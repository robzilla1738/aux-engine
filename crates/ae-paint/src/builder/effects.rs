//! Per-fragment paint property trees: transforms, groups, and overflow clips.
//!
//! The display-list builder records item geometry in document coordinates. This module adds
//! the `PaintNG` property-tree nodes those items reference, so a compositor can animate a
//! transform, an opacity, or a clip without repainting the item:
//!
//! * `transform` (with `transform-origin`) becomes one [`TransformNode`](crate::TransformNode)
//!   per transformed box.
//! * `opacity` and `filter` become one [`EffectNode`](crate::EffectNode) group per box.
//! * a non-`visible` `overflow` axis becomes a [`ClipNode`](crate::ClipNode) holding the
//!   padding box of the box, rounded by a uniform `border-radius` when one applies.
//!
//! Every plan is elided when it is identity, so an untransformed, fully opaque, unclipped box
//! reuses its parent's ids unchanged and contributes no nodes at all.
//!
//! # Coordinate space
//!
//! Item rectangles stay in document space (see the [parent module](super)). A transform node's
//! local matrix is therefore a document-space-to-document-space map:
//! `translate(origin) * M * translate(-origin)`, with `origin` resolved against the fragment's
//! border box. Because parent and child matrices are expressed in the same space, the tree
//! composes exactly as CSS does — `to_root(child) == parent.local * child.local` — and no item
//! geometry is pre-transformed or double-transformed. Spec: CSS Transforms 1 §5 (`transform`
//! post-multiplication) and §5.1 (`transform-origin`).
//!
//! # Unsupported values are counted, never approximated
//!
//! A value this phase cannot represent exactly is counted in [`PropertyDiagnostics`] and the
//! affected paint is dropped: an unsupported transform, group effect, backdrop filter, or
//! blend mode suppresses the box *and* its subtree, because the transform or group applies to
//! both. An unsupported overflow clip suppresses only the subtree, because a box's own
//! background is not clipped by its own overflow (CSS 2.2 §11.1.1). Nothing is painted with a
//! substituted value.
//!
//! # Known gaps
//!
//! - **Paint order for stacking contexts, positioned descendants, floats, and `z-index`** is not
//!   implemented; items stay in fragment-tree pre-order. This module never reorders paint.
//! - **Scroll containers** are not modelled: every item keeps [`ScrollNodeId::ROOT`] because
//!   `ae-layout` exposes no scrollport offset or geometry on `Fragment` yet.
//! - **3D transforms** (`perspective`, `rotate3d`, `translate3d`, `matrix3d`, `preserve-3d`) are
//!   not representable by the 2D [`AffineTransform`] model and are counted as unsupported.
//! - **`calc()` lengths and percentages** in `transform`, `transform-origin`, and `border-radius`
//!   need a font/viewport context paint does not own, so they are counted instead of being
//!   resolved against a guessed reference. `calc()` angles are exact and are supported.
//! - **Per-side or elliptical border radii** cannot be expressed by
//!   [`ClipShape::RoundedRect`]'s single radius, so they are counted rather than rounded
//!   approximately. Rounded *backgrounds* are not painted at all yet (see
//!   [`PropertyDiagnostics::rounded_backgrounds`]).
//! - **`clip-path`, `mask`, rounded `background-clip`, `contain: paint`, and
//!   `overflow-clip-margin`** are not attributed to the clip tree; they stay out of this phase.
//! - **The root element's `overflow`** clips its own descendants instead of propagating to the
//!   viewport (CSS Overflow 3 §3.3); the two differ only when the root box is smaller than the
//!   viewport.
//! - **`transform-box`, `transform-style`, and the independent `rotate`/`scale`/`translate`
//!   properties** are absent from the `ae-style` property registry, so the cascade drops such a
//!   declaration before paint sees it. `filter` and `backdrop-filter` are registered;
//!   `mix-blend-mode` is gated here for when the registry adds it.
//! - **Group compositing** is applied when the display list is lowered. A multi-item
//!   opacity group, and an `invert()` filter, become an offscreen layer. `blur()` is
//!   stored here and rejected at lowering. This module only builds the tree.
//!
//! Spec: Aux Engine SPEC §13 (`PaintNG` property trees).

