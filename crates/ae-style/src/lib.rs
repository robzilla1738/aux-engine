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
pub mod dark_mode;
pub mod element;
pub mod invalidation;
pub mod matcher;
pub mod properties;
pub mod resolver;
pub mod rule_tree;
pub mod ua;

pub use anchor::{
    AnchorBox, AnchorCandidate, AnchorContext, AnchorFunction, AnchorName, AnchorParseError,
    AnchorQuery, AnchorResolver, AnchorSide, AnchorSize, AnchorSizeFunction, AnchorValue, Axis,
    Direction, InsetProperty, PhysicalSide, PositionAnchor, Unresolvable, WritingMode,
    anchor_names, anchor_size_default, is_absolutely_positioned,
};
pub use bloom::StyleBloom;
pub use cascade::{CascadeOrigin, Importance, cascade_declarations, expand_shorthands};
pub use computed::{ComputedStyle, PropertyValue, is_inherited_property, substitute_var};
pub use container::ContainerBox;
pub use element::{Element, ElementState, TestElement, TestTree};
pub use invalidation::{InvalidationAnalysis, InvalidationKind, analyze_stylesheet};
pub use matcher::{MatchingContext, RuleIndex, matches_complex, matches_selector_list};
pub use resolver::{StyleResolver, SupportsEvaluator};
pub use rule_tree::{RuleNode, RuleTree};
pub use ua::ua_stylesheet;
