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
//! before its descendants paint theirs. That matches CSS 2.2 Appendix E for the
//! in-flow, non-positioned, non-floating subset this phase covers. A text
//! fragment's glyph run paints at the fragment's own pre-order position: after
//! its ancestors' backgrounds and before its next sibling's. Stacking contexts,
//! positioned descendants, float and inline paint phases, and fragmentation
//! resumption are not reordered or approximated here; those phases extend this
//! traversal instead of bypassing it.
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
//! The current phase records one solid [`DisplayItemKind::SolidRect`] per box
//! fragment whose computed `background-color` is a resolved, non-transparent
//! color, one [`DisplayItemKind::GlyphRun`] per exactly resolvable text
//! fragment, and paint property nodes for transforms, opacity groups, and
//! overflow clips. Box rects are the fragment's border box, matching a
//! `background-clip: border-box` default; any other computed `background-clip`
//! is reported as unresolved rather than painted with the wrong area. Border,
//! border-radius, and outline geometry and background images/gradients are not
//! implemented in this phase; they extend [`DisplayItemKind`] and the
//! per-fragment emission step in [`DisplayListBuilder::build`], and none of them
//! is stubbed with an approximate item. A box whose `background-color` cannot be
//! resolved or painted exactly is counted in [`BuildDiagnostics`] rather than
//! silently coerced. The root element's background is recorded as its border box
//! only; canvas propagation
//! (CSS 2.2 §14.2) is not implemented in this phase.
//!
//! Stacking contexts and `z-index` ordering are **not** implemented: items stay in fragment
//! pre-order regardless of `z-index`, `position`, or `float`. That is a documented gap of this
//! phase, not a silent approximation of Appendix E's full paint phases.
//!
//! Spec: CSS 2.2 §14.2 (background painting area) and Appendix E (painting
//! order), CSS Backgrounds 3 §3.1 (`background-color`), CSS 2.2 §11.2
//! (`visibility`), Aux Engine SPEC §13 (`PaintNG` property trees).

use std::collections::HashMap;
use std::sync::Arc;

use ae_base::NodeSlot;
use ae_layout::{Fragment, FragmentKind, FragmentTree, PhysicalRect};
use ae_raster::{Color, Rect};
use ae_style::ComputedStyle;
use ae_style::computed::PropertyValue;

use crate::display::{DisplayItem, DisplayItemKind, DisplayList, PaintPropertyTrees};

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
/// [`build_display_list`] is the frozen entry point. This type exists so tests and later paint
/// phases can inspect [`BuildDiagnostics`], read the property trees the emitted items reference,
/// and extend the per-fragment emission step without changing the entry point.
#[derive(Debug)]
pub struct DisplayListBuilder<'a> {
    fragments: &'a FragmentTree,
    styles: &'a StyleMap,
    diagnostics: BuildDiagnostics,
    properties: PaintPropertyTrees,
    property_diagnostics: effects::PropertyDiagnostics,
    text: text::TextDiagnostics,
}

impl<'a> DisplayListBuilder<'a> {
    /// Creates a builder for `fragments` and its style side table.
    #[must_use]
    pub fn new(fragments: &'a FragmentTree, styles: &'a StyleMap) -> Self {
        Self {
            fragments,
            styles,
            diagnostics: BuildDiagnostics::default(),
            properties: PaintPropertyTrees::new(),
            property_diagnostics: effects::PropertyDiagnostics::default(),
            text: text::TextDiagnostics::default(),
        }
    }

    /// Records the display list in paint order.
    ///
    /// Calling this again restarts from the beginning of the tree and rebuilds both the
    /// diagnostics counters and the property trees from scratch.
    #[must_use]
    pub fn build(&mut self) -> DisplayList {
        let mut recorder = Recorder {
            styles: self.styles,
            properties: PaintPropertyTrees::new(),
            diagnostics: BuildDiagnostics::default(),
            property_diagnostics: effects::PropertyDiagnostics::default(),
            text: text::TextDiagnostics::default(),
            items: Vec::new(),
            index: 0,
        };
        recorder.walk(
            &self.fragments.root,
            effects::PropertyContext::root(),
            false,
            false,
        );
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
    styles: &'a StyleMap,
    properties: PaintPropertyTrees,
    diagnostics: BuildDiagnostics,
    property_diagnostics: effects::PropertyDiagnostics,
    text: text::TextDiagnostics,
    items: Vec<DisplayItem>,
    index: u32,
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
        context: effects::PropertyContext,
        suppressed: bool,
        in_math: bool,
    ) {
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

        let mut children_context = context;
        let mut children_suppressed = suppressed;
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
            if paints_visible(style) {
                self.emit_background(
                    fragment.rect,
                    slot,
                    style,
                    &plan,
                    installed.own,
                    suppressed || installed.suppress_own,
                );
            }
        }