mod clip;
mod filter;
#[cfg(test)]
mod tests;
mod transform;

use ae_css::parser::ComponentValue;
use ae_css::tokenizer::Token;
use ae_css::values::{
    LengthPercentage, ValueContext, parse_angle, resolve_math_number_or_percentage,
};
use ae_layout::PhysicalRect;
use ae_raster::{AffineTransform, BlendMode, FillRule, Path, Rect};
use ae_style::ComputedStyle;

use super::paint_rect;
use crate::display::PaintPropertyTrees;
use crate::properties::{
    ClipNodeId, ClipShape, EffectNodeId, FilterEffect, Matrix4, ScrollNodeId, TransformNodeId,
};
use clip::clip_path_plan;
use clip::clip_plan;
use clip::radius_plan;
pub(crate) use clip::resolve_geometry_box;
use filter::effect_plan;
#[cfg(test)]
use filter::filter_value;
pub(crate) use filter::parse_backdrop_filters;
use transform::transform_plan;

/// Border-radius longhands, in the order CSS Backgrounds 3 §5.1 lists the corners.
const RADIUS_CORNERS: [&str; 4] = [
    "border-top-left-radius",
    "border-top-right-radius",
    "border-bottom-right-radius",
    "border-bottom-left-radius",
];

/// Property-tree ids one fragment inherits from its ancestors.
///
/// The ids are plain node indices: a child shares its parent's node exactly when its own style
/// is identity with respect to that tree, which is what makes identity elision observable from
/// the emitted [`DisplayItem`](crate::DisplayItem) values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PropertyContext {
    /// Transform node every item of this fragment lives in.
    pub(crate) transform: TransformNodeId,
    /// Effect group every item of this fragment belongs to.
    pub(crate) effect: EffectNodeId,
    /// Innermost clip applied to this fragment's content.
    pub(crate) clip: Option<ClipNodeId>,
    /// Scroll node holding this fragment's scroll offset.
    pub(crate) scroll: ScrollNodeId,
}

impl PropertyContext {
    /// Root context: identity transform, opaque group, no clip, no scroll offset.
    pub(crate) const fn root() -> Self {
        Self {
            transform: TransformNodeId::ROOT,
            effect: EffectNodeId::ROOT,
            clip: None,
            scroll: ScrollNodeId::ROOT,
        }
    }
}

/// Why paint input could not be represented exactly, and what was built instead.
///
/// Every counter is a fragment count, not a pixel count: one fragment with an unsupported value
/// increments its counter once. The display-list builder never fails, so a nonzero counter is
/// how a caller distinguishes "nothing to paint" from "paint input this phase cannot honor".
///
/// This is separate from [`BuildDiagnostics`](super::BuildDiagnostics), which counts background
/// paint geometry, so existing background coverage counters stay stable.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PropertyDiagnostics {
    /// Transform property nodes created.
    pub transform_nodes: usize,
    /// Effect property nodes created (opacity, filter, or both).
    pub effect_nodes: usize,
    /// Clip property nodes created.
    pub clip_nodes: usize,
    /// Boxes whose computed `transform` was not a representable 2D transform list.
    pub unsupported_transforms: usize,
    /// Boxes whose computed `transform-origin` was not a representable 2D origin.
    pub unsupported_transform_origins: usize,
    /// Boxes whose computed `opacity` was neither a number nor a percentage.
    pub unsupported_opacities: usize,
    /// Boxes whose computed `filter` was neither `none` nor a single `blur()`.
    pub unsupported_filters: usize,
    /// Boxes with a `backdrop-filter` other than `none`.
    pub unsupported_backdrop_filters: usize,
    /// Boxes with a `mix-blend-mode` other than `normal`.
    pub unsupported_blend_modes: usize,
    /// Overflow clips that could not be resolved to an exact padding box.
    pub unsupported_overflow_clips: usize,
    /// Clips whose corner radii are not one uniform circle.
    pub unsupported_border_radii: usize,
    /// Box backgrounds skipped because a `border-radius` rounds their corners.
    pub rounded_backgrounds: usize,
    /// Box backgrounds skipped because an ancestor (or the box itself) carries unsupported paint.
    pub suppressed_backgrounds: usize,
    /// Property-tree insertions rejected by node-capacity validation.
    pub property_node_failures: usize,
}

