//! Property registry and declaration-value grammar validation.
//!
//! Spec: CSS Cascading and Inheritance Level 4 §4.1 — a declaration whose property name is
//! not a supported property is invalid and dropped at parse time; CSS Values Level 4 §1.4 —
//! a value outside the property's definition grammar makes the declaration invalid. Because
//! the Syntax-level parser is grammarless by design (CSS Syntax 3 §5.4.6), validation happens
//! here at the cascade boundary, which is exactly where browser engines drop invalid
//! declarations before they can influence the cascade.
//!
//! Coverage: every property listed below has a real grammar check. Complex multi-type
//! grammars use a combination of the typed parsers from `ae-css-values`/`ae-css-color` and
//! keyword tables. Shorthands whose expansion is deferred to the layout milestone validate
//! only non-emptiness and cascade-wide keywords; they are never misreported as fully
//! validated — see [`GrammarCoverage`].

use std::sync::OnceLock;

use ae_css::color::parse_color_from_values;
use ae_css::parser::{ComponentValue, trim_whitespace_slice};
use ae_css::tokenizer::Token;
use ae_css::values::{CalcExpr, LengthPercentage, resolve_math_number_or_percentage};

/// How complete the grammar implementation for one property is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrammarCoverage {
    /// Full grammar validation for the property's value space.
    Full,
    /// Validates non-emptiness and cascade-wide keywords only (complex grammar deferred).
    Structural,
}

/// Whether a cascade-wide keyword occupies the entire value.
///
/// Spec: CSS Cascade Level 4 §7.3 — `initial`, `inherit`, `unset`, `revert`, `revert-layer`
/// are valid for every property.
#[must_use]
pub fn is_cascade_wide_keyword(values: &[ComponentValue]) -> bool {
    let trimmed = trim_whitespace_slice(values);
    matches!(
        trimmed,
        [ComponentValue::PreservedToken(Token::Ident(ident))] if matches!(
            ident.to_ascii_lowercase().as_str(),
            "initial" | "inherit" | "unset" | "revert" | "revert-layer" | "revert-rule"
        )
    )
}

/// Whether the token stream contains a `var()` reference, which defers validation to
/// computed-value time (invalid at computed-value time handling lives in the resolver).
#[must_use]
pub fn contains_var_reference_pub(values: &[ComponentValue]) -> bool {
    contains_var_reference(values)
}

fn contains_var_reference(values: &[ComponentValue]) -> bool {
    values.iter().any(|value| match value {
        ComponentValue::Function { name, value } => {
            name.eq_ignore_ascii_case("var")
                || name.eq_ignore_ascii_case("env")
                || contains_var_reference(value)
        }
        ComponentValue::SimpleBlock { value, .. } => contains_var_reference(value),
        ComponentValue::PreservedToken(_) => false,
    })
}

fn is_single_ident_in(values: &[ComponentValue], keywords: &[&str]) -> bool {
    let trimmed = trim_whitespace_slice(values);
    matches!(
        trimmed,
        [ComponentValue::PreservedToken(Token::Ident(ident))]
            if keywords.iter().any(|kw| ident.eq_ignore_ascii_case(kw))
    )
}

/// The identifiers of a value made only of identifiers, in lower case.
pub(crate) fn ident_words(values: &[ComponentValue]) -> Option<Vec<String>> {
    values
        .iter()
        .filter(|value| !matches!(value, ComponentValue::PreservedToken(Token::Whitespace)))
        .map(|value| match value {
            ComponentValue::PreservedToken(Token::Ident(ident)) => Some(ident.to_ascii_lowercase()),
            _ => None,
        })
        .collect()
}

/// Whether `words` is one of `alone`, or takes each word from a group of its
/// own (CSS Values 4 §2.1, the `||` combinator).
fn is_combination(words: &[String], alone: &[&str], groups: &[&[&str]]) -> bool {
    if let [word] = words
        && alone.contains(&word.as_str())
    {
        return true;
    }
    let mut taken = vec![false; groups.len()];
    !words.is_empty()
        && words.iter().all(|word| {
            let free = (0..groups.len())
                .find(|&index| !taken[index] && groups[index].contains(&word.as_str()));
            free.map(|index| taken[index] = true).is_some()
        })
}

/// The one keyword that a `display` value computes to, or `None` when the
/// value is not one this engine lays out.
///
/// Spec: CSS Display 3 §2 — the two-value `<display-outside> ||
/// <display-inside>` syntax and `list-item` compute to the short forms where
/// one exists (§2.8, "legacy precomposed" and canonical short forms).
pub(crate) fn canonical_display(words: &[String]) -> Option<&'static str> {
    if let [word] = words {
        if word == "flow" {
            return Some("block");
        }
        return DISPLAY_KEYWORDS
            .iter()
            .find(|keyword| *keyword == word)
            .copied();
    }
    let (mut inline, mut inside, mut list_item) = (None, None, false);
    for word in words {
        let fresh = match word.as_str() {
            "block" | "inline" => inline.replace(word == "inline").is_none(),
            "flow" | "flow-root" | "table" | "flex" | "grid" | "ruby" | "math" => {
                inside.replace(word.as_str()).is_none()
            }
            "list-item" => !std::mem::replace(&mut list_item, true),
            _ => false,
        };
        if !fresh {
            return None;
        }
    }
    let inline = inline.unwrap_or(inside == Some("ruby"));
    if list_item {
        return match (inline, inside.unwrap_or("flow")) {
            (false, "flow") => Some("list-item"),
            (false, "flow-root") => Some("flow-root list-item"),
            _ => None,
        };
    }
    Some(match (inline, inside.unwrap_or("flow")) {
        (false, "flow") => "block",
        (true, "flow") => "inline",
        (false, "flow-root") => "flow-root",
        (true, "flow-root") => "inline-block",
        (false, "table") => "table",
        (true, "table") => "inline-table",
        (false, "flex") => "flex",
        (true, "flex") => "inline-flex",
        (false, "grid") => "grid",
        (true, "grid") => "inline-grid",
        (true, "ruby") => "ruby",
        (false, "math") => "block math",
        (true, "math") => "inline math",
        _ => return None,
    })
}

fn is_length_percentage(values: &[ComponentValue]) -> bool {
    LengthPercentage::parse(trim_whitespace_slice(values)).is_ok()
}

fn is_non_negative_length_percentage(values: &[ComponentValue]) -> bool {
    let Ok(lp) = LengthPercentage::parse(trim_whitespace_slice(values)) else {
        return false;
    };
    match lp {
        LengthPercentage::Length(v, _) | LengthPercentage::Percentage(v) => v >= 0.0,
        // CSS Values 4 §10.9: math expressions are range-clamped at used-value time.
        LengthPercentage::Calc(_) => true,
    }
}

pub use ae_css::font_face::font_feature_settings;

fn is_resolvable_number_calc(values: &[ComponentValue]) -> bool {
    resolve_math_number_or_percentage(trim_whitespace_slice(values))
        .is_some_and(|(_, is_percentage)| !is_percentage)
}

fn is_non_negative_number(values: &[ComponentValue]) -> bool {
    matches!(
        trim_whitespace_slice(values),
        [ComponentValue::PreservedToken(Token::Number { value, .. })] if *value >= 0.0
    ) || is_resolvable_number_calc(values)
}

/// Whether the value is a valid specified `<number> | <percentage>` for `opacity`.
///
/// Spec: CSS Color Level 3 §3.2 — the specified value is any
/// `<number> | <percentage>`; values outside `[0, 1]` are *not* clamped at
/// specified-value time (clamping happens at computed-value time, see
/// `compute_value` in `computed.rs`). Math functions are valid when they
/// evaluate to a pure `<number>` or `<percentage>` (CSS Values Level 4 §10).
fn is_opacity_value(values: &[ComponentValue]) -> bool {
    let trimmed = trim_whitespace_slice(values);
    matches!(
        trimmed,
        [ComponentValue::PreservedToken(
            Token::Number { .. } | Token::Percentage { .. }
        )]
    ) || resolve_math_number_or_percentage(trimmed).is_some()
}

fn is_length(values: &[ComponentValue]) -> bool {
    ae_css::values::parse_length(trim_whitespace_slice(values)).is_ok()
}

fn is_number(values: &[ComponentValue]) -> bool {
    matches!(
        trim_whitespace_slice(values),
        [ComponentValue::PreservedToken(Token::Number { .. })]
    ) || is_resolvable_number_calc(values)
}

fn is_integer(values: &[ComponentValue]) -> bool {
    matches!(
        trim_whitespace_slice(values),
        [ComponentValue::PreservedToken(Token::Number {
            int_value: Some(_),
            ..
        })]
    )
}

fn is_resolvable_integer_calc(values: &[ComponentValue]) -> bool {
    matches!(
        trim_whitespace_slice(values),
        [ComponentValue::Function { name, value }]
            if matches!(
                name.to_ascii_lowercase().as_str(),
                "calc" | "min" | "max" | "clamp" | "abs" | "sign" | "round"
            ) && CalcExpr::parse_function(name, value)
                .is_ok_and(|expr| expr.resolve_number().is_some())
    )
}
/// Validates `math-depth: auto-add | add(<integer>) | <integer>`.
///
/// Spec: `MathML` Core §2.1.1 (`math-depth`). `calc()` and other numeric math
/// functions are valid when they resolve to a number without a percentage.
fn validate_math_depth(values: &[ComponentValue]) -> bool {
    let trimmed = trim_whitespace_slice(values);
    match trimmed {
        [ComponentValue::PreservedToken(Token::Ident(ident))] => {
            ident.eq_ignore_ascii_case("auto-add")
        }
        [
            ComponentValue::PreservedToken(Token::Number {
                int_value: Some(_), ..
            }),
        ] => true,
        [ComponentValue::Function { name, value }] if name.eq_ignore_ascii_case("add") => {
            crate::computed::math_depth_integer_argument(value).is_some()
        }
        [ComponentValue::Function { .. }] => {
            crate::computed::math_depth_integer_argument(trimmed).is_some()
        }
        _ => false,
    }
}

/// Spec: SVG 2 §§13.2, 14.2. Keep resource URLs for tree-scoped resolution.
fn is_svg_fill(values: &[ComponentValue]) -> bool {
    is_color(values)
        || is_single_ident_in(values, &["none"])
        || matches!(values, [ComponentValue::PreservedToken(Token::Url(_))])
        || matches!(values, [ComponentValue::Function {name,value}]
              if name.eq_ignore_ascii_case("url") && matches!(trim_whitespace_slice(value),
                    [ComponentValue::PreservedToken(Token::String(_))]))
}

fn is_color(values: &[ComponentValue]) -> bool {
    parse_color_from_values(trim_whitespace_slice(values)).is_ok()
}

/// Whether the value is one or two lengths (`border-spacing`).
///
/// Spec: CSS Tables 3 §2.4. Unitless zero counts as a length; anything else
/// (percentages, keywords, functions that are not `calc()`) is rejected so
/// the declaration drops out of the cascade.
fn is_border_spacing(values: &[ComponentValue]) -> bool {
    let items: Vec<&ComponentValue> = values
        .iter()
        .filter(|item| !matches!(item, ComponentValue::PreservedToken(Token::Whitespace)))
        .collect();
    if !matches!(items.len(), 1 | 2) {
        return false;
    }
    items
        .iter()
        .all(|item| ae_css::values::parse_length(std::slice::from_ref(item)).is_ok())
}

