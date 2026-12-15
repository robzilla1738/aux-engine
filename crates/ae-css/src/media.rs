//! Media Queries Level 4 parser and evaluator, including modern range syntax and
//! three-valued Kleene logic for `<general-enclosed>`.
//!
//! Spec: W3C Media Queries Level 4 §2 (Media Queries), §2.4 (Media Features),
//! §3 (Syntax), §3.1 (Evaluating Media Queries), and §4–§7 (media features).

use std::cmp::Ordering;

use crate::parser::{BlockKind, ComponentValue, split_top_level_commas, trim_whitespace_slice};
use crate::tokenizer::Token;
use crate::values::{
    CalcExpr, CalcType, LengthUnit, ResolutionUnit, ValueContext, is_math_function_name,
};

/// Three-valued logic used by Media Queries Level 4.
///
/// Spec: W3C Media Queries Level 4 §3.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kleene {
    /// Definitely true.
    True,
    /// Definitely false.
    False,
    /// Unknown future-compatible condition.
    Unknown,
}

impl Kleene {
    /// Kleene logical negation.
    #[must_use]
    pub const fn not(self) -> Self {
        match self {
            Self::True => Self::False,
            Self::False => Self::True,
            Self::Unknown => Self::Unknown,
        }
    }

    /// Kleene logical conjunction.
    #[must_use]
    pub const fn and(self, rhs: Self) -> Self {
        match (self, rhs) {
            (Self::False, _) | (_, Self::False) => Self::False,
            (Self::True, Self::True) => Self::True,
            _ => Self::Unknown,
        }
    }

    /// Kleene logical disjunction.
    #[must_use]
    pub const fn or(self, rhs: Self) -> Self {
        match (self, rhs) {
            (Self::True, _) | (_, Self::True) => Self::True,
            (Self::False, Self::False) => Self::False,
            _ => Self::Unknown,
        }
    }

    /// Converts unknown to false in two-valued contexts, as required by Media Queries 4 §3.1.
    #[must_use]
    pub const fn to_bool(self) -> bool {
        matches!(self, Self::True)
    }
}

/// Optional `not` / `only` media query modifier.
///
/// Spec: W3C Media Queries Level 4 §2.2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MediaQueryModifier {
    /// `not` negates the media query.
    Not,
    /// `only` hides the query from legacy user agents and has no effect in conforming modern UAs.
    Only,
}

/// Media feature comparison operator.
///
/// Spec: W3C Media Queries Level 4 §3 (`<mf-comparison>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MediaComparison {
    /// `<`
    Less,
    /// `<=`
    LessEqual,
    /// `>`
    Greater,
    /// `>=`
    GreaterEqual,
    /// `=`
    Equal,
}

impl MediaComparison {
    /// Reverses the direction of an inequality when operands are swapped.
    #[must_use]
    pub const fn reverse(self) -> Self {
        match self {
            Self::Less => Self::Greater,
            Self::LessEqual => Self::GreaterEqual,
            Self::Greater => Self::Less,
            Self::GreaterEqual => Self::LessEqual,
            Self::Equal => Self::Equal,
        }
    }
}

/// A media feature value.
///
/// Spec: W3C Media Queries Level 4 §3 (`<mf-value>`).
#[derive(Debug, Clone, PartialEq)]
pub enum MediaValue {
    /// Unitless number.
    Number(f64),
    /// Dimension with a lowercase unit.
    Dimension(f64, String),
    /// Identifier.
    Ident(String),
    /// Ratio `numerator / denominator`.
    Ratio(f64, f64),
}

/// Parsed media feature.
///
/// Spec: W3C Media Queries Level 4 §3 (`<media-feature>`).
#[derive(Debug, Clone, PartialEq)]
pub enum MediaFeature {
    /// Boolean-context feature such as `(color)`.
    Boolean {
        /// Lowercase feature name.
        name: String,
    },
    /// Plain feature comparison such as `(orientation: landscape)` or `(min-width: 40em)`.
    Plain {
        /// Lowercase feature name, including any `min-`/`max-` prefix.
        name: String,
        /// Compared value.
        value: MediaValue,
    },
    /// Range feature. If `value_before` is present the source form began with a value;
    /// otherwise it began with the feature name. `second` represents the optional second half
    /// of a chained range (`300px < width < 800px`).
    Range {
        /// Lowercase feature name.
        name: String,
        /// Leading value in value-first form.
        value_before: Option<MediaValue>,
        /// First comparison in source direction.
        comparison: MediaComparison,
        /// Trailing value in name-first form, or the feature-name-side value in value-first form.
        value_after: MediaValue,
        /// Optional second comparison and value in chained form.
        second: Option<(MediaComparison, MediaValue)>,
    },
}

/// Boolean media condition tree.
///
/// Spec: W3C Media Queries Level 4 §3.
#[derive(Debug, Clone, PartialEq)]
pub enum MediaCondition {
    /// `not <media-in-parens>`.
    Not(Box<MediaCondition>),
    /// Conjunction.
    And(Vec<MediaCondition>),
    /// Disjunction.
    Or(Vec<MediaCondition>),
    /// A media feature leaf.
    Feature(MediaFeature),
    /// Grammatically valid future/unknown enclosed syntax, evaluating to unknown.
    GeneralEnclosed,
}

impl MediaCondition {
    /// Evaluates this condition in three-valued logic.
    ///
    /// Spec: W3C Media Queries Level 4 §3.1.
    #[must_use]
    pub fn evaluate(&self, env: &MediaEnvironment) -> Kleene {
        match self {
            Self::Not(inner) => inner.evaluate(env).not(),
            Self::And(parts) => parts
                .iter()
                .fold(Kleene::True, |acc, part| acc.and(part.evaluate(env))),
            Self::Or(parts) => parts
                .iter()
                .fold(Kleene::False, |acc, part| acc.or(part.evaluate(env))),
            Self::Feature(feature) => evaluate_media_feature(feature, env),
            Self::GeneralEnclosed => Kleene::Unknown,
        }
    }
}

