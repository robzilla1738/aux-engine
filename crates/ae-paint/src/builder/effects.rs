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

use ae_css::parser::ComponentValue;
use ae_css::tokenizer::Token;
use ae_css::values::{
    LengthPercentage, ValueContext, parse_angle, resolve_math_number_or_percentage,
};
use ae_layout::PhysicalRect;
use ae_raster::{AffineTransform, LayerFilter, Rect};
use ae_style::{ComputedStyle, PropertyValue};

use crate::display::PaintPropertyTrees;
use crate::properties::{
    ClipNodeId, ClipShape, EffectNodeId, FilterEffect, ScrollNodeId, TransformNodeId,
};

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
    /// Local document-space matrix, origin already applied.
    Local(AffineTransform),
    /// A value this phase cannot represent; paint under it is suppressed.
    Unsupported,
}

/// Resolved group-effect input for one box.
#[derive(Debug, Clone, PartialEq)]
enum EffectPlan {
    /// Opaque and unfiltered: no effect node.
    Identity,
    /// A group with the given opacity and ordered filters.
    Group {
        /// Group opacity in `[0, 1]`.
        opacity: f32,
        /// Filters applied when the group is composited (innermost to outermost).
        filters: Vec<FilterEffect>,
    },
    /// A value this phase cannot represent; paint under it is suppressed.
    Unsupported,
}

/// Resolved overflow clip for one box.
#[derive(Debug, Clone, Copy, PartialEq)]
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
    /// A value this phase cannot represent; descendant paint is suppressed.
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
    radius: RadiusPlan,
    pub(crate) has_backdrop_filter: bool,
    backdrop_unsupported: bool,
    blend_unsupported: bool,
}

impl FragmentProperties {
    /// Whether this box's own items must be dropped.
    fn suppresses_own(&self) -> bool {
        matches!(self.transform, TransformPlan::Unsupported)
            || matches!(self.effect, EffectPlan::Unsupported)
            || matches!(self.clip_path, ClipPlan::Unsupported)
    }

    /// Whether every painted descendant must be dropped.
    fn suppresses_children(&self) -> bool {
        self.suppresses_own() || matches!(self.clip, ClipPlan::Unsupported)
    }

