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
//! paints no background of its own, which is exactly the CSS result for
//! anonymous boxes (CSS 2.2 §9.2.1.1) and line boxes. A text fragment is the
//! exception to "no entry": it paints glyph runs, so the caller must key it with
//! the computed style that shaped its run (see [`text`]). Generation numbers are
//! ignored by construction: a fragment tree is an immutable snapshot, so there
//! is no recycled-handle ABA problem to defend against.
//!
//! # Paint order
//!
//! Fragments are visited in tree pre-order, so every box paints its background
//! before its descendants paint theirs. After that walk, positioned boxes
//! (`relative`, `absolute`, `fixed`, `sticky`) and the descendants painted
//! inside them move after non-positioned items. Their order is the DOM tree
//! order supplied to [`DisplayListBuilder::set_tree_order`]. Allocation order
//! is only the fallback when that map is absent, because `createElement`
//! followed by a reversed `append` is not document order. A text fragment's
//! glyph run still paints after its ancestors' backgrounds. Floats, `z-index`,
//! and fragmentation are not reordered.
//!
//! # Paint property trees
//!
//! Every box also contributes the `PaintNG` property-tree nodes its computed style asks for,
//! and each emitted item carries the ids of the nodes it paints inside:
//!
//! * `transform`/`transform-origin` → one transform node (`effects` module).
//! * `opacity`/`filter` → one effect group node.
//! * a non-`visible` `overflow` axis → one clip node, parented to the ancestor clip.
//!
//! Identity input is elided: an untransformed, opaque, unclipped box references its parent's
//! nodes unchanged, and the root fragment references the tree roots. Property-tree ids are
//! emitted in fragment pre-order, so a parent's node index always precedes its children's.
//! Unsupported values are counted in [`effects::PropertyDiagnostics`] and the affected paint is
//! dropped; nothing is painted with a substituted property value.
//!
//! # Implemented phases and extension points
//!
//! The recorder emits box decoration, images and shaped glyphs with
//! transforms, opacity groups and overflow clips. Document callers supply
//! canvas bounds and the first HTML body to propagate the appropriate
//! background before painting the tree (CSS Backgrounds 3 §2.11).
//! Fragment-only callers paint box backgrounds without a document canvas.
//! Unresolved paint properties are counted in [`BuildDiagnostics`].
//!
//! `z-index` and float paint order are **not** implemented. `position: relative`,
//! `absolute`, `fixed`, and `sticky` boxes, with the descendants they contain, paint
//! after non-positioned content and in document order among themselves. That puts a
//! later relative canvas above an earlier absolute without lifting a following static
//! box above that absolute.
//!
//! Spec: CSS 2.2 §14.2 (background painting area) and Appendix E (painting
//! order), CSS Backgrounds 3 §3.1 (`background-color`), CSS 2.2 §11.2
//! (`visibility`), Aux Engine SPEC §13 (`PaintNG` property trees).

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

use ae_base::NodeSlot;
use ae_layout::{Fragment, FragmentKind, FragmentTree, PhysicalRect};
use ae_raster::{AffineTransform, Point, Rect};
use ae_style::ComputedStyle;
use ae_style::computed::{BoxPseudo, PropertyValue};

use crate::display::{
    DisplayItem, DisplayItemKind, DisplayList, HitTestRegion, HitTestScene, PaintPropertyTrees,
    ScrollContainerInfo,
};
use crate::properties::{ClipNodeId, EffectNodeId, TransformNodeId};

mod box_decoration;
pub mod decorators;
pub mod effects;

pub(crate) use box_decoration::{FilterPass, lower_filtered, lower_filtered_local};
pub use box_decoration::{FilteredContent, rasterize_svg_draws, rasterize_svg_draws_with_images};
pub mod text;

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
    /// Image items emitted (`img` content and background tiles).
    pub image_items: usize,
    /// Pixels allocated for SVG gradient and lighting surfaces.
    pub svg_surface_pixels: usize,
    /// Path commands, gradient stops, and dash entries SVG content has emitted.
    pub svg_output: usize,
    /// SVG effects whose surfaces exceeded the display-list raster budget.
    pub unsupported_svg_surfaces: usize,
    /// Image references that could not be painted (missing pixels, bad URL,
    /// empty source). Never a placeholder; the box keeps its other paint.
    pub unresolved_images: usize,
    /// Solid column-rule rectangles emitted.
    pub column_rule_items: usize,
    /// Column rules whose color was present but not a resolvable color.
    pub unresolved_column_rules: usize,
}

/// Stateful display-list builder over one fragment tree.
///
/// [`build_display_list`] is the frozen entry point. This type exists so tests and later paint
/// phases can inspect [`BuildDiagnostics`], read the property trees the emitted items reference,
/// and extend the per-fragment emission step without changing the entry point.
#[derive(Debug)]
pub struct DisplayListBuilder<'a> {
    /// DOM parent of each element node, when the embedder supplies it.
    /// 3D rendering-context membership follows the DOM tree even where the
    /// fragment tree hoists a box to its containing block
    /// (CSS Transforms 2 §4).
    dom_parents: std::collections::HashMap<ae_base::NodeSlot, ae_base::NodeSlot>,

    fragments: &'a FragmentTree,
    canvas: Option<box_decoration::canvas::Canvas<'a>>,
    styles: &'a StyleMap,
    images: Option<&'a crate::display::ImagePaintStore>,
    diagnostics: BuildDiagnostics,
    properties: PaintPropertyTrees,
    property_diagnostics: effects::PropertyDiagnostics,
    text: text::TextDiagnostics,
    /// Fragment pre-order slots whose text is inside the document selection.
    selection: HashSet<NodeSlot>,
    /// DOM preorder of each element. Positioned boxes sort by this, not by
    /// the slot allocated at `createElement`.
    tree_order: HashMap<NodeSlot, u32>,
    /// DOM nodes that should always allocate dedicated transform + effect
    /// property nodes so compositor animation ticks can retarget them in place.
    force_property_nodes: HashSet<NodeSlot>,
    /// Recorded transform/effect property handles for forced animated nodes.
    animated_handles: HashMap<NodeSlot, Vec<effects::AnimatedPropertyHandles>>,
    /// Per-element scroll offsets (`(scrollLeft, scrollTop)` in CSS pixels) for
    /// nested `overflow: hidden | scroll | auto` containers.
    element_scroll_offsets: HashMap<NodeSlot, Point>,
    /// Ancestor boxes whose text decorations reach each text fragment.
    decorators: decorators::TextDecorators,
    /// Flattened CSS 2.2 Appendix E hit-test regions from the most recent `build`.
    hit_regions: Vec<HitTestRegion>,
    /// Nested scrollable containers recorded during the most recent `build`.
    scroll_containers: Vec<ScrollContainerInfo>,
}

impl<'a> DisplayListBuilder<'a> {
    /// Creates a builder for `fragments` and its style side table.
    #[must_use]
    pub fn new(fragments: &'a FragmentTree, styles: &'a StyleMap) -> Self {
        Self {
            fragments,
            canvas: None,
            styles,
            images: None,
            diagnostics: BuildDiagnostics::default(),
            properties: PaintPropertyTrees::new(),
            property_diagnostics: effects::PropertyDiagnostics::default(),
            text: text::TextDiagnostics::default(),
            selection: HashSet::new(),
            tree_order: HashMap::new(),
            force_property_nodes: HashSet::new(),
            animated_handles: HashMap::new(),
            element_scroll_offsets: HashMap::new(),
            decorators: decorators::TextDecorators::default(),
            hit_regions: Vec::new(),
            scroll_containers: Vec::new(),
            dom_parents: std::collections::HashMap::new(),
        }
    }

    /// Creates a builder that can also paint raster images.
    ///
    /// `images` supplies decoded pixels for `img` fragments (by DOM slot) and
    /// `background-image` URLs (resolved through the store); anything missing
    /// stays unpainted with a typed diagnostic.
    #[must_use]
    pub fn with_images(
        fragments: &'a FragmentTree,
        styles: &'a StyleMap,
        images: &'a crate::display::ImagePaintStore,
    ) -> Self {
        Self {
            fragments,
            canvas: None,
            styles,
            images: Some(images),
            diagnostics: BuildDiagnostics::default(),
            properties: PaintPropertyTrees::new(),
            property_diagnostics: effects::PropertyDiagnostics::default(),
            text: text::TextDiagnostics::default(),
            selection: HashSet::new(),
            tree_order: HashMap::new(),
            force_property_nodes: HashSet::new(),
            animated_handles: HashMap::new(),
            element_scroll_offsets: HashMap::new(),
            decorators: decorators::TextDecorators::default(),
            hit_regions: Vec::new(),
            scroll_containers: Vec::new(),
            dom_parents: std::collections::HashMap::new(),
        }
    }

    /// Supplies the DOM parent of each element node, so 3D rendering-context
    /// membership follows the DOM tree where the fragment tree hoists a box
    /// to its containing block (CSS Transforms 2 §4). A transformed ancestor
    /// is always a containing block (CSS Transforms 1 §2), so re-parenting the
    /// transform context onto the DOM parent never changes the accumulated 2D
    /// matrix, only where flattening boundaries sit.
    pub fn set_dom_parents(
        &mut self,
        parents: std::collections::HashMap<ae_base::NodeSlot, ae_base::NodeSlot>,
    ) {
        self.dom_parents = parents;
    }