/// One entry in a media query list.
///
/// Spec: W3C Media Queries Level 4 §3.
#[derive(Debug, Clone, PartialEq)]
pub enum MediaQuery {
    /// Condition-only query such as `(width >= 40em)`.
    Condition(MediaCondition),
    /// Type query such as `screen and (color)` or `not print`.
    Type {
        /// Optional query modifier.
        modifier: Option<MediaQueryModifier>,
        /// Lowercase media type.
        media_type: String,
        /// Optional `and` condition.
        condition: Option<MediaCondition>,
    },
    /// Parser error recovery result `not all` (Media Queries 4 §3.2).
    NeverMatching,
}

impl MediaQuery {
    /// Evaluates this query in a two-valued `@media` context.
    #[must_use]
    pub fn matches(&self, env: &MediaEnvironment) -> bool {
        match self {
            Self::Condition(condition) => condition.evaluate(env).to_bool(),
            Self::Type {
                modifier,
                media_type,
                condition,
            } => {
                let type_matches = media_type == "all" || media_type.as_str() == env.media_type;
                let condition_matches = condition
                    .as_ref()
                    .map_or(Kleene::True, |condition| condition.evaluate(env));
                let mut result = Kleene::from_bool(type_matches).and(condition_matches);
                if matches!(modifier, Some(MediaQueryModifier::Not)) {
                    result = result.not();
                }
                result.to_bool()
            }
            Self::NeverMatching => false,
        }
    }
}

impl Kleene {
    const fn from_bool(value: bool) -> Self {
        if value { Self::True } else { Self::False }
    }
}

/// Parsed media query list.
///
/// Spec: W3C Media Queries Level 4 §3 (`<media-query-list>`).
#[derive(Debug, Clone, PartialEq)]
pub struct MediaQueryList {
    /// Queries in source order.
    pub queries: Vec<MediaQuery>,
}

impl MediaQueryList {
    /// Matches if any query matches; an empty media query list matches everything.
    #[must_use]
    pub fn matches(&self, env: &MediaEnvironment) -> bool {
        self.queries.is_empty() || self.queries.iter().any(|query| query.matches(env))
    }
}

/// User-agent/device environment consumed by media query evaluation.
///
/// The embedder owns these facts; style calculation never guesses or clamps them.
#[derive(Debug, Clone, PartialEq)]
pub struct MediaEnvironment {
    /// Active media type (`screen`, `print`, or another embedder-defined type).
    pub media_type: String,
    /// Layout viewport width in CSS pixels.
    pub width: f64,
    /// Layout viewport height in CSS pixels.
    pub height: f64,
    /// Device screen width in CSS pixels.
    pub device_width: f64,
    /// Device screen height in CSS pixels.
    pub device_height: f64,
    /// Device resolution in dots per CSS pixel.
    pub resolution_dppx: f64,
    /// `scan` feature value (`interlace` or `progressive`); `None` if not applicable.
    pub scan: Option<String>,
    /// Whether the display is grid-based.
    pub grid: bool,
    /// `update` feature value (`none`, `slow`, `fast`).
    pub update: String,
    /// `overflow-block` feature value (`none`, `scroll`, `optional-paged`, `paged`).
    pub overflow_block: String,
    /// `overflow-inline` feature value (`none`, `scroll`).
    pub overflow_inline: String,
    /// Bits per color component.
    pub color_bits: u32,
    /// Number of palette entries (`0` when not paletted).
    pub color_index: u32,
    /// Bits per monochrome pixel (`0` for color displays).
    pub monochrome_bits: u32,
    /// `color-gamut` value (`srgb`, `p3`, `rec2020`).
    pub color_gamut: String,
    /// Primary pointer quality (`none`, `coarse`, `fine`).
    pub pointer: String,
    /// Primary hover capability (`none`, `hover`).
    pub hover: String,
    /// Any-pointer quality (`none`, `coarse`, `fine`).
    pub any_pointer: String,
    /// Any-hover capability (`none`, `hover`).
    pub any_hover: String,
    /// Preferred color scheme (`light` or `dark`).
    pub prefers_color_scheme: String,
    /// `prefers-reduced-motion` (`no-preference` or `reduce`).
    pub prefers_reduced_motion: String,
    /// `prefers-contrast` (`no-preference`, `less`, `more`, `custom`).
    pub prefers_contrast: String,
    /// `prefers-reduced-transparency` (`no-preference` or `reduce`).
    pub prefers_reduced_transparency: String,
    /// `prefers-reduced-data` (`no-preference` or `reduce`).
    pub prefers_reduced_data: String,
    /// `forced-colors` (`none` or `active`).
    pub forced_colors: String,
    /// `inverted-colors` (`none` or `inverted`).
    pub inverted_colors: String,
    /// `scripting` (`none`, `initial-only`, `enabled`).
    pub scripting: String,
    /// `display-mode` (`fullscreen`, `standalone`, `minimal-ui`, `browser`, `window-controls-overlay`).
    pub display_mode: String,
    /// `dynamic-range` (`standard` or `high`).
    pub dynamic_range: String,
    /// `video-dynamic-range` (`standard` or `high`).
    pub video_dynamic_range: String,
    /// Horizontal viewport segment count.
    pub horizontal_viewport_segments: u32,
    /// Vertical viewport segment count.
    pub vertical_viewport_segments: u32,
}