    /// Whether this box's real authored transform, opacity/filter, or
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
/// Spec: CSS Transforms 1 §5; CSS Color 4 §3.2; CSS Filter Effects 1 §9.
#[must_use]
pub fn resolve_animated_property_values(
    style: &ComputedStyle,
    border_box: PhysicalRect,
) -> Option<(AffineTransform, f32, FilterEffect)> {
    let mut diag = PropertyDiagnostics::default();
    let ctx = style_value_context(style, None);
    let local = match transform_plan(style, border_box, &ctx, &mut diag) {
        TransformPlan::Identity => AffineTransform::IDENTITY,
        TransformPlan::Local(m) => m,
        TransformPlan::Unsupported => return None,
    };
    let (opacity, filter) = match effect_plan(style, &ctx, &mut diag) {
        EffectPlan::Identity => (1.0, FilterEffect::None),
        EffectPlan::Group { opacity, filters } => match filters.as_slice() {
            [] => (opacity, FilterEffect::None),
            [single] => (opacity, *single),
            _ => return None,
        },
        EffectPlan::Unsupported => return None,
    };
    Some((local, opacity, filter))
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
    let blend_unsupported = blend_mode_unsupported(style);
    if blend_unsupported {
        diagnostics.unsupported_blend_modes += 1;
    }

    let radius = radius_plan(style, fragment_rect, &ctx);
    let clip = clip_plan(style, fragment_rect, border, radius, diagnostics);
    let clip_path = clip_path_plan(style, fragment_rect, &ctx);

    FragmentProperties {
        transform,
        effect,
        clip,
        clip_path,
        radius,
        has_backdrop_filter,
        backdrop_unsupported,
        blend_unsupported,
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
        suppress_own: plan.suppresses_own(),
        suppress_children: plan.suppresses_children(),
    };
    if suppressed {
        installed.suppress_own = true;
        installed.suppress_children = true;
        return installed;
    }
    if installed.suppress_own {
        return installed;
    }

    let local_transform = match plan.transform {
        TransformPlan::Local(local) => Some(local),
        TransformPlan::Identity if force_nodes => Some(AffineTransform::IDENTITY),
        TransformPlan::Identity | TransformPlan::Unsupported => None,
    };
    if let Some(local) = local_transform {
        let Ok(id) = trees.transforms.insert(parent.transform, local) else {
            diagnostics.property_node_failures += 1;
            installed.suppress_own = true;
            installed.suppress_children = true;
            return installed;
        };
        installed.own.transform = id;
        diagnostics.transform_nodes += 1;
    }

    if let EffectPlan::Group { opacity, filters } = &plan.effect {
        let mut current = parent.effect;
        if filters.is_empty() {
            let Ok(id) = trees.effects.insert(current, *opacity, FilterEffect::None) else {
                diagnostics.property_node_failures += 1;
                installed.suppress_own = true;
                installed.suppress_children = true;
                installed.own = parent;
                installed.children = parent;
                return installed;
            };
            current = id;
            diagnostics.effect_nodes += 1;
        } else {
            // Spec: CSS Filter Effects 1 §6 — filter functions execute in
            // declaration order (first function sees the element's pixels
            // first; last function runs last, followed by element `opacity`).
            // Effect tree chains execute inner-to-outer (both in
            // `direct_transfers` and nested `BeginLayer`/`EndLayer` scopes),
            // so insert the last filter outermost (carrying `*opacity`) and
            // the first filter innermost (`installed.own.effect`).
            for (idx, filter) in filters.iter().rev().enumerate() {
                let node_opacity = if idx == 0 { *opacity } else { 1.0 };
                let Ok(id) = trees.effects.insert(current, node_opacity, *filter) else {
                    diagnostics.property_node_failures += 1;
                    installed.suppress_own = true;
                    installed.suppress_children = true;
                    installed.own = parent;
                    installed.children = parent;
                    return installed;
                };
                current = id;
                diagnostics.effect_nodes += 1;
            }
        }
        installed.own.effect = current;
    } else if force_nodes && matches!(plan.effect, EffectPlan::Identity) {
        let Ok(id) = trees.effects.insert(parent.effect, 1.0, FilterEffect::None) else {
            diagnostics.property_node_failures += 1;
            installed.suppress_own = true;
            installed.suppress_children = true;
            installed.own = parent;
            installed.children = parent;
            return installed;
        };
        installed.own.effect = id;
        diagnostics.effect_nodes += 1;
    }

    installed.children = installed.own;
    if let Some(shape) = clip_shape_of(plan.clip_path) {
        if let Ok(id) = trees
            .clips
            .insert(installed.own.clip, installed.own.transform, shape)
        {
            installed.own.clip = Some(id);
            installed.children.clip = Some(id);
            diagnostics.clip_nodes += 1;
        } else {
            diagnostics.property_node_failures += 1;
            installed.suppress_own = true;
            installed.suppress_children = true;
            return installed;
        }
    }
    let Some(shape) = clip_shape_of(plan.clip) else {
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
        installed.suppress_children = true;
    }
    installed
}

fn clip_shape_of(plan: ClipPlan) -> Option<ClipShape> {
    match plan {
        ClipPlan::None | ClipPlan::Unsupported => None,
        ClipPlan::Rect(rect) => Some(ClipShape::Rect(rect)),
        ClipPlan::Rounded { rect, radius } => Some(ClipShape::RoundedRect { rect, radius }),
        ClipPlan::Elliptical { rect, radii } => {
            Some(ClipShape::EllipticalRoundedRect { rect, radii })
        }
    }
}

// ---------------------------------------------------------------------------
// transform
// ---------------------------------------------------------------------------

/// Resolves `translate`, `rotate`, `scale`, `transform`, and `transform-origin`.
///
/// Spec: CSS Transforms 1 §5 (`transform`, `transform-origin`) and
/// CSS Transforms 2 §2.1 (individual transform properties compose in the order
/// `translate` -> `rotate` -> `scale` -> `transform`).
fn transform_plan(
    style: &ComputedStyle,
    fragment_rect: PhysicalRect,
    ctx: &ValueContext,
    diagnostics: &mut PropertyDiagnostics,
) -> TransformPlan {
    let has_translate = style.get("translate").is_some();
    let has_rotate = style.get("rotate").is_some();
    let has_scale = style.get("scale").is_some();
    let has_transform = style.get("transform").is_some();
    if !(has_translate || has_rotate || has_scale || has_transform) {
        return TransformPlan::Identity;
    }
    let Some(width) = finite(fragment_rect.width) else {
        diagnostics.unsupported_transforms += 1;
        return TransformPlan::Unsupported;
    };
    let Some(height) = finite(fragment_rect.height) else {
        diagnostics.unsupported_transforms += 1;
        return TransformPlan::Unsupported;
    };
    let mut matrix = AffineTransform::IDENTITY;
    if let Some(declared) = style.get("translate") {
        let Some(m) = individual_translate_matrix(declared, width, height, ctx) else {
            diagnostics.unsupported_transforms += 1;
            return TransformPlan::Unsupported;
        };
        matrix = matrix.multiply(m);
    }
    if let Some(declared) = style.get("rotate") {
        let Some(m) = individual_rotate_matrix(declared) else {
            diagnostics.unsupported_transforms += 1;
            return TransformPlan::Unsupported;
        };
        matrix = matrix.multiply(m);
    }
    if let Some(declared) = style.get("scale") {
        let Some(m) = individual_scale_matrix(declared) else {
            diagnostics.unsupported_transforms += 1;
            return TransformPlan::Unsupported;
        };
        matrix = matrix.multiply(m);
    }
    if let Some(declared) = style.get("transform") {
        let m = match declared {
            PropertyValue::Keyword(keyword) if keyword.eq_ignore_ascii_case("none") => {
                AffineTransform::IDENTITY
            }
            PropertyValue::Tokens(values) => {
                let Some(m) = transform_matrix(values, fragment_rect, ctx) else {
                    diagnostics.unsupported_transforms += 1;
                    return TransformPlan::Unsupported;
                };
                m
            }
            _ => {
                diagnostics.unsupported_transforms += 1;
                return TransformPlan::Unsupported;
            }
        };
        matrix = matrix.multiply(m);
    }
    if is_identity(matrix) {
        return TransformPlan::Identity;
    }
    let Some((origin_x, origin_y)) = transform_origin(style, fragment_rect, ctx) else {
        diagnostics.unsupported_transform_origins += 1;
        return TransformPlan::Unsupported;
    };
    let local = AffineTransform::translation(origin_x, origin_y)
        .multiply(matrix)
        .multiply(AffineTransform::translation(-origin_x, -origin_y));
    TransformPlan::Local(local)
}

/// Parses the individual `translate` property (CSS Transforms 2 §2.2).
fn individual_translate_matrix(
    declared: &PropertyValue,
    width: f32,
    height: f32,
    ctx: &ValueContext,
) -> Option<AffineTransform> {
    match declared {
        PropertyValue::Keyword(kw) if kw.eq_ignore_ascii_case("none") => {
            Some(AffineTransform::IDENTITY)
        }
        PropertyValue::LengthPercentage(lp) => {
            let local = ValueContext {
                percentage_basis: Some(f64::from(width)),
                ..*ctx
            };
            let tx = finite(lp.resolve(&local)?)?;
            Some(AffineTransform::translation(tx, 0.0))
        }
        PropertyValue::Percentage(p) => {
            let tx = finite(f64::from(width) * (*p) / 100.0)?;
            Some(AffineTransform::translation(tx, 0.0))
        }
        PropertyValue::Tokens(values) => {
            let args: Vec<&ComponentValue> = values
                .iter()
                .filter(|v| !matches!(v, ComponentValue::PreservedToken(Token::Whitespace)))
                .collect();
            match args.as_slice() {
                [ComponentValue::PreservedToken(Token::Ident(kw))]
                    if kw.eq_ignore_ascii_case("none") =>
                {
                    Some(AffineTransform::IDENTITY)
                }
                [x] => Some(AffineTransform::translation(length(x, width, ctx)?, 0.0)),
                [x, y] => Some(AffineTransform::translation(
                    length(x, width, ctx)?,
                    length(y, height, ctx)?,
                )),
                [x, y, z] => {
                    let _ = length(z, width, ctx)?;
                    Some(AffineTransform::translation(
                        length(x, width, ctx)?,
                        length(y, height, ctx)?,
                    ))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// Parses the individual `rotate` property (CSS Transforms 2 §2.3).
fn individual_rotate_matrix(declared: &PropertyValue) -> Option<AffineTransform> {
    match declared {
        PropertyValue::Keyword(kw) if kw.eq_ignore_ascii_case("none") => {
            Some(AffineTransform::IDENTITY)
        }
        PropertyValue::Tokens(values) => {
            let args: Vec<&ComponentValue> = values
                .iter()
                .filter(|v| !matches!(v, ComponentValue::PreservedToken(Token::Whitespace)))
                .collect();
            match args.as_slice() {
                [ComponentValue::PreservedToken(Token::Ident(kw))]
                    if kw.eq_ignore_ascii_case("none") =>
                {
                    Some(AffineTransform::IDENTITY)
                }
                [angle] => rotate_z_matrix(angle_radians(angle)?),
                [ComponentValue::PreservedToken(Token::Ident(axis)), angle]
                | [angle, ComponentValue::PreservedToken(Token::Ident(axis))] => {
                    let rad = angle_radians(angle)?;
                    if axis.eq_ignore_ascii_case("x") {
                        Some(AffineTransform::scale(1.0, rad.cos()))
                    } else if axis.eq_ignore_ascii_case("y") {
                        Some(AffineTransform::scale(rad.cos(), 1.0))
                    } else if axis.eq_ignore_ascii_case("z") {
                        rotate_z_matrix(rad)
                    } else {
                        None
                    }
                }
                [x, y, z, angle] => parse_rotate_transform("rotate3d", &[*x, *y, *z, *angle]),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Parses the individual `scale` property (CSS Transforms 2 §2.4).
fn individual_scale_matrix(declared: &PropertyValue) -> Option<AffineTransform> {
    match declared {
        PropertyValue::Keyword(kw) if kw.eq_ignore_ascii_case("none") => {
            Some(AffineTransform::IDENTITY)
        }
        PropertyValue::Number(n) => {
            let s = finite(*n)?;
            Some(AffineTransform::scale(s, s))
        }
        PropertyValue::Percentage(p) => {
            let s = finite(*p / 100.0)?;
            Some(AffineTransform::scale(s, s))
        }
        PropertyValue::Tokens(values) => {
            let args: Vec<&ComponentValue> = values
                .iter()
                .filter(|v| !matches!(v, ComponentValue::PreservedToken(Token::Whitespace)))
                .collect();
            match args.as_slice() {
                [ComponentValue::PreservedToken(Token::Ident(kw))]
                    if kw.eq_ignore_ascii_case("none") =>
                {
                    Some(AffineTransform::IDENTITY)
                }
                [s] => {
                    let f = scale_factor(s)?;
                    Some(AffineTransform::scale(f, f))
                }
                [sx, sy] => Some(AffineTransform::scale(scale_factor(sx)?, scale_factor(sy)?)),
                [sx, sy, sz] => {
                    let _ = scale_factor(sz)?;
                    Some(AffineTransform::scale(scale_factor(sx)?, scale_factor(sy)?))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn rotate_z_matrix(radians: f32) -> Option<AffineTransform> {
    let (sin, cos) = radians.sin_cos();
    AffineTransform::new(cos, sin, -sin, cos, 0.0, 0.0).ok()
}

/// Composes a `<transform-list>` left to right into one matrix.
///
/// Spec: CSS Transforms 1 §5 — the list is post-multiplied, so the rightmost function is the
/// first applied to a point.
fn transform_matrix(
    values: &[ComponentValue],
    fragment_rect: PhysicalRect,
    ctx: &ValueContext,
) -> Option<AffineTransform> {
    let width = finite(fragment_rect.width)?;
    let height = finite(fragment_rect.height)?;
    let mut matrix = AffineTransform::IDENTITY;
    for value in values {
        match value {
            ComponentValue::PreservedToken(Token::Whitespace) => {}
            ComponentValue::Function { name, value } => {
                matrix = matrix.multiply(transform_function(name, value, width, height, ctx)?);
            }
            _ => return None,
        }
    }
    Some(matrix)
}

/// Builds the matrix of one `<transform-function>`.
///
/// Spec: CSS Transforms 1 §6 (`matrix()`, `translate()`, `scale()`, `rotate()`, `skew()`).
/// CSS Transforms 2 §6 allows space-separated arguments, percentage `translate()`/`scale()`,
/// and 2D-planar 3D equivalents (`translate3d`, `translateZ`, `scale3d`, `scaleZ`, `rotateZ`,
/// `perspective`, and affine `matrix3d`).
#[allow(clippy::many_single_char_names)]
fn transform_function(
    name: &str,
    values: &[ComponentValue],
    width: f32,
    height: f32,
    ctx: &ValueContext,
) -> Option<AffineTransform> {
    let arguments = argument_values(values)?;
    match name.to_ascii_lowercase().as_str() {
        "matrix" | "matrix3d" => parse_matrix_transform(name, &arguments),
        "translate" | "translate3d" | "translatex" | "translatey" => {
            parse_translate_transform(name, &arguments, width, height, ctx)
        }
        "translatez" | "perspective" => {
            let [z] = arguments[..] else {
                return None;
            };
            let _ = length(z, width, ctx)?;
            Some(AffineTransform::IDENTITY)
        }
        "scale" | "scale3d" | "scalex" | "scaley" | "scalez" => {
            parse_scale_transform(name, &arguments)
        }
        "rotate" | "rotatex" | "rotatey" | "rotatez" | "rotate3d" => {
            parse_rotate_transform(name, &arguments)
        }
        "skew" | "skewx" | "skewy" => parse_skew_transform(name, &arguments),
        _ => None,
    }
}

fn parse_matrix_transform(name: &str, arguments: &[&ComponentValue]) -> Option<AffineTransform> {
    if name.eq_ignore_ascii_case("matrix") {
        let [m0, m1, m2, m3, m4, m5] = arguments[..] else {
            return None;
        };
        return AffineTransform::new(
            number(m0)?,
            number(m1)?,
            number(m2)?,
            number(m3)?,
            number(m4)?,
            number(m5)?,
        )
        .ok();
    }
    if arguments.len() != 16 {
        return None;
    }
    let mut m = [0.0_f32; 16];
    for (slot, arg) in m.iter_mut().zip(arguments) {
        *slot = number(arg)?;
    }
    // Only orthographic 2D-planar matrix3d (no perspective/Z shear) maps exactly to 2D affine.
    if m[2] == 0.0 && m[3] == 0.0 && m[6] == 0.0 && m[7] == 0.0 && (m[15] - 1.0).abs() <= 1e-6 {
        AffineTransform::new(m[0], m[1], m[4], m[5], m[12], m[13]).ok()
    } else {
        None
    }
}

fn parse_translate_transform(
    name: &str,
    arguments: &[&ComponentValue],
    width: f32,
    height: f32,
    ctx: &ValueContext,
) -> Option<AffineTransform> {
    match (name.to_ascii_lowercase().as_str(), arguments) {
        ("translate" | "translatex", [x]) => {
            Some(AffineTransform::translation(length(x, width, ctx)?, 0.0))
        }
        ("translate", [x, y]) => Some(AffineTransform::translation(
            length(x, width, ctx)?,
            length(y, height, ctx)?,
        )),
        ("translate3d", [x, y, z]) => {
            let _ = length(z, width, ctx)?;
            Some(AffineTransform::translation(
                length(x, width, ctx)?,
                length(y, height, ctx)?,
            ))
        }
        ("translatey", [y]) => Some(AffineTransform::translation(0.0, length(y, height, ctx)?)),
        _ => None,
    }
}

fn parse_scale_transform(name: &str, arguments: &[&ComponentValue]) -> Option<AffineTransform> {
    match (name.to_ascii_lowercase().as_str(), arguments) {
        ("scale", [x]) => {
            let factor = scale_factor(x)?;
            Some(AffineTransform::scale(factor, factor))
        }
        ("scale", [x, y]) => Some(AffineTransform::scale(scale_factor(x)?, scale_factor(y)?)),
        ("scale3d", [x, y, z]) => {
            let _ = scale_factor(z)?;
            Some(AffineTransform::scale(scale_factor(x)?, scale_factor(y)?))
        }
        ("scalex", [x]) => Some(AffineTransform::scale(scale_factor(x)?, 1.0)),
        ("scaley", [y]) => Some(AffineTransform::scale(1.0, scale_factor(y)?)),
        ("scalez", [z]) => {
            let _ = scale_factor(z)?;
            Some(AffineTransform::IDENTITY)
        }
        _ => None,
    }
}

fn parse_rotate_transform(name: &str, arguments: &[&ComponentValue]) -> Option<AffineTransform> {
    if name.eq_ignore_ascii_case("rotate3d") {
        let [x, y, z, angle] = arguments[..] else {
            return None;
        };
        let (nx, ny, nz) = (number(x)?, number(y)?, number(z)?);
        let radians = angle_radians(angle)?;
        if radians == 0.0 {
            return Some(AffineTransform::IDENTITY);
        }
        if nx == 0.0 && ny == 0.0 && nz != 0.0 {
            let signed = if nz < 0.0 { -radians } else { radians };
            return rotate_z_matrix(signed);
        }
        if ny == 0.0 && nz == 0.0 && nx != 0.0 {
            return Some(AffineTransform::scale(1.0, radians.cos()));
        }
        if nx == 0.0 && nz == 0.0 && ny != 0.0 {
            return Some(AffineTransform::scale(radians.cos(), 1.0));
        }
        return None;
    }
    let [angle] = arguments[..] else {
        return None;
    };
    let radians = angle_radians(angle)?;
    if name.eq_ignore_ascii_case("rotatex") {
        // Spec: CSS Transforms 2 §6 — orthographic 2D projection of X-axis rotation.
        return Some(AffineTransform::scale(1.0, radians.cos()));
    }
    if name.eq_ignore_ascii_case("rotatey") {
        // Spec: CSS Transforms 2 §6 — orthographic 2D projection of Y-axis rotation.
        return Some(AffineTransform::scale(radians.cos(), 1.0));
    }
    rotate_z_matrix(radians)
}

fn parse_skew_transform(name: &str, arguments: &[&ComponentValue]) -> Option<AffineTransform> {
    match (name.to_ascii_lowercase().as_str(), arguments) {
        ("skew" | "skewx", [ax]) => {
            let tx = angle_radians(ax)?.tan();
            AffineTransform::new(1.0, 0.0, tx, 1.0, 0.0, 0.0).ok()
        }
        ("skew", [ax, ay]) => {
            let tx = angle_radians(ax)?.tan();
            let ty = angle_radians(ay)?.tan();
            AffineTransform::new(1.0, ty, tx, 1.0, 0.0, 0.0).ok()
        }
        ("skewy", [ay]) => {
            let ty = angle_radians(ay)?.tan();
            AffineTransform::new(1.0, ty, 0.0, 1.0, 0.0, 0.0).ok()
        }
        _ => None,
    }
}

/// Flattens a function's argument component values.
///
/// Whitespace and commas are separators in both the legacy comma-separated and the current
/// space-separated syntax; an empty argument list or an empty comma-separated group is invalid.
fn argument_values(values: &[ComponentValue]) -> Option<Vec<&ComponentValue>> {
    let mut arguments = Vec::new();
    let mut group_is_empty = true;
    for value in values {
        match value {
            ComponentValue::PreservedToken(Token::Whitespace) => {}
            ComponentValue::PreservedToken(Token::Comma) => {
                if group_is_empty {
                    return None;
                }
                group_is_empty = true;
            }
            other => {
                arguments.push(other);
                group_is_empty = false;
            }
        }
    }
    (!arguments.is_empty() && !group_is_empty).then_some(arguments)
}

/// Border-box dimensions and offset used to resolve `transform-origin`.
#[derive(Debug, Clone, Copy)]
struct OriginBox {
    /// Border-box width.
    width: f32,
    /// Border-box height.
    height: f32,
    /// Border-box left edge in document space.
    left: f32,
    /// Border-box top edge in document space.
    top: f32,
}

/// Resolves `transform-origin` to a document-space point.
///
/// The initial value is `50% 50%` (CSS Transforms 1 §5.1). Percentages resolve against the border
/// box, keywords fill their own axis, and a third (z) value must be zero because the property
/// tree is 2D.
fn transform_origin(
    style: &ComputedStyle,
    fragment_rect: PhysicalRect,
    ctx: &ValueContext,
) -> Option<(f32, f32)> {
    let origin_box = OriginBox {
        width: finite(fragment_rect.width)?,
        height: finite(fragment_rect.height)?,
        left: finite(fragment_rect.x)?,
        top: finite(fragment_rect.y)?,
    };
    let tokens = origin_tokens(style.get("transform-origin"))?;
    let mut x: Option<f32> = None;
    let mut y: Option<f32> = None;
    for token in &tokens {
        match token {
            OriginToken::Keyword(keyword) => {
                assign_origin_keyword(keyword, &mut x, &mut y, origin_box)?;
            }
            OriginToken::Value(value) => {
                if x.is_none() {
                    set_once(&mut x, origin_length(value, origin_box.width, ctx)?)?;
                } else if y.is_none() {
                    set_once(&mut y, origin_length(value, origin_box.height, ctx)?)?;
                } else if !origin_is_zero(value) {
                    return None;
                }
            }
        }
    }
    let origin_x = origin_box.left + x.unwrap_or(origin_box.width * 0.5);
    let origin_y = origin_box.top + y.unwrap_or(origin_box.height * 0.5);
    Some((origin_x, origin_y))
}

/// One component of a computed `transform-origin`.
#[derive(Debug, Clone, Copy)]
enum OriginToken<'a> {
    /// A bare keyword (`left`, `center`, `top`, …).
    Keyword(&'a str),
    /// A length, percentage, or function value.
    Value(OriginValue<'a>),
}

/// One typed `transform-origin` value.
#[derive(Debug, Clone, Copy)]
enum OriginValue<'a> {
    /// A token inside a computed token stream.
    Component(&'a ComponentValue),
    /// A computed percentage, which [`ae_style`] types instead of leaving it as a token.
    Percentage(f32),
    /// A computed unitless zero, which is a valid zero length.
    Zero,
}

/// Splits a computed `transform-origin` into keyword and value tokens.
///
/// Returns `None` when the computed value is neither absent (initial `50% 50%`), a single
/// keyword, nor a token stream.
fn origin_tokens(value: Option<&PropertyValue>) -> Option<Vec<OriginToken<'_>>> {
    match value {
        None => Some(Vec::new()),
        Some(PropertyValue::Keyword(keyword)) => Some(vec![OriginToken::Keyword(keyword)]),
        Some(PropertyValue::Tokens(values)) => Some(
            values
                .iter()
                .filter_map(|value| match value {
                    ComponentValue::PreservedToken(Token::Whitespace) => None,
                    ComponentValue::PreservedToken(Token::Ident(ident)) => {
                        Some(OriginToken::Keyword(ident))
                    }
                    other => Some(OriginToken::Value(OriginValue::Component(other))),
                })
                .collect(),
        ),
        // A single typed percentage or zero computes to a typed value rather than a token
        // stream (see `ae_style::computed::compute_value`).
        Some(PropertyValue::Percentage(percent)) => Some(vec![OriginToken::Value(
            OriginValue::Percentage(finite(*percent)?),
        )]),
        Some(PropertyValue::Number(value)) if *value == 0.0 => {
            Some(vec![OriginToken::Value(OriginValue::Zero)])
        }
        Some(_) => None,
    }
}

/// Resolves one `transform-origin` value against `reference`.
fn origin_length(value: &OriginValue<'_>, reference: f32, ctx: &ValueContext) -> Option<f32> {
    match value {
        OriginValue::Component(component) => length(component, reference, ctx),
        OriginValue::Percentage(percent) => {
            let resolved = reference * percent / 100.0;
            resolved.is_finite().then_some(resolved)
        }
        OriginValue::Zero => Some(0.0),
    }
}

/// Whether one `transform-origin` value is an exactly-zero length.
#[allow(clippy::float_cmp)]
fn origin_is_zero(value: &OriginValue<'_>) -> bool {
    match value {
        OriginValue::Component(component) => is_zero_length(component),
        OriginValue::Percentage(percent) => *percent == 0.0,
        OriginValue::Zero => true,
    }
}

/// Applies one `transform-origin` keyword to the free axis.
fn assign_origin_keyword(
    keyword: &str,
    x: &mut Option<f32>,
    y: &mut Option<f32>,
    origin_box: OriginBox,
) -> Option<()> {
    if keyword.eq_ignore_ascii_case("left") {
        set_once(x, 0.0)
    } else if keyword.eq_ignore_ascii_case("right") {
        set_once(x, origin_box.width)
    } else if keyword.eq_ignore_ascii_case("top") {
        set_once(y, 0.0)
    } else if keyword.eq_ignore_ascii_case("bottom") {
        set_once(y, origin_box.height)
    } else if keyword.eq_ignore_ascii_case("center") {
        // `center` is ambiguous, so it fills the first free axis in x-then-y order. That is the
        // `<position>` grammar's keyword pairing. Spec: CSS Values 4 §9.1.
        if x.is_none() {
            set_once(x, origin_box.width * 0.5)
        } else if y.is_none() {
            set_once(y, origin_box.height * 0.5)
        } else {
            None
        }
    } else {
        None
    }
}

/// Stores `value` in a free axis slot.
fn set_once(slot: &mut Option<f32>, value: f32) -> Option<()> {
    if slot.is_some() {
        return None;
    }
    *slot = Some(value);
    Some(())
}

// ---------------------------------------------------------------------------
// opacity and filters
// ---------------------------------------------------------------------------

/// Resolves `opacity` and `filter` into one group plan.
///
/// Spec: CSS Color 3 §3.2 (`opacity`, clamped to `[0, 1]`), Compositing and Blending 1 §5
/// (element opacity applies to the group), CSS Filter Effects 1 §6 (`invert()`) and §8
/// (`blur()`).
#[allow(clippy::float_cmp)]
fn effect_plan(
    style: &ComputedStyle,
    ctx: &ValueContext,
    diagnostics: &mut PropertyDiagnostics,
) -> EffectPlan {
    let Some(opacity) = opacity_value(style) else {
        diagnostics.unsupported_opacities += 1;
        return EffectPlan::Unsupported;
    };
    let Some(filters) = filter_list(style.get("filter"), ctx) else {
        diagnostics.unsupported_filters += 1;
        return EffectPlan::Unsupported;
    };
    if opacity == 1.0 && filters.is_empty() {
        EffectPlan::Identity
    } else {
        EffectPlan::Group { opacity, filters }
    }
}

/// Parses `backdrop-filter` (or `-webkit-backdrop-filter`) into ordered
/// `ae-raster` `LayerFilter` operations.
///
/// Spec: CSS Filter Effects 2 §2.1.
pub(crate) fn parse_backdrop_filters(
    style: &ComputedStyle,
) -> Result<Option<Vec<LayerFilter>>, ()> {
    let Some(prop) = style
        .get("backdrop-filter")
        .or_else(|| style.get("-webkit-backdrop-filter"))
    else {
        return Ok(None);
    };
    if let PropertyValue::Keyword(kw) = prop
        && kw.eq_ignore_ascii_case("none")
    {
        return Ok(None);
    }
    let ctx = style_value_context(style, None);
    let Some(filters) = filter_list(Some(prop), &ctx) else {
        return Err(());
    };
    if filters.is_empty() {
        return Ok(None);
    }
    Ok(Some(filters.into_iter().map(to_layer_filter).collect()))
}

fn to_layer_filter(filter: FilterEffect) -> LayerFilter {
    match filter {
        FilterEffect::None => LayerFilter::None,
        FilterEffect::Invert { amount } => LayerFilter::Invert { amount },
        FilterEffect::Grayscale { amount } => LayerFilter::Grayscale { amount },
        FilterEffect::Blur { radius } => LayerFilter::Blur { radius },
        FilterEffect::Brightness { amount } => LayerFilter::Brightness { amount },
        FilterEffect::Contrast { amount } => LayerFilter::Contrast { amount },
        FilterEffect::Saturate { amount } => LayerFilter::Saturate { amount },
        FilterEffect::Sepia { amount } => LayerFilter::Sepia { amount },
        FilterEffect::HueRotate { degrees } => LayerFilter::HueRotate { degrees },
        FilterEffect::Opacity { amount } => LayerFilter::Opacity { amount },
    }
}

/// Resolves the computed `opacity` multiplier.
fn opacity_value(style: &ComputedStyle) -> Option<f32> {
    match style.get("opacity") {
        None => Some(1.0),
        Some(PropertyValue::Number(value)) => {
            let opacity = finite(*value)?;
            Some(opacity.clamp(0.0, 1.0))
        }
        Some(PropertyValue::Percentage(value)) => {
            let opacity = finite(*value / 100.0)?;
            Some(opacity.clamp(0.0, 1.0))
        }
        Some(_) => None,
    }
}

/// Resolves a computed `filter` / `backdrop-filter` property into ordered functions.
fn filter_list(prop: Option<&PropertyValue>, ctx: &ValueContext) -> Option<Vec<FilterEffect>> {
    match prop {
        None => Some(Vec::new()),
        Some(PropertyValue::Keyword(keyword)) if keyword.eq_ignore_ascii_case("none") => {
            Some(Vec::new())
        }
        Some(PropertyValue::Tokens(values)) => {
            let mut out = Vec::new();
            for value in values {
                match value {
                    ComponentValue::PreservedToken(Token::Whitespace) => {}
                    ComponentValue::Function { name, value } => {
                        out.push(parse_filter_fn(name, value, ctx)?);
                    }
                    _ => return None,
                }
            }
            if out.is_empty() { None } else { Some(out) }
        }
        Some(_) => None,
    }
}

#[cfg(test)]
fn filter_value(style: &ComputedStyle) -> Option<FilterEffect> {
    let ctx = style_value_context(style, None);
    let list = filter_list(style.get("filter"), &ctx)?;
    match list.as_slice() {
        [] => Some(FilterEffect::None),
        [single] => Some(*single),
        _ => None,
    }
}

fn parse_filter_fn(
    name: &str,
    values: &[ComponentValue],
    ctx: &ValueContext,
) -> Option<FilterEffect> {
    match name.to_ascii_lowercase().as_str() {
        "blur" => parse_blur(values, ctx),
        "invert" => parse_invert(values),
        "grayscale" => parse_grayscale(values),
        "brightness" => {
            parse_multiplier_filter(values, 1.0).map(|amount| FilterEffect::Brightness { amount })
        }
        "contrast" => {
            parse_multiplier_filter(values, 1.0).map(|amount| FilterEffect::Contrast { amount })
        }
        "saturate" => {
            parse_multiplier_filter(values, 1.0).map(|amount| FilterEffect::Saturate { amount })
        }
        "sepia" => {
            parse_clamped_unit_filter(values, 1.0).map(|amount| FilterEffect::Sepia { amount })
        }
        "opacity" => {
            parse_clamped_unit_filter(values, 1.0).map(|amount| FilterEffect::Opacity { amount })
        }
        "hue-rotate" => parse_hue_rotate(values),
        _ => None,
    }
}

fn parse_blur(values: &[ComponentValue], ctx: &ValueContext) -> Option<FilterEffect> {
    if values
        .iter()
        .all(|value| matches!(value, ComponentValue::PreservedToken(Token::Whitespace)))
    {
        return Some(FilterEffect::Blur { radius: 0.0 });
    }
    let arguments = argument_values(values)?;
    let [radius] = arguments[..] else {
        return None;
    };
    let radius = absolute_length(radius, ctx)?;
    (radius >= 0.0).then_some(FilterEffect::Blur { radius })
}

fn parse_invert(values: &[ComponentValue]) -> Option<FilterEffect> {
    parse_clamped_unit_filter(values, 1.0).map(|amount| FilterEffect::Invert { amount })
}

fn parse_grayscale(values: &[ComponentValue]) -> Option<FilterEffect> {
    parse_clamped_unit_filter(values, 1.0).map(|amount| FilterEffect::Grayscale { amount })
}

fn parse_multiplier_filter(values: &[ComponentValue], default: f32) -> Option<f32> {
    if values
        .iter()
        .all(|value| matches!(value, ComponentValue::PreservedToken(Token::Whitespace)))
    {
        return Some(default);
    }
    let arguments = argument_values(values)?;
    let [amount] = arguments[..] else {
        return None;
    };
    let raw = scale_factor(amount)?;
    (raw >= 0.0).then_some(raw)
}

fn parse_clamped_unit_filter(values: &[ComponentValue], default: f32) -> Option<f32> {
    parse_multiplier_filter(values, default).map(|v| v.min(1.0))
}

fn parse_hue_rotate(values: &[ComponentValue]) -> Option<FilterEffect> {
    if values
        .iter()
        .all(|value| matches!(value, ComponentValue::PreservedToken(Token::Whitespace)))
    {
        return Some(FilterEffect::HueRotate { degrees: 0.0 });
    }
    let arguments = argument_values(values)?;
    let [angle] = arguments[..] else {
        return None;
    };
    if let ComponentValue::PreservedToken(Token::Number { value, .. }) = angle
        && *value == 0.0
    {
        return Some(FilterEffect::HueRotate { degrees: 0.0 });
    }
    let parsed = parse_angle(std::slice::from_ref(angle)).ok()?;
    let degrees = finite(parsed.to_degrees())?;
    Some(FilterEffect::HueRotate { degrees })
}

/// Whether a non-`normal` `mix-blend-mode` is present.
///
/// The effect tree has no blend slot. `ae-style` does not register the property yet, so a
/// declaration is currently dropped by the cascade and never reaches paint; this gate keeps the
/// builder honest for the day the registry accepts it.
fn blend_mode_unsupported(style: &ComputedStyle) -> bool {
    match style.get("mix-blend-mode") {
        None => false,
        Some(PropertyValue::Keyword(keyword)) => !keyword.eq_ignore_ascii_case("normal"),
        Some(_) => true,
    }
}

// ---------------------------------------------------------------------------
// overflow clips and border-radius
// ---------------------------------------------------------------------------

/// Resolves the overflow clip of one box.
///
/// A box clips its content when either `overflow` axis is not `visible` (CSS Overflow 3 §3.1:
/// the other axis computes to `auto` and still clips). The clip region is the padding box
/// (CSS 2.2 §11.1.1), which is the border box inset by used border widths. `ae-layout` exposes
/// no border geometry on a fragment, so the clip is only exact when every border is provably
/// zero; otherwise it is counted instead of clipping to the wrong (outer) rectangle.
fn clip_plan(
    style: &ComputedStyle,
    fragment_rect: PhysicalRect,
    border: [f64; 4],
    radius: RadiusPlan,
    diagnostics: &mut PropertyDiagnostics,
) -> ClipPlan {
    match overflow_clipping(style) {
        OverflowClipping::Visible => return ClipPlan::None,
        OverflowClipping::Clips => {}
        OverflowClipping::Unknown => {
            diagnostics.unsupported_overflow_clips += 1;
            return ClipPlan::Unsupported;
        }
    }
    let [top_edge, right_edge, bottom_edge, left_edge] = border;
    let padding_rect = PhysicalRect {
        x: fragment_rect.x + left_edge,
        y: fragment_rect.y + top_edge,
        width: (fragment_rect.width - left_edge - right_edge).max(0.0),
        height: (fragment_rect.height - top_edge - bottom_edge).max(0.0),
    };
    let Some(rect) = super::paint_rect(padding_rect) else {
        diagnostics.unsupported_overflow_clips += 1;
        return ClipPlan::Unsupported;
    };
    let bt = finite(top_edge).unwrap_or(0.0);
    let br = finite(right_edge).unwrap_or(0.0);
    let bb = finite(bottom_edge).unwrap_or(0.0);
    let bl = finite(left_edge).unwrap_or(0.0);
    match radius {
        RadiusPlan::Zero => ClipPlan::Rect(rect),
        RadiusPlan::Uniform(r) => {
            if bt == 0.0 && br == 0.0 && bb == 0.0 && bl == 0.0 {
                ClipPlan::Rounded { rect, radius: r }
            } else {
                let radii = [
                    ((r - bl).max(0.0), (r - bt).max(0.0)),
                    ((r - br).max(0.0), (r - bt).max(0.0)),
                    ((r - br).max(0.0), (r - bb).max(0.0)),
                    ((r - bl).max(0.0), (r - bb).max(0.0)),
                ];
                if radii.iter().all(|&(rx, ry)| rx <= 0.0 && ry <= 0.0) {
                    ClipPlan::Rect(rect)
                } else {
                    ClipPlan::Elliptical { rect, radii }
                }
            }
        }
        RadiusPlan::Elliptical(outer) => {
            let radii = [
                ((outer[0].0 - bl).max(0.0), (outer[0].1 - bt).max(0.0)),
                ((outer[1].0 - br).max(0.0), (outer[1].1 - bt).max(0.0)),
                ((outer[2].0 - br).max(0.0), (outer[2].1 - bb).max(0.0)),
                ((outer[3].0 - bl).max(0.0), (outer[3].1 - bb).max(0.0)),
            ];
            if radii.iter().all(|&(rx, ry)| rx <= 0.0 && ry <= 0.0) {
                ClipPlan::Rect(rect)
            } else {
                ClipPlan::Elliptical { rect, radii }
            }
        }
        RadiusPlan::Unresolved => {
            diagnostics.unsupported_border_radii += 1;
            ClipPlan::Unsupported
        }
    }
}

/// Whether a box clips its overflow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OverflowClipping {
    /// Both axes are `visible`.
    Visible,
    /// At least one axis clips.
    Clips,
    /// A computed value is not a keyword this phase understands.
    Unknown,
}

/// Classifies `overflow-x`/`overflow-y`.
fn overflow_clipping(style: &ComputedStyle) -> OverflowClipping {
    let mut clipping = OverflowClipping::Visible;
    for axis in ["overflow-x", "overflow-y"] {
        match style.get(axis) {
            None => {}
            Some(PropertyValue::Keyword(keyword)) => {
                if keyword.eq_ignore_ascii_case("visible") {
                    continue;
                }
                if keyword.eq_ignore_ascii_case("hidden")
                    || keyword.eq_ignore_ascii_case("scroll")
                    || keyword.eq_ignore_ascii_case("auto")
                    || keyword.eq_ignore_ascii_case("clip")
                {
                    clipping = OverflowClipping::Clips;
                } else {
                    return OverflowClipping::Unknown;
                }
            }
            Some(_) => return OverflowClipping::Unknown,
        }
    }
    clipping
}

/// Spec: CSS Masking 1 §8.2 (`clip-path: inset(...)`).
fn clip_path_plan(
    style: &ComputedStyle,
    fragment_rect: PhysicalRect,
    ctx: &ValueContext,
) -> ClipPlan {
    let Some(PropertyValue::Tokens(tokens)) = style.get("clip-path") else {
        return ClipPlan::None;
    };
    let trimmed: Vec<&ComponentValue> = tokens
        .iter()
        .filter(|value| !matches!(value, ComponentValue::PreservedToken(Token::Whitespace)))
        .collect();
    let [ComponentValue::Function { name, value }] = trimmed.as_slice() else {
        return ClipPlan::None;
    };
    if !name.eq_ignore_ascii_case("inset") {
        return ClipPlan::None;
    }
    let items: Vec<&ComponentValue> = value
        .iter()
        .filter(|v| !matches!(v, ComponentValue::PreservedToken(Token::Whitespace)))
        .collect();
    let round_pos = items.iter().position(
        |v| matches!(v, ComponentValue::PreservedToken(Token::Ident(id)) if id.eq_ignore_ascii_case("round")),
    );
    let (edge_tokens, round_tokens) = match round_pos {
        Some(idx) => (&items[..idx], Some(&items[idx + 1..])),
        None => (items.as_slice(), None),
    };
    let (Some(width), Some(height)) = (finite(fragment_rect.width), finite(fragment_rect.height))
    else {
        return ClipPlan::None;
    };
    let Some([top_edge, right_edge, bottom_edge, left_edge]) =
        expand_four_edges(edge_tokens, width, height, ctx)
    else {
        return ClipPlan::None;
    };
    let clipped = PhysicalRect {
        x: fragment_rect.x + f64::from(left_edge),
        y: fragment_rect.y + f64::from(top_edge),
        width: (fragment_rect.width - f64::from(left_edge) - f64::from(right_edge)).max(0.0),
        height: (fragment_rect.height - f64::from(top_edge) - f64::from(bottom_edge)).max(0.0),
    };
    let Some(rect) = super::paint_rect(clipped) else {
        return ClipPlan::None;
    };
    let Some(round_tokens) = round_tokens else {
        return ClipPlan::Rect(rect);
    };
    let Some(plan) = parse_inset_round(round_tokens, rect.width(), rect.height(), ctx) else {
        return ClipPlan::None;
    };
    match plan {
        RadiusPlan::Uniform(radius) => ClipPlan::Rounded { rect, radius },
        RadiusPlan::Elliptical(radii) => ClipPlan::Elliptical { rect, radii },
        RadiusPlan::Zero | RadiusPlan::Unresolved => ClipPlan::Rect(rect),
    }
}

fn expand_four_edges(
    tokens: &[&ComponentValue],
    width: f32,
    height: f32,
    ctx: &ValueContext,
) -> Option<[f32; 4]> {
    match tokens {
        [t] => {
            let tb = length(t, height, ctx)?;
            let lr = length(t, width, ctx)?;
            Some([tb, lr, tb, lr])
        }
        [t, r] => {
            let tb = length(t, height, ctx)?;
            let lr = length(r, width, ctx)?;
            Some([tb, lr, tb, lr])
        }
        [t, r, b] => Some([
            length(t, height, ctx)?,
            length(r, width, ctx)?,
            length(b, height, ctx)?,
            length(r, width, ctx)?,
        ]),
        [t, r, b, l] => Some([
            length(t, height, ctx)?,
            length(r, width, ctx)?,
            length(b, height, ctx)?,
            length(l, width, ctx)?,
        ]),
        _ => None,
    }
}

fn parse_inset_round(
    tokens: &[&ComponentValue],
    width: f32,
    height: f32,
    ctx: &ValueContext,
) -> Option<RadiusPlan> {
    if tokens.is_empty() {
        return None;
    }
    let slash = tokens
        .iter()
        .position(|v| matches!(v, ComponentValue::PreservedToken(Token::Delim('/'))));
    let (h_tokens, v_tokens) = match slash {
        Some(idx) => (&tokens[..idx], &tokens[idx + 1..]),
        None => (tokens, tokens),
    };
    let h = expand_corner_axis(h_tokens, width, ctx)?;
    let v = expand_corner_axis(v_tokens, height, ctx)?;
    let raw = [
        (h[0].max(0.0), v[0].max(0.0)),
        (h[1].max(0.0), v[1].max(0.0)),
        (h[2].max(0.0), v[2].max(0.0)),
        (h[3].max(0.0), v[3].max(0.0)),
    ];
    Some(scale_radii_plan(raw, width, height))
}

fn expand_corner_axis(
    tokens: &[&ComponentValue],
    basis: f32,
    ctx: &ValueContext,
) -> Option<[f32; 4]> {
    match tokens {
        [all] => {
            let val = length(all, basis, ctx)?;
            Some([val, val, val, val])
        }
        [tl_br, tr_bl] => {
            let first = length(tl_br, basis, ctx)?;
            let second = length(tr_bl, basis, ctx)?;
            Some([first, second, first, second])
        }
        [tl, tr_bl, br] => {
            let top_left = length(tl, basis, ctx)?;
            let cross = length(tr_bl, basis, ctx)?;
            let bottom_right = length(br, basis, ctx)?;
            Some([top_left, cross, bottom_right, cross])
        }
        [tl, tr, br, bl] => Some([
            length(tl, basis, ctx)?,
            length(tr, basis, ctx)?,
            length(br, basis, ctx)?,
            length(bl, basis, ctx)?,
        ]),
        _ => None,
    }
}

#[allow(clippy::float_cmp)]
fn scale_radii_plan(mut raw: [(f32, f32); 4], width: f32, height: f32) -> RadiusPlan {
    if raw.iter().all(|&(x, y)| x == 0.0 && y == 0.0) {
        return RadiusPlan::Zero;
    }
    let mut factor = 1.0_f32;
    let constraints = [
        (raw[0].0 + raw[1].0, width),
        (raw[3].0 + raw[2].0, width),
        (raw[0].1 + raw[3].1, height),
        (raw[1].1 + raw[2].1, height),
    ];
    for (sum, side) in constraints {
        if sum > 1e-6 && side >= 0.0 {
            factor = factor.min(side / sum);
        }
    }
    if factor < 1.0 {
        for (x, y) in &mut raw {
            *x *= factor;
            *y *= factor;
        }
    }
    let first = raw[0].0;
    if raw.iter().all(|&(x, y)| x == first && y == first) {
        if first > 0.0 {
            RadiusPlan::Uniform(first)
        } else {
            RadiusPlan::Zero
        }
    } else {
        RadiusPlan::Elliptical(raw)
    }
}

/// Resolves the four `border-radius` longhands into one uniform circular radius.
///
/// Spec: CSS Backgrounds 3 §5.1 — overlapping corner curves are reduced proportionally, which
/// keeps a uniform radius uniform.
fn radius_plan(
    style: &ComputedStyle,
    fragment_rect: PhysicalRect,
    ctx: &ValueContext,
) -> RadiusPlan {
    let (Some(width), Some(height)) = (finite(fragment_rect.width), finite(fragment_rect.height))
    else {
        return RadiusPlan::Unresolved;
    };
    let mut raw = [(0.0_f32, 0.0_f32); 4];
    for (idx, corner) in RADIUS_CORNERS.iter().enumerate() {
        let Some((horizontal, vertical)) = corner_radius(style, corner, width, height, ctx) else {
            return RadiusPlan::Unresolved;
        };
        raw[idx] = (horizontal.max(0.0), vertical.max(0.0));
    }
    scale_radii_plan(raw, width, height)
}

/// Resolves one corner longhand to `(horizontal, vertical)` CSS-pixel radii.
///
/// The longhand accepts one or two `<length-percentage>` values. A percentage resolves against
/// the border-box width for the horizontal radius and its height for the vertical radius
/// (CSS Backgrounds 3 §5.1).
fn corner_radius(
    style: &ComputedStyle,
    corner: &str,
    width: f32,
    height: f32,
    ctx: &ValueContext,
) -> Option<(f32, f32)> {
    let Some(declared) = style.get(corner) else {
        return Some((0.0, 0.0));
    };
    let values: Vec<&ComponentValue> = match declared {
        PropertyValue::Number(value) if *value == 0.0 => return Some((0.0, 0.0)),
        PropertyValue::Percentage(percent) => {
            let percent = finite(*percent)?;
            let horizontal = width * percent / 100.0;
            let vertical = height * percent / 100.0;
            return Some((horizontal, vertical));
        }
        PropertyValue::LengthPercentage(length_percentage) => {
            return Some((
                length_percentage_px(length_percentage, width, ctx)?,
                length_percentage_px(length_percentage, height, ctx)?,
            ));
        }
        PropertyValue::Tokens(values) => values
            .iter()
            .filter(|value| !matches!(value, ComponentValue::PreservedToken(Token::Whitespace)))
            .collect(),
        _ => return None,
    };
    match values[..] {
        [single] => Some((length(single, width, ctx)?, length(single, height, ctx)?)),
        [horizontal, vertical] => Some((
            length(horizontal, width, ctx)?,
            length(vertical, height, ctx)?,
        )),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// value helpers
// ---------------------------------------------------------------------------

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

/// Whether a matrix is the exact identity.
#[allow(clippy::float_cmp)]
fn is_identity(matrix: AffineTransform) -> bool {
    matrix.a == 1.0
        && matrix.b == 0.0
        && matrix.c == 0.0
        && matrix.d == 1.0
        && matrix.e == 0.0
        && matrix.f == 0.0
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use ae_css::parse_component_values_str;
    use ae_layout::{ConstraintSpace, ElementNode, Fragment, FragmentTree, Node, layout};
    use ae_raster::{LinearColor, Point, Rect};
    use ae_style::computed::{ComputedStyle, compute_value};
    use ae_text::{FontSet, builtin_face};

    use crate::PaintError;
    use crate::builder::{DisplayListBuilder, StyleMap, fragment_slot};
    use crate::lower::lower_display_list;
    use crate::properties::{
        ClipNodeId, ClipShape, EffectNodeId, FilterEffect, ScrollNodeId, TransformNodeId,
    };

    use super::PropertyDiagnostics;

    type TestResult = Result<(), String>;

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
            node: None,
            first_line: None,
            marker: None,
            name: "",
            style,
            children,
        }
    }

    fn layout_document<'a>(
        root_style: &'a ComputedStyle,
        children: Vec<Node<'a>>,
    ) -> Result<FragmentTree, String> {
        let root = ElementNode {
            node: None,
            first_line: None,
            marker: None,
            name: "html",
            style: root_style,
            children,
        };
        let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
            .map_err(|err| err.to_string())?;
        Ok(laid.fragment_tree)
    }

    fn preorder<'a>(fragment: &'a Fragment, out: &mut Vec<&'a Fragment>) {
        out.push(fragment);
        for child in &fragment.children {
            preorder(child, out);
        }
    }

    fn fragments(tree: &FragmentTree) -> Vec<&Fragment> {
        let mut out = Vec::new();
        preorder(&tree.root, &mut out);
        out
    }

    fn style_map(
        fragments: &[&Fragment],
        style_at: impl Fn(usize, &Fragment) -> Option<ComputedStyle>,
    ) -> Result<StyleMap, String> {
        let mut map = StyleMap::new();
        for (index, fragment) in fragments.iter().enumerate() {
            if let Some(style) = style_at(index, fragment) {
                let index = u32::try_from(index).map_err(|err| err.to_string())?;
                map.insert(fragment_slot(index), Arc::new(style));
            }
        }
        Ok(map)
    }

    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    fn fragment_rect(fragment: &Fragment) -> Result<Rect, String> {
        Rect::from_xywh(
            fragment.rect.x as f32,
            fragment.rect.y as f32,
            fragment.rect.width as f32,
            fragment.rect.height as f32,
        )
        .map_err(|err| err.to_string())
    }

    fn paint<T>(result: Result<T, PaintError>) -> Result<T, String> {
        result.map_err(|err| err.to_string())
    }

    fn assert_close(actual: f32, expected: f32, label: &str) -> Result<(), String> {
        if (actual - expected).abs() > 1e-4 {
            return Err(format!("{label}: expected {expected}, got {actual}"));
        }
        Ok(())
    }

    #[test]
    fn identity_styles_reference_the_root_property_nodes() -> TestResult {
        let root_style = styles(&[("padding", "0px")]);
        let child_style = styles(&[("display", "block"), ("height", "10px")]);
        let tree = layout_document(
            &root_style,
            vec![Node::Element(element(&child_style, Vec::new()))],
        )?;
        let all = fragments(&tree);
        let map = style_map(&all, |_, _| {
            Some(styles(&[
                ("background-color", "rgb(1, 2, 3)"),
                ("transform", "none"),
                ("opacity", "1"),
                ("overflow-x", "visible"),
                ("overflow-y", "visible"),
            ]))
        })?;

        let mut builder = DisplayListBuilder::new(&tree, &map);
        let list = builder.build();

        assert_eq!(list.items.len(), 2, "root and child block");
        for item in &list.items {
            assert_eq!(item.transform, TransformNodeId::ROOT);
            assert_eq!(item.effect, EffectNodeId::ROOT);
            assert_eq!(item.scroll, ScrollNodeId::ROOT);
            assert!(item.clip.is_none());
        }
        let trees = builder.properties();
        assert!(
            trees.transforms.node(TransformNodeId(1)).is_err(),
            "identity transform must not create a node"
        );
        assert!(
            trees.effects.node(EffectNodeId(1)).is_err(),
            "opacity 1 must not create a group node"
        );
        assert!(
            trees.clips.node(ClipNodeId(0)).is_err(),
            "visible overflow must not create a clip"
        );
        assert_eq!(
            *builder.property_diagnostics(),
            PropertyDiagnostics::default()
        );
        Ok(())
    }

    #[test]
    fn computed_identity_transform_is_elided() -> TestResult {
        let root_style = styles(&[
            ("height", "20px"),
            ("transform", "scale(1) translate(0px, 0px)"),
            ("transform-origin", "0px 0px"),
        ]);
        let tree = layout_document(&root_style, Vec::new())?;
        let all = fragments(&tree);
        let map = style_map(&all, |_, _| {
            Some(styles(&[
                ("background-color", "rgb(1, 2, 3)"),
                ("transform", "scale(1) translate(0px, 0px)"),
                ("transform-origin", "0px 0px"),
            ]))
        })?;

        let mut builder = DisplayListBuilder::new(&tree, &map);
        let list = builder.build();

        assert_eq!(list.items.len(), 1);
        assert_eq!(list.items[0].transform, TransformNodeId::ROOT);
        assert_eq!(builder.property_diagnostics().transform_nodes, 0);
        Ok(())
    }

    #[test]
    fn opacity_creates_groups_and_elides_opaque_siblings() -> TestResult {
        let root_style = styles(&[("padding", "0px")]);
        let half_style = styles(&[("display", "block"), ("height", "10px"), ("opacity", "0.5")]);
        let opaque_style = styles(&[("display", "block"), ("height", "10px")]);
        let tree = layout_document(
            &root_style,
            vec![
                Node::Element(element(&half_style, Vec::new())),
                Node::Element(element(&opaque_style, Vec::new())),
            ],
        )?;
        let all = fragments(&tree);
        let map = style_map(&all, |index, _| match index {
            0 | 2 => Some(styles(&[("background-color", "rgb(1, 2, 3)")])),
            1 => Some(styles(&[
                ("background-color", "rgb(1, 2, 3)"),
                ("opacity", "0.5"),
            ])),
            _ => None,
        })?;

        let mut builder = DisplayListBuilder::new(&tree, &map);
        let list = builder.build();

        assert_eq!(list.items.len(), 3);
        assert_eq!(list.items[0].effect, EffectNodeId::ROOT);
        // Spec: CSS Color 3 §3.2 & CSS 2.2 Appendix E — the `opacity: 0.5` box
        // establishes a stacking context painted in step 8 after normal-flow
        // siblings, so the opaque sibling paints at index 1 and the grouped
        // sibling paints at index 2.
        assert_eq!(
            list.items[1].node,
            fragment_slot(2),
            "opaque sibling paints in normal flow"
        );
        assert_eq!(list.items[1].effect, EffectNodeId::ROOT, "opaque sibling");
        assert_eq!(
            list.items[2].node,
            fragment_slot(1),
            "opacity sibling paints as a stacking context"
        );
        let group = list.items[2].effect;
        assert_ne!(group, EffectNodeId::ROOT);
        let trees = builder.properties();
        assert_eq!(
            paint(trees.effects.node(group))?.parent,
            Some(EffectNodeId::ROOT)
        );
        assert_eq!(paint(trees.effects.opacity_to_root(group))?, 0.5);
        assert_eq!(builder.property_diagnostics().effect_nodes, 1);
        Ok(())
    }

    #[test]
    fn nested_opacity_groups_compose_multiplicatively() -> TestResult {
        let root_style = styles(&[("padding", "0px")]);
        let half_style = styles(&[("display", "block"), ("height", "10px"), ("opacity", "0.5")]);
        let leaf_style = styles(&[("display", "block"), ("height", "5px"), ("opacity", "0.5")]);
        let tree = layout_document(
            &root_style,
            vec![Node::Element(element(
                &half_style,
                vec![Node::Element(element(&leaf_style, Vec::new()))],
            ))],
        )?;
        let all = fragments(&tree);
        assert_eq!(all.len(), 3, "root, child, grandchild");
        let map = style_map(&all, |index, _| match index {
            0 => Some(styles(&[("background-color", "rgb(1, 2, 3)")])),
            _ => Some(styles(&[
                ("background-color", "rgb(1, 2, 3)"),
                ("opacity", "0.5"),
            ])),
        })?;

        let mut builder = DisplayListBuilder::new(&tree, &map);
        let list = builder.build();

        assert_eq!(list.items.len(), 3);
        let outer = list.items[1].effect;
        let inner = list.items[2].effect;
        assert_ne!(outer, EffectNodeId::ROOT);
        assert_ne!(inner, outer);
        let trees = builder.properties();
        assert_eq!(paint(trees.effects.node(inner))?.parent, Some(outer));
        assert_eq!(paint(trees.effects.opacity_to_root(inner))?, 0.25);
        assert_eq!(
            paint(trees.effects.chain_ids_to_root(inner))?.len(),
            3,
            "root, outer group, inner group"
        );
        assert_eq!(builder.property_diagnostics().effect_nodes, 2);
        Ok(())
    }

    #[test]
    fn transform_list_composes_rightmost_first_about_the_origin() -> TestResult {
        let root_style = styles(&[
            ("height", "40px"),
            ("transform", "translate(10px, 0px) rotate(90deg)"),
            ("transform-origin", "0px 0px"),
        ]);
        let tree = layout_document(&root_style, Vec::new())?;
        let all = fragments(&tree);
        let map = style_map(&all, |_, _| {
            Some(styles(&[
                ("background-color", "rgb(1, 2, 3)"),
                ("transform", "translate(10px, 0px) rotate(90deg)"),
                ("transform-origin", "0px 0px"),
            ]))
        })?;

        let mut builder = DisplayListBuilder::new(&tree, &map);
        let list = builder.build();

        assert_eq!(list.items.len(), 1);
        let node = list.items[0].transform;
        assert_ne!(node, TransformNodeId::ROOT);
        let world = paint(builder.properties().transforms.to_root(node))?;
        let rotated = world.transform_point(Point { x: 1.0, y: 0.0 });
        // rotate(90deg) first: (1, 0) -> (0, 1); translate(10px, 0) after: (10, 1).
        assert_close(rotated.x, 10.0, "x")?;
        assert_close(rotated.y, 1.0, "y")?;
        assert_close(world.a, 0.0, "a")?;
        assert_close(world.d, 0.0, "d")?;
        Ok(())
    }

    #[test]
    fn transform_origin_is_the_default_border_box_center() -> TestResult {
        let root_style = styles(&[("height", "40px"), ("transform", "scale(2)")]);
        let tree = layout_document(&root_style, Vec::new())?;
        let all = fragments(&tree);
        let map = style_map(&all, |_, _| {
            Some(styles(&[
                ("background-color", "rgb(1, 2, 3)"),
                ("transform", "scale(2)"),
            ]))
        })?;

        let mut builder = DisplayListBuilder::new(&tree, &map);
        let list = builder.build();

        let world = paint(
            builder
                .properties()
                .transforms
                .to_root(list.items[0].transform),
        )?;
        let rect = fragment_rect(&tree.root)?;
        let (center_x, center_y) = (
            rect.x0 + (rect.width() / 2.0),
            rect.y0 + (rect.height() / 2.0),
        );
        let center = world.transform_point(Point {
            x: center_x,
            y: center_y,
        });
        assert_close(center.x, center_x, "center x")?;
        assert_close(center.y, center_y, "center y")?;
        let corner = world.transform_point(Point {
            x: rect.x0,
            y: rect.y0,
        });
        assert_close(corner.x, center_x - (center_x - rect.x0) * 2.0, "corner x")?;
        assert_close(corner.y, center_y - (center_y - rect.y0) * 2.0, "corner y")?;
        Ok(())
    }

    #[test]
    fn child_transform_nodes_nest_under_the_parent_node() -> TestResult {
        let root_style = styles(&[("padding", "0px"), ("transform", "translate(5px, 7px)")]);
        let child_style = styles(&[
            ("display", "block"),
            ("height", "20px"),
            ("width", "50px"),
            ("transform", "scale(2)"),
        ]);
        let tree = layout_document(
            &root_style,
            vec![Node::Element(element(&child_style, Vec::new()))],
        )?;
        let all = fragments(&tree);
        let map = style_map(&all, |index, _| match index {
            0 => Some(styles(&[
                ("background-color", "rgb(1, 2, 3)"),
                ("transform", "translate(5px, 7px)"),
            ])),
            1 => Some(styles(&[
                ("background-color", "rgb(1, 2, 3)"),
                ("transform", "scale(2)"),
            ])),
            _ => None,
        })?;

        let mut builder = DisplayListBuilder::new(&tree, &map);
        let list = builder.build();

        assert_eq!(list.items.len(), 2);
        let root_node = list.items[0].transform;
        let child_node = list.items[1].transform;
        assert_ne!(root_node, TransformNodeId::ROOT);
        assert_ne!(child_node, root_node);

        let trees = builder.properties();
        let root_local = paint(trees.transforms.node(root_node))?;
        let child_local = paint(trees.transforms.node(child_node))?;
        assert_eq!(child_local.parent, Some(root_node));
        assert_eq!(
            paint(trees.transforms.to_root(child_node))?,
            root_local.local.multiply(child_local.local)
        );

        // The child's center is a fixed point of its own scale and is translated by the parent.
        let rect = fragment_rect(all[1])?;
        let center = Point {
            x: rect.x0 + (rect.width() / 2.0),
            y: rect.y0 + (rect.height() / 2.0),
        };
        let moved = paint(trees.transforms.to_root(child_node))?.transform_point(center);
        assert_close(moved.x, center.x + 5.0, "child center x")?;
        assert_close(moved.y, center.y + 7.0, "child center y")?;
        Ok(())
    }

    #[test]
    fn overflow_hidden_clips_descendants_to_the_padding_box() -> TestResult {
        let root_style = styles(&[("padding", "0px"), ("overflow-x", "hidden")]);
        let child_style = styles(&[
            ("display", "block"),
            ("height", "20px"),
            ("overflow-y", "hidden"),
        ]);
        let leaf_style = styles(&[("display", "block"), ("height", "10px")]);
        let tree = layout_document(
            &root_style,
            vec![Node::Element(element(
                &child_style,
                vec![Node::Element(element(&leaf_style, Vec::new()))],
            ))],
        )?;
        let all = fragments(&tree);
        assert_eq!(all.len(), 3, "root, child, grandchild");
        let map = style_map(&all, |index, _| match index {
            0 => Some(styles(&[
                ("background-color", "rgb(1, 2, 3)"),
                ("overflow-x", "hidden"),
            ])),
            1 => Some(styles(&[
                ("background-color", "rgb(1, 2, 3)"),
                ("overflow-y", "hidden"),
            ])),
            _ => Some(styles(&[("background-color", "rgb(1, 2, 3)")])),
        })?;

        let mut builder = DisplayListBuilder::new(&tree, &map);
        let list = builder.build();

        assert_eq!(list.items.len(), 3);
        assert!(
            list.items[0].clip.is_none(),
            "a box's own background is not clipped by its own overflow"
        );
        let outer = list.items[1].clip.ok_or("child must be clipped")?;
        let inner = list.items[2].clip.ok_or("grandchild must be clipped")?;
        assert_ne!(outer, inner);

        let trees = builder.properties();
        let outer_node = paint(trees.clips.node(outer))?;
        assert_eq!(outer_node.parent, None);
        assert_eq!(outer_node.transform, TransformNodeId::ROOT);
        assert_eq!(outer_node.shape, ClipShape::Rect(fragment_rect(all[1])?));
        let inner_node = paint(trees.clips.node(inner))?;
        assert_eq!(inner_node.parent, Some(outer));
        assert_eq!(
            paint(trees.clips.chain(inner))?.len(),
            2,
            "outer clip then inner clip"
        );
        assert_eq!(builder.property_diagnostics().clip_nodes, 2);
        Ok(())
    }

    #[test]
    fn overflow_clip_with_a_border_clips_to_padding_box() -> TestResult {
        let root_style = styles(&[
            ("padding", "0px"),
            ("overflow-x", "hidden"),
            ("border-top-style", "solid"),
            ("border-top-width", "1px"),
        ]);
        let child_style = styles(&[("display", "block"), ("height", "10px")]);
        let tree = layout_document(
            &root_style,
            vec![Node::Element(element(&child_style, Vec::new()))],
        )?;
        let all = fragments(&tree);
        let map = style_map(&all, |index, _| match index {
            0 => Some(styles(&[
                ("background-color", "rgb(1, 2, 3)"),
                ("overflow-x", "hidden"),
                ("border-top-style", "solid"),
                ("border-top-width", "1px"),
            ])),
            _ => Some(styles(&[("background-color", "rgb(1, 2, 3)")])),
        })?;

        let mut builder = DisplayListBuilder::new(&tree, &map);
        let list = builder.build();

        // Root background, root 1px top border, and clipped descendant all survive.
        assert_eq!(list.items.len(), 3);
        let diagnostics = builder.property_diagnostics();
        assert_eq!(diagnostics.unsupported_overflow_clips, 0);
        assert_eq!(diagnostics.clip_nodes, 1);
        assert_eq!(diagnostics.suppressed_backgrounds, 0);
        let clip_id = list.items[2].clip.ok_or("child must be clipped")?;
        let node = paint(builder.properties().clips.node(clip_id))?;
        let root_rect = fragment_rect(&tree.root)?;
        assert_eq!(
            node.shape,
            ClipShape::Rect(Rect {
                x0: root_rect.x0,
                y0: root_rect.y0 + 1.0,
                x1: root_rect.x1,
                y1: root_rect.y1,
            })
        );
        Ok(())
    }

    #[test]
    fn uniform_border_radius_rounds_the_clip_and_lowers_to_clip_layer() -> TestResult {
        let radius = [
            ("border-top-left-radius", "4px"),
            ("border-top-right-radius", "4px"),
            ("border-bottom-right-radius", "4px"),
            ("border-bottom-left-radius", "4px"),
        ];
        let mut root_pairs = vec![("padding", "0px"), ("overflow-x", "hidden")];
        root_pairs.extend_from_slice(&radius);
        let root_style = styles(&root_pairs);
        let child_style = styles(&[("display", "block"), ("height", "10px")]);
        let tree = layout_document(
            &root_style,
            vec![Node::Element(element(&child_style, Vec::new()))],
        )?;
        let all = fragments(&tree);
        let map = style_map(&all, |index, _| {
            let mut pairs = vec![("background-color", "rgb(1, 2, 3)")];
            if index == 0 {
                pairs.push(("overflow-x", "hidden"));
                pairs.extend_from_slice(&radius);
            }
            Some(styles(&pairs))
        })?;

        let mut builder = DisplayListBuilder::new(&tree, &map);
        let list = builder.build();

        assert_eq!(builder.property_diagnostics().rounded_backgrounds, 0);
        assert_eq!(builder.diagnostics().background_items, 2);
        let clip = list.items[1].clip.ok_or("child must be clipped")?;
        let node = paint(builder.properties().clips.node(clip))?;
        assert_eq!(
            node.shape,
            ClipShape::RoundedRect {
                rect: fragment_rect(&tree.root)?,
                radius: 4.0,
            }
        );
        let scene = paint(lower_display_list(
            200,
            100,
            LinearColor::BLACK,
            &list,
            builder.properties(),
        ))?;
        assert!(
            scene
                .commands
                .iter()
                .any(|c| matches!(c, ae_raster::DisplayCommand::EndClipLayer { .. })),
            "rounded clip lowers to an analytic clip layer"
        );
        Ok(())
    }

    #[test]
    fn rounded_background_is_painted_with_a_rounded_path() -> TestResult {
        let root_style = styles(&[
            ("height", "20px"),
            ("border-top-left-radius", "5px"),
            ("border-top-right-radius", "5px"),
            ("border-bottom-right-radius", "5px"),
            ("border-bottom-left-radius", "5px"),
        ]);
        let tree = layout_document(&root_style, Vec::new())?;
        let all = fragments(&tree);
        let map = style_map(&all, |_, _| {
            Some(styles(&[
                ("background-color", "rgb(1, 2, 3)"),
                ("border-top-left-radius", "5px"),
                ("border-top-right-radius", "5px"),
                ("border-bottom-right-radius", "5px"),
                ("border-bottom-left-radius", "5px"),
            ]))
        })?;

        let mut builder = DisplayListBuilder::new(&tree, &map);
        let list = builder.build();

        // A6 paints the resolved radius as a rounded fill path instead of a
        // square rect; the effects layer must not also count it as unresolved.
        assert_eq!(list.items.len(), 1);
        assert!(matches!(
            list.items[0].kind,
            crate::DisplayItemKind::FillPath { .. }
        ));
        assert_eq!(builder.diagnostics().background_items, 1);
        Ok(())
    }

    #[test]
    fn font_relative_and_calc_3d_transforms_resolve() -> TestResult {
        let root_style = styles(&[("padding", "0px"), ("transform", "translate3d(1em, 0, 0)")]);
        let child_style = styles(&[
            ("display", "block"),
            ("height", "10px"),
            ("transform", "translateY(calc(2px + 4px))"),
        ]);
        let tree = layout_document(
            &root_style,
            vec![Node::Element(element(&child_style, Vec::new()))],
        )?;
        let all = fragments(&tree);
        let map = style_map(&all, |index, _| {
            Some(if index == 0 {
                styles(&[
                    ("background-color", "rgb(1, 2, 3)"),
                    ("transform", "translate3d(1em, 0, 0)"),
                ])
            } else {
                styles(&[
                    ("background-color", "rgb(1, 2, 3)"),
                    ("transform", "translateY(calc(2px + 4px))"),
                ])
            })
        })?;

        let mut builder = DisplayListBuilder::new(&tree, &map);
        let list = builder.build();

        assert_eq!(list.items.len(), 2);
        let diagnostics = builder.property_diagnostics();
        assert_eq!(diagnostics.unsupported_transforms, 0);
        assert_eq!(diagnostics.suppressed_backgrounds, 0);
        assert_eq!(diagnostics.transform_nodes, 2);
        let world = paint(
            builder
                .properties()
                .transforms
                .to_root(list.items[1].transform),
        )?;
        assert_close(world.e, 16.0, "1em x translation")?;
        assert_close(world.f, 6.0, "calc(2px + 4px) y translation")?;
        Ok(())
    }

    #[test]
    fn blur_filter_shares_the_opacity_group_node() -> TestResult {
        let root_style = styles(&[("padding", "0px")]);
        let child_style = styles(&[
            ("display", "block"),
            ("height", "10px"),
            ("opacity", "0.5"),
            ("filter", "blur(2px)"),
        ]);
        let tree = layout_document(
            &root_style,
            vec![Node::Element(element(&child_style, Vec::new()))],
        )?;
        let all = fragments(&tree);
        let map = style_map(&all, |index, _| match index {
            0 => Some(styles(&[("background-color", "rgb(1, 2, 3)")])),
            _ => Some(styles(&[
                ("background-color", "rgb(1, 2, 3)"),
                ("opacity", "0.5"),
                ("filter", "blur(2px)"),
            ])),
        })?;

        let mut builder = DisplayListBuilder::new(&tree, &map);
        let list = builder.build();

        assert_eq!(list.items.len(), 2);
        let group = list.items[1].effect;
        let node = paint(builder.properties().effects.node(group))?;
        assert_eq!(node.opacity, 0.5);
        assert_eq!(node.filter, FilterEffect::Blur { radius: 2.0 });
        assert_eq!(builder.property_diagnostics().effect_nodes, 1);
        let scene = lower_display_list(200, 100, LinearColor::BLACK, &list, builder.properties())
            .map_err(|error| format!("blur must lower: {error:?}"))?;
        assert!(
            scene.commands.iter().any(|command| matches!(
                command,
                ae_raster::DisplayCommand::EndLayer {
                    filter: ae_raster::LayerFilter::Blur { radius },
                    ..
                } if (*radius - 2.0).abs() < f32::EPSILON
            )),
            "the blur becomes a layer filter"
        );
        Ok(())
    }

    #[test]
    fn invert_filter_parses_one_function() -> TestResult {
        let full = styles(&[("filter", "invert(100%)")]);
        if super::filter_value(&full) != Some(FilterEffect::Invert { amount: 1.0 }) {
            return Err(format!(
                "invert(100%) parsed as {:?}",
                super::filter_value(&full)
            ));
        }
        let bare = styles(&[("filter", "invert()")]);
        if super::filter_value(&bare) != Some(FilterEffect::Invert { amount: 1.0 }) {
            return Err(format!(
                "invert() parsed as {:?}",
                super::filter_value(&bare)
            ));
        }
        let quarter = styles(&[("filter", "invert(0.25)")]);
        if super::filter_value(&quarter) != Some(FilterEffect::Invert { amount: 0.25 }) {
            return Err(format!(
                "invert(0.25) parsed as {:?}",
                super::filter_value(&quarter)
            ));
        }
        let listed = styles(&[("filter", "invert(100%) blur(1px)")]);
        if super::filter_value(&listed).is_some() {
            return Err("a filter list is not one effect slot".into());
        }
        Ok(())
    }

    #[test]
    fn emitted_items_lower_through_the_builders_own_trees() -> TestResult {
        let root_style = styles(&[("padding", "0px")]);
        let child_style = styles(&[
            ("display", "block"),
            ("height", "10px"),
            ("width", "40px"),
            ("transform", "translate(3px, 4px)"),
        ]);
        let tree = layout_document(
            &root_style,
            vec![Node::Element(element(&child_style, Vec::new()))],
        )?;
        let all = fragments(&tree);
        let map = style_map(&all, |index, _| match index {
            0 => Some(styles(&[("background-color", "rgb(1, 2, 3)")])),
            _ => Some(styles(&[
                ("background-color", "rgb(1, 2, 3)"),
                ("transform", "translate(3px, 4px)"),
            ])),
        })?;

        let mut builder = DisplayListBuilder::new(&tree, &map);
        let list = builder.build();
        let scene = paint(lower_display_list(
            200,
            100,
            LinearColor::BLACK,
            &list,
            builder.properties(),
        ))?;

        assert_eq!(scene.commands.len(), 2);
        let child_rect = fragment_rect(all[1])?;
        let lowered = match &scene.commands[1] {
            ae_raster::DisplayCommand::SolidRect { rect, .. } => *rect,
            other => return Err(format!("expected a solid rect command, got {other:?}")),
        };
        assert_close(lowered.x0, child_rect.x0 + 3.0, "lowered x0")?;
        assert_close(lowered.y0, child_rect.y0 + 4.0, "lowered y0")?;
        Ok(())
    }

    #[test]
    fn transform_origin_falls_back_to_the_center_for_a_single_value() -> TestResult {
        let root_style = styles(&[
            ("height", "40px"),
            ("transform", "scale(2)"),
            ("transform-origin", "10px"),
        ]);
        let tree = layout_document(&root_style, Vec::new())?;
        let all = fragments(&tree);
        let map = style_map(&all, |_, _| {
            Some(styles(&[
                ("background-color", "rgb(1, 2, 3)"),
                ("transform", "scale(2)"),
                ("transform-origin", "10px"),
            ]))
        })?;

        let mut builder = DisplayListBuilder::new(&tree, &map);
        let list = builder.build();
        let world = paint(
            builder
                .properties()
                .transforms
                .to_root(list.items[0].transform),
        )?;
        let rect = fragment_rect(&tree.root)?;
        // x = 10px, y = 50% of the border box.
        let origin = Point {
            x: rect.x0 + 10.0,
            y: rect.y0 + (rect.height() / 2.0),
        };
        let fixed = world.transform_point(origin);
        assert_close(fixed.x, origin.x, "origin x")?;
        assert_close(fixed.y, origin.y, "origin y")?;
        let corner = world.transform_point(Point {
            x: rect.x0,
            y: rect.y0,
        });
        assert_close(corner.x, origin.x + (rect.x0 - origin.x) * 2.0, "corner x")?;
        assert_close(corner.y, origin.y + (rect.y0 - origin.y) * 2.0, "corner y")?;
        Ok(())
    }

    #[test]
    fn typed_percentage_origin_resolves_against_the_border_box() -> TestResult {
        let root_style = styles(&[
            ("width", "20px"),
            ("height", "20px"),
            ("transform", "scale(2)"),
            ("transform-origin", "25%"),
        ]);
        let tree = layout_document(&root_style, Vec::new())?;
        let all = fragments(&tree);
        let map = style_map(&all, |_, _| {
            Some(styles(&[
                ("background-color", "rgb(1, 2, 3)"),
                ("transform", "scale(2)"),
                ("transform-origin", "25%"),
            ]))
        })?;

        let mut builder = DisplayListBuilder::new(&tree, &map);
        let list = builder.build();
        let world = paint(
            builder
                .properties()
                .transforms
                .to_root(list.items[0].transform),
        )?;

        // x = 25% of 20px, y = the initial 50% of 20px.
        let origin = Point { x: 5.0, y: 10.0 };
        let fixed = world.transform_point(origin);
        assert_close(fixed.x, origin.x, "origin x")?;
        assert_close(fixed.y, origin.y, "origin y")?;
        let corner = world.transform_point(Point { x: 0.0, y: 0.0 });
        assert_close(corner.x, -5.0, "corner x")?;
        assert_close(corner.y, -10.0, "corner y")?;
        Ok(())
    }

    #[test]
    fn percentage_border_radius_is_a_circle_on_a_square_box() -> TestResult {
        let radius = [
            ("border-top-left-radius", "50%"),
            ("border-top-right-radius", "50%"),
            ("border-bottom-right-radius", "50%"),
            ("border-bottom-left-radius", "50%"),
        ];
        let mut root_pairs = vec![
            ("width", "20px"),
            ("height", "20px"),
            ("padding", "0px"),
            ("overflow-x", "hidden"),
        ];
        root_pairs.extend_from_slice(&radius);
        let root_style = styles(&root_pairs);
        let child_style = styles(&[("display", "block"), ("height", "10px")]);
        let tree = layout_document(
            &root_style,
            vec![Node::Element(element(&child_style, Vec::new()))],
        )?;
        let all = fragments(&tree);
        let map = style_map(&all, |index, _| {
            let mut pairs = vec![("background-color", "rgb(1, 2, 3)")];
            if index == 0 {
                pairs.push(("overflow-x", "hidden"));
                pairs.extend_from_slice(&radius);
            }
            Some(styles(&pairs))
        })?;

        let mut builder = DisplayListBuilder::new(&tree, &map);
        let list = builder.build();

        // The root's own rounded background is item 0; the clipped child is item 1.
        let clip = list.items[1].clip.ok_or("child must be clipped")?;
        let node = paint(builder.properties().clips.node(clip))?;
        // A 50% radius on a 20x20 border box reduces to a 10px circle.
        assert_eq!(
            node.shape,
            ClipShape::RoundedRect {
                rect: fragment_rect(&tree.root)?,
                radius: 10.0,
            }
        );
        assert_eq!(builder.property_diagnostics().clip_nodes, 1);
        Ok(())
    }

    #[test]
    fn unsupported_transform_origin_is_counted() -> TestResult {
        let root_style = styles(&[
            ("height", "40px"),
            ("transform", "scale(2)"),
            ("transform-origin", "left top bottom"),
        ]);
        let tree = layout_document(&root_style, Vec::new())?;
        let all = fragments(&tree);
        let map = style_map(&all, |_, _| {
            Some(styles(&[
                ("background-color", "rgb(1, 2, 3)"),
                ("transform", "scale(2)"),
                ("transform-origin", "left top bottom"),
            ]))
        })?;

        let mut builder = DisplayListBuilder::new(&tree, &map);
        let list = builder.build();

        assert_eq!(list.items.len(), 0);
        assert_eq!(
            builder.property_diagnostics().unsupported_transform_origins,
            1
        );
        Ok(())
    }

    #[test]
    fn percentage_opacity_is_grouped_and_clamped_opacity_is_elided() -> TestResult {
        let root_style = styles(&[("padding", "0px"), ("opacity", "25%")]);
        let child_style = styles(&[("display", "block"), ("height", "10px"), ("opacity", "1.5")]);
        let tree = layout_document(
            &root_style,
            vec![Node::Element(element(&child_style, Vec::new()))],
        )?;
        let all = fragments(&tree);
        let map = style_map(&all, |index, _| match index {
            0 => Some(styles(&[
                ("background-color", "rgb(1, 2, 3)"),
                ("opacity", "25%"),
            ])),
            _ => Some(styles(&[
                ("background-color", "rgb(1, 2, 3)"),
                ("opacity", "1.5"),
            ])),
        })?;

        let mut builder = DisplayListBuilder::new(&tree, &map);
        let list = builder.build();

        assert_eq!(list.items.len(), 2);
        let group = list.items[0].effect;
        assert_eq!(
            paint(builder.properties().effects.opacity_to_root(group))?,
            0.25
        );
        assert_eq!(
            list.items[1].effect, group,
            "an opacity above 1 clamps to 1 and adds no group"
        );
        assert_eq!(builder.property_diagnostics().effect_nodes, 1);
        Ok(())
    }

    #[test]
    fn backdrop_filter_renders_and_unsupported_blend_does_not_suppress() -> TestResult {
        let root_style = styles(&[
            ("height", "20px"),
            ("mix-blend-mode", "multiply"),
            ("backdrop-filter", "blur(2px) saturate(1.5)"),
        ]);
        let tree = layout_document(&root_style, Vec::new())?;
        let all = fragments(&tree);
        let map = style_map(&all, |_, _| {
            Some(styles(&[
                ("background-color", "rgba(255, 255, 255, 0.5)"),
                ("mix-blend-mode", "multiply"),
                ("backdrop-filter", "blur(2px) saturate(1.5)"),
            ]))
        })?;

        let mut builder = DisplayListBuilder::new(&tree, &map);
        let list = builder.build();

        assert_eq!(
            list.items.len(),
            2,
            "backdrop-filter + background both emit"
        );
        assert!(matches!(
            list.items[0].kind,
            crate::DisplayItemKind::BackdropFilter { .. }
        ));
        let diagnostics = builder.property_diagnostics();
        assert_eq!(diagnostics.unsupported_blend_modes, 1);
        assert_eq!(diagnostics.unsupported_backdrop_filters, 0);
        assert_eq!(diagnostics.suppressed_backgrounds, 0);
        let scene = paint(lower_display_list(
            20,
            20,
            LinearColor::new(1.0, 0.0, 0.0, 1.0).map_err(|e| e.to_string())?,
            &list,
            builder.properties(),
        ))?;
        let image = ae_raster::CpuRasterizer::new()
            .rasterize(&scene)
            .map_err(|err| err.to_string())?;
        let px = image.pixel(5, 5).ok_or("missing pixel")?;
        assert!(px[0] > 180, "translucent glass over red keeps red glow");
        Ok(())
    }

    #[test]
    fn grayscale_filter_parses_clamps_and_renders() -> TestResult {
        let zero = styles(&[("filter", "grayscale(0%)")]);
        assert_eq!(
            super::filter_value(&zero),
            Some(FilterEffect::Grayscale { amount: 0.0 })
        );
        let bare = styles(&[("filter", "grayscale()")]);
        assert_eq!(
            super::filter_value(&bare),
            Some(FilterEffect::Grayscale { amount: 1.0 })
        );
        let over = styles(&[("filter", "grayscale(250%)")]);
        assert_eq!(
            super::filter_value(&over),
            Some(FilterEffect::Grayscale { amount: 1.0 })
        );
        let neg = styles(&[("filter", "grayscale(-10%)")]);
        assert_eq!(super::filter_value(&neg), None);

        let root_style = styles(&[("height", "20px"), ("filter", "grayscale(100%)")]);
        let tree = layout_document(&root_style, Vec::new())?;
        let all = fragments(&tree);
        let map = style_map(&all, |_, _| {
            Some(styles(&[
                ("background-color", "rgb(255, 0, 0)"),
                ("filter", "grayscale(100%)"),
            ]))
        })?;
        let mut builder = DisplayListBuilder::new(&tree, &map);
        let list = builder.build();
        assert_eq!(list.items.len(), 1);
        assert_eq!(builder.property_diagnostics().unsupported_filters, 0);
        let scene = paint(lower_display_list(
            20,
            20,
            LinearColor::BLACK,
            &list,
            builder.properties(),
        ))?;
        let image = ae_raster::CpuRasterizer::new()
            .rasterize(&scene)
            .map_err(|err| err.to_string())?;
        let px = image.pixel(5, 5).ok_or("missing pixel")?;
        assert_eq!(px[0], px[1]);
        assert_eq!(px[1], px[2]);
        assert!(
            px[0] > 50 && px[0] < 60,
            "Rec.709 red luminance ~54, got {px:?}"
        );
        Ok(())
    }

    #[test]
    fn sepia_and_filter_lists_render() -> TestResult {
        let root_style = styles(&[("height", "20px"), ("filter", "sepia(50%) brightness(1.2)")]);
        let tree = layout_document(&root_style, Vec::new())?;
        let all = fragments(&tree);
        let map = style_map(&all, |_, _| {
            Some(styles(&[
                ("background-color", "rgb(100, 120, 140)"),
                ("filter", "sepia(50%) brightness(1.2)"),
            ]))
        })?;

        let mut builder = DisplayListBuilder::new(&tree, &map);
        let list = builder.build();

        assert_eq!(list.items.len(), 1);
        assert_eq!(builder.property_diagnostics().unsupported_filters, 0);
        assert_eq!(builder.property_diagnostics().effect_nodes, 2);
        let scene = paint(lower_display_list(
            20,
            20,
            LinearColor::BLACK,
            &list,
            builder.properties(),
        ))?;
        let image = ae_raster::CpuRasterizer::new()
            .rasterize(&scene)
            .map_err(|err| err.to_string())?;
        let px = image.pixel(5, 5).ok_or("missing pixel")?;
        assert!(px[0] > px[2], "sepia warms blue-gray toward red/yellow");
        Ok(())
    }

    #[test]
    fn filter_list_executes_left_to_right_for_direct_and_layered_groups() -> TestResult {
        // Spec: CSS Filter Effects 1 §6 — filter functions apply in list order.
        // On black `#000`:
        // - `invert(100%) brightness(50%)` -> white -> 50% gray (~128).
        // - `brightness(50%) invert(100%)` -> black -> white (255).
        let render_single = |filter: &str| -> Result<[u8; 4], String> {
            let root_style = styles(&[("height", "20px"), ("filter", filter)]);
            let tree = layout_document(&root_style, Vec::new())?;
            let all = fragments(&tree);
            let map = style_map(&all, |_, _| {
                Some(styles(&[
                    ("background-color", "rgb(0, 0, 0)"),
                    ("filter", filter),
                ]))
            })?;
            let mut builder = DisplayListBuilder::new(&tree, &map);
            let list = builder.build();
            let scene = paint(lower_display_list(
                20,
                20,
                LinearColor::WHITE,
                &list,
                builder.properties(),
            ))?;
            let image = ae_raster::CpuRasterizer::new()
                .rasterize(&scene)
                .map_err(|err| err.to_string())?;
            image.pixel(5, 5).ok_or_else(|| "missing pixel".to_owned())
        };

        let inv_then_dim = render_single("invert(100%) brightness(50%)")?;
        assert!(
            (115..=140).contains(&inv_then_dim[0]),
            "invert then brightness(50%) on black should yield ~50% gray, got {inv_then_dim:?}"
        );
        let dim_then_inv = render_single("brightness(50%) invert(100%)")?;
        assert_eq!(
            dim_then_inv,
            [255, 255, 255, 255],
            "brightness(50%) then invert on black should yield white"
        );

        // Chained colorization filter on `#000` (invert -> sepia -> saturate -> hue-rotate)
        // must produce a vivid chromatic blue/cyan tint, never greyscale.
        let chain = "invert(53%) sepia(62%) saturate(3361%) hue-rotate(164deg) brightness(100%) contrast(101%)";
        let direct_px = render_single(chain)?;
        let direct_chroma = direct_px[..3].iter().copied().max().unwrap_or(0)
            - direct_px[..3].iter().copied().min().unwrap_or(0);
        assert!(
            direct_chroma > 100 && direct_px[2] > direct_px[0],
            "direct chained colorization must be vivid blue/cyan, got {direct_px:?}"
        );

        // Multi-item isolated layer group must execute in the exact same order.
        let root_style = styles(&[("height", "20px"), ("width", "20px"), ("filter", chain)]);
        let child_style = styles(&[("display", "block"), ("height", "20px"), ("width", "20px")]);
        let tree = layout_document(
            &root_style,
            vec![Node::Element(element(&child_style, Vec::new()))],
        )?;
        let all = fragments(&tree);
        let map = style_map(&all, |idx, _| {
            if idx == 0 {
                Some(styles(&[
                    ("background-color", "rgb(0, 0, 0)"),
                    ("filter", chain),
                ]))
            } else {
                Some(styles(&[("background-color", "rgb(0, 0, 0)")]))
            }
        })?;
        let mut builder = DisplayListBuilder::new(&tree, &map);
        let list = builder.build();
        assert_eq!(list.items.len(), 2);
        let scene = paint(lower_display_list(
            20,
            20,
            LinearColor::WHITE,
            &list,
            builder.properties(),
        ))?;
        let image = ae_raster::CpuRasterizer::new()
            .rasterize(&scene)
            .map_err(|err| err.to_string())?;
        let layer_px = image.pixel(5, 5).ok_or("missing layer pixel")?;
        let layer_chroma = layer_px[..3].iter().copied().max().unwrap_or(0)
            - layer_px[..3].iter().copied().min().unwrap_or(0);
        assert!(
            layer_chroma > 100 && layer_px[2] > layer_px[0],
            "isolated layer chained colorization must be vivid blue/cyan, got {layer_px:?}"
        );
        Ok(())
    }

    #[test]
    fn clip_path_inset_clips_own_background_and_descendants() -> TestResult {
        let root_style = styles(&[("height", "40px"), ("width", "40px")]);
        let child_style = styles(&[("display", "block"), ("height", "40px"), ("width", "40px")]);
        let tree = layout_document(
            &root_style,
            vec![Node::Element(element(&child_style, Vec::new()))],
        )?;
        let all = fragments(&tree);
        let map = style_map(&all, |idx, _| {
            if idx == 0 {
                Some(styles(&[
                    ("background-color", "rgb(255, 0, 0)"),
                    ("clip-path", "inset(20px 0 0 round 6px)"),
                ]))
            } else {
                Some(styles(&[("background-color", "rgb(0, 0, 255)")]))
            }
        })?;

        let mut builder = DisplayListBuilder::new(&tree, &map);
        let list = builder.build();
        let scene = paint(lower_display_list(
            40,
            40,
            LinearColor::WHITE,
            &list,
            builder.properties(),
        ))?;
        let image = ae_raster::CpuRasterizer::new()
            .rasterize(&scene)
            .map_err(|err| err.to_string())?;
        // Top half (y < 20) is clipped away by `inset(20px 0 0 ...)` -> white canvas shows.
        assert_eq!(
            image.pixel(20, 10).ok_or("missing top pixel")?,
            [255, 255, 255, 255]
        );
        // Bottom half (y = 30) paints the child blue inside the clip.
        assert_eq!(
            image.pixel(20, 30).ok_or("missing bottom pixel")?,
            [0, 0, 255, 255]
        );
        Ok(())
    }

    #[test]
    fn webkit_backdrop_filter_and_scale_calc_resolve_cleanly() -> TestResult {
        let root_style = styles(&[("height", "40px"), ("width", "40px")]);
        let child_style = styles(&[("display", "block"), ("height", "20px"), ("width", "20px")]);
        let tree = layout_document(
            &root_style,
            vec![Node::Element(element(&child_style, Vec::new()))],
        )?;
        let all = fragments(&tree);
        let map = style_map(&all, |idx, _| {
            if idx == 1 {
                Some(styles(&[
                    ("background-color", "rgb(0, 255, 0)"),
                    ("-webkit-backdrop-filter", "blur(4px)"),
                    ("transform", "scale(calc(13 / 16))"),
                ]))
            } else {
                None
            }
        })?;
        let mut builder = DisplayListBuilder::new(&tree, &map);
        let list = builder.build();
        assert!(
            list.items
                .iter()
                .any(|item| matches!(item.kind, crate::DisplayItemKind::BackdropFilter { .. }))
        );
        let diag = builder.property_diagnostics();
        assert_eq!(diag.unsupported_transforms, 0);
        assert_eq!(diag.unsupported_backdrop_filters, 0);
        assert_eq!(diag.suppressed_backgrounds, 0);
        Ok(())
    }

    #[test]
    fn unitless_zero_angles_and_individual_transforms_resolve_cleanly() -> TestResult {
        // Spec: CSS Transforms 1 §15 (`<angle> | <zero>` in Tailwind v3 transforms)
        // and CSS Transforms 2 §2.1 (`translate`, `rotate`, `scale` + `transform`).
        let root_style = styles(&[("height", "40px"), ("width", "40px")]);
        let child_style = styles(&[("display", "block"), ("height", "20px"), ("width", "20px")]);
        let tree = layout_document(
            &root_style,
            vec![Node::Element(element(&child_style, Vec::new()))],
        )?;
        let all = fragments(&tree);
        let tw_v3 = "translate(0, 3px) rotate(0) skewX(0) skewY(0) scaleX(1) scaleY(1) rotateX(0) rotateY(0)";
        let map = style_map(&all, |idx, _| {
            if idx == 0 {
                Some(styles(&[
                    ("translate", "10px 4px"),
                    ("rotate", "90deg"),
                    ("scale", "2"),
                    ("transform-origin", "0 0"),
                ]))
            } else {
                Some(styles(&[
                    ("background-color", "rgb(255, 0, 0)"),
                    ("transform", tw_v3),
                ]))
            }
        })?;
        let mut builder = DisplayListBuilder::new(&tree, &map);
        let list = builder.build();
        let diag = builder.property_diagnostics();
        assert_eq!(diag.unsupported_transforms, 0);
        assert_eq!(diag.suppressed_backgrounds, 0);
        assert_eq!(list.items.len(), 1);
        // Verify root individual transform matrix: translate(10, 4) * rotate(90deg) * scale(2)
        // maps (1, 0) -> (10, 6).
        let child_item = list.items.last().ok_or("missing child display item")?;
        let world = paint(
            builder
                .properties()
                .transforms
                .to_root(child_item.transform),
        )?;
        let origin_mapped =
            world.transform_point(Point::new(0.0, 0.0).map_err(|err| err.to_string())?);
        // Root translates (0, 0) -> (10, 4); child translates (0, 3) -> scaled/rotated by root
        // (0, 3) -> scale(2) = (0, 6) -> rotate(90deg) = (-6, 0) -> translate(10, 4) = (4, 4).
        assert!((origin_mapped.x - 4.0).abs() < 1e-3);
        assert!((origin_mapped.y - 4.0).abs() < 1e-3);
        Ok(())
    }

    #[test]
    fn rotated_linear_gradient_rect_lowers_to_fill_gradient() -> TestResult {
        // Spec: CSS Transforms 1 §5 & CSS Images 3 §3.2 — a rotated two-stop
        // linear-gradient rectangle lowers cleanly as a transformed FillGradient
        // quad instead of failing with PaintError::Unsupported.
        let root_style = styles(&[("height", "40px"), ("width", "40px")]);
        let child_style = styles(&[("display", "block"), ("height", "20px"), ("width", "20px")]);
        let tree = layout_document(
            &root_style,
            vec![Node::Element(element(&child_style, Vec::new()))],
        )?;
        let all = fragments(&tree);
        let map = style_map(&all, |idx, _| {
            if idx == 1 {
                Some(styles(&[
                    (
                        "background-image",
                        "linear-gradient(to right, rgb(255, 0, 0), rgb(0, 0, 255))",
                    ),
                    ("transform", "rotate(45deg)"),
                ]))
            } else {
                None
            }
        })?;
        let mut builder = DisplayListBuilder::new(&tree, &map);
        let list = builder.build();
        let scene = paint(lower_display_list(
            40,
            40,
            LinearColor::BLACK,
            &list,
            builder.properties(),
        ))?;
        assert!(
            scene
                .commands
                .iter()
                .any(|cmd| matches!(cmd, ae_raster::DisplayCommand::FillGradient { .. }))
        );
        Ok(())
    }
}