    /// Spec: CSS Backgrounds 3 §2.11. Propagate the document background
    /// once, independently of the root or body border box. The caller
    /// supplies the first direct HTML body child of an HTML root, if any.
    pub fn set_canvas_background(
        &mut self,
        root: (NodeSlot, &'a ComputedStyle),
        body: Option<(NodeSlot, &'a ComputedStyle)>,
        width: u32,
        height: u32,
    ) {
        self.canvas = box_decoration::canvas::Canvas::select(root, body, width, height);
    }

    /// Marks text fragments whose governing element is inside the document selection.
    ///
    /// `slots` are [`fragment_slot`] keys. A selected run paints `Highlight` behind
    /// glyphs drawn in `HighlightText`. An empty set paints no highlight. The set
    /// survives [`Self::build`].
    pub fn set_selected_fragments(&mut self, slots: impl IntoIterator<Item = NodeSlot>) {
        self.selection.clear();
        self.selection.extend(slots);
    }

    /// Supplies the ancestor boxes whose text decorations reach each text
    /// fragment. Without them a run has only the lines of its own style.
    ///
    /// Spec: CSS Text Decoration 4 §2.1.
    pub fn set_text_decorators(&mut self, decorators: decorators::TextDecorators) {
        self.decorators = decorators;
    }

    /// Records DOM preorder so positioned boxes paint in tree order.
    ///
    /// Spec: CSS 2.2 Appendix E. `z-index: auto` positioned descendants paint
    /// in tree order, which is not the order `createElement` allocated slots.
    /// An empty map keeps the allocation-order fallback used by fragment fixtures.
    pub fn set_tree_order(&mut self, order: HashMap<NodeSlot, u32>) {
        self.tree_order = order;
    }

    /// Marks DOM element slots that must allocate dedicated transform and
    /// effect property nodes (even when identity on this frame) so subsequent
    /// compositor animation ticks can retarget them in place.
    pub fn set_force_property_nodes(&mut self, nodes: impl IntoIterator<Item = NodeSlot>) {
        self.force_property_nodes.clear();
        self.force_property_nodes.extend(nodes);
    }

    /// Sets per-element CSS-pixel scroll offsets `(scrollLeft, scrollTop)` for
    /// nested `overflow: hidden | scroll | auto` containers so both painted
    /// display items and hit-test regions translate descendants identically
    /// inside their clipped padding box.
    ///
    /// Spec: CSS Overflow 3 §3; CSSOM View §7.
    pub fn set_element_scroll_offsets(&mut self, offsets: HashMap<NodeSlot, Point>) {
        self.element_scroll_offsets = offsets;
    }

    /// Returns the dedicated transform/effect handles captured during the most
    /// recent [`Self::build`] for nodes requested via
    /// [`Self::set_force_property_nodes`].
    #[must_use]
    pub fn animated_handles(&self) -> &HashMap<NodeSlot, Vec<effects::AnimatedPropertyHandles>> {
        &self.animated_handles
    }

    /// Returns the unified paint-order [`HitTestScene`] captured during the
    /// most recent [`Self::build`], sharing the exact [`PaintPropertyTrees`]
    /// produced for painting.
    #[must_use]
    pub fn hit_test_scene(&self) -> HitTestScene {
        HitTestScene {
            regions: self.hit_regions.clone(),
            scroll_containers: self.scroll_containers.clone(),
            properties: self.properties.clone(),
        }
    }

    /// Returns the flattened CSS 2.2 Appendix E hit-test regions from the most
    /// recent [`Self::build`].
    #[must_use]
    pub fn hit_regions(&self) -> &[HitTestRegion] {
        &self.hit_regions
    }

    /// Returns the nested scrollable containers discovered during the most
    /// recent [`Self::build`].
    #[must_use]
    pub fn scroll_containers(&self) -> &[ScrollContainerInfo] {
        &self.scroll_containers
    }

    ///
    /// Calling this again restarts from the beginning of the tree and rebuilds both the
    /// diagnostics counters and the property trees from scratch.
    #[must_use]
    pub fn build(&mut self) -> DisplayList {
        let mut inline_line_spans = HashMap::new();
        let mut line_counter = 0_u32;
        collect_inline_line_spans(
            &self.fragments.root,
            None,
            &mut line_counter,
            &mut inline_line_spans,
        );
        let mut recorder = Recorder {
            styles: self.styles,
            canvas: self.canvas,
            images: self.images,
            properties: PaintPropertyTrees::new(),
            diagnostics: BuildDiagnostics::default(),
            property_diagnostics: effects::PropertyDiagnostics::default(),
            text: text::TextDiagnostics::default(),
            items: Vec::new(),
            hit_regions: Vec::new(),
            scroll_containers: Vec::new(),
            contexts: vec![StackingContext::default()],
            positioned_layers: Vec::new(),
            inline_effects: HashMap::new(),
            active_sc: 0,
            paint_phase: NormalPaintPhase::Block,
            active_target: PaintTarget::Normal,
            paint_groups: HashMap::new(),
            seq: 0,
            index: 0,
            clips_at: HashMap::new(),
            selection: self.selection.clone(),
            tree_order: &self.tree_order,
            force_property_nodes: &self.force_property_nodes,
            element_scroll_offsets: &self.element_scroll_offsets,
            dom_parents: &self.dom_parents,
            node_child_transforms: HashMap::new(),
            animated_handles: HashMap::new(),
            text_clip_layers: None,
            current_box_origin: None,
            inline_line_spans,
            decorators: &self.decorators,
            ancestor_lines: HashMap::new(),
            shared_lines: text::SharedLines::default(),
            current_line: None,
            next_line: 0,
        };
        recorder.walk(
            &self.fragments.root,
            effects::PropertyContext::root(),
            false,
            false,
            false,
            None,
        );
        let (ordered_items, ordered_hits) = recorder.flatten_stacking_contexts();
        self.properties = recorder.properties;
        self.diagnostics = recorder.diagnostics;
        self.property_diagnostics = recorder.property_diagnostics;
        self.text = recorder.text;
        self.animated_handles = recorder.animated_handles;
        self.hit_regions = ordered_hits;
        self.scroll_containers = recorder.scroll_containers;
        DisplayList {
            items: ordered_items,
        }
    }

    /// Returns the counters from the most recent [`Self::build`].
    #[must_use]
    pub fn diagnostics(&self) -> &BuildDiagnostics {
        &self.diagnostics
    }

    /// Returns the property trees the most recent [`Self::build`] items reference.
    ///
    /// Items carry plain node indices, so they are only meaningful together with the trees
    /// that produced them. [`build_display_list`] drops these trees because its signature
    /// predates property trees; use this builder when the list is lowered or hit-tested.
    #[must_use]
    pub fn properties(&self) -> &PaintPropertyTrees {
        &self.properties
    }

    /// Returns the property-tree counters from the most recent [`Self::build`].
    #[must_use]
    pub fn property_diagnostics(&self) -> &effects::PropertyDiagnostics {
        &self.property_diagnostics
    }

    /// Returns the text-painting counters from the most recent [`Self::build`].
    #[must_use]
    pub fn text_diagnostics(&self) -> &text::TextDiagnostics {
        &self.text
    }
}

/// Builds a paint-order display list from a laid-out fragment tree.
///
/// This signature is the frozen paint entry point. Style input stays a decoupled
/// side table (see [`StyleMap`]); layout and paint never reach into `ae-dom` or a
/// render tree.
///
/// The returned items reference property-tree nodes, but this signature can only return the
/// item list. A caller that lowers or hit-tests the result must build through
/// [`DisplayListBuilder`] and pass [`DisplayListBuilder::properties`] alongside the list; node
/// ids from one build are not interchangeable with another build's trees.
#[must_use]
pub fn build_display_list(fragments: &FragmentTree, styles: &StyleMap) -> DisplayList {
    let mut builder = DisplayListBuilder::new(fragments, styles);
    builder.build()
}

/// One CSS 2.2 Appendix E stacking context.
///
/// Spec: CSS 2.2 §9.9.1 and Appendix E; CSS Color 3 §3.2 (`opacity < 1`);
/// CSS Filter Effects 1 §2 (`filter`); CSS Transforms 1 §2 (`transform`).
#[derive(Default)]
struct StackingContext {
    /// Document canvas background (root stacking context only, behind negative `z-index`).
    canvas_items: Vec<Range<usize>>,
    /// Step 2: background and borders of the element forming this stacking context.
    own_items: Vec<Range<usize>>,
    /// Step 2 hit-test regions for the stacking context root's own box.
    own_hits: Vec<Range<usize>>,
    /// Step 3: child stacking contexts with negative `z-index`.
    neg_z: Vec<ChildStackingEntry>,
    /// Step 4: in-flow non-positioned block-level descendants.
    normal_block_items: Vec<Range<usize>>,
    /// Step 5: non-positioned floats.
    normal_float_items: Vec<Range<usize>>,
    /// Step 6: in-flow inline-level descendants, line boxes, and text runs.
    normal_inline_items: Vec<Range<usize>>,
    /// Step 4 hit-test regions: in-flow non-positioned block boxes.
    normal_block_hits: Vec<Range<usize>>,
    /// Step 5 hit-test regions: in-flow non-positioned floats.
    normal_float_hits: Vec<Range<usize>>,
    /// Steps 6–7 hit-test regions: in-flow inline-blocks and text runs.
    normal_inline_hits: Vec<Range<usize>>,
    /// Step 10 (normal flow): outlines of non-positioned boxes.
    normal_outline_items: Vec<Range<usize>>,
    /// Step 8: positioned descendants with `z-index: auto`/`0` and non-positioned
    /// stacking contexts (`opacity < 1`, `filter`, `transform`), sorted in tree order.
    zero_or_auto: Vec<Step8Entry>,
    /// Step 9: child stacking contexts with positive `z-index`.
    pos_z: Vec<ChildStackingEntry>,
}

/// Child stacking context placed in step 3 (`neg_z`) or step 9 (`pos_z`).
#[derive(Clone, Copy)]
struct ChildStackingEntry {
    z_index: i32,
    tree_order: u32,
    seq: usize,
    sc_id: usize,
}

/// Entry placed in step 8 (`zero_or_auto`) of an enclosing stacking context.
#[derive(Clone, Copy)]
struct Step8Entry {
    tree_order: u32,
    seq: usize,
    kind: Step8Kind,
}

#[derive(Clone, Copy)]
enum Step8Kind {
    /// Child stacking context (`z-index: 0`, `fixed`/`sticky` `auto`, or `opacity`/`filter`/`transform`).
    StackingContext(usize),
    /// Positioned box with `z-index: auto` that does not create a stacking context.
    PositionedLayer(usize),
}

/// Non-stacking-context positioned layer (`position: relative`/`absolute` with `z-index: auto`).
#[derive(Default)]
struct PositionedLayer {
    block_items: Vec<Range<usize>>,
    float_items: Vec<Range<usize>>,
    inline_items: Vec<Range<usize>>,
    outline_items: Vec<Range<usize>>,
    hits: Vec<Range<usize>>,
}

#[derive(Clone, Copy)]
enum NormalHitBucket {
    Block,
    Float,
    Inline,
}

/// CSS 2.2 Appendix E normal-flow paint phasing within a stacking context.
#[derive(Clone, Copy, PartialEq, Eq)]
enum NormalPaintPhase {
    Block,
    Float,
    Inline,
}

/// Where newly emitted display items in the current fragment are recorded.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PaintTarget {
    /// Normal flow of `active_sc`.
    Normal,
    /// Positioned non-SC layer `layer_id` in `positioned_layers`.
    PositionedLayer(usize),
}

/// Reused effect group + stacking context for an inline `FragmentKind::Effect`
/// split across multiple line fragments or floats.
#[derive(Clone, Copy)]
struct InlineEffectEntry {
    sc_id: usize,
    children_context: effects::PropertyContext,
    suppress_children: bool,
}

/// One display-list recording pass: fragment cursor, counters, trees, and items.
/// Whether the computed style takes the box out of flow (hoisted in the
/// fragment tree to its containing block).
fn is_out_of_flow(style: &Arc<ComputedStyle>) -> bool {
    matches!(
        style.get("position"),
        Some(PropertyValue::Keyword(kw))
            if kw.eq_ignore_ascii_case("absolute") || kw.eq_ignore_ascii_case("fixed")
    )
}

struct Recorder<'a> {
    canvas: Option<box_decoration::canvas::Canvas<'a>>,
    styles: &'a StyleMap,
    images: Option<&'a crate::display::ImagePaintStore>,
    properties: PaintPropertyTrees,
    diagnostics: BuildDiagnostics,
    property_diagnostics: effects::PropertyDiagnostics,
    text: text::TextDiagnostics,
    items: Vec<DisplayItem>,
    hit_regions: Vec<HitTestRegion>,
    scroll_containers: Vec<ScrollContainerInfo>,
    /// Arena of CSS 2.2 Appendix E stacking contexts; index 0 is the root context.
    contexts: Vec<StackingContext>,
    /// Arena of non-SC positioned layers (`z-index: auto`).
    positioned_layers: Vec<PositionedLayer>,
    /// Maps `(enclosing_sc, parent_effect, element_dom_slot, currentcolor)` to
    /// the shared stacking context and effect property context for split inline
    /// effects.
    inline_effects: HashMap<(usize, EffectNodeId, NodeSlot, [u8; 4]), InlineEffectEntry>,
    /// Active stacking context for the fragment currently being walked.
    active_sc: usize,
    /// CSS 2.2 Appendix E phase of the fragment currently being walked.
    paint_phase: NormalPaintPhase,
    /// Active paint target within `active_sc`.
    active_target: PaintTarget,
    /// Positioned ancestor slot to its `(stacking_context, layer)` pair, so
    /// hoisted float fragments paint inside that ancestor's layer.
    paint_groups: HashMap<NodeSlot, (usize, usize)>,
    /// Monotonic tie-breaker for entries with equal `(z_index, tree_order)`.
    seq: usize,
    index: u32,
    /// Children-clip of each element, saved when that element's fragment is
    /// entered. An out-of-flow descendant whose containing block is an ancestor
    /// of a clip reads the containing block's clip back (CSS 2.2 §11.1.1).
    clips_at: HashMap<NodeSlot, Option<ClipNodeId>>,
    /// Fragment slots that paint the selection highlight. See
    /// [`DisplayListBuilder::set_selected_fragments`].
    selection: HashSet<NodeSlot>,
    tree_order: &'a HashMap<NodeSlot, u32>,
    force_property_nodes: &'a HashSet<NodeSlot>,
    element_scroll_offsets: &'a HashMap<NodeSlot, Point>,
    /// DOM parent of each element node (see
    /// [`DisplayListBuilder::set_dom_parents`]).
    dom_parents: &'a HashMap<NodeSlot, NodeSlot>,
    /// The transform context each walked element hands to its DOM children.
    node_child_transforms: HashMap<NodeSlot, TransformNodeId>,
    animated_handles: HashMap<NodeSlot, Vec<effects::AnimatedPropertyHandles>>,
    /// Active `background-clip: text` layers inherited from an enclosing box fragment.
    text_clip_layers: Option<std::sync::Arc<Vec<DisplayItemKind>>>,
    /// Enclosing box fragment's `(node, box_pseudo)` origin, used to avoid
    /// re-painting inline box decorations on text runs belonging to an element
    /// whose principal box already painted (e.g., blockified `display: run-in`).
    current_box_origin: Option<(NodeSlot, Option<ae_style::computed::BoxPseudo>)>,
    /// First and last line-box indices spanned by each inline element origin,
    /// used for `box-decoration-break: slice` (CSS Fragmentation 3 §5).
    inline_line_spans: HashMap<(NodeSlot, Option<ae_style::computed::BoxPseudo>), (u32, u32)>,
    /// See [`DisplayListBuilder::set_text_decorators`].
    decorators: &'a decorators::TextDecorators,
    /// Resolved ancestor lines, built once per chain of decorating boxes.
    ancestor_lines: HashMap<decorators::LineKey, Arc<[text::TextDecoration]>>,
    /// The lists themselves, shared by chains that draw alike.
    shared_lines: text::SharedLines,
    /// Pre-order index and baseline of the enclosing `FragmentKind::Line`
    /// during `walk`.
    current_line: Option<(u32, f32)>,
    /// Next `FragmentKind::Line` pre-order index to assign during `walk`.
    next_line: u32,
}