impl Default for MediaEnvironment {
    fn default() -> Self {
        Self {
            media_type: "screen".to_owned(),
            width: 1280.0,
            height: 720.0,
            device_width: 1280.0,
            device_height: 720.0,
            resolution_dppx: 1.0,
            scan: Some("progressive".to_owned()),
            grid: false,
            update: "fast".to_owned(),
            overflow_block: "scroll".to_owned(),
            overflow_inline: "scroll".to_owned(),
            color_bits: 8,
            color_index: 0,
            monochrome_bits: 0,
            color_gamut: "srgb".to_owned(),
            pointer: "fine".to_owned(),
            hover: "hover".to_owned(),
            any_pointer: "fine".to_owned(),
            any_hover: "hover".to_owned(),
            prefers_color_scheme: "light".to_owned(),
            prefers_reduced_motion: "no-preference".to_owned(),
            prefers_contrast: "no-preference".to_owned(),
            prefers_reduced_transparency: "no-preference".to_owned(),
            prefers_reduced_data: "no-preference".to_owned(),
            forced_colors: "none".to_owned(),
            inverted_colors: "none".to_owned(),
            scripting: "enabled".to_owned(),
            display_mode: "browser".to_owned(),
            dynamic_range: "standard".to_owned(),
            video_dynamic_range: "standard".to_owned(),
            horizontal_viewport_segments: 1,
            vertical_viewport_segments: 1,
        }
    }
}

/// Parses a media query list, applying Media Queries Level 4 error recovery query-by-query.
///
/// Invalid queries become `not all`; the rest of the comma-separated list remains intact.
///
/// Spec: W3C Media Queries Level 4 §3 and §3.2.
#[must_use]
pub fn parse_media_query_list(values: &[ComponentValue]) -> MediaQueryList {
    if trim_whitespace_slice(values).is_empty() {
        return MediaQueryList {
            queries: Vec::new(),
        };
    }
    let queries = split_top_level_commas(values)
        .iter()
        .map(|part| parse_single_media_query(part).unwrap_or(MediaQuery::NeverMatching))
        .collect();
    MediaQueryList { queries }
}

fn parse_single_media_query(values: &[ComponentValue]) -> Option<MediaQuery> {
    let values = trim_whitespace_slice(values);
    if values.is_empty() {
        return None;
    }
    let mut parser = MediaParser::new(values);
    parser.skip_ws();

    if parser.eat_keyword("only") {
        return parse_media_type_query(&mut parser, Some(MediaQueryModifier::Only));
    }

    if parser.peek_keyword("not") {
        let after_not = parser.position_after_keyword("not")?;
        let mut lookahead = parser.clone_at(after_not);
        lookahead.skip_ws();
        if matches!(
            lookahead.peek(),
            Some(ComponentValue::PreservedToken(Token::Ident(_)))
        ) {
            return parse_media_type_query(&mut parser, Some(MediaQueryModifier::Not));
        }
    }

    if matches!(
        parser.peek(),
        Some(ComponentValue::PreservedToken(Token::Ident(_)))
    ) {
        // A leading ident that is not part of a `not/only` modifier is a media type query.
        return parse_media_type_query(&mut parser, None);
    }

    let condition = parser.parse_condition(true)?;
    parser.skip_ws();
    if parser.is_eof() {
        Some(MediaQuery::Condition(condition))
    } else {
        None
    }
}

fn parse_media_type_query(
    parser: &mut MediaParser<'_>,
    modifier: Option<MediaQueryModifier>,
) -> Option<MediaQuery> {
    // Consume `not` if it was not already consumed by the caller; `only` has no effect
    // in conforming modern UAs (Media Queries 4 §3.1).
    if matches!(modifier, Some(MediaQueryModifier::Not)) && !parser.eat_keyword("not") {
        return None;
    }
    parser.skip_ws();
    let media_type = parser.consume_ident()?.to_ascii_lowercase();
    if matches!(media_type.as_str(), "not" | "and" | "or" | "only" | "layer") {
        return None;
    }
    parser.skip_ws();
    let condition = if parser.eat_keyword("and") {
        parser.skip_ws();
        Some(parser.parse_condition(false)?)
    } else {
        None
    };
    parser.skip_ws();
    if !parser.is_eof() {
        return None;
    }
    Some(MediaQuery::Type {
        modifier,
        media_type,
        condition,
    })
}

#[derive(Clone, Copy)]
struct MediaParser<'a> {
    values: &'a [ComponentValue],
    pos: usize,
}

impl<'a> MediaParser<'a> {
    const fn new(values: &'a [ComponentValue]) -> Self {
        Self { values, pos: 0 }
    }

    fn clone_at(&self, pos: usize) -> Self {
        Self {
            values: self.values,
            pos,
        }
    }