/// Resolved transform input for one box.
#[derive(Debug, Clone, Copy, PartialEq)]
enum TransformPlan {
    /// No transform, or a transform list that composes to the identity matrix.
    Identity,
    /// Local document-space 2D affine matrix, origin already applied.
    Local(AffineTransform),
    /// Full 4x4 3D transform and/or container perspective, `preserve-3d`, or
    /// `backface-visibility: hidden`.
    Local3d {
        /// Local 4x4 transform matrix (origin already applied).
        matrix: Matrix4,
        /// Container perspective matrix applied to direct children.
        perspective: Option<Matrix4>,
        /// `transform-style: preserve-3d`.
        preserve_3d: bool,
        /// `backface-visibility: hidden`.
        backface_hidden: bool,
    },
    /// A value this phase cannot represent; counted without dropping subtrees.
    Unsupported,
}

/// Resolved group-effect input for one box.
#[derive(Debug, Clone, PartialEq)]
enum EffectPlan {
    /// Opaque, unfiltered, normal blend mode: no effect node.
    Identity,
    /// A group with the given opacity, ordered filters, and blend mode.
    Group {
        /// Group opacity in `[0, 1]`.
        opacity: f32,
        /// Filters applied when the group is composited (innermost to outermost).
        filters: Vec<FilterEffect>,
        /// CSS `mix-blend-mode` operator applied on the outermost node.
        blend_mode: BlendMode,
    },
}

/// Resolved overflow clip or `clip-path` for one box.
#[derive(Debug, Clone, PartialEq)]
enum ClipPlan {
    /// No clipping; `overflow` is `visible` on both axes.
    None,
    /// Axis-aligned padding box.
    Rect(Rect),
    /// Padding box with one uniform corner radius.
    Rounded {
        /// Padding box.
        rect: Rect,
        /// Uniform corner radius in CSS pixels.
        radius: f32,
    },
    /// Padding box with per-corner elliptical radii.
    Elliptical {
        /// Padding box.
        rect: Rect,
        /// Per-corner `(rx, ry)` radii in CSS pixels.
        radii: [(f32, f32); 4],
    },
    /// Arbitrary vector `clip-path` (`circle`, `ellipse`, `polygon`, `path`).
    Path {
        /// Vector clip path in document space.
        path: Path,
        /// Fill rule (`nonzero` or `evenodd`).
        fill_rule: FillRule,
    },
    /// A value this phase cannot represent; counted without dropping descendants.
    Unsupported,
}

/// Resolved `border-radius` of the border box.
#[derive(Debug, Clone, Copy, PartialEq)]
enum RadiusPlan {
    /// Every corner has zero radii.
    Zero,
    /// All four corners share one non-zero circular radius.
    Uniform(f32),
    /// Per-side, elliptical, or otherwise non-uniform radii.
    Elliptical([(f32, f32); 4]),
    /// Unresolvable radii.
    Unresolved,
}

/// Everything one box contributes to the property trees.
///
/// Resolved once per styled box so a value is never parsed twice and never counted twice.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct FragmentProperties {
    transform: TransformPlan,
    effect: EffectPlan,
    clip: ClipPlan,
    clip_path: ClipPlan,
    pub(crate) has_backdrop_filter: bool,
}

impl FragmentProperties {
    /// Unsupported paint values are counted honestly and never drop the box
    /// or its subtree (R15 gate).
    const fn suppresses_own() -> bool {
        false
    }

    /// Unsupported paint values never drop painted descendants (R15 gate).
    const fn suppresses_children() -> bool {
        false
    }