fn is_angle(values: &[ComponentValue]) -> bool {
    ae_css::values::parse_angle(trim_whitespace_slice(values)).is_ok()
}

fn is_time(values: &[ComponentValue]) -> bool {
    ae_css::values::parse_time(trim_whitespace_slice(values)).is_ok()
}

/// The grammar class used to validate one property.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Grammar {
    CssWideOnly,
    Color,
    Length,
    LengthPercentage,
    LengthPercentageOrAuto,
    /// `<length-percentage> | auto | <intrinsic-size-keyword>` (`width`, etc.).
    Size,
    /// [`Grammar::Size`] plus `content` (`flex-basis`).
    FlexBasis,
    /// [`Grammar::Size`] plus `none` (`max-width`, etc.).
    MaxSize,
    /// `<length-percentage> | auto | from-font`.
    TextDecorationThickness,
    LengthOrAuto,
    Gap,
    FontSize,
    LineHeight,
    FontWeight,
    Number,
    NonNegativeNumber,
    /// `<number> | <percentage>` with no range restriction at specified-value
    /// time (`opacity` only; clamping is a computed-value step).
    Opacity,
    Integer,
    IntegerOrAuto,
    Angle,
    Time,
    BorderWidth,
    /// `<length>{1,2}` (`border-spacing`: one axis or horizontal + vertical).
    BorderSpacing,
    Keywords(&'static [&'static str]),
    /// Keywords joined by `||`: one or more, at most one from each group, in
    /// any order; or one of `alone` by itself.
    Combination {
        alone: &'static [&'static str],
        groups: &'static [&'static [&'static str]],
    },
    /// The `display` grammar (CSS Display 3 §2).
    Display,
    /// One of the keywords, or a `<length-percentage>`.
    KeywordOrLengthPercentage(&'static [&'static str]),
    /// `normal | italic | oblique <angle [-90deg,90deg]>?` (CSS Fonts 4 §2.4).
    FontStyle,
    /// `<font-stretch-keyword> | <percentage [0,inf]>` (CSS Fonts 4 §2.3).
    FontStretch,
    /// Complex grammar deferred: validate structural sanity only.
    Structural,
}

const DISPLAY_KEYWORDS: &[&str] = &[
    "none",
    "block",
    "inline",
    "inline-block",
    "flex",
    "inline-flex",
    "grid",
    "inline-grid",
    "table",
    "inline-table",
    "table-row",
    "table-cell",
    "table-column",
    "table-column-group",
    "table-header-group",
    "table-footer-group",
    "table-row-group",
    "table-caption",
    "list-item",
    "flow-root",
    "contents",
    "ruby",
    "ruby-base",
    "ruby-text",
    "ruby-base-container",
    "ruby-text-container",
    // Spec: MathML Core §2.2 — the internal `math` display type. `block math`
    // and `inline math` are accepted as two-keyword combinations.
    "math",
];

const BORDER_STYLE_KEYWORDS: &[&str] = &[
    "none", "hidden", "dotted", "dashed", "solid", "double", "groove", "ridge", "inset", "outset",
];

const OVERFLOW_KEYWORDS: &[&str] = &["visible", "hidden", "clip", "scroll", "auto"];

const OVERSCROLL_BEHAVIOR_KEYWORDS: &[&str] = &["auto", "contain", "none"];

const FONT_SIZE_KEYWORDS: &[&str] = &[
    "xx-small",
    "x-small",
    "small",
    "medium",
    "large",
    "x-large",
    "xx-large",
    "xxx-large",
    "smaller",
    "larger",
    "math",
];