    fn peek(&self) -> Option<&'a ComponentValue> {
        self.values.get(self.pos)
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.values.len()
    }

    fn skip_ws(&mut self) {
        while matches!(
            self.peek(),
            Some(ComponentValue::PreservedToken(Token::Whitespace))
        ) {
            self.pos += 1;
        }
    }

    fn ident_at(&self, pos: usize) -> Option<&'a str> {
        match self.values.get(pos) {
            Some(ComponentValue::PreservedToken(Token::Ident(ident))) => Some(ident),
            _ => None,
        }
    }

    fn peek_keyword(&self, keyword: &str) -> bool {
        self.ident_at(self.pos)
            .is_some_and(|ident| ident.eq_ignore_ascii_case(keyword))
    }

    fn eat_keyword(&mut self, keyword: &str) -> bool {
        self.skip_ws();
        if self.peek_keyword(keyword) {
            self.pos += 1;
            return true;
        }
        false
    }

    fn position_after_keyword(&self, keyword: &str) -> Option<usize> {
        if self.peek_keyword(keyword) {
            Some(self.pos + 1)
        } else {
            None
        }
    }

    fn consume_ident(&mut self) -> Option<&'a str> {
        self.skip_ws();
        let ident = self.ident_at(self.pos)?;
        self.pos += 1;
        Some(ident)
    }

    fn parse_condition(&mut self, allow_or: bool) -> Option<MediaCondition> {
        self.skip_ws();
        if self.eat_keyword("not") {
            self.skip_ws();
            let inner = self.parse_in_parens()?;
            return Some(MediaCondition::Not(Box::new(inner)));
        }

        let first = self.parse_in_parens()?;
        self.skip_ws();
        if self.is_eof() {
            return Some(first);
        }

        let is_and = self.peek_keyword("and");
        let is_or = self.peek_keyword("or");
        if !is_and && !is_or {
            return None;
        }
        if is_or && !allow_or {
            return None;
        }

        let mut parts = vec![first];
        while if is_and {
            self.eat_keyword("and")
        } else {
            self.eat_keyword("or")
        } {
            self.skip_ws();
            parts.push(self.parse_in_parens()?);
            self.skip_ws();
            if self.is_eof() {
                break;
            }
            let same = if is_and {
                self.peek_keyword("and")
            } else {
                self.peek_keyword("or")
            };
            if !same {
                // Mixing `and`/`or` without parentheses is grammatically invalid.
                if self.peek_keyword("and") || self.peek_keyword("or") {
                    return None;
                }
                break;
            }
        }
        if is_and {
            Some(MediaCondition::And(parts))
        } else {
            Some(MediaCondition::Or(parts))
        }
    }

    fn parse_in_parens(&mut self) -> Option<MediaCondition> {
        self.skip_ws();
        let Some(ComponentValue::SimpleBlock {
            kind: BlockKind::Paren,
            value,
        }) = self.peek()
        else {
            return None;
        };
        let inner_values = value.clone();
        self.pos += 1;

        if trim_whitespace_slice(&inner_values).is_empty() {
            return Some(MediaCondition::GeneralEnclosed);
        }

        let mut nested = MediaParser::new(&inner_values);
        if let Some(condition) = nested.parse_condition(true) {
            nested.skip_ws();
            if nested.is_eof() {
                return Some(condition);
            }
        }

        if let Some(feature) = parse_media_feature(&inner_values) {
            return Some(MediaCondition::Feature(feature));
        }

        // `<general-enclosed>` is deliberately narrower than "anything unknown": inside the
        // outer parentheses it must be either a function token or another parenthesized block.
        // Other malformed content invalidates this media query (and then becomes `not all`).
        let trimmed = trim_whitespace_slice(&inner_values);
        if matches!(
            trimmed.first(),
            Some(
                ComponentValue::Function { .. }
                    | ComponentValue::SimpleBlock {
                        kind: BlockKind::Paren,
                        ..
                    }
            )
        ) {
            Some(MediaCondition::GeneralEnclosed)
        } else {
            None
        }
    }
}

pub(crate) fn parse_media_feature(values: &[ComponentValue]) -> Option<MediaFeature> {
    let values = trim_whitespace_slice(values);
    let mut pos = 0;
    skip_ws_at(values, &mut pos);

    if pos >= values.len() {
        return None;
    }

    let first_is_ident = matches!(
        values.get(pos),
        Some(ComponentValue::PreservedToken(Token::Ident(_)))
    );
    if first_is_ident {
        let name_start = pos;
        let name = token_ident(values.get(pos)?)?.to_ascii_lowercase();
        pos += 1;
        skip_ws_at(values, &mut pos);
        if pos == values.len() {
            return Some(MediaFeature::Boolean { name });
        }
        if matches!(
            values.get(pos),
            Some(ComponentValue::PreservedToken(Token::Colon))
        ) {
            pos += 1;
            let (value, next) = parse_media_value_at(values, pos)?;
            pos = next;
            skip_ws_at(values, &mut pos);
            if pos == values.len() {
                return Some(MediaFeature::Plain { name, value });
            }
            return None;
        }
        if let Some((comparison, after_cmp)) = parse_media_comparison_at(values, pos) {
            let (value_after, next) = parse_media_value_at(values, after_cmp)?;
            pos = next;
            skip_ws_at(values, &mut pos);
            if pos != values.len() {
                return None;
            }
            debug_assert_eq!(name_start, 0);
            return Some(MediaFeature::Range {
                name,
                value_before: None,
                comparison,
                value_after,
                second: None,
            });
        }
        return None;
    }

    // Value-first range forms: `<value> <cmp> <name>` optionally followed by `<cmp> <value>`.
    let (first_value, next) = parse_media_value_at(values, pos)?;
    pos = next;
    skip_ws_at(values, &mut pos);
    let (first_cmp, after_cmp) = parse_media_comparison_at(values, pos)?;
    pos = after_cmp;
    skip_ws_at(values, &mut pos);
    let name = token_ident(values.get(pos)?)?.to_ascii_lowercase();
    pos += 1;
    skip_ws_at(values, &mut pos);
    if pos == values.len() {
        return Some(MediaFeature::Range {
            name,
            value_before: Some(first_value),
            comparison: first_cmp,
            value_after: MediaValue::Number(0.0),
            second: None,
        });
    }
    let (second_cmp, after_second_cmp) = parse_media_comparison_at(values, pos)?;
    if chained_comparison_direction(first_cmp) != chained_comparison_direction(second_cmp) {
        return None;
    }
    let (second_value, after_second_value) = parse_media_value_at(values, after_second_cmp)?;
    pos = after_second_value;
    skip_ws_at(values, &mut pos);
    if pos != values.len() {
        return None;
    }
    Some(MediaFeature::Range {
        name,
        value_before: Some(first_value),
        comparison: first_cmp,
        value_after: MediaValue::Number(0.0),
        second: Some((second_cmp, second_value)),
    })
}

