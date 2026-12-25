#![forbid(unsafe_code)]

//! Tier 0 clean-room CSS engine parser primitives for Aux Engine:
//! CSS Syntax Level 3 tokenization/parsing, CSS Values & Units Level 4,
//! CSS Color Level 4 & 5, and CSS Animations Level 1 & 2.

pub mod anchor;
pub mod animation;
pub mod color;
pub mod color_layers;
pub mod color_mix;
pub mod color_specified;
pub mod conditional;
pub mod contain;
pub mod counter_style;
pub mod display;
pub mod filter;
pub mod font_face;
pub mod font_feature_values;
pub mod media;
pub mod parser;
pub mod property;
pub mod selector;
mod sha256;
pub mod shape;
pub mod starting_style;
pub mod stylesheet;
pub mod timeline;
pub mod tokenizer;
pub mod transition;
pub mod values;
pub mod view_transition;

pub use anchor::{
    AnchorFunction, AnchorName, AnchorNameValue, AnchorParseError, AnchorSide, AnchorSize,
    AnchorSizeFunction, PositionAnchor, PositionArea, PositionAreaAxis, PositionAreaKeyword,
    PositionTry, PositionTryFallback, PositionTryFallbacks, PositionTryOrder, PropertyValue,
    TryTactic, accepts_anchor_function, accepts_anchor_size_function, parse_anchor_function,
    parse_anchor_name_property, parse_anchor_property, parse_anchor_size_function,
    parse_position_anchor, parse_position_area, parse_position_try, parse_position_try_fallbacks,
    parse_position_try_order,
};
pub use animation::{
    AnimationDirection, AnimationFillMode, AnimationName, AnimationParseError, AnimationPlayState,
    AnimationTiming, CubicBezier, EasingFunction, IterationCount, KeyframesName,
    LinearControlPoint, LinearEasing, LinearEasingStop, StepPosition, StepsEasing,
    parse_animation_delay, parse_animation_direction, parse_animation_duration,
    parse_animation_fill_mode, parse_animation_iteration_count, parse_animation_name,
    parse_animation_play_state, parse_animation_shorthand, parse_animation_shorthand_str,
    parse_animation_timing_function, parse_keyframe_offsets, parse_keyframes_name,
};
pub use color::{
    ColorParseError, CssColor, HueInterpolationMethod, InterpolationColorSpace, Oklab, Oklch,
    PredefinedColorSpace, Rgba, parse_color, parse_color_from_values,
};
pub use color_mix::{
    ColorMix, ColorMixError, MixPercentages, MixedColor, parse_color_mix, parse_color_mix_args,
    parse_color_mix_from_values,
};
pub use shape::{
    BasicShape, BorderRadius, FillRule, PathCommand, PositionAxis, RadialExtent, RectEdge,
    ShapeBox, ShapeOutside, ShapePosition, ShapeRadius, parse_shape_margin, parse_shape_outside,
};

pub use selector::{
    AttributeCaseSensitivity, AttributeOperator, AttributeSelector, Combinator, ComplexSelector,
    CompoundSelector, Directionality, NamespaceConstraint, NthSelector, PseudoClass, PseudoElement,
    RelativeSelector, SelectorKey, SelectorList, SelectorParseError, SelectorParseErrorKind,
    SelectorParseOptions, SimpleSelector, Specificity, absolutize_relative_selector,
    nest_selector_implicitly, parse_complex_selector, parse_forgiving_selector_list,
    parse_relative_selector, parse_relative_selector_list, parse_selector_list,
    parse_selector_list_str, pseudo_class_name, substitute_nesting_selector,
};

pub use conditional::{
    ConditionParseError, ContainerCondition, ContainerQuery, StyleQuery, SupportsCondition,
    parse_container_query, parse_style_query, parse_supports_condition,
};

pub use contain::{
    ContainIntrinsicSize, ContainParseError, Containment, ContentVisibility, IntrinsicSize,
    parse_contain, parse_contain_intrinsic_size, parse_content_visibility,
    parse_intrinsic_size_axis,
};

pub use display::{canonical_display_value, interpolate_display, is_valid_display_value};

pub use counter_style::{
    AdditiveTuple, CounterRange, CounterRangeValue, CounterStyleDescriptor,
    CounterStyleDescriptorError, CounterStyleParseError, CounterStyleRule, CounterStyleStatus,
    CounterSymbol, CounterSystem, Negative, NoCounterStyleReason, Pad, RangeBound, SpeakAs,
    SpecifiedDescriptors, parse_additive_symbols, parse_counter_style_name, parse_negative,
    parse_pad, parse_range, parse_speak_as, parse_symbol, parse_symbols, parse_system,
};

pub use font_face::{
    FontAxisRange, FontFaceDescriptors, FontFaceDiagnostic, FontFaceDisplay, FontFaceSource,
    FontFaceStretch, FontFaceStyle, FontFaceWeight, FontObliqueRange, UnicodeRange,
    parse_font_face_descriptors, parse_unicode_range, parse_unicode_range_values,
};
pub use font_feature_values::{FeatureValueBlock, FontFeatureValuesRule};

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
pub use property::{
    PropertyRegistration, PropertyRuleError, PropertySyntax, PropertySyntaxError, SyntaxComponent,
    SyntaxComponentName, SyntaxDataType, SyntaxMultiplier, parse_property_descriptors,
};
pub use stylesheet::{
    CompiledStyleRule, CssRule, FontFaceRule, ImportRule, KeyframeBlock, KeyframesRule, LayerName,
    LayerOrderEntry, LayerPath, LayerSegment, NamespaceRule, PropertyRule, RuleCondition,
    ScopeSpec, StyleRule, StyleRuleContent, Stylesheet, StylesheetCache, StylesheetDiagnostic,
    StylesheetHash, UnknownAtRule,
};

pub use starting_style::{
    StartingStyleContext, StartingStyleParseError, StartingStyleRule, validate_starting_style,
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
pub use view_transition::{
    ViewTransitionClass, ViewTransitionName, ViewTransitionParseError, ViewTransitionPseudoElement,
    ViewTransitionPseudoElementKind, ViewTransitionPseudoName, ViewTransitionPseudoSelector,
    is_view_transition_class_ident, is_view_transition_name_ident, parse_view_transition_class,
    parse_view_transition_name, parse_view_transition_pseudo_element,
};