/// Looks up the grammar for a standard property. `None` means the property is unknown to
/// this engine and declarations using it are invalid (dropped), matching the web platform's
/// treatment of unsupported properties.
///
/// The table covers the properties consumed by the UA stylesheet, the layout-critical box
/// and text properties, and the broadly interoperable set of CSS2.1 + level-3/4 longhands.
// The property grammar table is inherently one large declarative dispatch. Splitting it
// would scatter the registry across functions and obscure coverage auditing, and merging
// same-grammar arms further would force unrelated properties onto shared lines, harming
// grep-ability of the registry.
#[allow(clippy::too_many_lines, clippy::match_same_arms)]
fn property_grammar(name: &str) -> Option<(Grammar, GrammarCoverage)> {
    use Grammar::{
        Angle, BorderWidth, Color, CssWideOnly, FontSize, FontStretch, FontStyle, FontWeight, Gap,
        Integer, IntegerOrAuto, Keywords, Length, LengthOrAuto, LengthPercentage,
        LengthPercentageOrAuto, LineHeight, NonNegativeNumber, Number, Structural, Time,
    };
    let full = GrammarCoverage::Full;
    let structural = GrammarCoverage::Structural;
    let (grammar, coverage) = match name {
        // Spec: CSS Cascade Level 5 §3.3 — `all` accepts only CSS-wide keywords.
        "all" => (CssWideOnly, full),
        // Colors
        "color"
        | "background-color"
        | "border-top-color"
        | "border-right-color"
        | "border-bottom-color"
        | "border-left-color"
        | "outline-color"
        | "text-decoration-color"
        | "text-emphasis-color"
        | "-webkit-text-fill-color"
        | "caret-color"
        | "fill"
        | "stroke"
        | "column-rule-color"
        | "flood-color"
        | "lighting-color"
        | "stop-color"
        | "accent-color" => (Color, full),
        // Lengths / length-percentages
        // Spec: CSS Sizing 3 §4.1 — the sizing keywords (`min-content`,
        // `max-content`, `fit-content`) apply to sizes, not to margins.
        "width" | "height" | "min-width" | "min-height" | "inline-size" | "block-size"
        | "min-inline-size" | "min-block-size" => (Grammar::Size, full),
        // Spec: CSS Sizing 3 §4.1 — `none` is a max-size-only keyword.
        "max-width" | "max-height" | "max-inline-size" | "max-block-size" => {
            (Grammar::MaxSize, full)
        }
        "top"
        | "right"
        | "bottom"
        | "left"
        | "inset-inline-start"
        | "inset-inline-end"
        | "inset-block-start"
        | "inset-block-end"
        | "margin-top"
        | "margin-right"
        | "margin-bottom"
        | "margin-left"
        | "margin-inline-start"
        | "margin-inline-end"
        | "margin-block-start"
        | "margin-block-end" => (LengthPercentageOrAuto, full),
        "flex-basis" => (Grammar::FlexBasis, full),
        "padding-top"
        | "padding-right"
        | "padding-bottom"
        | "padding-left"
        | "padding-inline-start"
        | "padding-inline-end"
        | "padding-block-start"
        | "padding-block-end"
        | "text-indent"
        | "stroke-width"
        | "stroke-miterlimit"
        | "stroke-dashoffset" => (LengthPercentage, full),
        // Spec: CSS Box Alignment Level 3 §8.1 (`normal | <length-percentage [0,∞]>`).
        "row-gap" | "column-gap" => (Gap, full),
        // Spec: CSS Fonts Level 4 §2.5 (`<absolute-size> | <relative-size> | <length-percentage [0,∞]>`).
        "font-size" => (FontSize, full),
        // Spec: CSS Inline Layout Level 3 §2.2 (`normal | <number [0,∞]> | <length [0,∞]> | <percentage [0,∞]>`).
        "line-height" => (LineHeight, full),
        // Spec: CSS Fonts Level 4 §2.2 (`normal | bold | bolder | lighter | <number [1,1000]>`).
        "font-weight" => (FontWeight, full),
        "letter-spacing" | "word-spacing" => (LengthOrAuto, full),
        // Spec: CSS Tables 3 §2.4 (`<length>{1,2}`: one axis or horizontal +
        // vertical). Two lengths must both validate so the layout's
        // `border-spacing` split never sees a partial value.
        "border-spacing" => (Grammar::BorderSpacing, full),
        "perspective" | "tab-size" | "border-spacing-x" | "border-spacing-y" => (Length, full),
        "outline-width"
        | "border-top-width"
        | "border-right-width"
        | "border-bottom-width"
        | "border-left-width"
        | "column-rule-width" => (BorderWidth, full),
        // Numbers / integers. `opacity` is split out: its specified grammar is
        // `<number> | <percentage>` with no range restriction (CSS Color 3 §3.2 —
        // out-of-range values clamp only at computed-value time).
        // Spec: CSS Shapes 1 §6.2 (`<opacity-value>`, clamped at computed-value time).
        "opacity" | "shape-image-threshold" => (Grammar::Opacity, full),
        "flex-grow" | "flex-shrink" | "fill-opacity" | "stroke-opacity" => {
            (NonNegativeNumber, full)
        }
        "stop-opacity" | "flood-opacity" => (Number, full),
        "color-interpolation" | "color-interpolation-filters" => {
            (Keywords(&["auto", "srgb", "linearrgb"]), full)
        }
        "z-index" => (IntegerOrAuto, full),
        "orphans" | "widows" | "order" | "reading-order" => (Integer, full),
        "zoom" => (Number, full),
        // Angles / times
        "hue-rotate" => (Angle, full),
        "transition-duration" | "animation-duration" | "transition-delay" | "animation-delay" => {
            (Time, full)
        }
        // Keywords
        "display" => (Grammar::Display, full),
        "position" => (
            Keywords(&["static", "relative", "absolute", "fixed", "sticky"]),
            full,
        ),
        "float" => (
            Keywords(&["left", "right", "none", "inline-start", "inline-end"]),
            full,
        ),
        "clear" => (
            Keywords(&[
                "left",
                "right",
                "both",
                "none",
                "inline-start",
                "inline-end",
            ]),
            full,
        ),
        "overflow-x" | "overflow-y" => (Keywords(OVERFLOW_KEYWORDS), full),
        // Spec: CSS Overscroll Behavior Level 1 §2 (`auto | contain | none`).
        "overscroll-behavior-x" | "overscroll-behavior-y" => {
            (Keywords(OVERSCROLL_BEHAVIOR_KEYWORDS), full)
        }
        // Spec: CSS Transitions 2 §3.2 (`normal | allow-discrete`).
        "transition-behavior" => (Keywords(&["normal", "allow-discrete"]), full),
        "visibility" => (Keywords(&["visible", "hidden", "collapse"]), full),
        "display-visibility" => (Keywords(&["normal", "none"]), full),
        "reading-flow" => (
            Keywords(&[
                "normal",
                "flex-visual",
                "flex-flow",
                "grid-rows",
                "grid-columns",
                "grid-order",
                "source-order",
                // CSS Grid Level 3 (tentative) reading-flow values.
                "grid-lanes-flow",
                "grid-lanes-track",
                "grid-lanes-order",
            ]),
            full,
        ),
        "font-style" => (FontStyle, full),
        // Spec: CSS Fonts 4 §2.3 — keywords or `<percentage [0,inf]>`.
        "font-stretch" | "font-width" => (FontStretch, full),
        "font-variant-caps" => (
            Keywords(&[
                "normal",
                "small-caps",
                "all-small-caps",
                "petite-caps",
                "all-petite-caps",
                "unicase",
                "titling-caps",
            ]),
            full,
        ),
        "font-kerning" => (Keywords(&["auto", "normal", "none"]), full),
        "font-synthesis" => (
            Grammar::Combination {
                alone: &["none"],
                groups: &[&["weight"], &["style"], &["small-caps"], &["position"]],
            },
            full,
        ),
        "text-align" => (
            Keywords(&["left", "right", "center", "justify", "start", "end"]),
            full,
        ),
        "text-align-last" => (
            Keywords(&["left", "right", "center", "justify", "start", "end", "auto"]),
            full,
        ),
        // Spec: CSS Text 3 §2.1 — `none | [capitalize | uppercase | lowercase ] ||
        // full-width || full-size-kana | math-auto`.
        "text-transform" => (
            Grammar::Combination {
                alone: &["none", "math-auto"],
                groups: &[
                    &["capitalize", "uppercase", "lowercase"],
                    &["full-width"],
                    &["full-size-kana"],
                ],
            },
            full,
        ),
        "text-decoration-line" => (
            Grammar::Combination {
                alone: &["none"],
                groups: &[&["underline"], &["overline"], &["line-through"], &["blink"]],
            },
            full,
        ),
        "text-decoration-style" => (
            Keywords(&["solid", "double", "dotted", "dashed", "wavy"]),
            full,
        ),
        "text-decoration-thickness" => (Grammar::TextDecorationThickness, full),
        "text-underline-offset" => (LengthPercentageOrAuto, full),
        "text-justify" => (
            Keywords(&["auto", "none", "inter-word", "inter-character"]),
            full,
        ),
        "text-overflow" => (
            Grammar::Combination {
                alone: &[],
                groups: &[&["clip", "ellipsis"], &["clip", "ellipsis"]],
            },
            full,
        ),
        "text-rendering" => (
            Keywords(&[
                "auto",
                "optimizeSpeed",
                "optimizeLegibility",
                "geometricPrecision",
            ]),
            full,
        ),
        "white-space" => (
            Keywords(&[
                "normal",
                "pre",
                "nowrap",
                "pre-wrap",
                "pre-line",
                "break-spaces",
            ]),
            full,
        ),
        "word-break" => (
            Keywords(&["normal", "break-all", "keep-all", "break-word"]),
            full,
        ),
        "overflow-wrap" | "word-wrap" => (Keywords(&["normal", "break-word", "anywhere"]), full),
        "hyphens" => (Keywords(&["none", "manual", "auto"]), full),
        "line-break" => (
            Keywords(&["auto", "loose", "normal", "strict", "anywhere"]),
            full,
        ),
        "writing-mode" => (
            Keywords(&[
                "horizontal-tb",
                "vertical-rl",
                "vertical-lr",
                "sideways-rl",
                "sideways-lr",
            ]),
            full,
        ),
        "direction" => (Keywords(&["ltr", "rtl"]), full),
        "unicode-bidi" => (
            Keywords(&[
                "normal",
                "embed",
                "isolate",
                "bidi-override",
                "isolate-override",
                "plaintext",
            ]),
            full,
        ),
        "text-orientation" => (Keywords(&["mixed", "upright", "sideways"]), full),
        "text-wrap" => (
            Grammar::Combination {
                alone: &[],
                groups: &[
                    &["wrap", "nowrap"],
                    &["auto", "balance", "pretty", "stable"],
                ],
            },
            full,
        ),
        "text-wrap-mode" => (Keywords(&["wrap", "nowrap"]), full),
        "text-wrap-style" => (Keywords(&["auto", "balance", "stable", "pretty"]), full),
        "list-style-position" => (Keywords(&["inside", "outside"]), full),
        "list-style-type" | "list-style-image" => (Structural, structural),
        "border-collapse" => (Keywords(&["separate", "collapse"]), full),
        "empty-cells" => (Keywords(&["show", "hide"]), full),
        "caption-side" => (
            Keywords(&["top", "bottom", "block-start", "block-end"]),
            full,
        ),
        "table-layout" => (Keywords(&["auto", "fixed"]), full),
        "vertical-align" => (
            Grammar::KeywordOrLengthPercentage(&[
                "baseline",
                "sub",
                "super",
                "top",
                "text-top",
                "middle",
                "bottom",
                "text-bottom",
            ]),
            full,
        ),
        "border-top-style"
        | "border-right-style"
        | "border-bottom-style"
        | "border-left-style"
        | "column-rule-style"
        | "outline-style" => (Keywords(BORDER_STYLE_KEYWORDS), full),
        "box-sizing" => (Keywords(&["content-box", "border-box"]), full),
        "flex-direction" => (
            Keywords(&["row", "row-reverse", "column", "column-reverse"]),
            full,
        ),
        "flex-wrap" => (Keywords(&["nowrap", "wrap", "wrap-reverse"]), full),
        "justify-content" | "align-content" => (
            Keywords(&[
                "normal",
                "flex-start",
                "flex-end",
                "center",
                "space-between",
                "space-around",
                "space-evenly",
                "stretch",
                "start",
                "end",
                "left",
                "right",
            ]),
            full,
        ),
        "align-items" | "align-self" | "justify-items" | "justify-self" => (
            Keywords(&[
                "normal",
                "flex-start",
                "flex-end",
                "center",
                "stretch",
                "start",
                "end",
                "self-start",
                "self-end",
                "baseline",
                "auto",
            ]),
            full,
        ),
        "cursor" => (Structural, structural),
        "pointer-events" => (
            Keywords(&[
                "auto",
                "none",
                "visiblePainted",
                "visibleFill",
                "visibleStroke",
                "visible",
                "painted",
                "fill",
                "stroke",
                "all",
            ]),
            full,
        ),
        "user-select" => (Keywords(&["auto", "none", "text", "all", "contain"]), full),
        "resize" => (
            Keywords(&["none", "both", "horizontal", "vertical", "block", "inline"]),
            full,
        ),
        "appearance" => (
            Keywords(&["none", "auto", "menulist-button", "textfield"]),
            full,
        ),
        "content" => (Structural, structural),
        "quotes" => (Structural, structural),
        "transform" => (Structural, structural),
        "transform-origin" => (Structural, structural),
        // Spec: CSS Transforms 2 §2 — individual transform properties.
        "translate" => (Structural, structural),
        "rotate" => (Structural, structural),
        "scale" => (Structural, structural),
        "object-fit" => (
            Keywords(&["fill", "contain", "cover", "none", "scale-down"]),
            full,
        ),
        "object-position" => (Structural, structural),
        "aspect-ratio" => (Structural, structural),
        "contain" => (Structural, full),
        "container" => (Structural, full),
        "container-type" => (
            Grammar::Combination {
                alone: &["normal"],
                groups: &[&["size", "inline-size"], &["scroll-state"]],
            },
            full,
        ),
        "container-name" => (Structural, full),
        "will-change" => (Structural, structural),
        "touch-action" => (Structural, structural),
        "scroll-behavior" => (Keywords(&["auto", "smooth"]), full),
        "color-scheme" => (Structural, structural),
        // Spec: CSS Compositing 1 §3.1 — `isolation: auto | isolate`.
        "isolation" => (Keywords(&["auto", "isolate"]), full),
        "forced-color-adjust" => (Keywords(&["auto", "none"]), full),
        // Spec: CSS Images 3 §5.3.
        "image-orientation" => (Keywords(&["from-image", "none"]), full),
        "image-rendering" => (
            Keywords(&["auto", "crisp-edges", "pixelated", "smooth"]),
            full,
        ),
        "speak" => (Keywords(&["auto", "none", "normal"]), full),
        // Complex shorthands and multi-value properties: structural validation only.
        "margin"
        | "margin-inline"
        | "margin-block"
        | "padding"
        | "padding-inline"
        | "padding-block"
        | "inset"
        | "inset-inline"
        | "inset-block"
        | "border-width"
        | "border-style"
        | "border-color"
        | "overflow"
        | "overscroll-behavior"
        | "gap"
        | "place-content"
        | "place-items"
        | "place-self"
        | "border"
        | "border-top"
        | "border-right"
        | "border-bottom"
        | "border-left"
        | "background"
        | "background-image"
        | "background-position"
        | "background-size"
        | "background-repeat"
        | "background-attachment"
        | "background-clip"
        | "-webkit-background-clip"
        | "background-origin"
        | "font"
        | "font-family"
        | "font-feature-settings"
        | "flex"
        | "flex-flow"
        | "grid"
        | "grid-template"
        | "grid-template-columns"
        | "grid-template-rows"
        | "grid-template-areas"
        | "grid-auto-columns"
        | "grid-auto-rows"
        | "grid-auto-flow"
        | "grid-column"
        | "grid-row"
        | "grid-column-start"
        | "grid-column-end"
        | "grid-row-start"
        | "grid-row-end"
        | "grid-area"
        | "transition"
        | "transition-property"
        | "transition-timing-function"
        | "animation"
        | "animation-name"
        | "animation-timing-function"
        | "animation-iteration-count"
        | "animation-direction"
        | "animation-fill-mode"
        | "animation-play-state"
        | "animation-timeline"
        | "border-radius"
        | "border-top-left-radius"
        | "border-top-right-radius"
        | "border-bottom-left-radius"
        | "border-bottom-right-radius"
        | "border-image"
        | "border-image-source"
        | "border-image-slice"
        | "border-image-width"
        | "border-image-outset"
        | "border-image-repeat"
        | "box-shadow"
        | "text-shadow"
        | "outline"
        | "outline-offset"
        | "list-style"
        | "text-decoration"
        | "text-emphasis"
        | "stroke-dasharray"
        | "stroke-linecap"
        | "stroke-linejoin"
        | "fill-rule"
        | "clip"
        | "clip-path"
        | "shape-outside"
        | "shape-margin"
        | "filter"
        | "backdrop-filter"
        | "-webkit-backdrop-filter"
        | "mask"
        | "-webkit-mask"
        | "mask-image"
        | "-webkit-mask-image"
        | "mask-size"
        | "-webkit-mask-size"
        | "mask-position"
        | "-webkit-mask-position"
        | "mask-repeat"
        | "-webkit-mask-repeat"
        | "mask-clip"
        | "mask-origin"
        | "mask-mode"
        | "counter-reset"
        | "counter-increment"
        | "counter-set"
        | "page-break-before"
        | "page-break-after"
        | "page-break-inside"
        | "break-before"
        | "break-after"
        | "break-inside"
        | "column-count"
        | "column-width"
        | "columns"
        | "column-rule"
        | "column-span"
        | "column-fill"
        | "src"
        | "font-display"
        | "size-adjust"
        | "ascent-override"
        | "descent-override"
        | "line-gap-override"
        | "unicode-range"
        | "line-clamp"
        | "border-inline"
        | "border-block"
        | "border-inline-width"
        | "border-block-width"
        | "border-inline-style"
        | "border-block-style"
        | "border-inline-color"
        | "border-block-color"
        | "scroll-margin"
        | "scroll-padding"
        | "scroll-snap-type"
        | "scroll-snap-align"
        | "scroll-snap-stop"
        | "overscroll-behavior-inline"
        | "overscroll-behavior-block" => (Structural, structural),
        _ => return None,
    };
    Some((grammar, coverage))
}