fn chained_comparison_direction(comparison: MediaComparison) -> Option<bool> {
    match comparison {
        MediaComparison::Less | MediaComparison::LessEqual => Some(false),
        MediaComparison::Greater | MediaComparison::GreaterEqual => Some(true),
        MediaComparison::Equal => None,
    }
}

fn token_ident(value: &ComponentValue) -> Option<&str> {
    match value {
        ComponentValue::PreservedToken(Token::Ident(ident)) => Some(ident),
        _ => None,
    }
}

fn skip_ws_at(values: &[ComponentValue], pos: &mut usize) {
    while matches!(
        values.get(*pos),
        Some(ComponentValue::PreservedToken(Token::Whitespace))
    ) {
        *pos += 1;
    }
}

fn parse_media_comparison_at(
    values: &[ComponentValue],
    start: usize,
) -> Option<(MediaComparison, usize)> {
    let mut pos = start;
    skip_ws_at(values, &mut pos);
    let first = match values.get(pos) {
        Some(ComponentValue::PreservedToken(Token::Delim('<'))) => MediaComparison::Less,
        Some(ComponentValue::PreservedToken(Token::Delim('>'))) => MediaComparison::Greater,
        Some(ComponentValue::PreservedToken(Token::Delim('='))) => {
            return Some((MediaComparison::Equal, pos + 1));
        }
        _ => return None,
    };
    pos += 1;
    let comparison = if matches!(
        values.get(pos),
        Some(ComponentValue::PreservedToken(Token::Delim('=')))
    ) {
        pos += 1;
        match first {
            MediaComparison::Less => MediaComparison::LessEqual,
            MediaComparison::Greater => MediaComparison::GreaterEqual,
            _ => first,
        }
    } else {
        first
    };
    Some((comparison, pos))
}

fn parse_media_value_at(values: &[ComponentValue], start: usize) -> Option<(MediaValue, usize)> {
    let mut pos = start;
    skip_ws_at(values, &mut pos);
    let value = match values.get(pos)? {
        ComponentValue::PreservedToken(Token::Number { value, .. }) => {
            let number = *value;
            pos += 1;
            // Ratios are component-token sequences `number / number` in CSS tokenization.
            let save = pos;
            skip_ws_at(values, &mut pos);
            if matches!(
                values.get(pos),
                Some(ComponentValue::PreservedToken(Token::Delim('/')))
            ) {
                pos += 1;
                skip_ws_at(values, &mut pos);
                if let Some(ComponentValue::PreservedToken(Token::Number {
                    value: denominator,
                    ..
                })) = values.get(pos)
                {
                    pos += 1;
                    MediaValue::Ratio(number, *denominator)
                } else {
                    pos = save;
                    MediaValue::Number(number)
                }
            } else {
                pos = save;
                MediaValue::Number(number)
            }
        }
        ComponentValue::PreservedToken(Token::Dimension { value, unit, .. }) => {
            pos += 1;
            MediaValue::Dimension(*value, unit.to_ascii_lowercase())
        }
        ComponentValue::PreservedToken(Token::Ident(ident)) => {
            pos += 1;
            MediaValue::Ident(ident.to_ascii_lowercase())
        }
        ComponentValue::Function { name, value } if is_math_function_name(name) => {
            // Spec: Media Queries 4 §1.3 & CSS Values 4 §10 — math functions are valid
            // `<mf-value>` terms; relative font units resolve against initial values.
            let expr = CalcExpr::parse_function(name, value).ok()?;
            let resolved = match expr.calc_type().ok()? {
                CalcType::Length => {
                    let px = expr.resolve_length(&ValueContext::default())?;
                    px.is_finite()
                        .then(|| MediaValue::Dimension(px, "px".to_owned()))?
                }
                CalcType::Number => {
                    let number = expr.resolve_number()?;
                    number.is_finite().then_some(MediaValue::Number(number))?
                }
                _ => return None,
            };
            pos += 1;
            resolved
        }
        _ => return None,
    };
    Some((value, pos))
}

/// Ordered color-gamut capability rank (Media Queries 4 §5.4).
fn gamut_rank(gamut: &str) -> u8 {
    match gamut {
        "srgb" => 1,
        "p3" => 2,
        "rec2020" => 3,
        _ => 0,
    }
}

/// Evaluates one media feature leaf.
///
/// Spec: W3C Media Queries Level 4 §2.4 and §4–§7.
#[must_use]
pub fn evaluate_media_feature(feature: &MediaFeature, env: &MediaEnvironment) -> Kleene {
    match feature {
        MediaFeature::Boolean { name } => evaluate_boolean_feature(name, env),
        MediaFeature::Plain { name, value } => evaluate_plain_feature(name, value, env),
        MediaFeature::Range {
            name,
            value_before,
            comparison,
            value_after,
            second,
        } => evaluate_range_feature(
            name,
            value_before.as_ref(),
            *comparison,
            value_after,
            second.as_ref(),
            env,
        ),
    }
}

fn evaluate_boolean_feature(name: &str, env: &MediaEnvironment) -> Kleene {
    let Some(base) = strip_range_prefix(name).map_or(Some(name), |_| None) else {
        return Kleene::False;
    };
    match feature_kind(base) {
        FeatureKind::Length
        | FeatureKind::Number
        | FeatureKind::Ratio
        | FeatureKind::Resolution => feature_number(base, env)
            .map_or(Kleene::Unknown, |value| Kleene::from_bool(value != 0.0)),
        FeatureKind::Discrete => feature_discrete_value(base, env)
            .map_or(Kleene::Unknown, |value| Kleene::from_bool(value != "none")),
        FeatureKind::Unknown => Kleene::Unknown,
    }
}

