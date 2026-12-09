#![forbid(unsafe_code)]

//! Tier 0 clean-room CSS engine parser primitives for Aux Engine:
//! CSS Syntax Level 3 tokenization/parsing, CSS Values & Units Level 4,
//! and CSS Color Level 4 & 5.

pub mod color;
pub mod conditional;
pub mod media;
pub mod parser;
pub mod selector;
mod sha256;
pub mod stylesheet;
pub mod timeline;
pub mod tokenizer;
pub mod values;

pub use color::{
    ColorParseError, CssColor, HueInterpolationMethod, InterpolationColorSpace, Oklab, Oklch,
    PredefinedColorSpace, Rgba, parse_color, parse_color_from_values,
};
pub use selector::{
    AttributeCaseSensitivity, AttributeOperator, AttributeSelector, Combinator, ComplexSelector,
    CompoundSelector, Directionality, NamespaceConstraint, NthSelector, PseudoClass, PseudoElement,
    RelativeSelector, SelectorKey, SelectorList, SelectorParseError, SelectorParseErrorKind,
    SelectorParseOptions, SimpleSelector, Specificity, nest_selector_implicitly,
    parse_complex_selector, parse_forgiving_selector_list, parse_relative_selector,
    parse_relative_selector_list, parse_selector_list, parse_selector_list_str, pseudo_class_name,
    substitute_nesting_selector,
};

pub use conditional::{
    ConditionParseError, ContainerCondition, ContainerQuery, StyleQuery, SupportsCondition,
    parse_container_query, parse_style_query, parse_supports_condition,
};

pub use media::{
    Kleene, MediaComparison, MediaCondition, MediaEnvironment, MediaFeature, MediaQuery,
    MediaQueryList, MediaQueryModifier, MediaValue, evaluate_media_feature, parse_media_query_list,
};

pub use parser::{
    AnPlusB, BlockKind, ComponentValue, RawAtRule, RawDeclaration, RawQualifiedRule, RawRule,
    StyleBlockItem, parse_an_plus_b, parse_an_plus_b_str, parse_component_values,
    parse_component_values_str, parse_declaration_list, parse_declaration_list_from_values,
    parse_rules_from_values, parse_style_block_contents, parse_stylesheet_rules,
};
pub use stylesheet::{
    CompiledStyleRule, CssRule, FontFaceRule, ImportRule, KeyframeBlock, KeyframesRule, LayerName,
    LayerOrderEntry, LayerPath, LayerSegment, NamespaceRule, PropertyRule, RuleCondition,
    ScopeSpec, StyleRule, StyleRuleContent, Stylesheet, StylesheetCache, StylesheetDiagnostic,
    StylesheetHash, UnknownAtRule,
};

pub use timeline::{
    AnimationRangePair, AnimationRangeValue, AnimationTimeline, DashedIdent, ScrollAxis,
    ScrollFunction, ScrollTimelineItem, Scroller, TimelineName, TimelineParseError,
    TimelineRangeName, TimelineScope, ViewFunction, ViewTimelineInset, ViewTimelineInsetValue,
    ViewTimelineItem, parse_animation_range, parse_animation_range_end,
    parse_animation_range_end_str, parse_animation_range_start, parse_animation_range_start_str,
    parse_animation_range_str, parse_animation_timeline, parse_animation_timeline_str,
    parse_scroll_timeline, parse_scroll_timeline_axis, parse_scroll_timeline_axis_str,
    parse_scroll_timeline_name, parse_scroll_timeline_name_str, parse_scroll_timeline_str,
    parse_timeline_scope, parse_timeline_scope_str, parse_view_timeline, parse_view_timeline_axis,
    parse_view_timeline_axis_str, parse_view_timeline_inset, parse_view_timeline_inset_str,
    parse_view_timeline_name, parse_view_timeline_name_str, parse_view_timeline_str,
};

pub use tokenizer::{SpannedToken, Token, Tokenizer, preprocess_input, tokenize, tokenize_spanned};
pub use values::{
    Angle, AngleUnit, CalcExpr, CalcType, LengthPercentage, LengthUnit, Resolution, ResolutionUnit,
    Time, TimeUnit, ValueContext, ValueParseError, parse_angle, parse_length, parse_resolution,
    parse_time,
};