impl Recorder<'_> {
    /// The transform context `node`'s nearest recorded DOM ancestor hands its
    /// children, when the embedder supplied DOM parentage (see
    /// [`DisplayListBuilder::set_dom_parents`]).
    fn dom_parent_transform(&self, node: Option<NodeSlot>) -> Option<TransformNodeId> {
        let mut cursor = self.dom_parents.get(&node?);
        let mut hops = 0usize;
        while let Some(&parent) = cursor {
            if let Some(&tx) = self.node_child_transforms.get(&parent) {
                return Some(tx);
            }
            if hops > self.dom_parents.len() {
                return None;
            }
            cursor = self.dom_parents.get(&parent);
            hops += 1;
        }
        None
    }

    /// Visits `fragment` in pre-order, installing property nodes and emitting its paint.
    ///
    /// `suppressed` carries an unsupported ancestor property down the subtree: the walk still
    /// counts fragments and unsupported values, but paints nothing. `in_math` marks `MathML`
    /// descendants, whose glyphs layout scaled without recording the used size.
    #[allow(clippy::too_many_lines, clippy::too_many_arguments)]
    fn walk(
        &mut self,
        root: &Fragment,
        root_context: effects::PropertyContext,
        root_suppressed: bool,
        root_in_math: bool,
        root_is_flex_or_grid_item: bool,
        root_scroll_container: Option<NodeSlot>,
    ) {
        enum WalkTask<'f> {
            Enter {
                fragment: &'f Fragment,
                context: effects::PropertyContext,
                suppressed: bool,
                in_math: bool,
                is_flex_or_grid_item: bool,
                grid_idx: Option<usize>,
                active_scroll_container: Option<NodeSlot>,
            },
            Exit {
                saved_sc: usize,
                saved_target: PaintTarget,
                saved_phase: NormalPaintPhase,
                saved_text_clip: Option<std::sync::Arc<Vec<DisplayItemKind>>>,
                saved_box_origin: Option<(NodeSlot, Option<ae_style::computed::BoxPseudo>)>,
                saved_line: Option<(u32, f32)>,
                popped_grid: bool,
            },
        }

        let mut grids: Vec<box_decoration::SharedGridLines> = Vec::new();
        let mut stack = vec![WalkTask::Enter {
            fragment: root,
            context: root_context,
            suppressed: root_suppressed,
            in_math: root_in_math,
            is_flex_or_grid_item: root_is_flex_or_grid_item,
            grid_idx: None,
            active_scroll_container: root_scroll_container,
        }];

        while let Some(task) = stack.pop() {
            match task {
                WalkTask::Exit {
                    saved_sc,
                    saved_target,
                    saved_phase,
                    saved_text_clip,
                    saved_box_origin,
                    saved_line,
                    popped_grid,
                } => {
                    if popped_grid {
                        let _ = grids.pop();
                    }
                    self.active_sc = saved_sc;
                    self.active_target = saved_target;
                    self.paint_phase = saved_phase;
                    self.text_clip_layers = saved_text_clip;
                    self.current_box_origin = saved_box_origin;
                    self.current_line = saved_line;
                }
                WalkTask::Enter {
                    fragment,
                    mut context,
                    suppressed,
                    in_math,
                    is_flex_or_grid_item,
                    grid_idx,
                    active_scroll_container,
                } => {
                    let grid = grid_idx.and_then(|i| grids.get(i));
                    if let Some(cb) = fragment.clip_from
                        && let Some(clip) = self.clips_at.get(&cb).copied()
                    {
                        context.clip = clip;
                    }
                    let slot = fragment_slot(self.index);
                    self.index = self.index.saturating_add(1);
                    self.diagnostics.fragments += 1;

                    let styles = self.styles;
                    let style = styles.get(&slot);
                    if style.is_some() {
                        self.diagnostics.styled_fragments += 1;
                    } else {
                        self.diagnostics.unstyled_fragments += 1;
                    }
                    // Spec: CSS Transforms 2 §4 — a hoisted box (absolute or
                    // fixed position) participates in 3D rendering contexts
                    // through its DOM parent, not its containing block. Only
                    // out-of-flow boxes are hoisted, and every transformed
                    // ancestor is a containing block (CSS Transforms 1 §2),
                    // so for them the 2D accumulation is identical either way
                    // and only the flattening boundaries move.
                    let mut context = context;
                    if style.is_some_and(is_out_of_flow)
                        && let Some(dom_tx) = self.dom_parent_transform(fragment.node)
                        && dom_tx != context.transform
                        && let (Ok(via_dom), Ok(via_walk)) = (
                            self.properties.transforms.to_root(dom_tx),
                            self.properties.transforms.to_root(context.transform),
                        )
                        && via_dom == via_walk
                    {
                        context.transform = dom_tx;
                    }

                    let saved_sc = self.active_sc;
                    let saved_target = self.active_target;
                    let saved_phase = self.paint_phase;
                    if let Some(group) = fragment.paint_group()
                        && let Some(&(sc_id, layer_id)) = self.paint_groups.get(&group)
                    {
                        self.active_sc = sc_id;
                        self.active_target = PaintTarget::PositionedLayer(layer_id);
                    }
                    let saved_text_clip = self.text_clip_layers.clone();
                    let saved_box_origin = self.current_box_origin;
                    let saved_line = self.current_line;
                    self.paint_phase = match self.paint_phase {
                        phase @ (NormalPaintPhase::Float | NormalPaintPhase::Inline) => phase,
                        NormalPaintPhase::Block => match fragment.kind {
                            FragmentKind::Float { .. } => NormalPaintPhase::Float,
                            FragmentKind::Line
                            | FragmentKind::Text
                            | FragmentKind::InlineBlock
                            | FragmentKind::Effect => NormalPaintPhase::Inline,
                            _ => NormalPaintPhase::Block,
                        },
                    };
                    if matches!(fragment.kind, FragmentKind::Line) {
                        let line_id = self.next_line;
                        self.next_line = self.next_line.saturating_add(1);
                        let baseline = fragment.rect.y + fragment.line_ascent();
                        self.current_line =
                            text::narrow(baseline).map(|baseline| (line_id, baseline));
                    }
                    let mut children_context = context;
                    let mut children_suppressed = suppressed;
                    let mut child_scroll_container = active_scroll_container;

                    if matches!(
                        fragment.kind,
                        FragmentKind::Effect | FragmentKind::InlineBoundary
                    ) && let Some(style) = style
                    {
                        // `::first-line` can give one line's fragment of the
                        // box another `currentcolor`, so it is part of the key.
                        let cache_key = fragment.node.map(|node| {
                            let color = style.current_color().to_u8_rgba();
                            (self.active_sc, context.effect, node, color)
                        });
                        if let Some(entry) =
                            cache_key.and_then(|key| self.inline_effects.get(&key).copied())
                        {
                            children_context = entry.children_context;
                            children_suppressed = suppressed || entry.suppress_children;
                            self.active_sc = entry.sc_id;
                            self.active_target = PaintTarget::Normal;
                        } else {
                            let plan = effects::resolve(
                                style,
                                fragment.rect,
                                [
                                    fragment.border.top,
                                    fragment.border.right,
                                    fragment.border.bottom,
                                    fragment.border.left,
                                ],
                                &mut self.property_diagnostics,
                            );
                            let force_nodes = fragment
                                .node
                                .is_some_and(|node| self.force_property_nodes.contains(&node));
                            // Spec: CSS Transforms 2 §3 and §4 — `perspective`
                            // and `preserve-3d` act on an element's children,
                            // and a flat child flattens its own subtree. A
                            // child without transform properties still needs
                            // its own (identity, flat) node so deeper
                            // descendants do not inherit the container's 3D
                            // behavior directly.
                            let in_3d_container =
                                self.properties.transforms.is_preserve_3d(context.transform)
                                    || self
                                        .properties
                                        .transforms
                                        .perspective_of(context.transform)
                                        .is_some();
                            let installed = effects::install(
                                &plan,
                                context,
                                suppressed,
                                force_nodes || in_3d_container,
                                &mut self.properties,
                                &mut self.property_diagnostics,
                            );
                            if force_nodes
                                && !installed.suppress_own
                                && !plan.has_multi_filter()
                                && let Some(dom_node) = fragment.node
                                && installed.own.transform != context.transform
                                && installed.own.effect != context.effect
                            {
                                self.animated_handles.entry(dom_node).or_default().push(
                                    effects::AnimatedPropertyHandles {
                                        transform: installed.own.transform,
                                        effect: installed.own.effect,
                                        border_box: fragment.rect,
                                    },
                                );
                            }
                            children_context = installed.children;
                            children_suppressed = suppressed || installed.suppress_children;
                            if let Some(node) = fragment.node {
                                self.node_child_transforms
                                    .insert(node, children_context.transform);
                            }
                            let created_effect = plan.creates_effect_stacking_context();
                            let (sc_id, _) = self.enter_stacking_for_style(
                                Some(style.as_ref()),
                                fragment.node,
                                slot,
                                created_effect,
                                is_flex_or_grid_item,
                            );
                            if let Some(key) = cache_key
                                && (created_effect || installed.suppress_children)
                            {
                                self.inline_effects.insert(
                                    key,
                                    InlineEffectEntry {
                                        sc_id,
                                        children_context,
                                        suppress_children: installed.suppress_children,
                                    },
                                );
                            }
                        }
                        let inline_bounds = fragment
                            .inline_content_box
                            .and_then(|(cy, ch)| {
                                paint_rect(ae_layout::PhysicalRect {
                                    x: fragment.rect.x,
                                    y: cy,
                                    width: fragment.rect.width,
                                    height: ch,
                                })
                            })
                            .or_else(|| paint_rect(fragment.rect));
                        if !children_suppressed
                            && matches!(fragment.kind, FragmentKind::Effect)
                            && targets_originating_element(fragment)
                            && let Some(dom_node) = fragment.node
                            && let Some(rect) = inline_bounds
                            && !rect.is_empty()
                        {
                            let idx = self.hit_regions.len();
                            self.hit_regions.push(HitTestRegion {
                                dom_node,
                                rect,
                                transform: children_context.transform,
                                clip: children_context.clip,
                                scroll: children_context.scroll,
                                scroll_container: active_scroll_container,
                                is_text: false,
                                pointer_events_none: is_pointer_events_none(style),
                                visibility_hidden: !paints_visible(style),
                            });
                            self.push_hit_range(idx..idx + 1, NormalHitBucket::Inline);
                        }
                        let already_painted_box = fragment.node.is_some_and(|node| {
                            self.current_box_origin == Some((node, fragment.box_pseudo))
                        });
                        if !children_suppressed
                            && !already_painted_box
                            && effect_wraps_nested_text(fragment)
                        {
                            let start = self.items.len();
                            let edges = self.inline_fragment_edges(fragment);
                            if box_decoration::emit_inline_box(
                                fragment,
                                slot,
                                style,
                                self.images,
                                edges,
                                &mut self.items,
                            ) {
                                for item in &mut self.items[start..] {
                                    item.transform = children_context.transform;
                                    item.clip = children_context.clip;
                                    item.effect = children_context.effect;
                                    item.scroll = children_context.scroll;
                                }
                                if start < self.items.len() {
                                    self.push_range(start..self.items.len(), false);
                                }
                            }
                        }
                    }

                    if is_box(&fragment.kind)
                        && let Some(style) = style
                    {
                        self.current_box_origin =
                            fragment.node.map(|node| (node, fragment.box_pseudo));
                        let plan = effects::resolve(
                            style,
                            fragment.rect,
                            [
                                fragment.border.top,
                                fragment.border.right,
                                fragment.border.bottom,
                                fragment.border.left,
                            ],
                            &mut self.property_diagnostics,
                        );
                        let force_nodes = fragment
                            .node
                            .is_some_and(|node| self.force_property_nodes.contains(&node));
                        // Spec: CSS Transforms 2 §3 and §4 — see the box path
                        // above: children of a 3D container always get their
                        // own flat node.
                        let in_3d_container =
                            self.properties.transforms.is_preserve_3d(context.transform)
                                || self
                                    .properties
                                    .transforms
                                    .perspective_of(context.transform)
                                    .is_some();
                        let mut installed = effects::install(
                            &plan,
                            context,
                            suppressed,
                            force_nodes || in_3d_container,
                            &mut self.properties,
                            &mut self.property_diagnostics,
                        );
                        let mut group_masked = false;
                        if let Some(group_mask) = box_decoration::build_group_mask(
                            fragment.rect,
                            [
                                fragment.border.top,
                                fragment.border.right,
                                fragment.border.bottom,
                                fragment.border.left,
                            ],
                            !fragment.children.is_empty(),
                            style,
                            self.images,
                        ) && let Ok(mask_id) = self.properties.effects.insert_mask(group_mask)
                            && let Ok(eff_id) = self.properties.effects.insert_full(
                                installed.own.effect,
                                1.0,
                                crate::properties::FilterEffect::None,
                                ae_raster::BlendMode::Normal,
                                Some(mask_id),
                            )
                        {
                            installed.own.effect = eff_id;
                            installed.children.effect = eff_id;
                            self.properties
                                .group_spaces
                                .insert(eff_id, installed.own.transform);
                            self.property_diagnostics.effect_nodes += 1;
                            group_masked = true;
                        }
                        if force_nodes
                            && !installed.suppress_own
                            && !plan.has_multi_filter()
                            && let Some(dom_node) = fragment.node
                            && installed.own.transform != context.transform
                            && installed.own.effect != context.effect
                        {
                            self.animated_handles.entry(dom_node).or_default().push(
                                effects::AnimatedPropertyHandles {
                                    transform: installed.own.transform,
                                    effect: installed.own.effect,
                                    border_box: fragment.rect,
                                },
                            );
                        }
                        children_context = installed.children;
                        children_suppressed = suppressed || installed.suppress_children;
                        if let Some(node) = fragment.node {
                            self.node_child_transforms
                                .insert(node, children_context.transform);
                        }
                        let creates_effect_sc =
                            plan.creates_effect_stacking_context() || group_masked;
                        let (_, is_sc_root) = self.enter_stacking_for_style(
                            Some(style.as_ref()),
                            fragment.node,
                            slot,
                            creates_effect_sc,
                            is_flex_or_grid_item,
                        );
                        let own_suppressed = suppressed || installed.suppress_own;
                        self.record_box(
                            fragment,
                            slot,
                            style,
                            grid,
                            installed.own,
                            own_suppressed,
                            is_sc_root,
                            group_masked,
                        );
                        let mut own_scroll_container = active_scroll_container;
                        if !own_suppressed
                            && slot != fragment_slot(0)
                            && let Some(dom_node) = fragment.node
                            && fragment.box_pseudo.is_none()
                            && let Some(scroll_kind) = overflow_scroll_kind(style)
                        {
                            let (pad_rect, max_scroll_x, max_scroll_y) =
                                compute_scroll_container_bounds(fragment, scroll_kind);
                            if let Some(padding_box) = pad_rect {
                                if scroll_kind.user_scrollable() {
                                    self.scroll_containers.push(ScrollContainerInfo {
                                        dom_node,
                                        padding_box,
                                        max_scroll_x,
                                        max_scroll_y,
                                        transform: installed.own.transform,
                                        clip: installed.own.clip,
                                        scroll: installed.own.scroll,
                                    });
                                    if max_scroll_x > 0.0 || max_scroll_y > 0.0 {
                                        child_scroll_container = Some(dom_node);
                                        own_scroll_container = Some(dom_node);
                                    }
                                }
                                if let Some(&raw_offset) =
                                    self.element_scroll_offsets.get(&dom_node)
                                {
                                    let clamped_x = raw_offset.x.clamp(0.0, max_scroll_x);
                                    let clamped_y = raw_offset.y.clamp(0.0, max_scroll_y);
                                    if (clamped_x != 0.0 || clamped_y != 0.0)
                                        && let Ok(tx_id) = self.properties.transforms.insert(
                                            children_context.transform,
                                            AffineTransform::translation(-clamped_x, -clamped_y),
                                        )
                                    {
                                        children_context.transform = tx_id;
                                    }
                                }
                            }
                        }
                        if !own_suppressed {
                            self.record_box_hit_region(
                                fragment,
                                style,
                                installed.own,
                                is_sc_root,
                                own_scroll_container,
                            );
                        }
                        if !(suppressed || installed.suppress_own)
                            && box_decoration::has_background_clip_text(style)
                        {
                            let layers = box_decoration::build_text_clip_background_layers(
                                fragment,
                                style,
                                slot,
                                self.images,
                                &mut self.diagnostics,
                            );
                            self.text_clip_layers =
                                (!layers.is_empty()).then(|| std::sync::Arc::new(layers));
                        }
                    }

                    self.paint_text_fragment(fragment, slot, style, context, suppressed, in_math);
                    self.record_text_hit_region(fragment, style, context, active_scroll_container);
                    self.paint_column_rule(fragment, slot, style, context, suppressed);

                    if let Some(node) = fragment.node {
                        self.clips_at.entry(node).or_insert(children_context.clip);
                    }

                    let child_in_math = in_math || matches!(fragment.kind, FragmentKind::Math);
                    let (child_grid_idx, popped_grid) = match fragment.kind {
                        FragmentKind::Table => {
                            grids.push(box_decoration::SharedGridLines::collect(fragment));
                            (Some(grids.len() - 1), true)
                        }
                        FragmentKind::TableRowGroup | FragmentKind::TableRow => (grid_idx, false),
                        _ => (None, false),
                    };
                    let child_is_flex_or_grid_item =
                        matches!(fragment.kind, FragmentKind::Flex | FragmentKind::Grid);
                    stack.push(WalkTask::Exit {
                        saved_sc,
                        saved_target,
                        saved_phase,
                        saved_text_clip,
                        saved_box_origin,
                        saved_line,
                        popped_grid,
                    });
                    for child in fragment.children.iter().rev() {
                        stack.push(WalkTask::Enter {
                            fragment: child,
                            context: children_context,
                            suppressed: children_suppressed,
                            in_math: child_in_math,
                            is_flex_or_grid_item: child_is_flex_or_grid_item,
                            grid_idx: child_grid_idx,
                            active_scroll_container: child_scroll_container,
                        });
                    }
                }
            }
        }
    }

    /// Returns `(is_first_line, is_last_line)` for an inline fragment across
    /// line breaks (`box-decoration-break: slice`, CSS Fragmentation 3 §5).
    fn inline_fragment_edges(&self, fragment: &Fragment) -> (bool, bool) {
        let Some((line_id, _)) = self.current_line else {
            return (true, true);
        };
        let Some(node) = fragment.node else {
            return (true, true);
        };
        let Some(&(first, last)) = self.inline_line_spans.get(&(node, fragment.box_pseudo)) else {
            return (true, true);
        };
        (line_id == first, line_id == last)
    }

    /// Resolves whether a fragment establishes a new stacking context or a
    /// positioned `z-index: auto` layer, updates `active_sc`/`active_target`,
    /// and returns `(active_sc, is_sc_root)`.
    ///
    /// Spec: CSS 2.2 §9.9.1 and Appendix E; CSS Color 3 §3.2; CSS Filter
    /// Effects 1 §2; CSS Transforms 1 §2; CSS Positioned Layout 3 §3.4 & §3.6.
    fn enter_stacking_for_style(
        &mut self,
        style: Option<&ComputedStyle>,
        node: Option<NodeSlot>,
        slot: NodeSlot,
        creates_effect_sc: bool,
        is_flex_or_grid_item: bool,
    ) -> (usize, bool) {
        if slot == fragment_slot(0) {
            return (0, true);
        }
        let Some(style) = style else {
            return (self.active_sc, false);
        };
        let position = position_kind(style);
        // Spec: CSS Flexbox 1 §4, CSS Grid 1 §5.4 — flex/grid items establish
        // stacking contexts when `z-index` is non-auto even if `position: static`.
        let z_index = if position.is_some() || is_flex_or_grid_item {
            parsed_z_index(style)
        } else {
            None
        };
        let is_fixed_or_sticky = matches!(position, Some(PositionKind::FixedOrSticky));
        // Spec: CSS Compositing 1 §3.1 — `isolation: isolate` establishes a stacking context.
        let is_isolated = matches!(
            style.get("isolation"),
            Some(PropertyValue::Keyword(kw))
                if kw.eq_ignore_ascii_case("isolate")
        );
        let creates_sc =
            creates_effect_sc || z_index.is_some() || is_fixed_or_sticky || is_isolated;
        let order = self.element_tree_order(node, slot);
        if creates_sc {
            let parent_sc = self.active_sc;
            let sc_id = self.contexts.len();
            self.contexts.push(StackingContext::default());
            let seq = self.next_seq();
            match z_index {
                Some(z) if z < 0 => {
                    self.contexts[parent_sc].neg_z.push(ChildStackingEntry {
                        z_index: z,
                        tree_order: order,
                        seq,
                        sc_id,
                    });
                }
                Some(z) if z > 0 => {
                    self.contexts[parent_sc].pos_z.push(ChildStackingEntry {
                        z_index: z,
                        tree_order: order,
                        seq,
                        sc_id,
                    });
                }
                _ => {
                    self.contexts[parent_sc].zero_or_auto.push(Step8Entry {
                        tree_order: order,
                        seq,
                        kind: Step8Kind::StackingContext(sc_id),
                    });
                }
            }
            self.active_sc = sc_id;
            self.active_target = PaintTarget::Normal;
            return (sc_id, true);
        }
        if position.is_some() {
            let layer_id = self.positioned_layers.len();
            self.positioned_layers.push(PositionedLayer::default());
            let seq = self.next_seq();
            self.contexts[self.active_sc].zero_or_auto.push(Step8Entry {
                tree_order: order,
                seq,
                kind: Step8Kind::PositionedLayer(layer_id),
            });
            if let Some(owner) = node {
                self.paint_groups.insert(owner, (self.active_sc, layer_id));
            }
            self.active_target = PaintTarget::PositionedLayer(layer_id);
        }
        (self.active_sc, false)
    }

    fn element_tree_order(&self, node: Option<NodeSlot>, slot: NodeSlot) -> u32 {
        match node {
            Some(node) => self
                .tree_order
                .get(&node)
                .copied()
                .unwrap_or_else(|| node.raw_index()),
            None => slot.raw_index(),
        }
    }

    fn next_seq(&mut self) -> usize {
        let seq = self.seq;
        self.seq = self.seq.saturating_add(1);
        seq
    }

    /// SVG 2 §8.2 and WHATWG HTML §15.3.12. Apply each clip in the element's
    /// local paint space, intersected with any ancestor clips.
    fn clip_items(
        &mut self,
        viewport: box_decoration::ItemClip,
        context: effects::PropertyContext,
    ) {
        let clip = self
            .properties
            .clips
            .insert(context.clip, context.transform, viewport.shape);
        if let Ok(id) = clip {
            self.property_diagnostics.clip_nodes += 1;
            for item in &mut self.items[viewport.items] {
                item.clip = Some(id);
            }
        } else {
            self.property_diagnostics.property_node_failures += 1;
            self.items.drain(viewport.items);
        }
    }

    /// Paint the canvas and box in the correct effect group. Only the
    /// local box inherits the element transform and clipping chain.
    #[allow(clippy::too_many_arguments)]
    #[allow(clippy::too_many_arguments)]
    fn record_box(
        &mut self,
        fragment: &Fragment,
        slot: NodeSlot,
        style: &ComputedStyle,
        grid: Option<&box_decoration::SharedGridLines>,
        own: effects::PropertyContext,
        suppressed: bool,
        is_sc_root: bool,
        group_masked: bool,
    ) {
        // Spec: Compositing 1 §8.4. The canvas belongs to the root
        // group, independent of the body's effects or the root box clip.
        if slot == fragment_slot(0)
            && let Some(canvas) = self.canvas
        {
            let canvas_start = self.items.len();
            canvas.emit(
                fragment,
                self.images,
                &mut self.diagnostics,
                &mut self.items,
            );
            for item in &mut self.items[canvas_start..] {
                item.effect = own.effect;
            }
            if canvas_start < self.items.len() {
                self.contexts[0]
                    .canvas_items
                    .push(canvas_start..self.items.len());
            }
        }
        if paints_visible(style) {
            if suppressed {
                self.property_diagnostics.suppressed_backgrounds += 1;
            } else {
                let start = self.items.len();
                let (clips, transforms, outline_start) = box_decoration::emit_box(
                    fragment,
                    grid.filter(|_| own.transform == TransformNodeId::ROOT),
                    slot,
                    style,
                    &mut box_decoration::BoxPaint {
                        images: self.images,
                        text: &mut self.text,
                        canvas_source: self.canvas.map(|canvas| canvas.source),
                        group_masked,
                    },
                    &mut self.diagnostics,
                    &mut self.items,
                );
                for item in &mut self.items[start..] {
                    item.transform = own.transform;
                    item.clip = own.clip;
                    item.effect = own.effect;
                    item.scroll = own.scroll;
                }
                for tx in transforms {
                    if let Ok(tx_id) = self.properties.transforms.insert(own.transform, tx.local) {
                        for item in &mut self.items[tx.items] {
                            item.transform = tx_id;
                        }
                    }
                }
                for clip in clips {
                    self.clip_items(clip, own);
                }
                let end = self.items.len();
                if start < end {
                    let bg_end = outline_start.min(end);
                    if start < bg_end {
                        if is_sc_root {
                            self.contexts[self.active_sc].own_items.push(start..bg_end);
                        } else {
                            self.push_range(start..bg_end, false);
                        }
                    }
                    if bg_end < end {
                        self.push_range(bg_end..end, true);
                    }
                }
            }
        }
    }

    /// Paints a text run inside the current ancestor group.
    ///
    /// Spec: CSS Color 3 §3.2 (opacity applies to the element as one group);
    /// CSS Transforms 1 §2 (a transform applies to the element and its descendants).
    fn paint_text_fragment(
        &mut self,
        fragment: &Fragment,
        slot: NodeSlot,
        style: Option<&Arc<ComputedStyle>>,
        context: effects::PropertyContext,
        suppressed: bool,
        in_math: bool,
    ) {
        if !matches!(fragment.kind, FragmentKind::Text) {
            return;
        }
        if suppressed {
            self.text.hidden_text_fragments += 1;
            return;
        }
        let clip_bg_layers = style
            .filter(|s| box_decoration::has_background_clip_text(s))
            .and_then(|s| {
                let layers = box_decoration::build_text_clip_background_layers(
                    fragment,
                    s,
                    slot,
                    self.images,
                    &mut self.diagnostics,
                );
                (!layers.is_empty()).then_some(layers)
            })
            .or_else(|| self.text_clip_layers.as_deref().cloned());
        let start = self.items.len();
        let already_painted_box = fragment
            .node
            .is_some_and(|node| self.current_box_origin == Some((node, fragment.box_pseudo)));
        let edges = self.inline_fragment_edges(fragment);
        let inline_box_painted = already_painted_box
            || style.is_some_and(|s| {
                !in_math
                    && box_decoration::emit_inline_box(
                        fragment,
                        slot,
                        s,
                        self.images,
                        edges,
                        &mut self.items,
                    )
            });
        let above = self.decorators.key(slot).map(|key| {
            let (decorators, diagnostics) = (self.decorators, &mut self.text);
            let shared = &mut self.shared_lines;
            Arc::clone(self.ancestor_lines.entry(key).or_insert_with(|| {
                text::ancestor_lines(&decorators.boxes(key), shared, diagnostics)
            }))
        });
        text::emit_text(
            fragment,
            slot,
            style.map(Arc::as_ref),
            in_math,
            self.selection.contains(&slot),
            inline_box_painted,
            text::Ancestry {
                underline_right: self.decorators.underline_right(slot),
                lines: above.as_ref(),
                line_baseline: self.current_line.map(|(_, baseline)| baseline),
            },
            &mut self.text,
            &mut self.items,
        );
        if let Some(layers) = clip_bg_layers
            && start < self.items.len()
        {
            let emitted = self.items.split_off(start);
            for item in emitted {
                if let DisplayItemKind::GlyphRun(ref run) = item.kind {
                    self.items.push(DisplayItem {
                        node: item.node,
                        kind: DisplayItemKind::ClippedTextBackground {
                            layers: layers.clone(),
                            mask: run.clone(),
                        },
                        transform: item.transform,
                        clip: item.clip,
                        effect: item.effect,
                        scroll: item.scroll,
                    });
                }
                self.items.push(item);
            }
        }
        for item in &mut self.items[start..] {
            item.transform = context.transform;
            item.clip = context.clip;
            item.effect = context.effect;
            item.scroll = context.scroll;
        }
        if start < self.items.len() {
            self.push_range(start..self.items.len(), false);
        }
    }

    fn record_box_hit_region(
        &mut self,
        fragment: &Fragment,
        style: &ComputedStyle,
        own: effects::PropertyContext,
        is_sc_root: bool,
        scroll_container: Option<NodeSlot>,
    ) {
        if !targets_originating_element(fragment) {
            return;
        }
        let Some(dom_node) = fragment.node else {
            return;
        };
        let Some(rect) = paint_rect(fragment.rect) else {
            return;
        };
        if rect.is_empty() {
            return;
        }
        let idx = self.hit_regions.len();
        self.hit_regions.push(HitTestRegion {
            dom_node,
            rect,
            transform: own.transform,
            clip: own.clip,
            scroll: own.scroll,
            scroll_container,
            is_text: false,
            pointer_events_none: is_pointer_events_none(style),
            visibility_hidden: !paints_visible(style),
        });
        let range = idx..idx + 1;
        if is_sc_root {
            self.contexts[self.active_sc].own_hits.push(range);
        } else {
            let bucket = match fragment.kind {
                FragmentKind::Float { .. } => NormalHitBucket::Float,
                FragmentKind::InlineBlock => NormalHitBucket::Inline,
                _ => NormalHitBucket::Block,
            };
            self.push_hit_range(range, bucket);
        }
    }

    fn record_text_hit_region(
        &mut self,
        fragment: &Fragment,
        style: Option<&Arc<ComputedStyle>>,
        context: effects::PropertyContext,
        scroll_container: Option<NodeSlot>,
    ) {
        if !matches!(fragment.kind, FragmentKind::Text) || !targets_originating_element(fragment) {
            return;
        }
        let Some(dom_node) = fragment.node else {
            return;
        };
        let Some(rect) = paint_rect(fragment.rect) else {
            return;
        };
        if rect.is_empty() {
            return;
        }
        let idx = self.hit_regions.len();
        self.hit_regions.push(HitTestRegion {
            dom_node,
            rect,
            transform: context.transform,
            clip: context.clip,
            scroll: context.scroll,
            scroll_container,
            is_text: true,
            pointer_events_none: style.is_some_and(|s| is_pointer_events_none(s)),
            visibility_hidden: style.is_some_and(|s| !paints_visible(s)),
        });
        self.push_hit_range(idx..idx + 1, NormalHitBucket::Inline);
    }

    fn push_hit_range(&mut self, range: Range<usize>, bucket: NormalHitBucket) {
        match self.active_target {
            PaintTarget::Normal => match bucket {
                NormalHitBucket::Block => {
                    self.contexts[self.active_sc].normal_block_hits.push(range);
                }
                NormalHitBucket::Float => {
                    self.contexts[self.active_sc].normal_float_hits.push(range);
                }
                NormalHitBucket::Inline => {
                    self.contexts[self.active_sc].normal_inline_hits.push(range);
                }
            },
            PaintTarget::PositionedLayer(layer_id) => {
                self.positioned_layers[layer_id].hits.push(range);
            }
        }
    }

    /// Records a range of newly emitted display items in the active paint target.
    fn push_range(&mut self, range: Range<usize>, is_outline: bool) {
        match self.active_target {
            PaintTarget::Normal => {
                if is_outline {
                    self.contexts[self.active_sc]
                        .normal_outline_items
                        .push(range);
                } else {
                    match self.paint_phase {
                        NormalPaintPhase::Block => {
                            self.contexts[self.active_sc].normal_block_items.push(range);
                        }
                        NormalPaintPhase::Float => {
                            self.contexts[self.active_sc].normal_float_items.push(range);
                        }
                        NormalPaintPhase::Inline => {
                            self.contexts[self.active_sc]
                                .normal_inline_items
                                .push(range);
                        }
                    }
                }
            }
            PaintTarget::PositionedLayer(layer_id) => {
                let layer = &mut self.positioned_layers[layer_id];
                if is_outline {
                    layer.outline_items.push(range);
                } else {
                    match self.paint_phase {
                        NormalPaintPhase::Block => layer.block_items.push(range),
                        NormalPaintPhase::Float => layer.float_items.push(range),
                        NormalPaintPhase::Inline => layer.inline_items.push(range),
                    }
                }
            }
        }
    }

    /// Flattens the hierarchical CSS 2.2 Appendix E stacking-context tree into
    /// final display-list and hit-test paint order.
    fn flatten_stacking_contexts(&mut self) -> (Vec<DisplayItem>, Vec<HitTestRegion>) {
        let mut pool: Vec<Option<DisplayItem>> = self.items.drain(..).map(Some).collect();
        let mut hit_pool: Vec<Option<HitTestRegion>> =
            self.hit_regions.drain(..).map(Some).collect();
        let mut out = Vec::with_capacity(pool.len());
        let mut hit_out = Vec::with_capacity(hit_pool.len());
        self.emit_stacking_context(0, &mut pool, &mut out, &mut hit_pool, &mut hit_out);
        (out, hit_out)
    }

    fn emit_stacking_context(
        &mut self,
        root_sc_id: usize,
        pool: &mut [Option<DisplayItem>],
        out: &mut Vec<DisplayItem>,
        hit_pool: &mut [Option<HitTestRegion>],
        hit_out: &mut Vec<HitTestRegion>,
    ) {
        enum EmitTask {
            Enter(usize),
            Normal(Box<StackingContext>),
            PositionedLayer(usize),
        }

        let mut stack = vec![EmitTask::Enter(root_sc_id)];
        while let Some(task) = stack.pop() {
            match task {
                EmitTask::Enter(sc_id) => {
                    let mut sc = std::mem::take(&mut self.contexts[sc_id]);
                    for range in std::mem::take(&mut sc.canvas_items) {
                        drain_range(range, pool, out);
                    }
                    for range in std::mem::take(&mut sc.own_items) {
                        drain_range(range, pool, out);
                    }
                    for range in std::mem::take(&mut sc.own_hits) {
                        drain_range(range, hit_pool, hit_out);
                    }
                    let mut neg_z = std::mem::take(&mut sc.neg_z);
                    neg_z.sort_by_key(|entry| (entry.z_index, entry.tree_order, entry.seq));
                    stack.push(EmitTask::Normal(Box::new(sc)));
                    for entry in neg_z.into_iter().rev() {
                        stack.push(EmitTask::Enter(entry.sc_id));
                    }
                }
                EmitTask::Normal(mut sc) => {
                    for range in sc.normal_block_items {
                        drain_range(range, pool, out);
                    }
                    for range in sc.normal_float_items {
                        drain_range(range, pool, out);
                    }
                    for range in sc.normal_inline_items {
                        drain_range(range, pool, out);
                    }
                    for range in sc.normal_block_hits {
                        drain_range(range, hit_pool, hit_out);
                    }
                    for range in sc.normal_float_hits {
                        drain_range(range, hit_pool, hit_out);
                    }
                    for range in sc.normal_inline_hits {
                        drain_range(range, hit_pool, hit_out);
                    }
                    for range in sc.normal_outline_items {
                        drain_range(range, pool, out);
                    }
                    sc.zero_or_auto
                        .sort_by_key(|entry| (entry.tree_order, entry.seq));
                    sc.pos_z
                        .sort_by_key(|entry| (entry.z_index, entry.tree_order, entry.seq));
                    for entry in sc.pos_z.into_iter().rev() {
                        stack.push(EmitTask::Enter(entry.sc_id));
                    }
                    for entry in sc.zero_or_auto.into_iter().rev() {
                        match entry.kind {
                            Step8Kind::StackingContext(child_sc) => {
                                stack.push(EmitTask::Enter(child_sc));
                            }
                            Step8Kind::PositionedLayer(layer_id) => {
                                stack.push(EmitTask::PositionedLayer(layer_id));
                            }
                        }
                    }
                }
                EmitTask::PositionedLayer(layer_id) => {
                    let layer = std::mem::take(&mut self.positioned_layers[layer_id]);
                    for range in layer.block_items {
                        drain_range(range, pool, out);
                    }
                    for range in layer.float_items {
                        drain_range(range, pool, out);
                    }
                    for range in layer.inline_items {
                        drain_range(range, pool, out);
                    }
                    for range in layer.outline_items {
                        drain_range(range, pool, out);
                    }
                    for range in layer.hits {
                        drain_range(range, hit_pool, hit_out);
                    }
                }
            }
        }
    }

    /// A column rule is not a box. It paints in the parent's property context,
    /// under the column content that follows it in the tree.
    fn paint_column_rule(
        &mut self,
        fragment: &Fragment,
        slot: NodeSlot,
        style: Option<&Arc<ComputedStyle>>,
        context: effects::PropertyContext,
        suppressed: bool,
    ) {
        if !matches!(fragment.kind, FragmentKind::ColumnRule) {
            return;
        }
        if suppressed {
            return;
        }
        let Some(style) = style else {
            self.diagnostics.unresolved_column_rules += 1;
            return;
        };
        let start = self.items.len();
        box_decoration::emit_column_rule(
            fragment,
            slot,
            style,
            &mut self.diagnostics,
            &mut self.items,
        );
        for item in &mut self.items[start..] {
            item.transform = context.transform;
            item.clip = context.clip;
            item.effect = context.effect;
            item.scroll = context.scroll;
        }
        if start < self.items.len() {
            self.push_range(start..self.items.len(), false);
        }
    }
}