    /// Whether this box's real authored transform, opacity/filter/blend, or
    /// `backdrop-filter` establishes a stacking context (ignoring identity
    /// nodes forced for compositor animation retargeting).
    pub(crate) fn creates_effect_stacking_context(&self) -> bool {
        !matches!(self.transform, TransformPlan::Identity)
            || !matches!(self.effect, EffectPlan::Identity)
            || self.has_backdrop_filter
    }

    /// Whether this box has more than one chained filter node.
    pub(crate) fn has_multi_filter(&self) -> bool {
        matches!(&self.effect, EffectPlan::Group { filters, .. } if filters.len() > 1)
    }
}

/// Dedicated property-tree handles recorded for a compositor-animated element
/// fragment so transform/opacity/filter ticks can retarget `PaintPropertyTrees`
/// in place without rebuilding the display list.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AnimatedPropertyHandles {
    /// Dedicated transform property node for this fragment.
    pub transform: TransformNodeId,
    /// Dedicated effect property node for this fragment.
    pub effect: EffectNodeId,
    /// Fragment border box in CSS pixels used as `transform-origin` reference.
    pub border_box: PhysicalRect,
}

/// Resolves compositor-eligible `(local_transform, opacity, filter)` for
/// `style` on `border_box`, returning `None` if the style requires multiple
/// chained filters or unsupported values.
///
/// Spec: CSS Transforms 1 §5; CSS Transforms 2 §3; CSS Color 4 §3.2;
/// CSS Filter Effects 1 §9.
#[must_use]
pub fn resolve_animated_property_values(
    style: &ComputedStyle,
    border_box: PhysicalRect,
) -> Option<(AnimatedLocalTransform, f32, FilterEffect)> {
    let mut diag = PropertyDiagnostics::default();
    let ctx = style_value_context(style, None);
    let local = match transform_plan(style, border_box, &ctx, &mut diag) {
        TransformPlan::Identity => AnimatedLocalTransform::Flat(AffineTransform::IDENTITY),
        TransformPlan::Local(m) => AnimatedLocalTransform::Flat(m),
        TransformPlan::Local3d {
            matrix,
            perspective,
            preserve_3d,
            backface_hidden,
        } => AnimatedLocalTransform::ThreeD {
            matrix,
            perspective,
            preserve_3d,
            backface_hidden,
        },
        TransformPlan::Unsupported => return None,
    };
    let (opacity, filter) = match effect_plan(style, &ctx, &mut diag) {
        EffectPlan::Identity => (1.0, FilterEffect::None),
        EffectPlan::Group {
            opacity,
            filters,
            blend_mode,
        } => {
            if blend_mode != BlendMode::Normal {
                return None;
            }
            match filters.as_slice() {
                [] => (opacity, FilterEffect::None),
                [single] => (opacity, *single),
                _ => return None,
            }
        }
    };
    Some((local, opacity, filter))
}

/// One animation tick's resolved local transform (CSS Transforms 2 §3).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AnimatedLocalTransform {
    /// A 2D affine local matrix.
    Flat(AffineTransform),
    /// A full 3D local matrix with its container perspective and context
    /// flags; retargeting requires the flags to match the installed node.
    ThreeD {
        /// Local 4x4 matrix (origin applied).
        matrix: Matrix4,
        /// Container `perspective` matrix for direct children.
        perspective: Option<Matrix4>,
        /// `transform-style: preserve-3d` after grouping-property flattening.
        preserve_3d: bool,
        /// `backface-visibility: hidden`.
        backface_hidden: bool,
    },
}

/// Property contexts after installing one box's nodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Installed {
    /// Context for this box's own display items: own transform and group, inherited clip.
    pub(crate) own: PropertyContext,
    /// Context handed to descendants: `own` plus this box's overflow clip.
    pub(crate) children: PropertyContext,
    /// Whether this box's own background must be dropped.
    pub(crate) suppress_own: bool,
    /// Whether every painted descendant must be dropped.
    pub(crate) suppress_children: bool,
}