fn evaluate_plain_feature(name: &str, value: &MediaValue, env: &MediaEnvironment) -> Kleene {
    if let Some(prefix) = strip_range_prefix(name) {
        let base = &name[prefix.len()..];
        if !is_range_feature(base) {
            return Kleene::False;
        }
        let Some(actual) = feature_number(base, env) else {
            return Kleene::Unknown;
        };
        let Some(expected) = query_number(base, value) else {
            return Kleene::False;
        };
        let result = if prefix == "min-" {
            actual >= expected
        } else {
            actual <= expected
        };
        return Kleene::from_bool(result);
    }

    match feature_kind(name) {
        FeatureKind::Discrete => {
            let Some(actual) = feature_discrete_value(name, env) else {
                return Kleene::Unknown;
            };
            let MediaValue::Ident(expected) = value else {
                return Kleene::False;
            };
            if name == "color-gamut" {
                // Media Queries 4 §5.4: gamuts form an ordered capability chain
                // srgb < p3 < rec2020; a wider display supports every narrower gamut.
                return Kleene::from_bool(gamut_rank(actual) >= gamut_rank(expected));
            }
            Kleene::from_bool(actual.eq_ignore_ascii_case(expected))
        }
        FeatureKind::Length
        | FeatureKind::Number
        | FeatureKind::Ratio
        | FeatureKind::Resolution => {
            let Some(actual) = feature_number(name, env) else {
                return Kleene::Unknown;
            };
            let Some(expected) = query_number(name, value) else {
                return Kleene::False;
            };
            Kleene::from_bool(compare_f64(actual, expected) == Ordering::Equal)
        }
        FeatureKind::Unknown => Kleene::Unknown,
    }
}

fn evaluate_range_feature(
    name: &str,
    value_before: Option<&MediaValue>,
    comparison: MediaComparison,
    value_after: &MediaValue,
    second: Option<&(MediaComparison, MediaValue)>,
    env: &MediaEnvironment,
) -> Kleene {
    if strip_range_prefix(name).is_some() || !is_range_feature(name) {
        return Kleene::False;
    }
    let Some(actual) = feature_number(name, env) else {
        return Kleene::Unknown;
    };

    if let Some((second_comparison, second_value)) = second {
        // Canonical chained form is `value cmp feature cmp value`.
        let Some(before) = value_before else {
            return Kleene::False;
        };
        let Some(lower) = query_number(name, before) else {
            return Kleene::False;
        };
        let Some(upper) = query_number(name, second_value) else {
            return Kleene::False;
        };
        let first_ok = evaluate_ordering(compare_f64(lower, actual), comparison);
        let second_ok = evaluate_ordering(compare_f64(actual, upper), *second_comparison);
        return Kleene::from_bool(first_ok && second_ok);
    }

    if let Some(before) = value_before {
        let Some(expected) = query_number(name, before) else {
            return Kleene::False;
        };
        // `value cmp feature` is equivalent to `feature reverse(cmp) value`.
        return Kleene::from_bool(evaluate_ordering(
            compare_f64(actual, expected),
            comparison.reverse(),
        ));
    }

    let Some(expected) = query_number(name, value_after) else {
        return Kleene::False;
    };
    Kleene::from_bool(evaluate_ordering(compare_f64(actual, expected), comparison))
}

fn evaluate_ordering(ordering: Ordering, comparison: MediaComparison) -> bool {
    match comparison {
        MediaComparison::Less => ordering == Ordering::Less,
        MediaComparison::LessEqual => ordering != Ordering::Greater,
        MediaComparison::Greater => ordering == Ordering::Greater,
        MediaComparison::GreaterEqual => ordering != Ordering::Less,
        MediaComparison::Equal => ordering == Ordering::Equal,
    }
}

fn compare_f64(lhs: f64, rhs: f64) -> Ordering {
    lhs.partial_cmp(&rhs).unwrap_or(Ordering::Greater)
}

fn strip_range_prefix(name: &str) -> Option<&'static str> {
    if name.starts_with("min-") {
        Some("min-")
    } else if name.starts_with("max-") {
        Some("max-")
    } else {
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FeatureKind {
    Length,
    Number,
    Ratio,
    Resolution,
    Discrete,
    Unknown,
}

fn feature_kind(name: &str) -> FeatureKind {
    match name {
        "width" | "height" | "device-width" | "device-height" => FeatureKind::Length,
        "aspect-ratio" | "device-aspect-ratio" => FeatureKind::Ratio,
        "resolution" => FeatureKind::Resolution,
        "color"
        | "color-index"
        | "monochrome"
        | "grid"
        | "horizontal-viewport-segments"
        | "vertical-viewport-segments" => FeatureKind::Number,
        "orientation"
        | "scan"
        | "update"
        | "overflow-block"
        | "overflow-inline"
        | "color-gamut"
        | "pointer"
        | "hover"
        | "any-pointer"
        | "any-hover"
        | "prefers-color-scheme"
        | "prefers-reduced-motion"
        | "prefers-contrast"
        | "prefers-reduced-transparency"
        | "prefers-reduced-data"
        | "forced-colors"
        | "inverted-colors"
        | "scripting"
        | "display-mode"
        | "dynamic-range"
        | "video-dynamic-range" => FeatureKind::Discrete,
        _ => FeatureKind::Unknown,
    }
}

fn is_range_feature(name: &str) -> bool {
    // Media Queries 4 §2.4: only continuous range-type features accept range syntax.
    // `grid` is an `<mq-boolean>` — numerically typed for plain comparison but discrete in
    // kind — so `(grid >= 0)` is invalid rather than trivially true.
    if name == "grid" {
        return false;
    }
    matches!(
        feature_kind(name),
        FeatureKind::Length | FeatureKind::Number | FeatureKind::Ratio | FeatureKind::Resolution
    )
}

fn feature_discrete_value<'a>(name: &str, env: &'a MediaEnvironment) -> Option<&'a str> {
    match name {
        "orientation" => {
            if env.height >= env.width {
                Some("portrait")
            } else {
                Some("landscape")
            }
        }
        "scan" => env.scan.as_deref(),
        "update" => Some(&env.update),
        "overflow-block" => Some(&env.overflow_block),
        "overflow-inline" => Some(&env.overflow_inline),
        "color-gamut" => Some(&env.color_gamut),
        "pointer" => Some(&env.pointer),
        "hover" => Some(&env.hover),
        "any-pointer" => Some(&env.any_pointer),
        "any-hover" => Some(&env.any_hover),
        "prefers-color-scheme" => Some(&env.prefers_color_scheme),
        "prefers-reduced-motion" => Some(&env.prefers_reduced_motion),
        "prefers-contrast" => Some(&env.prefers_contrast),
        "prefers-reduced-transparency" => Some(&env.prefers_reduced_transparency),
        "prefers-reduced-data" => Some(&env.prefers_reduced_data),
        "forced-colors" => Some(&env.forced_colors),
        "inverted-colors" => Some(&env.inverted_colors),
        "scripting" => Some(&env.scripting),
        "display-mode" => Some(&env.display_mode),
        "dynamic-range" => Some(&env.dynamic_range),
        "video-dynamic-range" => Some(&env.video_dynamic_range),
        _ => None,
    }
}

