#![forbid(unsafe_code)]

//! Selector matching, cascade, computed-style resolution, invalidation, and UA styles.
//!
//! Spec: CSS Cascade Level 5, W3C Selectors Level 4 §18 (evaluating selectors),
//! CSS Scoping Level 1, and CSS Custom Properties Level 1 §3.

pub mod anchor;
pub mod bloom;
pub mod cascade;
pub mod computed;
pub mod container;
pub mod cssom;
pub mod dark_mode;
pub mod element;
mod font_variant;
pub mod generated_properties;
pub mod invalidation;
pub mod logical;
mod marker_animation;
mod marker_counter;
pub mod matcher;
pub mod properties;
pub mod resolver;
pub mod rule_tree;
pub mod scroll_timeline;
mod section48;
pub mod starting;
pub mod ua;
pub mod view_transition;

pub use anchor::{
    AnchorBox, AnchorCandidate, AnchorContext, AnchorFunction, AnchorName, AnchorParseError,
    AnchorQuery, AnchorResolver, AnchorSide, AnchorSize, AnchorSizeFunction, AnchorValue, Axis,
    Direction, InsetProperty, PhysicalSide, PositionAnchor, Unresolvable, WritingMode,
    anchor_names, anchor_size_default, is_absolutely_positioned,
};
pub use bloom::StyleBloom;
pub use cascade::{CascadeOrigin, Importance, cascade_declarations, expand_shorthands};
pub use computed::{
    ComputedStyle, CssomColorTokens, CustomProperties, CustomPropertyLookup, PropertyIdSet,
    PropertyMap, PropertyValue, StyleGroup, StyleGroupKind, is_inherited_id, is_inherited_property,
    property_id, style_query_matches, substitute_var,
};
pub use container::{
    ContainerBox, ContainerCapabilities, ElementQueryContainers, QueryContainerProvider,
    QueryContainerSnapshot, ScrollState, query_matches_with,
};
pub use cssom::CSSOM_COMPUTED_PROPERTIES;
pub use element::{Element, ElementState, TestElement, TestTree};
pub use generated_properties::{
    AnimationKind, GeneratedGrammar, InvalidationClass, PROPERTY_SPECS, PropertyId, PropertySpec,
    lookup_property_by_camel_case, lookup_property_spec, property_spec_by_id,
};
pub use invalidation::{
    DescendantSet, FilterKey, HasInvalidationEdge, InvalidationAnalysis, InvalidationKind,
    InvalidationMap, InvalidationSet, PrevSiblingScope, StateKey, StructuralInvalidation, UpScope,
    analyze_stylesheet, attr_pseudo_states,
};
pub use logical::{
    Flow, LogicalAxis, LogicalBoxStyle, LogicalEdge, LogicalLonghand, PhysicalLonghand, SizeBound,
    physical_longhands,
};
pub use marker_animation::{
    AnimationFastKind, PaintOnlyAnimationState, is_compositor_animation_property,
    is_paint_only_animation_property, resolved_animation_timings,
};
pub use matcher::{MatchingContext, RuleIndex, matches_complex, matches_selector_list};
pub use resolver::{
    FontMetricsProvider, StyleResolver, SupportsEvaluator, supports_condition_text,
    supports_declaration_text,
};
pub use rule_tree::{RuleNode, RuleTree};
pub use scroll_timeline::{
    AnimationRange, AnimationTimeline, AttachmentRange, RangeBound, ScrollAxis, ScrollTimeline,
    Scroller, TimelineName, TimelineParseError, TimelineRange, TimelineRangeMap, ViewTimeline,
};
pub use starting::{
    StartingStyle, compute_starting_style, rule_is_starting_style, starting_style_rules,
};
pub use ua::ua_stylesheet;
pub use view_transition::{
    CaptureError, CapturedElement, CapturedStyle, InvalidViewTransitionName,
    ROOT_VIEW_TRANSITION_NAME, ViewTransitionCapture, ViewTransitionGroup, ViewTransitionName,
    ViewTransitionPseudoTree, ViewTransitionStyle,
};