/// Resolves one box's computed style into paint-property input.
///
/// Counters are incremented here, exactly once per unsupported value. The caller decides what to
/// suppress; [`install`] turns the plan into tree nodes.
pub(crate) fn resolve(
    style: &ComputedStyle,
    fragment_rect: PhysicalRect,
    border: [f64; 4],
    diagnostics: &mut PropertyDiagnostics,
) -> FragmentProperties {
    let ctx = style_value_context(style, None);
    let transform = transform_plan(style, fragment_rect, &ctx, diagnostics);
    let effect = effect_plan(style, &ctx, diagnostics);

    let (has_backdrop_filter, backdrop_unsupported) = match parse_backdrop_filters(style) {
        Ok(Some(_)) => (true, false),
        Ok(None) => (false, false),
        Err(()) => (false, true),
    };
    if backdrop_unsupported {
        diagnostics.unsupported_backdrop_filters += 1;
    }

    let radius = radius_plan(style, fragment_rect, &ctx);
    let clip = clip_plan(style, fragment_rect, border, radius, diagnostics);
    let clip_path = clip_path_plan(style, fragment_rect, border, &ctx);

    FragmentProperties {
        transform,
        effect,
        clip,
        clip_path,
        has_backdrop_filter,
    }
}

fn style_value_context(style: &ComputedStyle, percentage_basis: Option<f64>) -> ValueContext {
    let font_size = style.font_size_px().unwrap_or(16.0);
    let root_font_size = style.root_font_size_px.unwrap_or(16.0);
    let mut ctx = match (style.viewport_width, style.viewport_height) {
        (Some(w), Some(h)) if w > 0.0 && h > 0.0 => ValueContext::with_viewport(w, h),
        _ => ValueContext::default(),
    };
    ctx.font_size = font_size;
    ctx.root_font_size = root_font_size;
    ctx.line_height = font_size * 1.2;
    ctx.root_line_height = root_font_size * 1.2;
    ctx.percentage_basis = percentage_basis;
    ctx
}

/// Inserts the property nodes this box introduces and reports the resulting contexts.
///
/// Node insertion follows the caller's fragment pre-order, so ids are dense and stable for a
/// given tree. An insertion rejected by capacity validation suppresses paint instead of
/// returning an error, because the display-list entry point cannot fail. A box inside an
/// already-suppressed subtree installs nothing: no item of that subtree can reference a node,
/// so creating one would only leave dead tree entries.
pub(crate) fn install(
    plan: &FragmentProperties,
    parent: PropertyContext,
    suppressed: bool,
    force_nodes: bool,
    trees: &mut PaintPropertyTrees,
    diagnostics: &mut PropertyDiagnostics,
) -> Installed {
    let mut installed = Installed {
        own: parent,
        children: parent,
        suppress_own: FragmentProperties::suppresses_own(),
        suppress_children: FragmentProperties::suppresses_children(),
    };
    if suppressed {
        installed.suppress_own = true;
        installed.suppress_children = true;
        return installed;
    }
    if installed.suppress_own {
        return installed;
    }

    installed.own.transform = install_transform(
        plan.transform,
        parent.transform,
        force_nodes,
        trees,
        diagnostics,
    );

    if let EffectPlan::Group {
        opacity,
        filters,
        blend_mode,
    } = &plan.effect
    {
        let mut current = parent.effect;
        if filters.is_empty() {
            if let Ok(id) =
                trees
                    .effects
                    .insert_full(current, *opacity, FilterEffect::None, *blend_mode, None)
            {
                current = id;
                trees.group_spaces.insert(id, installed.own.transform);
                diagnostics.effect_nodes += 1;
            } else {
                diagnostics.property_node_failures += 1;
            }
        } else {
            // Spec: CSS Filter Effects 1 §6 — filter functions execute in
            // declaration order (first function sees the element's pixels
            // first; last function runs last, followed by element `opacity`
            // and `mix-blend-mode`).
            for (idx, filter) in filters.iter().rev().enumerate() {
                let node_opacity = if idx == 0 { *opacity } else { 1.0 };
                let node_blend = if idx == 0 {
                    *blend_mode
                } else {
                    BlendMode::Normal
                };
                if let Ok(id) =
                    trees
                        .effects
                        .insert_full(current, node_opacity, *filter, node_blend, None)
                {
                    current = id;
                    trees.group_spaces.insert(id, installed.own.transform);
                    diagnostics.effect_nodes += 1;
                } else {
                    diagnostics.property_node_failures += 1;
                }
            }
        }
        installed.own.effect = current;
    } else if force_nodes && matches!(plan.effect, EffectPlan::Identity) {
        if let Ok(id) = trees.effects.insert(parent.effect, 1.0, FilterEffect::None) {
            installed.own.effect = id;
            diagnostics.effect_nodes += 1;
        } else {
            diagnostics.property_node_failures += 1;
        }
    }

    installed.children = installed.own;
    if let Some(shape) = clip_shape_of(&plan.clip_path, trees, diagnostics) {
        if let Ok(id) = trees
            .clips
            .insert(installed.own.clip, installed.own.transform, shape)
        {
            installed.own.clip = Some(id);
            installed.children.clip = Some(id);
            diagnostics.clip_nodes += 1;
        } else {
            diagnostics.property_node_failures += 1;
        }
    }
    let Some(shape) = clip_shape_of(&plan.clip, trees, diagnostics) else {
        return installed;
    };
    // The clip lives in the box's own paint space, so it is transformed by the box's own
    // transform node exactly like the box's descendants. Spec: CSS Transforms 1 §5 (a
    // transformed element establishes a containing block and transforms its own clip).
    if let Ok(id) = trees
        .clips
        .insert(installed.children.clip, installed.children.transform, shape)
    {
        installed.children.clip = Some(id);
        diagnostics.clip_nodes += 1;
    } else {
        diagnostics.property_node_failures += 1;
    }
    installed
}