fn feature_number(name: &str, env: &MediaEnvironment) -> Option<f64> {
    match name {
        "width" => Some(env.width),
        "height" => Some(env.height),
        "device-width" => Some(env.device_width),
        "device-height" => Some(env.device_height),
        "aspect-ratio" => nonzero_ratio(env.width, env.height),
        "device-aspect-ratio" => nonzero_ratio(env.device_width, env.device_height),
        "resolution" => Some(env.resolution_dppx),
        "color" => Some(f64::from(env.color_bits)),
        "color-index" => Some(f64::from(env.color_index)),
        "monochrome" => Some(f64::from(env.monochrome_bits)),
        // Media Queries 4 §2.5: grid is an `<mq-boolean>` numeric feature — 1 for grid
        // displays, 0 otherwise. `(grid)` boolean context tests nonzero; `(grid: 0)` compares.
        "grid" => Some(if env.grid { 1.0 } else { 0.0 }),
        "horizontal-viewport-segments" => Some(f64::from(env.horizontal_viewport_segments)),
        "vertical-viewport-segments" => Some(f64::from(env.vertical_viewport_segments)),
        _ => None,
    }
}

fn nonzero_ratio(width: f64, height: f64) -> Option<f64> {
    if height == 0.0 {
        None
    } else {
        Some(width / height)
    }
}