fn drain_range<T>(range: Range<usize>, pool: &mut [Option<T>], out: &mut Vec<T>) {
    for index in range {
        if let Some(item) = pool.get_mut(index).and_then(Option::take) {
            out.push(item);
        }
    }
}

/// Whether a hit on `fragment` targets its element. `::before` and `::after`
/// boxes hit-test as their originating element (CSS Pseudo-Elements 4 §2).
fn targets_originating_element(fragment: &Fragment) -> bool {
    matches!(
        fragment.box_pseudo,
        None | Some(BoxPseudo::Before | BoxPseudo::After)
    )
}

fn is_pointer_events_none(style: &ComputedStyle) -> bool {
    matches!(
        style.get("pointer-events"),
        Some(PropertyValue::Keyword(kw)) if kw.eq_ignore_ascii_case("none")
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AxisScrollMode {
    None,
    Programmatic,
    User,
}

impl AxisScrollMode {
    const fn allows_scroll(self) -> bool {
        !matches!(self, Self::None)
    }
}

#[derive(Clone, Copy)]
struct OverflowScrollAxes {
    x: AxisScrollMode,
    y: AxisScrollMode,
}

impl OverflowScrollAxes {
    const fn user_scrollable(self) -> bool {
        matches!(self.x, AxisScrollMode::User) || matches!(self.y, AxisScrollMode::User)
    }
}

fn overflow_axis_mode(style: &ComputedStyle, axis: &str) -> AxisScrollMode {
    let val = style.get(axis).or_else(|| style.get("overflow"));
    match val {
        Some(PropertyValue::Keyword(kw))
            if kw.eq_ignore_ascii_case("auto") || kw.eq_ignore_ascii_case("scroll") =>
        {
            AxisScrollMode::User
        }
        Some(PropertyValue::Keyword(kw)) if kw.eq_ignore_ascii_case("hidden") => {
            AxisScrollMode::Programmatic
        }
        _ => AxisScrollMode::None,
    }
}

fn overflow_scroll_kind(style: &ComputedStyle) -> Option<OverflowScrollAxes> {
    let x = overflow_axis_mode(style, "overflow-x");
    let y = overflow_axis_mode(style, "overflow-y");
    (x.allows_scroll() || y.allows_scroll()).then_some(OverflowScrollAxes { x, y })
}

fn collect_descendant_max_edges(fragment: &Fragment, max_x: &mut f64, max_y: &mut f64) {
    let mut stack: Vec<&Fragment> = fragment.children.iter().collect();
    while let Some(node) = stack.pop() {
        if node.rect.width > 0.0 && node.rect.height > 0.0 {
            *max_x = max_x.max(node.rect.x + node.rect.width);
            *max_y = max_y.max(node.rect.y + node.rect.height);
        }
        stack.extend(node.children.iter());
    }
}

fn compute_scroll_container_bounds(
    fragment: &Fragment,
    axes: OverflowScrollAxes,
) -> (Option<Rect>, f32, f32) {
    let pad = PhysicalRect {
        x: fragment.rect.x + fragment.border.left,
        y: fragment.rect.y + fragment.border.top,
        width: (fragment.rect.width - fragment.border.left - fragment.border.right).max(0.0),
        height: (fragment.rect.height - fragment.border.top - fragment.border.bottom).max(0.0),
    };
    let Some(pad_rect) = paint_rect(pad) else {
        return (None, 0.0, 0.0);
    };
    let mut max_x = pad.x + pad.width;
    let mut max_y = pad.y + pad.height;
    collect_descendant_max_edges(fragment, &mut max_x, &mut max_y);
    #[allow(clippy::cast_possible_truncation)]
    let max_scroll_x = if axes.x.allows_scroll() {
        ((max_x - (pad.x + pad.width)).max(0.0)) as f32
    } else {
        0.0
    };
    #[allow(clippy::cast_possible_truncation)]
    let max_scroll_y = if axes.y.allows_scroll() {
        ((max_y - (pad.y + pad.height)).max(0.0)) as f32
    } else {
        0.0
    };
    (Some(pad_rect), max_scroll_x, max_scroll_y)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PositionKind {
    RelativeOrAbsolute,
    FixedOrSticky,
}

fn position_kind(style: &ComputedStyle) -> Option<PositionKind> {
    let PropertyValue::Keyword(keyword) = style.get("position")? else {
        return None;
    };
    match keyword.to_ascii_lowercase().as_str() {
        "relative" | "absolute" => Some(PositionKind::RelativeOrAbsolute),
        "fixed" | "sticky" => Some(PositionKind::FixedOrSticky),
        _ => None,
    }
}

#[allow(clippy::cast_possible_truncation)]
fn parsed_z_index(style: &ComputedStyle) -> Option<i32> {
    match style.get("z-index")? {
        PropertyValue::Number(value) if value.is_finite() && value.fract() == 0.0 => {
            Some(*value as i32)
        }
        PropertyValue::Tokens(tokens) => {
            let trimmed = ae_css::parser::trim_whitespace_slice(tokens);
            match trimmed {
                [
                    ae_css::ComponentValue::PreservedToken(ae_css::Token::Number {
                        int_value: Some(value),
                        ..
                    }),
                ] => i32::try_from(*value).ok(),
                [ae_css::ComponentValue::Function { name, value }] => {
                    ae_css::values::CalcExpr::parse_function(name, value)
                        .ok()
                        .and_then(|expr| expr.resolve_number())
                        .filter(|n| n.is_finite())
                        .map(|n| (n + 0.5).floor() as i32)
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// Whether an inline `Effect` wrapper encloses a `Text` fragment whose own
/// originating node or pseudo-element differs from the wrapper's DOM node.
fn effect_wraps_nested_text(wrapper: &Fragment) -> bool {
    let mut current = wrapper;
    while matches!(current.kind, FragmentKind::Effect) {
        let Some(child) = current.children.first() else {
            return false;
        };
        current = child;
    }
    matches!(current.kind, FragmentKind::Text)
        && (current.node != wrapper.node || current.box_pseudo.is_some())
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
        | FragmentKind::TableRowGroup
        | FragmentKind::TableRow
        | FragmentKind::TableCell
        | FragmentKind::Math => true,
        FragmentKind::AnonymousBlock
        | FragmentKind::Line
        | FragmentKind::Text
        | FragmentKind::MathRule
        | FragmentKind::ColumnRule
        | FragmentKind::Effect
        | FragmentKind::InlineBoundary => false,
    }
}

/// Converts a fragment border box to a raster rect.
///
/// Returns `None` for non-finite, negative-size, or non-representable rects;
/// the caller reports those instead of painting an approximation.
#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
fn paint_rect(rect: PhysicalRect) -> Option<Rect> {
    Rect::from_xywh(
        rect.x as f32,
        rect.y as f32,
        rect.width as f32,
        rect.height as f32,
    )
    .ok()
}

/// Records the `(first_line, last_line)` line-box indices spanned by each
/// inline element origin for `box-decoration-break: slice` (CSS Fragmentation 3 §5).
fn collect_inline_line_spans(
    root: &Fragment,
    initial_line: Option<u32>,
    next_line: &mut u32,
    spans: &mut HashMap<(NodeSlot, Option<ae_style::computed::BoxPseudo>), (u32, u32)>,
) {
    let mut stack = vec![(root, initial_line)];
    while let Some((fragment, current_line)) = stack.pop() {
        let line = if matches!(fragment.kind, FragmentKind::Line) {
            let id = *next_line;
            *next_line = next_line.saturating_add(1);
            Some(id)
        } else {
            current_line
        };
        if let Some(line_id) = line
            && matches!(fragment.kind, FragmentKind::Text | FragmentKind::Effect)
            && let Some(node) = fragment.node
        {
            spans
                .entry((node, fragment.box_pseudo))
                .and_modify(|(first, last)| {
                    *first = (*first).min(line_id);
                    *last = (*last).max(line_id);
                })
                .or_insert((line_id, line_id));
        }
        for child in fragment.children.iter().rev() {
            stack.push((child, line));
        }
    }
}

/// Whether the resolved `visibility` lets this fragment paint.
///
/// Spec: CSS 2.2 §11.2 — `hidden` boxes take up space but paint nothing, and
/// descendants may opt back in, so this decision stays per fragment.
fn paints_visible(style: &ComputedStyle) -> bool {
    match style.get("visibility") {
        Some(PropertyValue::Keyword(keyword)) => {
            !keyword.eq_ignore_ascii_case("hidden") && !keyword.eq_ignore_ascii_case("collapse")
        }
        _ => true,
    }
}