        // A text fragment paints its shaped glyphs; it never contributes a box
        // background. A suppressed ancestor property suppresses text as well.
        if matches!(fragment.kind, FragmentKind::Text) {
            if suppressed {
                self.text.hidden_text_fragments += 1;
            } else {
                text::emit_text(
                    fragment,
                    slot,
                    style.map(Arc::as_ref),
                    in_math,
                    &mut self.text,
                    &mut self.items,
                );
            }
        }

        let child_in_math = in_math || matches!(fragment.kind, FragmentKind::Math);
        for child in &fragment.children {
            self.walk(child, children_context, children_suppressed, child_in_math);
        }
    }

    /// Emits the solid background of one box, or counts why it was not emitted.
    fn emit_background(
        &mut self,
        fragment_rect: PhysicalRect,
        slot: NodeSlot,
        style: &ComputedStyle,
        plan: &effects::FragmentProperties,
        context: effects::PropertyContext,
        suppressed: bool,
    ) {
        if !clips_to_border_box(style) {
            // A padding/content/text clip changes the painted area; this phase only
            // knows the border box, so it reports the value instead of overpainting.
            self.diagnostics.unresolved_backgrounds += 1;
            return;
        }
        let color = match background_color(style) {
            BackgroundColor::Resolved(color) => color,
            BackgroundColor::Transparent => return,
            BackgroundColor::Unresolved => {
                self.diagnostics.unresolved_backgrounds += 1;
                return;
            }
        };
        let Some(rect) = paint_rect(fragment_rect) else {
            self.diagnostics.invalid_rects += 1;
            return;
        };
        if rect.is_empty() {
            self.diagnostics.empty_backgrounds += 1;
            return;
        }
        // `Color::srgb` validates finiteness and alpha; an out-of-range computed
        // color is reported instead of clamped into a different paint result.
        let Ok(color) = Color::srgb(color[0], color[1], color[2], color[3]) else {
            self.diagnostics.unresolved_backgrounds += 1;
            return;
        };
        if plan.background_is_rounded() {
            // A solid rect fills the corners a `border-radius` would round off, so the
            // background is counted instead of painted square.
            self.property_diagnostics.rounded_backgrounds += 1;
            return;
        }
        if suppressed {
            self.property_diagnostics.suppressed_backgrounds += 1;
            return;
        }
        let color = color.to_linear_srgb();
        self.items.push(DisplayItem {
            node: slot,
            kind: DisplayItemKind::SolidRect { rect, color },
            transform: context.transform,
            clip: context.clip,
            effect: context.effect,
            scroll: context.scroll,
        });
        self.diagnostics.background_items += 1;
    }
}

/// Box kinds that own a `background-color` paint area.
///
/// `Line`, `Text`, `AnonymousBlock`, and `MathRule` are excluded: they are
/// layout-generated or rule geometry, never element backgrounds.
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

enum BackgroundColor {
    /// Resolved sRGB channels, possibly fully transparent.
    Resolved([f32; 4]),
    /// `background-color` is absent or explicitly transparent.
    Transparent,
    /// Present but not a resolvable color in this paint phase.
    Unresolved,
}

/// Whether the computed `background-clip` keeps the background in the border box.
///
/// Spec: CSS Backgrounds 3 §3.7 — the initial value is `border-box`. Other
/// values are not approximated by this phase.
fn clips_to_border_box(style: &ComputedStyle) -> bool {
    match style.get("background-clip") {
        None => true,
        Some(PropertyValue::Keyword(keyword)) => keyword.eq_ignore_ascii_case("border-box"),
        Some(_) => false,
    }
}

/// Resolves the computed `background-color` for one box.
///
/// Spec: CSS Backgrounds 3 §3.2 — the initial value is `transparent`, and
/// `currentcolor` resolves against the element's computed `color`.
fn background_color(style: &ComputedStyle) -> BackgroundColor {
    match style.get("background-color") {
        None => BackgroundColor::Transparent,
        Some(PropertyValue::Color(rgba)) if rgba.a <= 0.0 => BackgroundColor::Transparent,
        Some(PropertyValue::Color(rgba)) => {
            BackgroundColor::Resolved([rgba.r, rgba.g, rgba.b, rgba.a])
        }
        Some(PropertyValue::Keyword(keyword)) if keyword.eq_ignore_ascii_case("currentcolor") => {
            let rgba = style.current_color();
            BackgroundColor::Resolved([rgba.r, rgba.g, rgba.b, rgba.a])
        }
        Some(_) => BackgroundColor::Unresolved,
    }
}

/// Converts a fragment border box to a raster rect.
///
/// Returns `None` for non-finite, negative-size, or non-representable rects;
/// the caller reports those instead of painting an approximation.
#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
fn paint_rect(rect: PhysicalRect) -> Option<Rect> {
    // Layout geometry is CSS pixels and fits in f32 for any real device surface.
    // A value that overflows f32 becomes infinite and is rejected by
    // `Rect::from_xywh` below, which is why the narrowing cast is not silent.
    Rect::from_xywh(
        rect.x as f32,
        rect.y as f32,
        rect.width as f32,
        rect.height as f32,
    )
    .ok()
}