fn query_number(feature: &str, value: &MediaValue) -> Option<f64> {
    match feature_kind(feature) {
        FeatureKind::Length => match value {
            MediaValue::Dimension(number, unit) => {
                let unit = LengthUnit::from_ident(unit)?;
                // Media Queries 4 §1.3: relative units use initial values, never element styles.
                if let Some(px) = unit.to_px_absolute(*number) {
                    Some(px)
                } else {
                    match unit {
                        LengthUnit::Em | LengthUnit::Rem => Some(number * 16.0),
                        LengthUnit::Ex | LengthUnit::Ch => Some(number * 8.0),
                        LengthUnit::Cap => Some(number * 11.2),
                        LengthUnit::Lh | LengthUnit::Rlh => Some(number * 19.2),
                        _ => None,
                    }
                }
            }
            MediaValue::Number(number) if *number == 0.0 => Some(0.0),
            _ => None,
        },
        FeatureKind::Resolution => match value {
            MediaValue::Dimension(number, unit) => {
                let unit = ResolutionUnit::from_ident(unit)?;
                Some(match unit {
                    ResolutionUnit::Dpi => number / 96.0,
                    ResolutionUnit::Dpcm => number * (2.54 / 96.0),
                    ResolutionUnit::Dppx | ResolutionUnit::X => *number,
                })
            }
            _ => None,
        },
        FeatureKind::Ratio => match value {
            MediaValue::Ratio(numerator, denominator) if *denominator != 0.0 => {
                Some(numerator / denominator)
            }
            MediaValue::Number(number) => Some(*number),
            _ => None,
        },
        FeatureKind::Number => match value {
            MediaValue::Number(number) => Some(*number),
            MediaValue::Ratio(numerator, denominator) if *denominator != 0.0 => {
                Some(numerator / denominator)
            }
            _ => None,
        },
        FeatureKind::Discrete | FeatureKind::Unknown => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_component_values_str;

    fn parse(input: &str) -> MediaQueryList {
        parse_media_query_list(&parse_component_values_str(input))
    }

    #[test]
    fn evaluates_plain_min_max_and_boolean_media_features() {
        let env = MediaEnvironment {
            width: 800.0,
            height: 600.0,
            ..MediaEnvironment::default()
        };
        assert!(parse("screen and (min-width: 700px)").matches(&env));
        assert!(!parse("screen and (max-width: 700px)").matches(&env));
        assert!(parse("(width: 800px)").matches(&env));
        assert!(parse("(color)").matches(&env));
        assert!(parse("(orientation: landscape)").matches(&env));
    }

    #[test]
    fn evaluates_range_queries_in_both_directions_and_chains() {
        let env = MediaEnvironment {
            width: 800.0,
            height: 600.0,
            ..MediaEnvironment::default()
        };
        assert!(parse("(width >= 800px)").matches(&env));
        assert!(parse("(800px <= width)").matches(&env));
        assert!(parse("(400px < width < 900px)").matches(&env));
        assert!(!parse("(900px < width < 1000px)").matches(&env));
        assert!(parse("(aspect-ratio = 4/3)").matches(&env));
    }

    #[test]
    fn combines_media_conditions_with_strict_boolean_grammar() {
        let env = MediaEnvironment::default();
        assert!(parse("screen and (color) and (width > 1px)").matches(&env));
        assert!(parse("(monochrome) or (color)").matches(&env));
        assert_ne!(
            parse("not print").matches(&env),
            parse("print").matches(&env)
        );
        assert_eq!(parse("only screen and (color)").queries.len(), 1);
    }

    #[test]
    fn invalid_query_becomes_not_all_without_poisoning_list() {
        let list = parse("(example, all,), screen");
        assert_eq!(list.queries.len(), 2);
        assert!(matches!(list.queries[0], MediaQuery::NeverMatching));
        assert!(list.matches(&MediaEnvironment::default()));
    }

    #[test]
    fn general_enclosed_uses_kleene_unknown_logic() {
        let env = MediaEnvironment::default();
        assert!(!parse("(unknown-future(1))").matches(&env));
        assert!(parse("(color) or (unknown-future(1))").matches(&env));
        assert!(!parse("(monochrome) and (unknown-future(1))").matches(&env));
    }

    #[test]
    fn evaluates_user_preference_and_interaction_features() {
        let env = MediaEnvironment {
            prefers_color_scheme: "dark".to_owned(),
            prefers_reduced_motion: "reduce".to_owned(),
            pointer: "coarse".to_owned(),
            ..MediaEnvironment::default()
        };
        assert!(parse("(prefers-color-scheme: dark)").matches(&env));
        assert!(parse("(prefers-reduced-motion: reduce)").matches(&env));
        assert!(parse("(pointer: coarse)").matches(&env));
        assert!(!parse("(hover: none)").matches(&env));
    }
}

#[cfg(test)]
mod gamut_grid_tests {
    use super::*;

    fn parse(input: &str) -> MediaQueryList {
        parse_media_query_list(&crate::parser::parse_component_values_str(input))
    }

    #[test]
    fn grid_is_numeric_mq_boolean() {
        // Probe regression: `(grid)` must be false in a non-grid environment and `(grid: 0)`
        // must be true — grid is a numeric mq-boolean, not a discrete presence test.
        let env = MediaEnvironment::default();
        assert!(!parse("(grid)").matches(&env));
        assert!(parse("(grid: 0)").matches(&env));
        assert!(!parse("(grid: 1)").matches(&env));
        let grid_env = MediaEnvironment {
            grid: true,
            ..MediaEnvironment::default()
        };
        assert!(parse("(grid)").matches(&grid_env));
        assert!(parse("(grid: 1)").matches(&grid_env));
    }

    #[test]
    fn color_gamut_uses_ordered_capability_chain() {
        // Probe regression: a P3 display also supports srgb.
        let p3_env = MediaEnvironment {
            color_gamut: "p3".to_owned(),
            ..MediaEnvironment::default()
        };
        assert!(parse("(color-gamut: srgb)").matches(&p3_env));
        assert!(parse("(color-gamut: p3)").matches(&p3_env));
        assert!(!parse("(color-gamut: rec2020)").matches(&p3_env));
        let rec_env = MediaEnvironment {
            color_gamut: "rec2020".to_owned(),
            ..MediaEnvironment::default()
        };
        assert!(parse("(color-gamut: rec2020)").matches(&rec_env));
        assert!(parse("(color-gamut: p3)").matches(&rec_env));
        let srgb_env = MediaEnvironment::default();
        assert!(parse("(color-gamut: srgb)").matches(&srgb_env));
        assert!(!parse("(color-gamut: p3)").matches(&srgb_env));
    }
}

#[cfg(test)]
mod grid_range_tests {
    use super::*;

    fn parse(input: &str) -> MediaQueryList {
        parse_media_query_list(&crate::parser::parse_component_values_str(input))
    }

    #[test]
    fn grid_rejects_range_syntax_as_discrete_mq_boolean() {
        // Regression: `<mq-boolean>` features are numerically typed for plain comparison
        // but discrete in kind — range syntax is invalid per Media Queries 4 §2.4/§5.3.
        let env = MediaEnvironment::default();
        assert!(!parse("(grid >= 0)").matches(&env));
        assert!(!parse("(grid > 0)").matches(&env));
        assert!(!parse("(min-grid: 0)").matches(&env));
        // Plain and boolean contexts remain valid.
        assert!(parse("(grid: 0)").matches(&env));
    }

    #[test]
    fn math_functions_evaluate_in_media_queries() {
        // Spec: Media Queries 4 §1.3 & CSS Values 4 §10 — calc()/min()/max()/clamp()
        // resolve font-relative units against initial values (1rem = 16px).
        // `1rem * 2 + (15rem + 2rem) * 2 + 31rem` = 67rem = 1072px.
        let wide = MediaEnvironment {
            width: 1120.0,
            height: 760.0,
            ..MediaEnvironment::default()
        };
        let narrow = MediaEnvironment {
            width: 1000.0,
            height: 760.0,
            ..MediaEnvironment::default()
        };
        let query = parse("(width >= calc(1rem * 2 + (15rem + 2rem) * 2 + 31rem))");
        assert!(query.matches(&wide));
        assert!(!query.matches(&narrow));
        assert!(parse("(width < calc(1rem * 2 + (15rem + 2rem) * 2 + 31rem))").matches(&narrow));
        assert!(parse("(min-width: max(50rem, 900px))").matches(&wide));
        assert!(!parse("(min-width: max(80rem, 900px))").matches(&wide));
        assert!(parse("(width >= clamp(500px, 60rem, 1100px))").matches(&wide));
    }
}
