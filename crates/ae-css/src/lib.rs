#![forbid(unsafe_code)]

//! Tier 0 clean-room CSS engine parser primitives for Aux Engine:
//! CSS Syntax Level 3 tokenization/parsing, CSS Values & Units Level 4,
//! and CSS Color Level 4 & 5.

pub mod color;
pub mod parser;
pub mod tokenizer;
pub mod values;

pub use color::{
    ColorParseError, CssColor, HueInterpolationMethod, InterpolationColorSpace, Oklab, Oklch,
    PredefinedColorSpace, Rgba, parse_color, parse_color_from_values,
};
pub use parser::{
    AnPlusB, BlockKind, ComponentValue, RawAtRule, RawDeclaration, RawQualifiedRule, RawRule,
    StyleBlockItem, parse_an_plus_b, parse_an_plus_b_str, parse_component_values,
    parse_component_values_str, parse_declaration_list, parse_declaration_list_from_values,
    parse_rules_from_values, parse_style_block_contents, parse_stylesheet_rules,
};
pub use tokenizer::{SpannedToken, Token, Tokenizer, preprocess_input, tokenize, tokenize_spanned};
pub use values::{
    Angle, AngleUnit, CalcExpr, CalcType, LengthPercentage, LengthUnit, Resolution, ResolutionUnit,
    Time, TimeUnit, ValueContext, ValueParseError, parse_angle, parse_length, parse_resolution,
    parse_time,
};
