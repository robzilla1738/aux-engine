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
//! # Implemented phases and extension points
//!
//! The current phase records one solid [`DisplayItemKind::SolidRect`] per box
//! fragment whose computed `background-color` is a resolved, non-transparent
//! color, and one [`DisplayItemKind::GlyphRun`] per text fragment whose font,
//! color, and geometry are exactly resolvable. Box rects are the fragment's
//! border box, matching a `background-clip: border-box` default; any other
//! computed `background-clip` is reported as unresolved rather than painted with
//! the wrong area. Border, border-radius, and outline geometry, background
//! images and gradients, and effect/opacity attribution are not implemented in
//! this phase. They extend [`DisplayItemKind`] and the per-fragment emission step
//! in [`DisplayListBuilder::build`]; none of them is stubbed with an approximate
//! item. A box whose `background-color` cannot be resolved or painted exactly is
//! counted in [`BuildDiagnostics`] rather than silently coerced. The root
//! element's background is recorded as its border box only; canvas propagation
//! (CSS 2.2 §14.2) is not implemented in this phase.
//!
//! Spec: CSS 2.2 §14.2 (background painting area) and Appendix E (painting
//! order), CSS Backgrounds 3 §3.1 (`background-color`), CSS 2.2 §11.2
//! (`visibility`).

use std::collections::HashMap;
use std::sync::Arc;

use ae_base::NodeSlot;
use ae_layout::{Fragment, FragmentKind, FragmentTree, PhysicalRect};
use ae_raster::{Color, Rect};
use ae_style::ComputedStyle;
use ae_style::computed::PropertyValue;

use crate::display::{DisplayItem, DisplayItemKind, DisplayList};
use crate::properties::{EffectNodeId, ScrollNodeId, TransformNodeId};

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
/// [`build_display_list`] is the frozen entry point. This type exists so tests
/// and later paint phases can inspect [`BuildDiagnostics`] and extend the
/// per-fragment emission step without changing the entry point.
#[derive(Debug)]
pub struct DisplayListBuilder<'a> {
    fragments: &'a FragmentTree,
    styles: &'a StyleMap,
    diagnostics: BuildDiagnostics,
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
            text: text::TextDiagnostics::default(),
        }
    }

    /// Records the display list in paint order.
    ///
    /// Calling this again restarts from the beginning of the tree and resets the
    /// diagnostics counters.
    #[must_use]
    pub fn build(&mut self) -> DisplayList {
        self.diagnostics = BuildDiagnostics::default();
        self.text = text::TextDiagnostics::default();
        let mut items = Vec::new();
        let mut index = 0_u32;
        walk(
            &self.fragments.root,
            &mut index,
            false,
            self.styles,
            &mut self.diagnostics,
            &mut self.text,
            &mut items,
        );
        DisplayList { items }
    }

    /// Returns the counters from the most recent [`Self::build`].
    #[must_use]
    pub fn diagnostics(&self) -> &BuildDiagnostics {
        &self.diagnostics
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
#[must_use]
pub fn build_display_list(fragments: &FragmentTree, styles: &StyleMap) -> DisplayList {
    let mut builder = DisplayListBuilder::new(fragments, styles);
    builder.build()
}

fn walk(
    fragment: &Fragment,
    index: &mut u32,
    in_math: bool,
    styles: &StyleMap,
    diagnostics: &mut BuildDiagnostics,
    text_diagnostics: &mut text::TextDiagnostics,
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
    // element, so they have no background of their own even if a caller leaves a
    // style entry at their index (CSS 2.2 §9.2.1.1). The same holds for line
    // boxes and text runs, which paint glyphs, not rects.
    if is_box(&fragment.kind)
        && let Some(style) = style
        && paints_visible(style)
    {
        emit_background(fragment.rect, slot, style, diagnostics, items);
    }

    // A text fragment paints its shaped glyphs; it never contributes a box
    // background. Math descendants are flagged because layout scales their
    // glyphs in a way the fragment does not record.
    if matches!(fragment.kind, FragmentKind::Text) {
        text::emit_text(
            fragment,
            slot,
            style.map(Arc::as_ref),
            in_math,
            text_diagnostics,
            items,
        );
    }

    let in_math = in_math || matches!(fragment.kind, FragmentKind::Math);
    for child in &fragment.children {
        walk(
            child,
            index,
            in_math,
            styles,
            diagnostics,
            text_diagnostics,
            items,
        );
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

fn emit_background(
    fragment_rect: PhysicalRect,
    slot: NodeSlot,
    style: &ComputedStyle,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) {
    if !clips_to_border_box(style) {
        // A padding/content/text clip changes the painted area; this phase only
        // knows the border box, so it reports the value instead of overpainting.
        diagnostics.unresolved_backgrounds += 1;
        return;
    }
    let color = match background_color(style) {
        BackgroundColor::Resolved(color) => color,
        BackgroundColor::Transparent => return,
        BackgroundColor::Unresolved => {
            diagnostics.unresolved_backgrounds += 1;
            return;
        }
    };
    let Some(rect) = paint_rect(fragment_rect) else {
        diagnostics.invalid_rects += 1;
        return;
    };
    if rect.is_empty() {
        diagnostics.empty_backgrounds += 1;
        return;
    }
    // `Color::srgb` validates finiteness and alpha; an out-of-range computed
    // color is reported instead of clamped into a different paint result.
    let Ok(color) = Color::srgb(color[0], color[1], color[2], color[3]) else {
        diagnostics.unresolved_backgrounds += 1;
        return;
    };
    let color = color.to_linear_srgb();
    items.push(DisplayItem {
        node: slot,
        kind: DisplayItemKind::SolidRect { rect, color },
        transform: TransformNodeId::ROOT,
        clip: None,
        effect: EffectNodeId::ROOT,
        scroll: ScrollNodeId::ROOT,
    });
    diagnostics.background_items += 1;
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
