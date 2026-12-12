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
use std::sync::Arc;

use ae_base::NodeSlot;
use ae_layout::{Fragment, FragmentKind, FragmentTree, PhysicalRect};
use ae_raster::Rect;
use ae_style::ComputedStyle;
use ae_style::computed::PropertyValue;

use crate::display::{DisplayItem, DisplayList, PaintPropertyTrees};
use crate::properties::{ClipNodeId, ClipShape, TransformNodeId};

mod box_decoration;
pub mod effects;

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
        }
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

    /// Records DOM preorder so positioned boxes paint in tree order.
    ///
    /// Spec: CSS 2.2 Appendix E. `z-index: auto` positioned descendants paint
    /// in tree order, which is not the order `createElement` allocated slots.
    /// An empty map keeps the allocation-order fallback used by fragment fixtures.
    pub fn set_tree_order(&mut self, order: HashMap<NodeSlot, u32>) {
        self.tree_order = order;
    }

    ///
    /// Calling this again restarts from the beginning of the tree and rebuilds both the
    /// diagnostics counters and the property trees from scratch.
    #[must_use]
    pub fn build(&mut self) -> DisplayList {
        let mut recorder = Recorder {
            styles: self.styles,
            canvas: self.canvas,
            images: self.images,
            properties: PaintPropertyTrees::new(),
            diagnostics: BuildDiagnostics::default(),
            property_diagnostics: effects::PropertyDiagnostics::default(),
            text: text::TextDiagnostics::default(),
            items: Vec::new(),
            paint_groups: Vec::new(),
            paint_group: PaintGroup::Normal,
            index: 0,
            clips_at: HashMap::new(),
            selection: self.selection.clone(),
            tree_order: &self.tree_order,
        };
        recorder.walk(
            &self.fragments.root,
            effects::PropertyContext::root(),
            false,
            false,
            None,
        );
        recorder.order_positioned_items();
        self.properties = recorder.properties;
        self.diagnostics = recorder.diagnostics;
        self.property_diagnostics = recorder.property_diagnostics;
        self.text = recorder.text;
        DisplayList {
            items: recorder.items,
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

/// One display-list recording pass: fragment cursor, counters, trees, and items.
struct Recorder<'a> {
    canvas: Option<box_decoration::canvas::Canvas<'a>>,
    styles: &'a StyleMap,
    images: Option<&'a crate::display::ImagePaintStore>,
    properties: PaintPropertyTrees,
    diagnostics: BuildDiagnostics,
    property_diagnostics: effects::PropertyDiagnostics,
    text: text::TextDiagnostics,
    items: Vec<DisplayItem>,
    /// Parallel to `items`. Records each item's painting layer (canvas,
    /// normal flow, or positioned with its `z-index` and DOM order).
    paint_groups: Vec<PaintGroup>,
    /// Active paint group for the fragment currently being walked.
    paint_group: PaintGroup,
    index: u32,
    /// Children-clip of each element, saved when that element's fragment is
    /// entered. An out-of-flow descendant whose containing block is an ancestor
    /// of a clip reads the containing block's clip back (CSS 2.2 §11.1.1).
    clips_at: HashMap<NodeSlot, Option<ClipNodeId>>,
    /// Fragment slots that paint the selection highlight. See
    /// [`DisplayListBuilder::set_selected_fragments`].
    selection: HashSet<NodeSlot>,
    tree_order: &'a HashMap<NodeSlot, u32>,
}

impl Recorder<'_> {
    /// Visits `fragment` in pre-order, installing property nodes and emitting its paint.
    ///
    /// `suppressed` carries an unsupported ancestor property down the subtree: the walk still
    /// counts fragments and unsupported values, but paints nothing. `in_math` marks `MathML`
    /// descendants, whose glyphs layout scaled without recording the used size.
    fn walk(
        &mut self,
        fragment: &Fragment,
        mut context: effects::PropertyContext,
        suppressed: bool,
        in_math: bool,
        grid: Option<&box_decoration::SharedGridLines>,
    ) {
        // The box was parented under an opacity or filter ancestor. Its
        // containing block's clip replaces the clips of the elements in between.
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
        let saved_group = self.enter_paint_group(style, fragment.node);
        if style.is_some() {
            self.diagnostics.styled_fragments += 1;
        } else {
            self.diagnostics.unstyled_fragments += 1;
        }

        let mut children_context = context;
        let mut children_suppressed = suppressed;
        // An effect fragment is the inline ancestor of a float. It installs that
        // inline's opacity or filter and paints no box of its own.
        // Spec: CSS Color 3 §3.2.
        if matches!(fragment.kind, FragmentKind::Effect)
            && let Some(style) = style
        {
            let plan = effects::resolve(style, fragment.rect, &mut self.property_diagnostics);
            let installed = effects::install(
                &plan,
                context,
                suppressed,
                &mut self.properties,
                &mut self.property_diagnostics,
            );
            children_context = installed.children;
            children_suppressed = suppressed || installed.suppress_children;
        }
        // Anonymous boxes are generated by layout and are not associated with an
        // element, so they have no background of their own even if a caller leaves a
        // style entry at their index (CSS 2.2 §9.2.1.1). The same holds for line
        // boxes and text runs, which paint glyphs, not rects. Property nodes follow the
        // same rule: only an element box can introduce a transform, group, or clip.
        if is_box(&fragment.kind)
            && let Some(style) = style
        {
            let plan = effects::resolve(style, fragment.rect, &mut self.property_diagnostics);
            let installed = effects::install(
                &plan,
                context,
                suppressed,
                &mut self.properties,
                &mut self.property_diagnostics,
            );
            children_context = installed.children;
            children_suppressed = suppressed || installed.suppress_children;
            self.record_box(
                fragment,
                slot,
                style,
                grid,
                installed.own,
                suppressed || installed.suppress_own,
            );
        }

        self.paint_text_fragment(fragment, slot, style, context, suppressed, in_math);
        self.paint_column_rule(fragment, slot, style, context, suppressed);

        if let Some(node) = fragment.node {
            self.clips_at.entry(node).or_insert(children_context.clip);
        }

        let child_in_math = in_math || matches!(fragment.kind, FragmentKind::Math);
        let table;
        let child_grid = match fragment.kind {
            FragmentKind::Table => {
                table = box_decoration::SharedGridLines::collect(fragment);
                Some(&table)
            }
            FragmentKind::TableRow => grid,
            _ => None,
        };
        for child in &fragment.children {
            self.walk(
                child,
                children_context,
                children_suppressed,
                child_in_math,
                child_grid,
            );
        }
        self.paint_group = saved_group;
    }

    /// SVG 2 §8.2 and WHATWG HTML §15.3.12. Apply each clip in the element's
    /// local paint space, intersected with any ancestor clips.
    fn clip_items(
        &mut self,
        viewport: box_decoration::ItemClip,
        context: effects::PropertyContext,
    ) {
        let clip = self.properties.clips.insert(
            context.clip,
            context.transform,
            ClipShape::Rect(viewport.bounds),
        );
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

    /// Sets the paint group when this fragment is positioned, and returns the previous group.
    fn enter_paint_group(
        &mut self,
        style: Option<&Arc<ComputedStyle>>,
        node: Option<NodeSlot>,
    ) -> PaintGroup {
        let saved = self.paint_group;
        if let Some(group) = positioned_paint_group(style.map(Arc::as_ref), node, self.tree_order) {
            self.paint_group = group;
        }
        saved
    }

    /// Paint the canvas and box in the correct effect group. Only the
    /// local box inherits the element transform and clipping chain.
    fn record_box(
        &mut self,
        fragment: &Fragment,
        slot: NodeSlot,
        style: &ComputedStyle,
        grid: Option<&box_decoration::SharedGridLines>,
        own: effects::PropertyContext,
        suppressed: bool,
    ) {
        // Spec: Compositing 1 §8.4. The canvas belongs to the root
        // group, independent of the body's effects or the root box clip.
        if slot == fragment_slot(0)
            && let Some(canvas) = self.canvas
        {
            canvas.emit(
                fragment,
                self.images,
                &mut self.diagnostics,
                &mut self.items,
            );
            for item in &mut self.items {
                item.effect = own.effect;
            }
            self.note_paint_group_as(0, PaintGroup::Canvas);
        }
        if paints_visible(style) {
            if suppressed {
                self.property_diagnostics.suppressed_backgrounds += 1;
            } else {
                let start = self.items.len();
                let (clips, outline_start) = box_decoration::emit_box(
                    fragment,
                    grid.filter(|_| own.transform == TransformNodeId::ROOT),
                    slot,
                    style,
                    &mut box_decoration::BoxPaint {
                        images: self.images,
                        text: &mut self.text,
                        canvas_source: self.canvas.map(|canvas| canvas.source),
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
                for clip in clips {
                    self.clip_items(clip, own);
                }
                let outline_group = if self.paint_group == PaintGroup::Normal {
                    PaintGroup::NormalOutline
                } else {
                    self.paint_group
                };
                if outline_start < self.items.len() && outline_group != self.paint_group {
                    self.note_paint_group_range(start, outline_start, self.paint_group);
                    self.note_paint_group_as(outline_start, outline_group);
                } else {
                    self.note_paint_group(start);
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
        let start = self.items.len();
        text::emit_text(
            fragment,
            slot,
            style.map(Arc::as_ref),
            in_math,
            self.selection.contains(&slot),
            &mut self.text,
            &mut self.items,
        );
        for item in &mut self.items[start..] {
            item.transform = context.transform;
            item.clip = context.clip;
            item.effect = context.effect;
            item.scroll = context.scroll;
        }
        self.note_paint_group(start);
    }

    /// Records the paint group of items emitted since `start`.
    fn note_paint_group(&mut self, start: usize) {
        self.note_paint_group_as(start, self.paint_group);
    }

    /// Records an explicit paint group for items emitted since `start`.
    fn note_paint_group_as(&mut self, start: usize, group: PaintGroup) {
        self.note_paint_group_range(start, self.items.len(), group);
    }

    /// Records an explicit paint group for items in `start..end`.
    fn note_paint_group_range(&mut self, start: usize, end: usize, group: PaintGroup) {
        if self.paint_groups.len() < start {
            self.paint_groups.resize(start, PaintGroup::Normal);
        }
        if self.paint_groups.len() < end {
            self.paint_groups.resize(end, group);
        }
    }

    /// Orders items by CSS 2.2 Appendix E stacking layers: document canvas,
    /// negative `z-index` positioned boxes, normal-flow content, `z-index: auto`/0
    /// positioned boxes, and positive `z-index` positioned boxes.
    fn order_positioned_items(&mut self) {
        if self.paint_groups.len() < self.items.len() {
            self.paint_groups
                .resize(self.items.len(), PaintGroup::Normal);
        }
        let mut order: Vec<usize> = (0..self.items.len()).collect();
        order.sort_by(|&left, &right| {
            let left_group = self
                .paint_groups
                .get(left)
                .copied()
                .unwrap_or(PaintGroup::Normal);
            let right_group = self
                .paint_groups
                .get(right)
                .copied()
                .unwrap_or(PaintGroup::Normal);
            left_group
                .sort_key()
                .cmp(&right_group.sort_key())
                .then(left.cmp(&right))
        });
        let mut items: Vec<Option<DisplayItem>> = self.items.drain(..).map(Some).collect();
        for index in order {
            if let Some(item) = items.get_mut(index).and_then(Option::take) {
                self.items.push(item);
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
        self.note_paint_group(start);
    }
}

/// Painting layer assigned to a display item (CSS 2.2 Appendix E).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PaintGroup {
    /// Document canvas background (paints behind everything, including negative `z-index`).
    Canvas,
    /// Non-positioned normal-flow content.
    Normal,
    /// Outlines on non-positioned boxes (CSS 2.2 Appendix E step 10, painted after normal flow and floats).
    NormalOutline,
    /// Positioned element (and its descendants) with its `z-index` and DOM preorder index.
    Positioned { z_index: Option<i32>, index: u32 },
}

impl PaintGroup {
    fn sort_key(self) -> (u8, i32, u32) {
        match self {
            Self::Canvas => (0, 0, 0),
            Self::Positioned {
                z_index: Some(z),
                index,
            } if z < 0 => (1, z, index),
            Self::Normal => (2, 0, 0),
            Self::NormalOutline => (2, 1, 0),
            Self::Positioned {
                z_index: None | Some(0),
                index,
            } => (3, 0, index),
            Self::Positioned {
                z_index: Some(z),
                index,
            } => (4, z, index),
        }
    }
}

/// Paint group of a positioned box, or `None` when `position` is `static` or absent.
///
/// Spec: CSS 2.2 §9.9.1 and Appendix E. Positioned elements sort by `z-index`
/// layer first (negative, `auto`/0, positive), then by DOM preorder.
fn positioned_paint_group(
    style: Option<&ComputedStyle>,
    node: Option<NodeSlot>,
    tree_order: &HashMap<NodeSlot, u32>,
) -> Option<PaintGroup> {
    let style = style?;
    let node = node?;
    let PropertyValue::Keyword(keyword) = style.get("position")? else {
        return None;
    };
    match keyword.to_ascii_lowercase().as_str() {
        "relative" | "absolute" | "fixed" | "sticky" => {
            let index = tree_order
                .get(&node)
                .copied()
                .unwrap_or_else(|| node.raw_index());
            Some(PaintGroup::Positioned {
                z_index: parsed_z_index(style),
                index,
            })
        }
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
                _ => None,
            }
        }
        _ => None,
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
        | FragmentKind::MathRule
        | FragmentKind::ColumnRule
        | FragmentKind::Effect => false,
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