/// Whether `name` is a property this engine recognizes (standard non-descriptor
/// property in the generated `webref` registry or a custom property).
///
/// Note: recognizing a property for parsing and CSSOM serialization does not
/// imply that it has a rendering effect; use [`property_has_effect`] (and
/// `supports_declaration_text`) for honest `@supports` / `CSS.supports` queries.
///
/// Spec: CSS Cascade Level 4 §4.1.
#[must_use]
pub fn is_known_property(name: &str) -> bool {
    if name.starts_with("--") {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    crate::generated_properties::lookup_property_spec(&lower)
        .is_some_and(|spec| !spec.is_descriptor)
        || property_grammar(&lower).is_some()
}

/// Returns the dense [`crate::generated_properties::PropertyId`] for `name`.
#[must_use]
pub fn property_id(name: &str) -> Option<crate::generated_properties::PropertyId> {
    let lower = name.to_ascii_lowercase();
    crate::generated_properties::lookup_property_spec(&lower).map(|spec| spec.id)
}

/// Returns the generated spec metadata row for `name`.
#[must_use]
pub fn property_spec(name: &str) -> Option<&'static crate::generated_properties::PropertySpec> {
    let lower = name.to_ascii_lowercase();
    crate::generated_properties::lookup_property_spec(&lower)
}

/// Returns the CSSOM camelCase IDL attribute name for `name` (CSSOM §6.6.2).
#[must_use]
pub fn property_camel_case(name: &str) -> Option<&'static str> {
    property_spec(name).map(|spec| spec.camel_case)
}