fn clip_shape_of(
    plan: &ClipPlan,
    trees: &mut PaintPropertyTrees,
    diagnostics: &mut PropertyDiagnostics,
) -> Option<ClipShape> {
    match plan {
        ClipPlan::None | ClipPlan::Unsupported => None,
        ClipPlan::Rect(rect) => Some(ClipShape::Rect(*rect)),
        ClipPlan::Rounded { rect, radius } => Some(ClipShape::RoundedRect {
            rect: *rect,
            radius: *radius,
        }),
        ClipPlan::Elliptical { rect, radii } => Some(ClipShape::EllipticalRoundedRect {
            rect: *rect,
            radii: *radii,
        }),
        ClipPlan::Path { path, fill_rule } => {
            if let Ok(id) = trees.clips.insert_path(path.clone()) {
                Some(ClipShape::Path {
                    id,
                    fill_rule: *fill_rule,
                })
            } else {
                diagnostics.property_node_failures += 1;
                None
            }
        }
    }
}
fn install_transform(
    plan: TransformPlan,
    parent: TransformNodeId,
    force_nodes: bool,
    trees: &mut PaintPropertyTrees,
    diagnostics: &mut PropertyDiagnostics,
) -> TransformNodeId {
    match plan {
        TransformPlan::Local(local) => {
            if let Ok(id) = trees.transforms.insert(parent, local) {
                diagnostics.transform_nodes += 1;
                id
            } else {
                diagnostics.property_node_failures += 1;
                parent
            }
        }
        TransformPlan::Local3d {
            matrix,
            perspective,
            preserve_3d,
            backface_hidden,
        } => {
            if let Ok(id) = trees.transforms.insert_3d(parent, matrix) {
                if let Some(p) = perspective {
                    trees.transforms.set_perspective(id, p);
                }
                if preserve_3d {
                    trees.transforms.set_preserve_3d(id);
                }
                if backface_hidden {
                    trees.transforms.set_backface_hidden(id);
                }
                diagnostics.transform_nodes += 1;
                id
            } else {
                diagnostics.property_node_failures += 1;
                parent
            }
        }
        TransformPlan::Identity if force_nodes => {
            if let Ok(id) = trees.transforms.insert(parent, AffineTransform::IDENTITY) {
                diagnostics.transform_nodes += 1;
                id
            } else {
                diagnostics.property_node_failures += 1;
                parent
            }
        }
        TransformPlan::Identity | TransformPlan::Unsupported => parent,
    }
}

