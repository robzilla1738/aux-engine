#![forbid(unsafe_code)]

//! `LayoutNG` fragment tree for block, inline, float, flex, grid, table, multicol,
//! ruby, basic `MathML` Core, and inline SVG formatting.
//!
//! Spec: CSS 2.2 §8.3.1, §9.2.1.1, §9.3.1, §9.4.1, §9.4.2, §9.5, §9.6, §9.7, §10.1.4,
//! §10.3.3, §10.3.5, §10.3.7, §10.6.3, §10.6.4, §10.6.7,
//! §17.5.2, §17.6.1; CSS Display 3 §2.7; CSS Flexbox 1 §4 and §9; CSS Grid 1 §6
//! and §8–§9;
//! CSS Multicol 1 §2–§4; CSS Containment 3 §2 and §4; CSS Text 3 §4–§5;
//! CSS Text 4 `white-space` and `text-wrap`; CSS Ruby 1 §3.1–§3.2, §4.1, and §4.3;
//! `MathML` Core §2.2 and §3;
//! CSS Anchor Positioning 1 §2.1–§2.4, §3.1, §3.2, and §5.1;
//! SVG 2 §5.1, §8.2, §8.6–§8.9, §8.12, and §10.2; CSS Images 3 §4.3.1.

mod anchor;
mod anonymous;
mod block;
pub use block::forms_fixed_containing_block;
mod cache;
mod constraint;
mod error;
mod exclusion;
mod flex;
mod flow;
mod font_tuning;
mod fragment;
mod grid;
mod inline;
mod marker;
mod math;
mod multicol;
mod reuse;
pub mod ruby;
mod shape;
mod shape_image;
mod stack;
mod svg;
mod svg_filter;
mod svg_path;
mod table;
mod token;
mod transform;
mod tree;
mod used;

pub use anchor::{
    AnchorBox, AnchorInsets, AnchorSet, AnchorSide, AnchorSize, BoxSize, Directions, InsetProperty,
    PhysicalAxis, PositionArea, anchor_inset, anchor_size, place_against_named_anchor,
    place_in_position_area, place_with_insets,
};
pub use anonymous::is_document_white_space;
pub use constraint::ConstraintSpace;
pub use error::LayoutError;
pub use exclusion::{Clear, ExclusionSpace, FloatSide};
pub use fragment::{
    FaceIndex, Fragment, FragmentKind, FragmentTree, PhysicalRect, PositionedGlyph,
};
pub use reuse::LayoutReuse;
pub use shape_image::{ShapeImage, ShapeImageMap};
pub use stack::{run_nested, run_nested_result};
pub use svg::{
    SvgAlign, SvgAlignX, SvgAlignY, SvgDraw, SvgLength, SvgLinearGradient, SvgMeetOrSlice, SvgNode,
    SvgPaint, SvgPreserveAspectRatio, SvgSizing, SvgSpread, SvgTextRun, SvgUsedSize, ViewBox,
    ViewportTransform,
};
pub use svg_filter::{
    SvgBlendMode, SvgCompositeOp, SvgFilterContent, SvgFilterGraph, SvgFilterInput, SvgFilterKind,
    SvgFilterPrimitive, SvgLightSource, SvgTransferFn,
};
pub use svg_path::{
    SVG_CSS_PREFIX, SVG_NATURAL_SIZE, SVG_TRANSFORM_PROPERTIES, SVG_UNREPRODUCIBLE, SampledSvgPath,
    SvgDrawStats, SvgFillRule, SvgGroupDraw, SvgImageDraw, SvgLineCap, SvgLineJoin, SvgPathDraw,
    SvgPathOp, SvgRadialGradient, SvgStops, SvgStroke, circle_to_svg_ops, collect_svg_node_draws,
    collect_svg_node_draws_with_stats, ellipse_to_svg_ops, line_to_svg_ops, mul_svg_affine,
    parse_svg_path_data, parse_svg_transform, poly_to_svg_ops, rect_to_svg_ops,
    svg_viewport_affine,
};
pub use token::BreakToken;
pub use transform::{
    IDENTITY_TRANSFORM, TransformMatrix, TransformProperties, compose_transform, finite, length,
    length_percentage_px, multiply, transform_origin_offset,
};
pub use tree::{
    ElementNode, LaidQueryContainer, LayoutResult, Node, layout, layout_reusing,
    layout_tolerant_reusing, layout_with_break, layout_with_shape_images,
};
pub use used::{
    font_families, font_metrics, font_style_slant, font_variations, optical_sizing,
    root_font_metrics, synthesis_style_oblique_only,
};