/// Whether `name` inherits by default according to the generated W3C `webref` registry.
///
/// The registry has `white-space` as a shorthand that does not inherit itself.
/// The cascade stores it whole, so here it inherits as its longhands do.
///
/// Spec: CSS Cascading and Inheritance Level 5; CSS Text 4 §3.
#[must_use]
pub fn is_inherited_property(name: &str) -> bool {
    if name.starts_with("--") || name.eq_ignore_ascii_case("white-space") {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    crate::generated_properties::lookup_property_spec(&lower).is_some_and(|spec| spec.inherited)
}

/// Whether `name` currently has an audited live consumer/effect in the engine.
///
/// `CSS.supports` and `@supports` gate on this predicate so registered
/// parse-only or unimplemented properties are never falsely reported as supported.
#[must_use]
pub fn property_has_effect(name: &str) -> bool {
    if name.starts_with("--") {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    EFFECTFUL_PROPERTIES.binary_search(&lower.as_str()).is_ok()
}

/// Spec: CSS Display 3 §2, CSS Lists 3 §3, CSS Animations 1 §§3–4.
/// These values have a richer syntax than their generic grammar category.
fn dedicated_grammar(name: &str, trimmed: &[ComponentValue]) -> Option<bool> {
    Some(match name {
        "math-depth" => validate_math_depth(trimmed),
        "list-style-image" => ae_css::property::list_style_image(trimmed, false).is_some(),
        "background-image" if ae_css::property::contains_light_dark_function(trimmed) => {
            ae_css::property::resolve_image_light_dark_list(trimmed, false, true).is_some()
        }
        "border-image-source" | "content"
            if ae_css::property::contains_light_dark_function(trimmed) =>
        {
            ae_css::property::resolve_image_light_dark_list(trimmed, false, false).is_some()
        }
        "zoom" => {
            is_non_negative_number(trimmed)
                || matches!(
                    trimmed,
                    [ComponentValue::PreservedToken(Token::Percentage { value, .. })] if *value >= 0.0
                )
                || is_single_ident_in(trimmed, &["normal"])
        }
        "isolation" => is_single_ident_in(trimmed, &["auto", "isolate"]),
        // Spec: CSS Fonts 4 §6.6 and §6.4 — exactly one keyword each.
        "font-variant-caps" => is_single_ident_in(
            trimmed,
            &[
                "normal",
                "small-caps",
                "all-small-caps",
                "petite-caps",
                "all-petite-caps",
                "unicase",
                "titling-caps",
            ],
        ),
        "font-kerning" => is_single_ident_in(trimmed, &["auto", "normal", "none"]),
        // Spec: CSS Fonts 4 §6.14 — `normal | <string>`.
        "font-language-override" => {
            is_single_ident_in(trimmed, &["normal"])
                || matches!(trimmed, [ComponentValue::PreservedToken(Token::String(_))])
        }
        "display" => validate_display(trimmed),
        "filter" | "-webkit-filter" | "backdrop-filter" | "-webkit-backdrop-filter" => {
            ae_css::filter::parse_filter_value_list(trimmed).is_some()
        }
        "reading-order" => is_integer(trimmed) || is_resolvable_integer_calc(trimmed),
        "display-visibility" => is_single_ident_in(trimmed, &["normal", "none"]),
        "reading-flow" => is_single_ident_in(
            trimmed,
            &[
                "normal",
                "flex-visual",
                "flex-flow",
                "grid-rows",
                "grid-columns",
                "grid-order",
                "source-order",
                "grid-lanes-flow",
                "grid-lanes-track",
                "grid-lanes-order",
            ],
        ),
        "shape-outside" => ae_css::shape::parse_shape_outside(trimmed).is_some(),
        "shape-margin" => ae_css::shape::parse_shape_margin(trimmed).is_some(),
        "contain" => validate_contain(trimmed),
        "container" => validate_container(trimmed),
        "container-name" => validate_container_name(trimmed),
        "animation" => ae_css::parse_animation_shorthand(trimmed).is_ok(),
        "animation-name" => ae_css::parse_animation_name(trimmed).is_ok(),
        "animation-delay" => ae_css::parse_animation_delay(trimmed).is_ok(),
        "animation-duration" => ae_css::parse_animation_duration(trimmed).is_ok(),
        "animation-direction" => ae_css::parse_animation_direction(trimmed).is_ok(),
        "animation-fill-mode" => ae_css::parse_animation_fill_mode(trimmed).is_ok(),
        "animation-play-state" => ae_css::parse_animation_play_state(trimmed).is_ok(),
        "animation-iteration-count" => ae_css::parse_animation_iteration_count(trimmed).is_ok(),
        "animation-timing-function" => ae_css::parse_animation_timing_function(trimmed).is_ok(),
        "animation-timeline" => {
            crate::scroll_timeline::AnimationTimeline::parse_list(trimmed).is_ok()
        }
        // CSS Transitions 2 §2.1: duration/delay longhands are `<time>#` lists
        // (negative durations invalid, negative delays valid).
        "transition-duration" => ae_css::transition::parse_transition_duration(trimmed).is_ok(),
        "transition-delay" => ae_css::transition::parse_transition_delay(trimmed).is_ok(),
        // CSS Grid Layout 2 §7.3–§7.5: validate `grid-template-areas`, `grid-template`,
        // and `grid` shorthands at parse/cascade time.
        "grid-template-areas" => validate_grid_template_areas(trimmed),
        "grid-template" | "grid" => {
            !crate::cascade::expand_shorthands(&[ae_css::parser::RawDeclaration {
                name: name.to_owned(),
                value: trimmed.to_vec(),
                important: false,
            }])
            .is_empty()
        }
        _ => return None,
    })
}

/// Spec: CSS Grid Layout 2 §7.3 (`grid-template-areas`).
///
/// Accepts `none` or one or more `<string>` row templates whose longest-match
/// tokenization yields identical non-zero cell counts and filled rectangular
/// named areas.
fn validate_grid_template_areas(values: &[ComponentValue]) -> bool {
    let mut non_ws = values
        .iter()
        .filter(|v| !matches!(v, ComponentValue::PreservedToken(Token::Whitespace)));
    let Some(first) = non_ws.next() else {
        return false;
    };
    if let ComponentValue::PreservedToken(Token::Ident(kw)) = first {
        return kw.eq_ignore_ascii_case("none") && non_ws.next().is_none();
    }
    let mut rows: Vec<Vec<Option<String>>> = Vec::new();
    for token in std::iter::once(first).chain(non_ws) {
        let ComponentValue::PreservedToken(Token::String(text)) = token else {
            return false;
        };
        if rows.len() >= 10_000 {
            return false;
        }
        let Some(cells) = tokenize_grid_area_row(text) else {
            return false;
        };
        rows.push(cells);
    }
    let width = rows[0].len();
    if width == 0 || rows.iter().any(|row| row.len() != width) {
        return false;
    }
    let mut names: Vec<String> = Vec::new();
    let mut bounds: Vec<(usize, usize, usize, usize)> = Vec::new();
    let mut grid: Vec<Vec<Option<usize>>> = vec![vec![None; width]; rows.len()];
    for (r, cells) in rows.iter().enumerate() {
        for (c, cell) in cells.iter().enumerate() {
            let Some(name) = cell else {
                continue;
            };
            let idx = if let Some(idx) = names.iter().position(|n| n == name) {
                let b = &mut bounds[idx];
                b.0 = b.0.min(r);
                b.1 = b.1.max(r + 1);
                b.2 = b.2.min(c);
                b.3 = b.3.max(c + 1);
                idx
            } else {
                names.push(name.clone());
                bounds.push((r, r + 1, c, c + 1));
                names.len() - 1
            };
            grid[r][c] = Some(idx);
        }
    }
    for (idx, &(r0, r1, c0, c1)) in bounds.iter().enumerate() {
        for row in &grid[r0..r1] {
            if row[c0..c1].iter().any(|cell| *cell != Some(idx)) {
                return false;
            }
        }
    }
    true
}

fn tokenize_grid_area_row(text: &str) -> Option<Vec<Option<String>>> {
    let mut cells = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(&ch) = chars.peek() {
        if ch.is_whitespace() {
            let _ = chars.next();
        } else if ch == '.' {
            while chars.peek() == Some(&'.') {
                let _ = chars.next();
            }
            cells.push(None);
        } else if ch.is_ascii_alphanumeric()
            || ch == '-'
            || ch == '_'
            || (!ch.is_ascii() && !ch.is_control())
        {
            let mut ident = String::new();
            while let Some(&c) = chars.peek() {
                if c.is_ascii_alphanumeric()
                    || c == '-'
                    || c == '_'
                    || (!c.is_ascii() && !c.is_control())
                {
                    ident.push(c.to_ascii_lowercase());
                    let _ = chars.next();
                } else {
                    break;
                }
            }
            cells.push(Some(ident));
        } else {
            return None;
        }
    }
    (!cells.is_empty()).then_some(cells)
}

/// Spec: CSS Containment 2 §2. Size and inline-size occupy one slot.
fn validate_contain(values: &[ComponentValue]) -> bool {
    let mut seen = 0u8;
    for token in values {
        let ComponentValue::PreservedToken(Token::Ident(ident)) = token else {
            if matches!(token, ComponentValue::PreservedToken(Token::Whitespace)) {
                continue;
            }
            return false;
        };
        let bit = match ident.to_ascii_lowercase().as_str() {
            "none" | "strict" | "content" => return values.len() == 1,
            "size" | "inline-size" => 1,
            "layout" => 2,
            "style" => 4,
            "paint" => 8,
            _ => return false,
        };
        if seen & bit != 0 {
            return false;
        }
        seen |= bit;
    }
    seen != 0
}

/// Validates one declaration's value against the property grammar.
///
/// Values containing `var()` pass structurally because their validity can only be determined
/// at computed-value time (CSS Custom Properties 1 §3.1); the resolver enforces the
/// guaranteed-invalid fallback there. Cascade-wide keywords are valid for every property.
///
/// Spec: CSS Values Level 4 §1.4 and individual property definition tables.
#[must_use]
pub fn validate_declaration_value(name: &str, values: &[ComponentValue]) -> bool {
    let trimmed = trim_whitespace_slice(values);
    if name.starts_with("--") {
        // CSS Custom Properties 1 §2.1: custom properties accept any token stream —
        // including the empty stream (`--x:;` is valid and distinct from guaranteed-invalid).
        return true;
    }
    if trimmed.is_empty() {
        return false;
    }
    let lname = name.to_ascii_lowercase();
    let spec = crate::generated_properties::lookup_property_spec(&lname);
    if spec.is_none() && property_grammar(&lname).is_none() {
        return false;
    }
    if is_cascade_wide_keyword(trimmed) {
        return true;
    }
    // CSS Custom Properties §3: an ill-formed var() is invalid before the cascade.
    // Well-formed var() stays deferred until computed-value time.
    if contains_var_reference(trimmed) {
        return crate::computed::var_functions_are_well_formed(trimmed);
    }
    if let Some(valid) = crate::section48::validate_section48(&lname, trimmed) {
        return valid;
    }
    if let Some(valid) = dedicated_grammar(&lname, trimmed) {
        return valid;
    }
    let Some((grammar, coverage)) = property_grammar(&lname) else {
        return spec.is_some_and(|s| validate_generated_grammar(s.grammar, trimmed));
    };
    if coverage == GrammarCoverage::Structural {
        return validate_structural(&lname, trimmed);
    }
    // Spec: Filter Effects 1 §9.13 & SVG 2 §13.4 — `flood-opacity`/`stop-opacity` accept `<number> | <percentage>`.
    if grammar == Grammar::Number && matches!(lname.as_str(), "flood-opacity" | "stop-opacity") {
        return is_opacity_value(trimmed);
    }
    if let Some(valid) = numeric_grammar(grammar, trimmed) {
        return valid;
    }
    match grammar {
        // Cascade-wide keywords and var() already returned true above, and
        // the numeric families were handled by `numeric_grammar`; anything
        // left (including `CssWideOnly`) only accepts those keywords.
        Grammar::BorderSpacing => is_border_spacing(trimmed),
        // SVG 2 §§13.2, 14.2 and Filter Effects 1 §9.13.
        Grammar::Color if matches!(lname.as_str(), "fill" | "stroke") => is_svg_fill(trimmed),
        Grammar::Color => is_color(trimmed),
        Grammar::Keywords(keywords) => is_single_ident_in(trimmed, keywords),
        Grammar::Combination { alone, groups } => {
            ident_words(trimmed).is_some_and(|words| is_combination(&words, alone, groups))
        }
        Grammar::Display => {
            ident_words(trimmed).is_some_and(|words| canonical_display(&words).is_some())
        }
        Grammar::FontStyle => validate_font_style(trimmed),
        Grammar::FontStretch => match trimmed {
            [ComponentValue::PreservedToken(Token::Ident(keyword))] => FONT_STRETCH_KEYWORDS
                .iter()
                .any(|kw| keyword.eq_ignore_ascii_case(kw)),
            [ComponentValue::PreservedToken(Token::Percentage { value, .. })] => *value >= 0.0,
            _ => false,
        },
        Grammar::Structural => true,
        _ => false,
    }
}

/// Validates `font-style: normal | italic | oblique <angle [-90deg,90deg]>?`
/// (CSS Fonts 4 §2.4).
fn validate_font_style(trimmed: &[ComponentValue]) -> bool {
    let mut parts = trimmed
        .iter()
        .filter(|value| !matches!(value, ComponentValue::PreservedToken(Token::Whitespace)));
    let Some(ComponentValue::PreservedToken(Token::Ident(keyword))) = parts.next() else {
        return false;
    };
    let angle = parts.next();
    if parts.next().is_some() {
        return false;
    }
    match keyword.to_ascii_lowercase().as_str() {
        "normal" | "italic" => angle.is_none(),
        "oblique" => match angle {
            None => true,
            Some(ComponentValue::PreservedToken(Token::Dimension { value, unit, .. })) => {
                let degrees = match unit.to_ascii_lowercase().as_str() {
                    "deg" => *value,
                    "grad" => *value * 0.9,
                    "rad" => value.to_degrees(),
                    "turn" => *value * 360.0,
                    _ => return false,
                };
                (-90.0..=90.0).contains(&degrees)
            }
            Some(_) => false,
        },
        _ => false,
    }
}

/// `font-stretch` keywords (CSS Fonts 4 §2.3).
const FONT_STRETCH_KEYWORDS: &[&str] = &[
    "normal",
    "condensed",
    "expanded",
    "ultra-condensed",
    "extra-condensed",
    "semi-condensed",
    "semi-expanded",
    "extra-expanded",
    "ultra-expanded",
];

fn validate_container_name(trimmed: &[ComponentValue]) -> bool {
    !trimmed.is_empty()
        && trimmed.iter().all(|token| match token {
            ComponentValue::PreservedToken(Token::Whitespace) => true,
            ComponentValue::PreservedToken(Token::Ident(name)) => {
                (trimmed.len() == 1 && name.eq_ignore_ascii_case("none"))
                    || ae_css::conditional::is_container_name(name)
            }
            _ => false,
        })
}

/// Validates `container: <'container-name'> [ / <'container-type'> ]?`
/// (CSS Conditional Rules Level 5 §5.1.2).
fn validate_container(trimmed: &[ComponentValue]) -> bool {
    if trimmed.is_empty() {
        return false;
    }
    let mut slash_pos = None;
    for (idx, item) in trimmed.iter().enumerate() {
        if matches!(item, ComponentValue::PreservedToken(Token::Delim('/'))) {
            if slash_pos.is_some() {
                return false;
            }
            slash_pos = Some(idx);
        }
    }
    match slash_pos {
        Some(pos) => {
            let left = trim_whitespace_slice(&trimmed[..pos]);
            let right = trim_whitespace_slice(&trimmed[pos + 1..]);
            validate_container_name(left)
                && is_single_ident_in(right, &["normal", "size", "inline-size", "scroll-state"])
        }
        None => validate_container_name(trimmed),
    }
}

/// Validates the numeric, length, and length-percentage grammars.
///
/// Returns `None` when `grammar` is not one of those families, so the caller
/// can keep the color, keyword, and structural dispatch small.
fn numeric_grammar(grammar: Grammar, trimmed: &[ComponentValue]) -> Option<bool> {
    Some(match grammar {
        Grammar::Length => is_length(trimmed),
        Grammar::LengthPercentage => is_length_percentage(trimmed),
        // Spec: CSS Box Model 3 §1 and CSS Sizing 3 §4.1 — `auto | <length-percentage>`
        // for margins, insets and offsets; `none` and the intrinsic keywords belong
        // to other property families and must be rejected at parse time.
        Grammar::LengthPercentageOrAuto => {
            is_single_ident_in(trimmed, &["auto"]) || is_length_percentage(trimmed)
        }
        Grammar::Size => {
            is_single_ident_in(
                trimmed,
                &["auto", "min-content", "max-content", "fit-content"],
            ) || is_length_percentage(trimmed)
        }
        Grammar::FlexBasis => {
            is_single_ident_in(
                trimmed,
                &[
                    "auto",
                    "content",
                    "min-content",
                    "max-content",
                    "fit-content",
                ],
            ) || is_length_percentage(trimmed)
        }
        Grammar::MaxSize => {
            is_single_ident_in(
                trimmed,
                &["auto", "none", "min-content", "max-content", "fit-content"],
            ) || is_length_percentage(trimmed)
        }
        Grammar::TextDecorationThickness => {
            is_single_ident_in(trimmed, &["auto", "from-font"]) || is_length_percentage(trimmed)
        }
        Grammar::LengthOrAuto => {
            is_single_ident_in(trimmed, &["auto", "normal"]) || is_length(trimmed)
        }
        Grammar::Gap => {
            is_single_ident_in(trimmed, &["normal"]) || is_non_negative_length_percentage(trimmed)
        }
        Grammar::FontSize => {
            is_single_ident_in(trimmed, FONT_SIZE_KEYWORDS)
                || is_non_negative_length_percentage(trimmed)
        }
        Grammar::KeywordOrLengthPercentage(keywords) => {
            is_single_ident_in(trimmed, keywords) || is_length_percentage(trimmed)
        }
        Grammar::LineHeight => {
            is_single_ident_in(trimmed, &["normal"])
                || is_non_negative_number(trimmed)
                || is_non_negative_length_percentage(trimmed)
        }
        Grammar::FontWeight => {
            is_single_ident_in(trimmed, &["normal", "bold", "bolder", "lighter"])
                || matches!(
                    trim_whitespace_slice(trimmed),
                    [ComponentValue::PreservedToken(Token::Number { value, .. })]
                        if (1.0..=1000.0).contains(value)
                )
                || is_resolvable_number_calc(trimmed)
        }
        Grammar::Number => is_number(trimmed),
        Grammar::Opacity => is_opacity_value(trimmed),
        Grammar::NonNegativeNumber => is_non_negative_number(trimmed),
        Grammar::Integer => is_integer(trimmed) || is_resolvable_integer_calc(trimmed),
        Grammar::IntegerOrAuto => {
            is_single_ident_in(trimmed, &["auto"])
                || is_integer(trimmed)
                || is_resolvable_integer_calc(trimmed)
        }
        Grammar::Angle => is_angle(trimmed),
        Grammar::Time => is_time(trimmed),
        Grammar::BorderWidth => {
            is_single_ident_in(trimmed, &["thin", "medium", "thick"])
                || (is_length(trimmed) && is_non_negative_length_percentage(trimmed))
        }
        _ => return None,
    })
}

/// Structural validation for complex-grammar properties: every bare top-level identifier
/// must be a keyword the property's grammar actually defines, while typed tokens
/// (dimensions, numbers, percentages, strings), functions (`repeat()`, `minmax()`, `var()`
/// already deferred), and bracketed line-name blocks are grammar-shaped by construction.
/// This is honestly incomplete validation — it can accept some invalid combinations — but
/// it never rejects valid values, and it catches the corruption class that matters for
/// `@supports` honesty (bare nonsense keywords).
// The keyword table is declarative registry data; splitting it would obscure coverage.
#[allow(clippy::too_many_lines)]
fn validate_structural(name: &str, values: &[ComponentValue]) -> bool {
    if name == "font-feature-settings" {
        return font_feature_settings(values).is_some();
    }
    // `display` has closed-class combination rules beyond keyword membership.
    if name == "display" {
        return validate_display(values);
    }
    let keywords: &[&str] = match name {
        "grid-template-columns" | "grid-template-rows" | "grid-template" => &[
            "none",
            "auto",
            "subgrid",
            "masonry",
            "min-content",
            "max-content",
            "fit-content",
        ],
        "grid-template-areas" | "background-image" => &["none"],
        "grid-auto-columns" | "grid-auto-rows" => {
            &["auto", "min-content", "max-content", "fit-content"]
        }
        "grid-auto-flow" => &["row", "column", "dense"],
        "flex" | "flex-flow" | "flex-direction" | "flex-wrap" => &[
            "row",
            "row-reverse",
            "column",
            "column-reverse",
            "nowrap",
            "wrap",
            "wrap-reverse",
            "none",
            "initial",
            "auto",
        ],
        "justify-content" | "align-content" => &[
            "normal",
            "start",
            "end",
            "center",
            "space-between",
            "space-around",
            "space-evenly",
            "stretch",
            "flex-start",
            "flex-end",
            "left",
            "right",
        ],
        "justify-items" | "align-items" | "justify-self" | "align-self" => &[
            "normal",
            "start",
            "end",
            "center",
            "stretch",
            "flex-start",
            "flex-end",
            "self-start",
            "self-end",
            "baseline",
            "auto",
        ],
        "font" => {
            return !crate::cascade::expand_shorthands(&[ae_css::parser::RawDeclaration {
                name: "font".to_owned(),
                value: values.to_vec(),
                important: false,
            }])
            .is_empty();
        }
        "background-attachment" => &["scroll", "fixed", "local"],
        "background-clip" | "-webkit-background-clip" => {
            &["border-box", "padding-box", "content-box", "text"]
        }
        "background-origin" => &["padding-box", "border-box", "content-box"],
        "background-position" => &["center", "top", "bottom", "left", "right"],
        "background-size" => &["auto", "cover", "contain"],
        "background-repeat" => &[
            "repeat",
            "repeat-x",
            "repeat-y",
            "no-repeat",
            "space",
            "round",
        ],
        "background" => &[
            "none",
            "repeat",
            "repeat-x",
            "repeat-y",
            "no-repeat",
            "space",
            "round",
            "cover",
            "contain",
            "auto",
            "center",
            "top",
            "bottom",
            "left",
            "right",
            "scroll",
            "fixed",
            "local",
            "padding-box",
            "border-box",
            "content-box",
            "text",
        ],
        "border" | "border-top" | "border-right" | "border-bottom" | "border-left" => &[
            "none", "thin", "medium", "thick", "solid", "dashed", "dotted", "double", "groove",
            "ridge", "inset", "outset", "hidden",
        ],
        "overflow" | "overflow-x" | "overflow-y" => {
            &["visible", "hidden", "scroll", "auto", "clip"]
        }
        _ => return true,
    };
    let accepts_color_ident = matches!(
        name,
        "background" | "border" | "border-top" | "border-right" | "border-bottom" | "border-left"
    );
    // Typed tokens, whitespace, and compound values are grammar-shaped; unknown bare
    // keywords are the corruption class this validation rejects.
    !values.iter().any(|value| {
        matches!(
            value,
            ComponentValue::PreservedToken(Token::Ident(ident))
                if !(keywords.iter().any(|kw| ident.eq_ignore_ascii_case(kw))
                    || (accepts_color_ident && is_color(std::slice::from_ref(value))))
        )
    })
}

/// CSS Display Level 3 §2: multi-keyword display values are one outside value
/// (`block`/`inline`/`run-in`), one inside value (`flow`/`flow-root`/`table`/
/// `flex`/`grid`/`grid-lanes`/`ruby`/`math`), and optionally `list-item`.
fn validate_display(values: &[ComponentValue]) -> bool {
    ae_css::is_valid_display_value(values)
}

fn validate_generated_grammar(
    grammar: crate::generated_properties::GeneratedGrammar,
    trimmed: &[ComponentValue],
) -> bool {
    use crate::generated_properties::GeneratedGrammar;
    match grammar {
        // CSS-wide keywords and well-formed var() already returned true above.
        GeneratedGrammar::CssWideOnly | GeneratedGrammar::Structural => false,
        GeneratedGrammar::Color => is_color(trimmed),
        GeneratedGrammar::Length => is_length(trimmed),
        GeneratedGrammar::LengthPercentage => is_length_percentage(trimmed),
        GeneratedGrammar::Number => is_number(trimmed),
        GeneratedGrammar::NonNegativeNumber => is_non_negative_number(trimmed),
        GeneratedGrammar::Integer => is_integer(trimmed) || is_resolvable_integer_calc(trimmed),
        GeneratedGrammar::Angle => is_angle(trimmed),
        GeneratedGrammar::Time => is_time(trimmed),
        GeneratedGrammar::Keywords(keywords) => validate_keyword_set(trimmed, keywords, false),
        GeneratedGrammar::KeywordList(keywords) => validate_keyword_set(trimmed, keywords, true),
    }
}

fn validate_keyword_set(trimmed: &[ComponentValue], keywords: &[&str], comma_list: bool) -> bool {
    if !comma_list {
        return is_single_ident_in(trimmed, keywords);
    }
    trimmed
        .split(|v| matches!(v, ComponentValue::PreservedToken(Token::Comma)))
        .all(|entry| is_single_ident_in(entry, keywords))
}

/// Sorted allowlist of CSS properties with an audited live consumer in
/// `ae-style`, `ae-layout`, `ae-paint`, `ae-text`, or `ae-runtime`.
///
/// Properties absent from this list may still be registered in `PROPERTY_SPECS`
/// for accurate parsing and metadata lookup, but `CSS.supports` and `@supports`
/// honestly report them as unsupported until an effect lands.
const EFFECTFUL_PROPERTIES: &[&str] = &[
    "-webkit-backdrop-filter",
    "-webkit-background-clip",
    "-webkit-mask",
    "-webkit-mask-image",
    "-webkit-mask-position",
    "-webkit-mask-repeat",
    "-webkit-mask-size",
    "-webkit-text-fill-color",
    "align-content",
    "align-items",
    "align-self",
    "all",
    "anchor-name",
    "animation",
    "animation-delay",
    "animation-direction",
    "animation-duration",
    "animation-fill-mode",
    "animation-iteration-count",
    "animation-name",
    "animation-play-state",
    "animation-timeline",
    "animation-timing-function",
    "aspect-ratio",
    "backdrop-filter",
    "background",
    "background-attachment",
    "background-clip",
    "background-color",
    "background-image",
    "background-origin",
    "background-position",
    "background-repeat",
    "background-size",
    "block-size",
    "border",
    "border-bottom",
    "border-bottom-color",
    "border-bottom-left-radius",
    "border-bottom-right-radius",
    "border-bottom-style",
    "border-bottom-width",
    "border-collapse",
    "border-color",
    "border-image-outset",
    "border-image-repeat",
    "border-image-slice",
    "border-image-source",
    "border-image-width",
    "border-left",
    "border-left-color",
    "border-left-style",
    "border-left-width",
    "border-radius",
    "border-right",
    "border-right-color",
    "border-right-style",
    "border-right-width",
    "border-spacing",
    "border-style",
    "border-top",
    "border-top-color",
    "border-top-left-radius",
    "border-top-right-radius",
    "border-top-style",
    "border-top-width",
    "border-width",
    "bottom",
    "box-decoration-break",
    "box-shadow",
    "box-sizing",
    "break-after",
    "break-before",
    "break-inside",
    "caption-side",
    "caret-color",
    "clear",
    "clip",
    "clip-path",
    "clip-rule",
    "color",
    "color-interpolation",
    "color-interpolation-filters",
    "color-scheme",
    "column-count",
    "column-fill",
    "column-gap",
    "column-rule",
    "column-rule-color",
    "column-rule-style",
    "column-rule-width",
    "column-span",
    "column-width",
    "contain",
    "container",
    "container-name",
    "container-type",
    "content",
    "content-visibility",
    "counter-increment",
    "counter-reset",
    "counter-set",
    "cursor",
    "direction",
    "display",
    "empty-cells",
    "fill",
    "fill-opacity",
    "fill-rule",
    "filter",
    "flex",
    "flex-basis",
    "flex-direction",
    "flex-flow",
    "flex-grow",
    "flex-shrink",
    "flex-wrap",
    "float",
    "flood-color",
    "flood-opacity",
    "font",
    "font-family",
    "font-feature-settings",
    "font-kerning",
    "font-language-override",
    "font-optical-sizing",
    "font-palette",
    "font-size",
    "font-size-adjust",
    "font-stretch",
    "font-style",
    "font-synthesis",
    "font-synthesis-position",
    "font-synthesis-small-caps",
    "font-synthesis-style",
    "font-synthesis-weight",
    "font-variant",
    "font-variant-alternates",
    "font-variant-caps",
    "font-variant-east-asian",
    "font-variant-emoji",
    "font-variant-ligatures",
    "font-variant-numeric",
    "font-variant-position",
    "font-variation-settings",
    "font-weight",
    "gap",
    "grid",
    "grid-area",
    "grid-auto-columns",
    "grid-auto-flow",
    "grid-auto-rows",
    "grid-column",
    "grid-column-end",
    "grid-column-start",
    "grid-row",
    "grid-row-end",
    "grid-row-start",
    "grid-template",
    "grid-template-areas",
    "grid-template-columns",
    "grid-template-rows",
    "height",
    "hue-rotate",
    "hyphens",
    "image-orientation",
    "inline-size",
    "inset",
    "inset-block",
    "inset-block-end",
    "inset-block-start",
    "inset-inline",
    "inset-inline-end",
    "inset-inline-start",
    "isolation",
    "justify-content",
    "justify-items",
    "justify-self",
    "left",
    "letter-spacing",
    "lighting-color",
    "line-break",
    "line-height",
    "list-style",
    "list-style-image",
    "list-style-position",
    "list-style-type",
    "margin",
    "margin-block",
    "margin-block-end",
    "margin-block-start",
    "margin-bottom",
    "margin-inline",
    "margin-inline-end",
    "margin-inline-start",
    "margin-left",
    "margin-right",
    "margin-top",
    "mask",
    "mask-image",
    "mask-mode",
    "mask-position",
    "mask-repeat",
    "mask-size",
    "mask-type",
    "max-block-size",
    "max-height",
    "max-inline-size",
    "max-width",
    "min-block-size",
    "min-height",
    "min-inline-size",
    "min-width",
    "mix-blend-mode",
    "object-fit",
    "object-position",
    "opacity",
    "order",
    "orphans",
    "outline",
    "outline-color",
    "outline-offset",
    "outline-style",
    "outline-width",
    "overflow",
    "overflow-wrap",
    "overflow-x",
    "overflow-y",
    "overscroll-behavior",
    "overscroll-behavior-x",
    "overscroll-behavior-y",
    "padding",
    "padding-block",
    "padding-block-end",
    "padding-block-start",
    "padding-bottom",
    "padding-inline",
    "padding-inline-end",
    "padding-inline-start",
    "padding-left",
    "padding-right",
    "padding-top",
    "page-break-after",
    "page-break-before",
    "page-break-inside",
    "perspective",
    "place-content",
    "place-items",
    "place-self",
    "pointer-events",
    "position",
    "position-anchor",
    "position-area",
    "quotes",
    "reading-flow",
    "reading-order",
    "resize",
    "right",
    "rotate",
    "row-gap",
    "ruby-align",
    "ruby-position",
    "scale",
    "shape-image-threshold",
    "shape-margin",
    "shape-outside",
    "speak",
    "stop-color",
    "stop-opacity",
    "stroke",
    "stroke-dasharray",
    "stroke-dashoffset",
    "stroke-linecap",
    "stroke-linejoin",
    "stroke-miterlimit",
    "stroke-opacity",
    "stroke-width",
    "tab-size",
    "table-layout",
    "text-align",
    "text-align-last",
    "text-decoration",
    "text-decoration-color",
    "text-decoration-line",
    "text-decoration-style",
    "text-decoration-thickness",
    "text-emphasis-color",
    "text-indent",
    "text-justify",
    "text-orientation",
    "text-rendering",
    "text-shadow",
    "text-transform",
    "text-underline-offset",
    "text-wrap",
    "top",
    "transform",
    "transform-origin",
    "transition",
    "transition-delay",
    "transition-duration",
    "transition-property",
    "transition-timing-function",
    "translate",
    "unicode-bidi",
    "user-select",
    "vertical-align",
    "view-transition-name",
    "visibility",
    "white-space",
    "widows",
    "width",
    "will-change",
    "word-break",
    "word-spacing",
    "word-wrap",
    "writing-mode",
    "z-index",
];

/// All longhand property names known to this engine, excluding shorthands,
/// descriptors, `direction`, and `unicode-bidi`.
///
/// Spec: CSS Cascade Level 5 §3.3 — `all` resets every property except those two
/// and custom properties. Derived directly from the single generated registry.
#[must_use]
pub fn all_longhand_names() -> &'static [&'static str] {
    static NAMES: OnceLock<Vec<&'static str>> = OnceLock::new();
    NAMES
        .get_or_init(|| {
            crate::generated_properties::PROPERTY_SPECS
                .iter()
                .filter(|spec| !spec.excluded_from_all && property_grammar(spec.name).is_some())
                .map(|spec| spec.name)
                .collect()
        })
        .as_slice()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ae_css::parser::parse_component_values_str;

    fn valid(name: &str, value: &str) -> bool {
        validate_declaration_value(name, &parse_component_values_str(value))
    }

    /// Spec: CSS 2.2 §10.8.1 — `vertical-align` takes a keyword, a length or
    /// a percentage, negative ones lowering the box.
    #[test]
    fn vertical_align_accepts_lengths_and_percentages() {
        for value in [
            "middle",
            "text-top",
            "10px",
            "-10px",
            "0",
            "-50%",
            "calc(1em - 2px)",
        ] {
            assert!(valid("vertical-align", value), "{value}");
        }
        for value in ["10", "auto", "middle top", "10px 10px"] {
            assert!(!valid("vertical-align", value), "{value}");
        }
    }

    /// A keyword property takes one keyword unless its grammar combines them,
    /// and then only the combinations it names (CSS Values 4 §2.1).
    #[test]
    fn keyword_properties_take_only_the_combinations_their_grammar_names() {
        for (name, value) in [
            ("position", "absolute relative"),
            ("float", "left left"),
            ("float", "left right"),
            ("visibility", "visible hidden"),
            ("overflow-x", "hidden auto"),
            ("white-space", "nowrap pre"),
            ("box-sizing", "border-box content-box"),
            ("text-align", "left center"),
            ("font-synthesis", "none weight"),
            ("font-synthesis", "style style"),
            ("text-decoration-line", "underline underline"),
            ("text-decoration-line", "none underline"),
            ("text-wrap", "wrap nowrap"),
            ("container-type", "size inline-size"),
            ("container-type", "normal size"),
            ("display", "block none"),
            ("display", "inline block"),
            ("display", "flex grid"),
            ("display", "block inline"),
            ("display", "flex list-item"),
        ] {
            assert!(!valid(name, value), "{name}: {value}");
        }
        for (name, value) in [
            ("position", "absolute"),
            ("font-synthesis", "none"),
            ("font-synthesis", "style position weight small-caps"),
            ("text-decoration-line", "overline underline line-through"),
            ("text-wrap", "balance nowrap"),
            ("text-wrap", "pretty"),
            ("container-type", "scroll-state inline-size"),
            ("text-overflow", "clip ellipsis"),
            ("text-overflow", "ellipsis ellipsis"),
            ("display", "inline flex"),
            ("display", "flow-root inline"),
            ("display", "block flow"),
            ("display", "flow-root list-item"),
            ("display", "list-item block flow"),
            ("display", "block math"),
        ] {
            assert!(valid(name, value), "{name}: {value}");
        }
    }

    #[test]
    fn contain_rejects_duplicate_and_conflicting_components() {
        for value in [
            "none",
            "strict",
            "content",
            "PAINT",
            "style size",
            "paint inline-size layout style",
        ] {
            assert!(valid("contain", value), "{value}");
        }
        for value in [
            "layout layout",
            "paint none",
            "content size",
            "strict style",
            "size inline-size",
            "auto",
            "style,paint",
        ] {
            assert!(!valid("contain", value), "{value}");
        }
    }

    #[test]
    fn filter_declarations_outside_the_grammar_are_rejected() {
        // Spec: Filter Effects 1 §5.
        for name in ["filter", "backdrop-filter", "-webkit-backdrop-filter"] {
            for value in [
                "none",
                "blur(2px)",
                "url(#f) grayscale(50%)",
                "var(--f)",
                "inherit",
            ] {
                assert!(valid(name, value), "{name}: {value}");
            }
            for value in ["alpha(opacity=50)", "blur(2)", "blur(-1px)", "none none"] {
                assert!(!valid(name, value), "{name}: {value}");
            }
        }
    }

    #[test]
    fn invalid_colors_and_lengths_are_rejected() {
        assert!(!valid("color", "not-a-real-color"));
        assert!(!valid("width", "nonsense"));
        assert!(valid("color", "rgb(1, 2, 3)"));
        assert!(valid("color", "oklch(0.5 0.1 200)"));
        assert!(valid("width", "auto"));
        assert!(valid("width", "50%"));
        assert!(valid("width", "calc(10px + 2em)"));
        assert!(!valid("width", ""));
        assert!(!valid("definitely-not-a-property", "red"));
    }

    #[test]
    fn cascade_wide_keywords_and_var_pass_structurally() {
        assert!(valid("color", "inherit"));
        assert!(valid("width", "var(--w)"));
        assert!(valid("width", "var(--w, 10px)"));
    }

    #[test]
    fn keyword_properties_enforce_keyword_sets() {
        assert!(valid("display", "grid"));
        assert!(valid("display", "inline-block"));
        assert!(valid("display", "math"));
        assert!(valid("display", "block math"));
        assert!(valid("display", "inline math"));
        assert!(!valid("display", "block inline"));
        assert!(!valid("display", "not-a-display"));
        assert!(valid("position", "absolute"));
        assert!(!valid("border-top-style", "rotating"));
        assert!(valid("border-top-width", "thin"));
        assert!(valid("border-top-width", "2px"));
    }

    #[test]
    fn custom_properties_accept_anything() {
        assert!(valid("--Anything-Goes", "literally any tokens 123%"));
    }

    #[test]
    fn all_longhands_are_derived_from_the_registry() {
        let names = all_longhand_names();
        assert!(names.contains(&"transform"));
        assert!(names.contains(&"background-color"));
        assert!(names.contains(&"background-image"));
        assert!(!names.contains(&"direction"));
        assert!(!names.contains(&"unicode-bidi"));
        assert!(!names.contains(&"background"));
        assert!(!names.contains(&"margin"));
        assert!(!names.contains(&"all"));
        assert!(names.iter().all(|name| property_grammar(name).is_some()));
    }

    #[test]
    fn ill_formed_var_is_rejected_before_the_cascade() {
        assert!(!valid("color", "var(--x junk)"));
        assert!(valid("color", "var(--missing,)"));
        assert!(valid("color", "var(--missing,) red"));
    }

    #[test]
    fn all_gap_overscroll_font_size_and_line_height_grammars() {
        // `all` accepts only CSS-wide keywords (or var()).
        assert!(!valid("all", "red"));
        assert!(!valid("all", "10px"));
        assert!(valid("all", "initial"));
        assert!(valid("all", "inherit"));
        assert!(valid("all", "unset"));
        assert!(valid("all", "revert"));
        assert!(valid("all", "revert-layer"));

        // `row-gap` / `column-gap`: normal | <length-percentage [0,∞]>
        assert!(valid("row-gap", "normal"));
        assert!(valid("row-gap", "10px"));
        assert!(valid("column-gap", "20%"));
        assert!(!valid("row-gap", "-5px"));
        assert!(!valid("column-gap", "bogus"));

        // `overscroll-behavior-x/y`: auto | contain | none
        assert!(valid("overscroll-behavior-x", "auto"));
        assert!(valid("overscroll-behavior-x", "contain"));
        assert!(valid("overscroll-behavior-y", "none"));
        assert!(!valid("overscroll-behavior-x", "scroll"));
        assert!(!valid("overscroll-behavior-y", "hidden"));

        // `font-size`: absolute-size | relative-size | <length-percentage [0,∞]>
        for kw in [
            "xx-small",
            "x-small",
            "small",
            "medium",
            "large",
            "x-large",
            "xx-large",
            "xxx-large",
            "smaller",
            "larger",
        ] {
            assert!(valid("font-size", kw), "font-size: {kw} must be valid");
        }
        assert!(valid("font-size", "16px"));
        assert!(valid("font-size", "120%"));
        assert!(!valid("font-size", "-4px"));
        assert!(!valid("font-size", "bold"));

        // `line-height`: normal | <number [0,∞]> | <length [0,∞]> | <percentage [0,∞]>
        assert!(valid("line-height", "normal"));
        assert!(valid("line-height", "1.5"));
        assert!(valid("line-height", "20px"));
        assert!(valid("line-height", "150%"));
        assert!(!valid("line-height", "bold"));
        assert!(!valid("line-height", "auto"));
        assert!(!valid("line-height", "-1"));
    }

    #[test]
    fn size_keywords_belong_only_to_the_size_properties() {
        // Spec: CSS Box Model 3 §1 — margins and insets are `auto | <length-percentage>`.
        // `none` and the intrinsic sizing keywords are invalid there and must be
        // dropped at parse time instead of reaching layout.
        for name in [
            "margin-top",
            "margin-right",
            "margin-bottom",
            "margin-left",
            "margin-block-start",
            "margin-inline-end",
            "top",
            "left",
            "inset-block-end",
        ] {
            assert!(valid(name, "auto"), "{name}: auto");
            assert!(valid(name, "12px"), "{name}: length");
            assert!(valid(name, "-10%"), "{name}: percentage");
            for keyword in ["none", "min-content", "max-content", "fit-content"] {
                assert!(!valid(name, keyword), "{name}: {keyword} must be invalid");
            }
        }
        // Spec: CSS Sizing 3 §4.1 — sizes accept the intrinsic keywords; only
        // max sizes accept `none`.
        for name in ["width", "height", "min-width", "block-size"] {
            assert!(valid(name, "auto"), "{name}: auto");
            assert!(valid(name, "min-content"), "{name}: min-content");
            assert!(valid(name, "fit-content"), "{name}: fit-content");
            assert!(!valid(name, "none"), "{name}: none must be invalid");
        }
        for name in ["max-width", "max-height", "max-inline-size"] {
            assert!(valid(name, "none"), "{name}: none");
            assert!(valid(name, "max-content"), "{name}: max-content");
        }
        // Spec: CSS Text Decoration 4 §2.4 — thickness is `auto | from-font | <length-percentage>`.
        assert!(valid("text-decoration-thickness", "from-font"));
        assert!(!valid("text-decoration-thickness", "none"));
        assert!(valid("text-underline-offset", "auto"));
        assert!(!valid("text-underline-offset", "none"));
    }

    #[test]
    fn opacity_accepts_any_number_percentage_or_number_math() {
        // CSS Color 3 §3.2: negatives and overrange values are valid specified
        // values; clamping to [0, 1] happens at computed-value time only.
        for name in ["opacity", "shape-image-threshold"] {
            for value in [
                "1",
                "0.5",
                "0",
                "-2",
                "3",
                "-0.0",
                "-7439.79",
                "-100%",
                "50%",
                "300%",
                "calc(-50% - 50%)",
                "calc(25% * 2)",
                "calc(-0.5 - 0.5)",
                "calc(1 + 1)",
                "clamp(50%, 80%, 70%)",
                "min(-40%, 50%)",
                "max(0.5, 0)",
                "2.5e-1",
                "2.5e1%",
            ] {
                assert!(valid(name, value), "{name}: {value} must be valid");
            }
            for value in [
                "auto",
                "10px",
                "0 1",
                "1.",
                "calc(1px + 1px)",
                "calc(1 + 1px)",
            ] {
                assert!(!valid(name, value), "{name}: {value} must be invalid");
            }
        }
        // The shared NonNegativeNumber group keeps its range restriction.
        assert!(!valid("flex-grow", "-1"));
        assert!(!valid("flex-shrink", "-1"));
        assert!(!valid("fill-opacity", "-0.5"));
        assert!(!valid("stroke-opacity", "50%"));
    }

    #[test]
    fn grid_template_areas_validation_accepts_adjacent_null_cells_and_rejects_invalid() {
        for value in [
            "none",
            "\"stack\"",
            "\".media\" \"title media\" \"body media\" \".media\"",
            "\"a.b\" \"a..b\"",
            "\"...a\" \"b...\"",
        ] {
            assert!(
                valid("grid-template-areas", value),
                "grid-template-areas: {value} must be valid"
            );
        }
        for value in [
            "\"\"",
            "\"   \"",
            "\"a b\" \"a\"",
            "\"a b\" \"a a\"",
            "\"a #\"",
            "auto",
            "none \"a\"",
        ] {
            assert!(
                !valid("grid-template-areas", value),
                "grid-template-areas: {value} must be invalid"
            );
        }
    }
}

#[cfg(test)]
mod features {
    use super::{font_feature_settings, validate_declaration_value};
    use ae_css::parser::parse_component_values_str as parse;
    #[test]
    fn explicit_feature_values_preserve_case_and_order() -> Result<(), String> {
        let values = parse("'kern' off, 'ss01' 3, 'KERN', 'kern' on");
        assert!(validate_declaration_value("font-feature-settings", &values));
        let settings = font_feature_settings(&values).ok_or("invalid feature list")?;
        assert_eq!(settings.len(), 3);
        assert_eq!(settings[b"kern"], 1);
        assert_eq!(settings[b"KERN"], 1);
        assert_eq!(settings[b"ss01"], 3);
        for input in [
            "'foo'",
            "'abcde'",
            "'kern' -1",
            "'kern' 1.5",
            "'liga',",
            "'éab'",
            "kern off",
            "'liga' 1 off",
        ] {
            assert!(
                !validate_declaration_value("font-feature-settings", &parse(input)),
                "{input}"
            );
        }
        Ok(())
    }

    #[test]
    fn generated_registry_is_sorted_unique_dense_and_honest_about_supports() {
        let specs = crate::generated_properties::PROPERTY_SPECS;
        assert!(specs.len() > 800);
        for (idx, spec) in specs.iter().enumerate() {
            assert_eq!(usize::from(spec.id.0), idx);
            if idx > 0 {
                assert!(
                    specs[idx - 1].name < spec.name,
                    "duplicate or unsorted: {}",
                    spec.name
                );
            }
        }
        assert!(super::EFFECTFUL_PROPERTIES.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(
            super::property_camel_case("mix-blend-mode"),
            Some("mixBlendMode")
        );
        assert_eq!(super::property_camel_case("float"), Some("cssFloat"));
        assert!(super::is_inherited_property("color"));
        // Stored whole although the registry has it as a shorthand.
        assert!(super::is_inherited_property("white-space"));
        assert!(!super::is_inherited_property("display"));
        assert!(super::is_inherited_property("font-variation-settings"));
        assert!(super::is_inherited_property("scrollbar-color"));

        // Honest CSS.supports / @supports: effectful properties report true; no-effect report false.
        assert!(crate::supports_declaration_text("display", "grid"));
        assert!(crate::supports_declaration_text(
            "mix-blend-mode",
            "multiply"
        ));
        assert!(crate::supports_declaration_text(
            "content-visibility",
            "hidden"
        ));
        assert!(crate::supports_declaration_text("ruby-position", "over"));
        assert!(crate::supports_declaration_text(
            "font-variant-numeric",
            "tabular-nums"
        ));
        assert!(crate::supports_declaration_text("--custom", "123"));
        assert!(!crate::supports_declaration_text("mix-blend-mode", "bogus"));
        assert!(!crate::supports_declaration_text(
            "background-blend-mode",
            "multiply"
        ));
        assert!(!crate::supports_declaration_text("scrollbar-width", "thin"));
        assert!(!crate::supports_declaration_text(
            "backface-visibility",
            "hidden"
        ));
        assert!(!crate::supports_declaration_text(
            "transform-style",
            "preserve-3d"
        ));
        assert!(!crate::supports_declaration_text("accent-color", "red"));
        assert!(crate::supports_declaration_text(
            "font-optical-sizing",
            "none"
        ));
        assert!(!crate::supports_declaration_text("src", "url(a.woff2)"));
        // CSS Cascade 4 §4.1: unknown properties reject even CSS-wide keywords and var().
        assert!(!validate_declaration_value(
            "definitely-not-a-property",
            &parse("initial")
        ));
        assert!(!validate_declaration_value(
            "definitely-not-a-property",
            &parse("var(--x)")
        ));
        assert!(!validate_declaration_value(
            "isolation",
            &parse("auto isolate")
        ));
    }

    #[test]
    fn section48_properties_validate_strictly() {
        // Section 4.8 strict parsing checks.
        for (prop, good, bad) in [
            ("mix-blend-mode", "multiply", "bogus"),
            (
                "background-blend-mode",
                "multiply, screen",
                "multiply, nope",
            ),
            ("backface-visibility", "hidden", "both"),
            ("transform-style", "preserve-3d", "3d"),
            ("transform-box", "fill-box", "margin-box"),
            ("perspective-origin", "left 10px top 20%", "10px 20px 30px"),
            ("offset-path", "ray(45deg) border-box", "nonsense"),
            ("offset-distance", "50%", "red"),
            ("content-visibility", "hidden", "collapse"),
            ("contain-intrinsic-size", "auto 100px", "bogus"),
            ("anchor-name", "--nav, --menu", "nav"),
            ("anchor-scope", "--nav", "nav"),
            ("position-area", "top left", "bogus"),
            ("position-anchor", "--nav", "10px"),
            ("position-visibility", "no-overflow", "hidden"),
            (
                "font-variation-settings",
                "'wght' 700, 'wdth' 85",
                "'bad' 700",
            ),
            ("font-optical-sizing", "none", "auto none"),
            ("font-language-override", "'DEU'", "DEU"),
            ("font-palette", "dark", "bright"),
            ("font-size-adjust", "ex-height 0.5", "0.5 ex-height"),
            (
                "font-variant-ligatures",
                "common-ligatures no-contextual",
                "common-ligatures no-common-ligatures",
            ),
            (
                "font-variant-numeric",
                "lining-nums tabular-nums",
                "lining-nums oldstyle-nums",
            ),
            (
                "font-variant-east-asian",
                "jis04 full-width ruby",
                "jis04 jis78",
            ),
            ("font-variant-emoji", "emoji", "bitmap"),
            ("font-variant-position", "super", "baseline"),
            ("font-synthesis-weight", "none", "bold"),
            ("text-emphasis-style", "open dot", "open filled"),
            ("text-underline-position", "under left", "left right"),
            ("text-decoration-skip-ink", "all", "auto none"),
            ("text-autospace", "ideograph-alpha insert", "insert replace"),
            ("text-spacing-trim", "trim-both", "bogus"),
            ("text-box-trim", "trim-both", "trim-all"),
            ("text-box-edge", "cap alphabetic", "alphabetic cap"),
            ("text-combine-upright", "digits 3", "digits 5"),
            ("text-size-adjust", "120%", "-10%"),
            ("white-space-collapse", "preserve-breaks", "nowrap"),
            (
                "hanging-punctuation",
                "first force-end",
                "force-end allow-end",
            ),
            ("hyphenate-character", "'~'", "12px"),
            ("hyphenate-limit-chars", "6 3 2", "1 2 3 4"),
            ("hyphenate-limit-lines", "2", "auto"),
            ("initial-letter", "2 3", "0.5"),
            ("ruby-position", "alternate over", "over under"),
            ("ruby-align", "space-between", "justify"),
            ("ruby-overhang", "spaces", "none"),
            ("-webkit-line-clamp", "3", "0"),
            ("scrollbar-width", "thin", "10px"),
            ("scrollbar-color", "red blue", "red"),
            ("scrollbar-gutter", "stable both-edges", "auto both-edges"),
            ("overflow-anchor", "none", "auto none"),
            ("overflow-clip-margin", "padding-box 4px", "-2px"),
            ("scroll-margin-top", "12px", "auto"),
            ("scroll-padding-top", "10%", "-5px"),
        ] {
            assert!(
                validate_declaration_value(prop, &parse(good)),
                "{prop}: {good} should be valid"
            );
            assert!(
                !validate_declaration_value(prop, &parse(bad)),
                "{prop}: {bad} should be invalid"
            );
        }
    }
}