/// Narrows a computed number to `f32`, rejecting overflow to infinity.
#[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
fn finite(value: f64) -> Option<f32> {
    let narrowed = value as f32;
    narrowed.is_finite().then_some(narrowed)
}

/// Resolves a length, percentage, or unitless zero against `reference`.
fn length(value: &ComponentValue, reference: f32, ctx: &ValueContext) -> Option<f32> {
    let parsed = LengthPercentage::parse(std::slice::from_ref(value)).ok()?;
    length_percentage_px(&parsed, reference, ctx)
}

/// Resolves an absolute `<length>` (no percentages), for properties where they are invalid.
fn absolute_length(value: &ComponentValue, ctx: &ValueContext) -> Option<f32> {
    match LengthPercentage::parse(std::slice::from_ref(value)).ok()? {
        LengthPercentage::Percentage(_) => None,
        other @ (LengthPercentage::Length(_, _) | LengthPercentage::Calc(_)) => {
            let mut abs_ctx = *ctx;
            abs_ctx.percentage_basis = None;
            finite(other.resolve(&abs_ctx)?)
        }
    }
}

/// Resolves a parsed `<length-percentage>` against `reference`.
fn length_percentage_px(
    value: &LengthPercentage,
    reference: f32,
    ctx: &ValueContext,
) -> Option<f32> {
    let mut local_ctx = *ctx;
    local_ctx.percentage_basis = Some(f64::from(reference));
    finite(value.resolve(&local_ctx)?)
}

/// Whether a component value is an exactly-zero `<length>`.
fn is_zero_length(value: &ComponentValue) -> bool {
    matches!(
        LengthPercentage::parse(std::slice::from_ref(value)),
        Ok(LengthPercentage::Length(amount, _)) if amount == 0.0
    )
}

/// Resolves a unitless `<number>`, including math functions (`calc()`, `min()`, `max()`, `clamp()`).
fn number(value: &ComponentValue) -> Option<f32> {
    match value {
        ComponentValue::PreservedToken(Token::Number { value, .. }) => finite(*value),
        ComponentValue::Function { .. } => {
            let (resolved, is_pct) =
                resolve_math_number_or_percentage(std::slice::from_ref(value))?;
            (!is_pct).then(|| finite(resolved)).flatten()
        }
        _ => None,
    }
}

/// Resolves a `<number>` or `<percentage>` scale factor (`50%` is `0.5`),
/// including math functions (`calc()`, `min()`, `max()`, `clamp()`).
fn scale_factor(value: &ComponentValue) -> Option<f32> {
    match value {
        ComponentValue::PreservedToken(Token::Number { value, .. }) => finite(*value),
        ComponentValue::PreservedToken(Token::Percentage { value, .. }) => finite(*value / 100.0),
        ComponentValue::Function { .. } => {
            let (resolved, is_pct) =
                resolve_math_number_or_percentage(std::slice::from_ref(value))?;
            finite(if is_pct { resolved / 100.0 } else { resolved })
        }
        _ => None,
    }
}

/// Resolves an `<angle>` to radians.
/// Parses a CSS transform `<angle> | <zero>` into radians.
///
/// Spec: CSS Transforms 1 §15 — `rotate()`, `skew()`, `skewX()`, `skewY()`,
/// and `rotate3d()` explicitly accept unitless `0` alongside `<angle>`.
fn angle_radians(value: &ComponentValue) -> Option<f32> {
    if let ComponentValue::PreservedToken(Token::Number { value: n, .. }) = value
        && *n == 0.0
    {
        return Some(0.0);
    }
    finite(parse_angle(std::slice::from_ref(value)).ok()?.to_radians())
}
