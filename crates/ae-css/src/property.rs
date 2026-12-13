//! `@property` custom property registrations: descriptor parsing, syntax string
//! definitions, and initial-value validation.
//!
//! Spec: CSS Properties and Values API Level 1 §2.1 (determining the registration),
//! §3 (the `@property` rule), §3.1–§3.3 (`syntax`, `inherits`, and `initial-value`
//! descriptors), §5–§5.4.4 (syntax strings: supported names, multipliers, the `|`
//! combinator, and the consume algorithms), CSS Values and Units Level 4 §4.2
//! (`<custom-ident>`), CSS Transforms Level 1 §14 and Level 2 (`<transform-function>`),
//! CSS Images Level 4 §2 (`<image>`), and CSS Color Level 4 §4 (`<color>`).
//!
//! Registrations follow the 2024 W3C Working Draft: `syntax` and `inherits` are required,
//! and a non-universal syntax additionally requires a matching, computationally
//! independent `initial-value`. A rule that violates those conditions is invalid and
//! must be ignored as a whole. Unknown descriptors are ignored and do not invalidate
//! the rule.
//!
//! Initial values are matched against the registered syntax using the crate's typed
//! value parsers. `<image>` values are checked structurally (the value must be a
//! `<url>` or a known image function); `<transform-function>` values additionally check
//! each function's argument arity and argument kinds, but neither branch recurses into
//! the full image/transform argument grammar.

use std::fmt;

use crate::parser::{
    ComponentValue, RawDeclaration, split_top_level_commas, trim_whitespace_slice,
};
use crate::tokenizer::{Token, tokenize};
use crate::values::{
    CalcExpr, CalcType, LengthPercentage, LengthUnit, parse_angle, parse_length, parse_resolution,
    parse_time,
};

/// Supported syntax component data type names.
///
/// Spec: CSS Properties and Values API Level 1 §5.1 (supported names). Names are
/// matched codepoint-wise, so `<Length>` is not a supported name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SyntaxDataType {
    /// `<length>`.
    Length,
    /// `<number>`.
    Number,
    /// `<percentage>`.
    Percentage,
    /// `<length-percentage>`.
    LengthPercentage,
    /// `<color>`.
    Color,
    /// `<image>`.
    Image,
    /// `<url>`.
    Url,
    /// `<integer>`.
    Integer,
    /// `<angle>`.
    Angle,
    /// `<time>`.
    Time,
    /// `<resolution>`.
    Resolution,
    /// `<transform-function>`.
    TransformFunction,
    /// `<transform-list>`, a pre-multiplied `<transform-function>+`.
    TransformList,
    /// `<custom-ident>`.
    CustomIdent,
    /// `<string>`.
    String,
}

impl SyntaxDataType {
    /// Resolves a data type name without angle brackets.
    ///
    /// Spec: CSS Properties and Values API Level 1 §5.4.4 (consume a data type name).
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "length" => Some(Self::Length),
            "number" => Some(Self::Number),
            "percentage" => Some(Self::Percentage),
            "length-percentage" => Some(Self::LengthPercentage),
            "color" => Some(Self::Color),
            "image" => Some(Self::Image),
            "url" => Some(Self::Url),
            "integer" => Some(Self::Integer),
            "angle" => Some(Self::Angle),
            "time" => Some(Self::Time),
            "resolution" => Some(Self::Resolution),
            "transform-function" => Some(Self::TransformFunction),
            "transform-list" => Some(Self::TransformList),
            "custom-ident" => Some(Self::CustomIdent),
            "string" => Some(Self::String),
            _ => None,
        }
    }

    /// Returns the data type name including angle brackets.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Length => "<length>",
            Self::Number => "<number>",
            Self::Percentage => "<percentage>",
            Self::LengthPercentage => "<length-percentage>",
            Self::Color => "<color>",
            Self::Image => "<image>",
            Self::Url => "<url>",
            Self::Integer => "<integer>",
            Self::Angle => "<angle>",
            Self::Time => "<time>",
            Self::Resolution => "<resolution>",
            Self::TransformFunction => "<transform-function>",
            Self::TransformList => "<transform-list>",
            Self::CustomIdent => "<custom-ident>",
            Self::String => "<string>",
        }
    }

    /// Whether this is a pre-multiplied data type name.
    ///
    /// Spec: CSS Properties and Values API Level 1 §5.2 — pre-multiplied names such as
    /// `<transform-list>` already carry a `+` multiplier and cannot be multiplied again.
    #[must_use]
    pub const fn is_premultiplied(self) -> bool {
        matches!(self, Self::TransformList)
    }
}

/// A multiplier immediately following a syntax component name.
///
/// Spec: CSS Properties and Values API Level 1 §5.2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SyntaxMultiplier {
    /// No multiplier: exactly one value.
    Single,
    /// `+`: a space-separated list of values.
    SpaceSeparated,
    /// `#`: a comma-separated list of values.
    CommaSeparated,
}

/// One syntax component name: either a data type or a literal `<custom-ident>`.
///
/// Spec: CSS Properties and Values API Level 1 §5.1 (supported names).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SyntaxComponentName {
    /// A bracketed data type name such as `<length>`.
    DataType(SyntaxDataType),
    /// A literal identifier matched codepoint-wise (`big`, `Red`).
    Ident(String),
}

/// One syntax component: a name plus an optional multiplier.
///
/// Spec: CSS Properties and Values API Level 1 §5.4.1 (definitions).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SyntaxComponent {
    /// Component name or data type.
    pub name: SyntaxComponentName,
    /// List multiplier.
    pub multiplier: SyntaxMultiplier,
}

/// A parsed syntax definition: either the universal `*` or a `|`-separated component list.
///
/// Spec: CSS Properties and Values API Level 1 §5 (syntax strings).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum PropertySyntax {
    /// The universal syntax definition `*`, accepting any token stream.
    Universal,
    /// One or more syntax components, matched in order.
    Components(Vec<SyntaxComponent>),
}

impl PropertySyntax {
    /// Consumes a syntax definition from a descriptor string.
    ///
    /// Spec: CSS Properties and Values API Level 1 §5.4.2 (consume a syntax definition),
    /// §5.4.3 (consume a syntax component), and §5.4.4 (consume a data type name).
    ///
    /// # Errors
    /// Returns [`PropertySyntaxError`] when the string is empty, names an unsupported
    /// data type, misplaces a multiplier or `|`, or contains any other unexpected token.
    pub fn parse(input: &str) -> Result<Self, PropertySyntaxError> {
        let trimmed = input.trim_matches(|character: char| character.is_ascii_whitespace());
        if trimmed.is_empty() {
            return Err(PropertySyntaxError::Empty);
        }
        // Comments are not whitespace inside a syntax string; the spec's consume
        // algorithm only skips whitespace, so `/* ... */` is an unexpected code point.
        if trimmed.contains("/*") {
            return Err(PropertySyntaxError::UnexpectedComment);
        }
        if trimmed == "*" {
            return Ok(Self::Universal);
        }
        let tokens = tokenize(trimmed)
            .into_iter()
            .filter(|token| !matches!(token, Token::Eof))
            .collect();
        let mut stream = SyntaxTokenStream::new(tokens);
        let mut components = Vec::new();
        loop {
            let component = stream.consume_component()?;
            components.push(component);
            stream.skip_whitespace();
            match stream.peek() {
                None => return Ok(Self::Components(components)),
                Some(Token::Delim('|')) => {
                    stream.advance();
                    stream.skip_whitespace();
                    if stream.peek().is_none() {
                        return Err(PropertySyntaxError::MissingComponent);
                    }
                }
                Some(token) => {
                    return Err(PropertySyntaxError::UnexpectedToken(describe_token(token)));
                }
            }
        }
    }

    /// Whether this is the universal syntax definition `*`.
    #[must_use]
    pub const fn is_universal(&self) -> bool {
        matches!(self, Self::Universal)
    }

    /// Whether a token stream parses according to this syntax definition.
    ///
    /// Spec: CSS Properties and Values API Level 1 §5.3 — with several components the
    /// value matches if any component, in source order, accepts it.
    #[must_use]
    pub fn matches(&self, value: &[ComponentValue]) -> bool {
        match self {
            Self::Universal => true,
            Self::Components(components) => {
                let trimmed = trim_whitespace_slice(value);
                components
                    .iter()
                    .any(|component| component.matches(trimmed))
            }
        }
    }
}

impl SyntaxComponent {
    fn matches(&self, value: &[ComponentValue]) -> bool {
        match self.multiplier {
            SyntaxMultiplier::Single => matches_component_name(&self.name, value),
            SyntaxMultiplier::SpaceSeparated => {
                let groups = whitespace_groups(value);
                !groups.is_empty()
                    && groups
                        .iter()
                        .all(|group| matches_component_name(&self.name, group))
            }
            SyntaxMultiplier::CommaSeparated => {
                let parts = split_top_level_commas(value);
                !parts.is_empty()
                    && parts.iter().all(|part| {
                        let part = trim_whitespace_slice(part);
                        !part.is_empty() && matches_component_name(&self.name, part)
                    })
            }
        }
    }
}

impl fmt::Display for PropertySyntax {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Universal => formatter.write_str("*"),
            Self::Components(components) => {
                for (index, component) in components.iter().enumerate() {
                    if index > 0 {
                        formatter.write_str(" | ")?;
                    }
                    match &component.name {
                        SyntaxComponentName::DataType(data_type) => {
                            formatter.write_str(data_type.as_str())?;
                        }
                        SyntaxComponentName::Ident(ident) => formatter.write_str(ident)?,
                    }
                    match component.multiplier {
                        SyntaxMultiplier::Single => {}
                        SyntaxMultiplier::SpaceSeparated => formatter.write_str("+")?,
                        SyntaxMultiplier::CommaSeparated => formatter.write_str("#")?,
                    }
                }
                Ok(())
            }
        }
    }
}

/// Error produced while consuming a syntax string.
///
/// Spec: CSS Properties and Values API Level 1 §5.4.2–§5.4.4.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PropertySyntaxError {
    /// The descriptor string contains only whitespace.
    Empty,
    /// A comment appeared between syntax components.
    UnexpectedComment,
    /// A component name is missing after a `|`.
    MissingComponent,
    /// A token appeared where a component name, multiplier, `|`, or EOF was expected.
    UnexpectedToken(String),
    /// A `<` was not followed by an identifier and `>`.
    InvalidDataTypeName,
    /// A well-formed data type name is not one of the supported names.
    UnsupportedDataTypeName(String),
    /// A literal identifier is not a valid `<custom-ident>`.
    InvalidIdent(String),
    /// A `+` or `#` multiplier followed a pre-multiplied data type name.
    MultipliedPremultipliedName,
}

impl fmt::Display for PropertySyntaxError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => formatter.write_str("syntax string is empty"),
            Self::UnexpectedComment => {
                formatter.write_str("comments are not allowed inside a syntax string")
            }
            Self::MissingComponent => {
                formatter.write_str("syntax string is missing a component after `|`")
            }
            Self::UnexpectedToken(token) => {
                write!(formatter, "unexpected {token} in syntax string")
            }
            Self::InvalidDataTypeName => {
                formatter.write_str("data type name must be an identifier enclosed in `<` and `>`")
            }
            Self::UnsupportedDataTypeName(name) => {
                write!(formatter, "unsupported data type name `<{name}>`")
            }
            Self::InvalidIdent(ident) => {
                write!(formatter, "`{ident}` is not a valid syntax component name")
            }
            Self::MultipliedPremultipliedName => {
                formatter.write_str("a pre-multiplied data type name cannot take a multiplier")
            }
        }
    }
}

impl std::error::Error for PropertySyntaxError {}

/// A validated custom property registration from an `@property` rule.
///
/// Spec: CSS Properties and Values API Level 1 §2.1 (custom property registration).
#[derive(Debug, Clone, PartialEq)]
pub struct PropertyRegistration {
    /// Parsed syntax definition.
    pub syntax: PropertySyntax,
    /// The syntax descriptor string exactly as authored (unquoted), for CSSOM.
    pub syntax_text: String,
    /// Whether the registered property inherits.
    pub inherits: bool,
    /// Initial value token stream, validated against the syntax.
    pub initial_value: Option<Vec<ComponentValue>>,
    /// Descriptor names that were ignored as unknown.
    pub ignored_descriptors: Vec<String>,
}

/// Error produced when an `@property` descriptor list cannot form a valid registration.
///
/// Spec: CSS Properties and Values API Level 1 §3.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PropertyRuleError {
    /// The required `syntax` descriptor is missing.
    MissingSyntax,
    /// The `syntax` descriptor value is not a string.
    SyntaxNotString,
    /// The `syntax` descriptor string is not a valid syntax string.
    InvalidSyntax(PropertySyntaxError),
    /// The required `inherits` descriptor is missing.
    MissingInherits,
    /// The `inherits` descriptor is not exactly `true` or `false`.
    InvalidInherits,
    /// A non-universal syntax has no `initial-value`.
    MissingInitialValue,
    /// The `initial-value` does not parse according to the registered syntax.
    InvalidInitialValue,
    /// The `initial-value` depends on element state or custom properties.
    NotComputationallyIndependent,
}

impl fmt::Display for PropertyRuleError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingSyntax => {
                formatter.write_str("the required `syntax` descriptor is missing")
            }
            Self::SyntaxNotString => {
                formatter.write_str("the `syntax` descriptor value must be a string")
            }
            Self::InvalidSyntax(error) => write!(formatter, "invalid syntax string: {error}"),
            Self::MissingInherits => {
                formatter.write_str("the required `inherits` descriptor is missing")
            }
            Self::InvalidInherits => {
                formatter.write_str("the `inherits` descriptor must be `true` or `false`")
            }
            Self::MissingInitialValue => {
                formatter.write_str("a non-universal syntax requires an `initial-value` descriptor")
            }
            Self::InvalidInitialValue => {
                formatter.write_str("the `initial-value` does not match the registered syntax")
            }
            Self::NotComputationallyIndependent => {
                formatter.write_str("the `initial-value` is not computationally independent")
            }
        }
    }
}

impl std::error::Error for PropertyRuleError {}

/// Validates an `@property` descriptor list into a custom property registration.
///
/// The last declaration for a descriptor wins, as for normal CSS declarations. Unknown
/// descriptors are collected into [`PropertyRegistration::ignored_descriptors`] without
/// invalidating the rule.
///
/// Spec: CSS Properties and Values API Level 1 §3 (the `@property` rule), §3.1 (`syntax`),
/// §3.2 (`inherits`), and §3.3 (`initial-value`).
///
/// # Errors
/// Returns [`PropertyRuleError`] when a required descriptor is missing, a descriptor value
/// is invalid, the syntax string cannot be consumed, the initial value does not match the
/// syntax, or the initial value is not computationally independent.
pub fn parse_property_descriptors(
    declarations: &[RawDeclaration],
) -> Result<PropertyRegistration, PropertyRuleError> {
    let mut syntax_value = None;
    let mut inherits_value = None;
    let mut initial_value = None;
    let mut ignored_descriptors = Vec::new();
    for declaration in declarations {
        let name = declaration.name.to_ascii_lowercase();
        match name.as_str() {
            "syntax" => syntax_value = Some(declaration.value.clone()),
            "inherits" => inherits_value = Some(declaration.value.clone()),
            "initial-value" => initial_value = Some(declaration.value.clone()),
            _ => ignored_descriptors.push(name),
        }
    }
    // Descriptor values are validated after collection: as with normal declarations,
    // a later declaration for the same descriptor replaces an earlier invalid one.
    let syntax_text = parse_syntax_descriptor(
        syntax_value
            .as_deref()
            .ok_or(PropertyRuleError::MissingSyntax)?,
    )?;
    let syntax = PropertySyntax::parse(&syntax_text).map_err(PropertyRuleError::InvalidSyntax)?;
    let inherits = parse_inherits_descriptor(
        inherits_value
            .as_deref()
            .ok_or(PropertyRuleError::MissingInherits)?,
    )?;
    if !syntax.is_universal() {
        let initial = initial_value
            .as_ref()
            .ok_or(PropertyRuleError::MissingInitialValue)?;
        if !syntax.matches(initial) {
            return Err(PropertyRuleError::InvalidInitialValue);
        }
        if !is_computationally_independent(initial) {
            return Err(PropertyRuleError::NotComputationallyIndependent);
        }
    }
    Ok(PropertyRegistration {
        syntax,
        syntax_text,
        inherits,
        initial_value,
        ignored_descriptors,
    })
}

fn parse_syntax_descriptor(value: &[ComponentValue]) -> Result<String, PropertyRuleError> {
    match trim_whitespace_slice(value) {
        [ComponentValue::PreservedToken(Token::String(text))] => Ok(text.clone()),
        _ => Err(PropertyRuleError::SyntaxNotString),
    }
}

fn parse_inherits_descriptor(value: &[ComponentValue]) -> Result<bool, PropertyRuleError> {
    match trim_whitespace_slice(value) {
        [ComponentValue::PreservedToken(Token::Ident(ident))]
            if ident.eq_ignore_ascii_case("true") =>
        {
            Ok(true)
        }
        [ComponentValue::PreservedToken(Token::Ident(ident))]
            if ident.eq_ignore_ascii_case("false") =>
        {
            Ok(false)
        }
        _ => Err(PropertyRuleError::InvalidInherits),
    }
}

struct SyntaxTokenStream {
    tokens: Vec<Token>,
    position: usize,
}

impl SyntaxTokenStream {
    const fn new(tokens: Vec<Token>) -> Self {
        Self {
            tokens,
            position: 0,
        }
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.position)
    }

    fn advance(&mut self) -> Option<Token> {
        let token = self.tokens.get(self.position).cloned()?;
        self.position += 1;
        Some(token)
    }

    fn skip_whitespace(&mut self) {
        while matches!(self.peek(), Some(Token::Whitespace)) {
            self.position += 1;
        }
    }

    /// Spec: CSS Properties and Values API Level 1 §5.4.3.
    fn consume_component(&mut self) -> Result<SyntaxComponent, PropertySyntaxError> {
        self.skip_whitespace();
        let name = match self.advance() {
            Some(Token::Delim('<')) => self.consume_data_type_name()?,
            Some(Token::Ident(ident)) => {
                if is_excluded_custom_ident(&ident) {
                    return Err(PropertySyntaxError::InvalidIdent(ident));
                }
                SyntaxComponentName::Ident(ident)
            }
            Some(token) => {
                return Err(PropertySyntaxError::UnexpectedToken(describe_token(&token)));
            }
            None => return Err(PropertySyntaxError::MissingComponent),
        };
        let multiplier = match self.peek() {
            Some(Token::Delim('+')) => {
                self.advance();
                SyntaxMultiplier::SpaceSeparated
            }
            Some(Token::Delim('#')) => {
                self.advance();
                SyntaxMultiplier::CommaSeparated
            }
            _ => SyntaxMultiplier::Single,
        };
        if multiplier != SyntaxMultiplier::Single
            && matches!(
                &name,
                SyntaxComponentName::DataType(data_type) if data_type.is_premultiplied()
            )
        {
            return Err(PropertySyntaxError::MultipliedPremultipliedName);
        }
        Ok(SyntaxComponent { name, multiplier })
    }

    /// Spec: CSS Properties and Values API Level 1 §5.4.4.
    fn consume_data_type_name(&mut self) -> Result<SyntaxComponentName, PropertySyntaxError> {
        let Some(Token::Ident(ident)) = self.advance() else {
            return Err(PropertySyntaxError::InvalidDataTypeName);
        };
        if !matches!(self.advance(), Some(Token::Delim('>'))) {
            return Err(PropertySyntaxError::InvalidDataTypeName);
        }
        let data_type = SyntaxDataType::from_name(&ident)
            .ok_or(PropertySyntaxError::UnsupportedDataTypeName(ident))?;
        Ok(SyntaxComponentName::DataType(data_type))
    }
}

fn describe_token(token: &Token) -> String {
    match token {
        Token::Ident(ident) => format!("identifier `{ident}`"),
        Token::Delim(delimiter) => format!("delimiter `{delimiter}`"),
        Token::Whitespace => "whitespace".to_owned(),
        other => format!("token `{other:?}`"),
    }
}

fn matches_component_name(name: &SyntaxComponentName, value: &[ComponentValue]) -> bool {
    let trimmed = trim_whitespace_slice(value);
    match name {
        SyntaxComponentName::Ident(expected) => matches!(
            trimmed,
            [ComponentValue::PreservedToken(Token::Ident(actual))] if actual == expected
        ),
        SyntaxComponentName::DataType(SyntaxDataType::TransformList) => {
            transform_list_matches(trimmed)
        }
        SyntaxComponentName::DataType(data_type) => matches!(
            trimmed,
            [single] if data_type_matches(*data_type, single)
        ),
    }
}

fn data_type_matches(data_type: SyntaxDataType, value: &ComponentValue) -> bool {
    match data_type {
        SyntaxDataType::Length => parse_length(std::slice::from_ref(value)).is_ok(),
        SyntaxDataType::Number => number_matches(std::slice::from_ref(value)),
        SyntaxDataType::Percentage => percentage_matches(value),
        SyntaxDataType::LengthPercentage => {
            LengthPercentage::parse(std::slice::from_ref(value)).is_ok()
        }
        SyntaxDataType::Color => {
            crate::color::parse_color_from_values(std::slice::from_ref(value)).is_ok()
        }
        SyntaxDataType::Image => image_matches(value),
        SyntaxDataType::Url => url_matches(value),
        SyntaxDataType::Integer => integer_matches(value),
        SyntaxDataType::Angle => parse_angle(std::slice::from_ref(value)).is_ok(),
        SyntaxDataType::Time => parse_time(std::slice::from_ref(value)).is_ok(),
        SyntaxDataType::Resolution => parse_resolution(std::slice::from_ref(value)).is_ok(),
        SyntaxDataType::TransformFunction => transform_function_matches(value),
        SyntaxDataType::TransformList => false,
        SyntaxDataType::CustomIdent => custom_ident_matches(value),
        SyntaxDataType::String => matches!(value, ComponentValue::PreservedToken(Token::String(_))),
    }
}

/// Splits a token stream into whitespace-separated groups of non-whitespace values.
fn whitespace_groups(value: &[ComponentValue]) -> Vec<&[ComponentValue]> {
    let mut groups = Vec::new();
    let mut start = None;
    for (index, component) in value.iter().enumerate() {
        if matches!(component, ComponentValue::PreservedToken(Token::Whitespace)) {
            if let Some(group_start) = start.take() {
                groups.push(&value[group_start..index]);
            }
        } else if start.is_none() {
            start = Some(index);
        }
    }
    if let Some(group_start) = start {
        groups.push(&value[group_start..]);
    }
    groups
}

fn number_matches(value: &[ComponentValue]) -> bool {
    match trim_whitespace_slice(value) {
        [ComponentValue::PreservedToken(Token::Number { .. })] => true,
        [ComponentValue::Function { name, value }] => {
            calc_type_matches(name, value, CalcType::Number)
        }
        _ => false,
    }
}

fn percentage_matches(value: &ComponentValue) -> bool {
    match value {
        ComponentValue::PreservedToken(Token::Percentage { .. }) => true,
        ComponentValue::Function { name, value } => {
            calc_type_matches(name, value, CalcType::Percentage)
        }
        _ => false,
    }
}

fn integer_matches(value: &ComponentValue) -> bool {
    match value {
        ComponentValue::PreservedToken(Token::Number {
            int_value: Some(_), ..
        }) => true,
        ComponentValue::Function { name, value } => CalcExpr::parse_function(name, value)
            .ok()
            .and_then(|expr| expr.resolve_number())
            .is_some_and(|number| number.is_finite() && number.fract().abs() < f64::EPSILON),
        _ => false,
    }
}

fn calc_type_matches(name: &str, value: &[ComponentValue], expected: CalcType) -> bool {
    CalcExpr::parse_function(name, value)
        .ok()
        .and_then(|expr| expr.calc_type().ok())
        .is_some_and(|calc_type| calc_type == expected)
}

fn url_matches(value: &ComponentValue) -> bool {
    match value {
        ComponentValue::PreservedToken(Token::Url(_)) => true,
        ComponentValue::Function { name, value } => {
            matches!(name.to_ascii_lowercase().as_str(), "url" | "src")
                && matches!(
                    trim_whitespace_slice(value),
                    [ComponentValue::PreservedToken(
                        Token::String(_) | Token::Url(_) | Token::Ident(_)
                    )]
                )
        }
        _ => false,
    }
}

/// Spec: CSS Lists 3 §3.3 and CSS Color 5 §7. Select the image for the
/// used scheme. A bare `none` allows a marker fallback. Inside `light-dark()`
/// it computes to an actual transparent image, suppressing the fallback.
#[must_use]
pub fn list_style_image(values: &[ComponentValue], dark: bool) -> Option<ComponentValue> {
    resolve_single_image_or_none(values, dark, 0)
}

/// Resolves `light-dark()` functions in a comma-separated `<bg-image>#` list
/// (`background-image`) or single `<image> | none` property (`list-style-image`,
/// `border-image-source`, `content`).
///
/// Spec: CSS Color Level 5 §7 (`light-dark()` on `<image>` values) & CSSOM §6.7.2.
#[must_use]
pub fn resolve_image_light_dark_list(
    values: &[ComponentValue],
    dark: bool,
    allow_comma_list: bool,
) -> Option<Vec<ComponentValue>> {
    let trimmed = trim_whitespace_slice(values);
    if trimmed.is_empty() {
        return None;
    }
    if !allow_comma_list {
        return resolve_single_image_or_none(trimmed, dark, 0).map(|cv| vec![cv]);
    }
    let parts = split_top_level_commas(trimmed);
    let mut out = Vec::new();
    for (idx, part) in parts.into_iter().enumerate() {
        if idx > 0 {
            out.push(ComponentValue::PreservedToken(Token::Comma));
            out.push(ComponentValue::PreservedToken(Token::Whitespace));
        }
        out.push(resolve_single_image_or_none(part, dark, 0)?);
    }
    Some(out)
}

/// Returns `true` when `values` contains any `light-dark(...)` function call.
#[must_use]
pub fn contains_light_dark_function(values: &[ComponentValue]) -> bool {
    values.iter().any(|cv| match cv {
        ComponentValue::Function { name, value } => {
            name.eq_ignore_ascii_case("light-dark") || contains_light_dark_function(value)
        }
        ComponentValue::SimpleBlock { value, .. } => contains_light_dark_function(value),
        ComponentValue::PreservedToken(_) => false,
    })
}

fn resolve_single_image_or_none(
    values: &[ComponentValue],
    dark: bool,
    depth: usize,
) -> Option<ComponentValue> {
    if depth >= 32 {
        return None;
    }
    let [image] = trim_whitespace_slice(values) else {
        return None;
    };
    if let ComponentValue::PreservedToken(Token::Ident(word)) = image
        && word.eq_ignore_ascii_case("none")
    {
        return Some(if depth == 0 {
            ComponentValue::PreservedToken(Token::Ident("none".to_owned()))
        } else {
            // CSS Color 5 §7: `none` inside `light-dark()` computes to `image(transparent)`,
            // where `transparent` computes to `rgba(0, 0, 0, 0)`.
            ComponentValue::Function {
                name: "image".to_owned(),
                value: crate::parser::parse_component_values_str("rgba(0, 0, 0, 0)"),
            }
        });
    }
    if let ComponentValue::Function { name, value } = image
        && name.eq_ignore_ascii_case("light-dark")
    {
        let branches = split_top_level_commas(value);
        let [light, night] = branches.as_slice() else {
            return None;
        };
        let first = resolve_single_image_or_none(light, dark, depth + 1)?;
        let second = resolve_single_image_or_none(night, dark, depth + 1)?;
        return Some(if dark { second } else { first });
    }
    if !image_matches(image) {
        return None;
    }
    canonicalize_resolved_image(image, dark, depth)
}

#[allow(clippy::too_many_lines)]
fn canonicalize_resolved_image(
    image: &ComponentValue,
    dark: bool,
    depth: usize,
) -> Option<ComponentValue> {
    match image {
        ComponentValue::PreservedToken(Token::Url(u)) => Some(ComponentValue::Function {
            name: "url".to_owned(),
            value: vec![ComponentValue::PreservedToken(Token::String(u.clone()))],
        }),
        ComponentValue::Function { name, value } => {
            let lower = name.to_ascii_lowercase();
            match lower.as_str() {
                "url" | "src" => {
                    let inner = trim_whitespace_slice(value);
                    let url_str = match inner {
                        [ComponentValue::PreservedToken(Token::String(s) | Token::Url(s))] => {
                            s.clone()
                        }
                        [ComponentValue::PreservedToken(Token::Ident(s))] => s.clone(),
                        _ => return None,
                    };
                    Some(ComponentValue::Function {
                        name: lower,
                        value: vec![ComponentValue::PreservedToken(Token::String(url_str))],
                    })
                }
                "image-set" | "-webkit-image-set" => {
                    let options = split_top_level_commas(value);
                    if options.is_empty() {
                        return None;
                    }
                    let mut rebuilt = Vec::new();
                    for (idx, opt) in options.into_iter().enumerate() {
                        let opt_trimmed = trim_whitespace_slice(opt);
                        if opt_trimmed.is_empty() {
                            return None;
                        }
                        if idx > 0 {
                            rebuilt.push(ComponentValue::PreservedToken(Token::Comma));
                            rebuilt.push(ComponentValue::PreservedToken(Token::Whitespace));
                        }
                        let first = &opt_trimmed[0];
                        let resolved_first = if matches!(
                            first,
                            ComponentValue::PreservedToken(Token::String(_))
                        ) {
                            first.clone()
                        } else {
                            resolve_single_image_or_none(
                                std::slice::from_ref(first),
                                dark,
                                depth + 1,
                            )?
                        };
                        rebuilt.push(resolved_first);
                        rebuilt.extend_from_slice(&opt_trimmed[1..]);
                    }
                    Some(ComponentValue::Function {
                        name: lower,
                        value: rebuilt,
                    })
                }
                "cross-fade" | "-webkit-cross-fade" => {
                    let args = split_top_level_commas(value);
                    if args.is_empty() {
                        return None;
                    }
                    let mut rebuilt = Vec::new();
                    for (idx, arg) in args.into_iter().enumerate() {
                        let arg_trimmed = trim_whitespace_slice(arg);
                        if arg_trimmed.is_empty() {
                            return None;
                        }
                        if idx > 0 {
                            rebuilt.push(ComponentValue::PreservedToken(Token::Comma));
                            rebuilt.push(ComponentValue::PreservedToken(Token::Whitespace));
                        }
                        let mut replaced = false;
                        for (t_idx, tok) in arg_trimmed.iter().enumerate() {
                            if let ComponentValue::Function { name: fn_name, .. } = tok
                                && fn_name.eq_ignore_ascii_case("light-dark")
                            {
                                let resolved = resolve_single_image_or_none(
                                    std::slice::from_ref(tok),
                                    dark,
                                    depth + 1,
                                )?;
                                rebuilt.extend_from_slice(&arg_trimmed[..t_idx]);
                                rebuilt.push(resolved);
                                rebuilt.extend_from_slice(&arg_trimmed[t_idx + 1..]);
                                replaced = true;
                                break;
                            }
                        }
                        if !replaced {
                            for tok in arg_trimmed {
                                if let ComponentValue::Function { name: fn_name, .. } = tok
                                    && matches!(
                                        fn_name.to_ascii_lowercase().as_str(),
                                        "url" | "src" | "image"
                                    )
                                    && let Some(canon) =
                                        canonicalize_resolved_image(tok, dark, depth + 1)
                                {
                                    rebuilt.push(canon);
                                } else {
                                    rebuilt.push(tok.clone());
                                }
                            }
                        }
                    }
                    Some(ComponentValue::Function {
                        name: lower,
                        value: rebuilt,
                    })
                }
                "image"
                | "linear-gradient"
                | "repeating-linear-gradient"
                | "radial-gradient"
                | "repeating-radial-gradient"
                | "conic-gradient"
                | "repeating-conic-gradient"
                | "-webkit-linear-gradient"
                | "-webkit-radial-gradient"
                | "-webkit-repeating-linear-gradient"
                | "-webkit-repeating-radial-gradient" => {
                    let args = split_top_level_commas(value);
                    if args.is_empty() {
                        return None;
                    }
                    let mut rebuilt = Vec::new();
                    for (idx, arg) in args.into_iter().enumerate() {
                        let arg_trimmed = trim_whitespace_slice(arg);
                        if arg_trimmed.is_empty() {
                            return None;
                        }
                        if idx > 0 {
                            rebuilt.push(ComponentValue::PreservedToken(Token::Comma));
                            rebuilt.push(ComponentValue::PreservedToken(Token::Whitespace));
                        }
                        for tok in arg_trimmed {
                            if let Ok(parsed_color) =
                                crate::color::parse_color_from_values(std::slice::from_ref(tok))
                                && !parsed_color.uses_currentcolor()
                            {
                                let rgba =
                                    parsed_color.resolve(crate::color::Rgba::BLACK, dark);
                                let css = crate::color::serialize_cssom_rgba(rgba);
                                rebuilt.extend(crate::parser::parse_component_values_str(&css));
                            } else {
                                rebuilt.push(tok.clone());
                            }
                        }
                    }
                    Some(ComponentValue::Function {
                        name: lower,
                        value: rebuilt,
                    })
                }
                _ => Some(image.clone()),
            }
        }
        _ => Some(image.clone()),
    }
}

/// Structural `<image>` matcher: a `<url>` or one of the CSS Images Level 4 functions.
fn image_matches(value: &ComponentValue) -> bool {
    match value {
        ComponentValue::PreservedToken(Token::Url(_)) => true,
        ComponentValue::Function { name, .. } => {
            matches!(
                name.to_ascii_lowercase().as_str(),
                "url"
                    | "src"
                    | "image"
                    | "image-set"
                    | "-webkit-image-set"
                    | "cross-fade"
                    | "-webkit-cross-fade"
                    | "element"
                    | "light-dark"
                    | "linear-gradient"
                    | "repeating-linear-gradient"
                    | "radial-gradient"
                    | "repeating-radial-gradient"
                    | "conic-gradient"
                    | "repeating-conic-gradient"
                    | "-webkit-linear-gradient"
                    | "-webkit-radial-gradient"
                    | "-webkit-repeating-linear-gradient"
                    | "-webkit-repeating-radial-gradient"
            )
        }
        _ => false,
    }
}

fn custom_ident_matches(value: &ComponentValue) -> bool {
    matches!(
        value,
        ComponentValue::PreservedToken(Token::Ident(ident))
            if !is_excluded_custom_ident(ident)
    )
}

/// `<custom-ident>` excludes the CSS-wide keywords and `default`.
///
/// Spec: CSS Values and Units Level 4 §4.2.
fn is_excluded_custom_ident(ident: &str) -> bool {
    ident.eq_ignore_ascii_case("default")
        || matches!(
            ident.to_ascii_lowercase().as_str(),
            "initial" | "inherit" | "unset" | "revert" | "revert-layer"
        )
}

/// Structural `<transform-function>` matcher.
///
/// The function identity and each comma-separated argument's type are checked; nested
/// math functions are accepted through the typed value parsers.
///
/// Spec: CSS Transforms Level 1 §14 and CSS Transforms Level 2.
fn transform_function_matches(value: &ComponentValue) -> bool {
    let ComponentValue::Function { name, value } = value else {
        return false;
    };
    let args: Vec<&[ComponentValue]> = split_top_level_commas(value)
        .into_iter()
        .map(trim_whitespace_slice)
        .collect();
    let all = |expected: fn(&[ComponentValue]) -> bool| args.iter().all(|arg| expected(arg));
    match name.to_ascii_lowercase().as_str() {
        "matrix" => args.len() == 6 && all(number_argument),
        "matrix3d" => args.len() == 16 && all(number_argument),
        "translate" => (1..=2).contains(&args.len()) && all(length_percentage_argument),
        "translatex" | "translatey" => args.len() == 1 && all(length_percentage_argument),
        "translatez" => args.len() == 1 && all(length_argument),
        "translate3d" => {
            args.len() == 3
                && length_percentage_argument(args[0])
                && length_percentage_argument(args[1])
                && length_argument(args[2])
        }
        "scale" => (1..=2).contains(&args.len()) && all(scale_argument),
        "scalex" | "scaley" | "scalez" => args.len() == 1 && all(scale_argument),
        "scale3d" => args.len() == 3 && all(scale_argument),
        "rotate" | "rotatex" | "rotatey" | "rotatez" | "skewx" | "skewy" => {
            args.len() == 1 && all(angle_argument)
        }
        "rotate3d" => {
            args.len() == 4
                && number_argument(args[0])
                && number_argument(args[1])
                && number_argument(args[2])
                && angle_argument(args[3])
        }
        "skew" => args.len() == 2 && all(angle_argument),
        "perspective" => args.len() == 1 && all(perspective_argument),
        _ => false,
    }
}

/// Structural `<transform-list>` matcher: one or more transform functions.
fn transform_list_matches(value: &[ComponentValue]) -> bool {
    let mut count = 0;
    for component in value {
        if matches!(component, ComponentValue::PreservedToken(Token::Whitespace)) {
            continue;
        }
        if !transform_function_matches(component) {
            return false;
        }
        count += 1;
    }
    count > 0
}

fn number_argument(value: &[ComponentValue]) -> bool {
    number_matches(value)
}

fn scale_argument(value: &[ComponentValue]) -> bool {
    number_matches(value)
        || matches!(
            trim_whitespace_slice(value),
            [ComponentValue::PreservedToken(Token::Percentage { .. })]
        )
        || matches!(
            trim_whitespace_slice(value),
            [ComponentValue::Function { name, value }]
                if calc_type_matches(name, value, CalcType::Percentage)
        )
}

fn length_argument(value: &[ComponentValue]) -> bool {
    parse_length(value).is_ok()
}

fn length_percentage_argument(value: &[ComponentValue]) -> bool {
    LengthPercentage::parse(value).is_ok()
}

fn angle_argument(value: &[ComponentValue]) -> bool {
    parse_angle(value).is_ok()
}

fn perspective_argument(value: &[ComponentValue]) -> bool {
    match parse_length(value) {
        Ok(LengthPercentage::Length(length, _)) => length >= 0.0,
        Ok(LengthPercentage::Calc(_)) => true,
        _ => false,
    }
}

/// Whether a value is computationally independent.
///
/// Spec: CSS Properties and Values API Level 1 §4.1 — a value is computationally
/// independent when computing it needs only the value itself plus global information
/// that CSS cannot change. Font-relative units, container-relative units, `var()`,
/// `attr()`, and layout-dependent functions are therefore rejected; absolute units,
/// percentages, and viewport units are accepted.
fn is_computationally_independent(value: &[ComponentValue]) -> bool {
    value.iter().all(component_is_independent)
}

fn component_is_independent(component: &ComponentValue) -> bool {
    match component {
        ComponentValue::PreservedToken(token) => token_is_independent(token),
        ComponentValue::SimpleBlock { value, .. } => is_computationally_independent(value),
        ComponentValue::Function { name, value } => {
            let lower = name.to_ascii_lowercase();
            if matches!(
                lower.as_str(),
                "var"
                    | "attr"
                    | "anchor"
                    | "anchor-size"
                    | "calc-size"
                    | "sibling-index"
                    | "sibling-count"
            ) {
                return false;
            }
            is_computationally_independent(value)
        }
    }
}

fn token_is_independent(token: &Token) -> bool {
    match token {
        Token::Dimension { unit, .. } => !is_relative_length_unit(unit),
        Token::Ident(ident) => !ident.eq_ignore_ascii_case("currentcolor"),
        _ => true,
    }
}

fn is_relative_length_unit(unit: &str) -> bool {
    LengthUnit::from_ident(unit).is_some_and(|length_unit| {
        length_unit.is_element_font_relative()
            || matches!(
                length_unit,
                LengthUnit::Rem
                    | LengthUnit::Rlh
                    | LengthUnit::Cqw
                    | LengthUnit::Cqh
                    | LengthUnit::Cqi
                    | LengthUnit::Cqb
                    | LengthUnit::Cqmin
                    | LengthUnit::Cqmax
            )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::{parse_component_values_str, parse_declaration_list_from_values};

    fn values(input: &str) -> Vec<ComponentValue> {
        parse_component_values_str(input)
    }

    fn syntax(input: &str) -> Result<PropertySyntax, PropertySyntaxError> {
        PropertySyntax::parse(input)
    }

    fn declarations(body: &str) -> Vec<RawDeclaration> {
        parse_declaration_list_from_values(&values(body))
    }

    fn registration(body: &str) -> Result<PropertyRegistration, PropertyRuleError> {
        parse_property_descriptors(&declarations(body))
    }

    fn components(parsed: PropertySyntax) -> Vec<SyntaxComponent> {
        match parsed {
            PropertySyntax::Components(components) => components,
            PropertySyntax::Universal => Vec::new(),
        }
    }

    #[test]
    fn consumes_universal_and_component_syntax_strings() -> Result<(), PropertySyntaxError> {
        assert_eq!(syntax("*")?, PropertySyntax::Universal);
        assert_eq!(syntax(" \t* ")?, PropertySyntax::Universal);

        let parsed = syntax("<length> | <percentage>")?;
        let parsed_components = components(parsed);
        assert_eq!(parsed_components.len(), 2);
        assert_eq!(
            parsed_components[0].name,
            SyntaxComponentName::DataType(SyntaxDataType::Length)
        );
        assert_eq!(
            parsed_components[1].name,
            SyntaxComponentName::DataType(SyntaxDataType::Percentage)
        );

        let parsed = components(syntax("big | bigger | BIGGER")?);
        assert_eq!(
            parsed
                .iter()
                .map(|component| component.name.clone())
                .collect::<Vec<_>>(),
            vec![
                SyntaxComponentName::Ident("big".to_owned()),
                SyntaxComponentName::Ident("bigger".to_owned()),
                SyntaxComponentName::Ident("BIGGER".to_owned()),
            ]
        );

        let parsed = components(syntax("<length>+")?);
        assert_eq!(parsed[0].multiplier, SyntaxMultiplier::SpaceSeparated);
        let parsed = components(syntax("<color>#")?);
        assert_eq!(parsed[0].multiplier, SyntaxMultiplier::CommaSeparated);

        let parsed = components(syntax("<transform-list>")?);
        assert_eq!(
            parsed[0].name,
            SyntaxComponentName::DataType(SyntaxDataType::TransformList)
        );
        assert_eq!(syntax("<length>+")?.to_string(), "<length>+");
        Ok(())
    }

    #[test]
    fn rejects_invalid_syntax_strings() {
        assert_eq!(syntax(""), Err(PropertySyntaxError::Empty));
        assert_eq!(syntax("  "), Err(PropertySyntaxError::Empty));
        assert!(matches!(
            syntax("<>"),
            Err(PropertySyntaxError::InvalidDataTypeName)
        ));
        assert!(matches!(
            syntax("<length"),
            Err(PropertySyntaxError::InvalidDataTypeName)
        ));
        assert_eq!(
            syntax("<gandalf>"),
            Err(PropertySyntaxError::UnsupportedDataTypeName(
                "gandalf".to_owned()
            ))
        );
        assert_eq!(
            syntax("<Length>"),
            Err(PropertySyntaxError::UnsupportedDataTypeName(
                "Length".to_owned()
            ))
        );
        assert_eq!(
            syntax("initial"),
            Err(PropertySyntaxError::InvalidIdent("initial".to_owned()))
        );
        assert_eq!(
            syntax(" Default "),
            Err(PropertySyntaxError::InvalidIdent("Default".to_owned()))
        );
        assert_eq!(
            syntax("|<length>"),
            Err(PropertySyntaxError::UnexpectedToken(
                "delimiter `|`".to_owned()
            ))
        );
        assert_eq!(
            syntax("<length>|"),
            Err(PropertySyntaxError::MissingComponent)
        );
        assert!(matches!(
            syntax("<length> || <color>"),
            Err(PropertySyntaxError::UnexpectedToken(_))
        ));
        assert!(matches!(
            syntax("<length> <percentage>"),
            Err(PropertySyntaxError::UnexpectedToken(_))
        ));
        assert!(matches!(
            syntax("foo+bar"),
            Err(PropertySyntaxError::UnexpectedToken(_))
        ));
        assert!(matches!(
            syntax("foo+ bar"),
            Err(PropertySyntaxError::UnexpectedToken(_))
        ));
        assert!(matches!(
            syntax("foo++"),
            Err(PropertySyntaxError::UnexpectedToken(_))
        ));
        assert!(matches!(
            syntax("foo+#"),
            Err(PropertySyntaxError::UnexpectedToken(_))
        ));
        assert!(matches!(
            syntax("<length> +"),
            Err(PropertySyntaxError::UnexpectedToken(_))
        ));
        assert_eq!(
            syntax("<transform-list>#"),
            Err(PropertySyntaxError::MultipliedPremultipliedName)
        );
        assert_eq!(
            syntax("<length>/*x*/+"),
            Err(PropertySyntaxError::UnexpectedComment)
        );
    }

    #[test]
    fn matches_typed_values_against_syntax_components() -> Result<(), PropertySyntaxError> {
        let length = syntax("<length>")?;
        assert!(length.matches(&values("10px")));
        assert!(length.matches(&values("0")));
        assert!(length.matches(&values("calc(10px + 2px)")));
        assert!(!length.matches(&values("10%")));
        assert!(!length.matches(&values("1")));

        let length_percentage = syntax("<length-percentage>")?;
        assert!(length_percentage.matches(&values("10px")));
        assert!(length_percentage.matches(&values("10%")));
        assert!(length_percentage.matches(&values("calc(10% + 10px)")));

        let percentage = syntax("<percentage>")?;
        assert!(percentage.matches(&values("10%")));
        assert!(!percentage.matches(&values("10px")));

        let number = syntax("<number>")?;
        assert!(number.matches(&values("2.5")));
        assert!(number.matches(&values("calc(1 + 2)")));
        assert!(!number.matches(&values("2.5px")));

        let integer = syntax("<integer>")?;
        assert!(integer.matches(&values("5")));
        assert!(!integer.matches(&values("5.0")));
        assert!(!integer.matches(&values("1.5")));
        assert!(integer.matches(&values("calc(1 + 2)")));

        let color = syntax("<color>")?;
        assert!(color.matches(&values("red")));
        assert!(color.matches(&values("rgb(1, 2, 3)")));
        assert!(!color.matches(&values("notacolor")));

        let string = syntax("<string>")?;
        assert!(string.matches(&values("'foo bar'")));
        assert!(!string.matches(&values("foo")));
        assert!(!string.matches(&values("'foo' 2px")));

        let custom_ident = syntax("<custom-ident>")?;
        assert!(custom_ident.matches(&values("foo")));
        assert!(!custom_ident.matches(&values("initial")));
        assert!(!custom_ident.matches(&values("default")));

        let url = syntax("<url>")?;
        assert!(url.matches(&values("url(\"http://a/\")")));
        assert!(url.matches(&values("url(http://a/)")));
        assert!(!url.matches(&values("none")));

        let image = syntax("<image>")?;
        assert!(image.matches(&values("url(\"http://a/\")")));
        assert!(image.matches(&values("linear-gradient(red, blue)")));
        assert!(!image.matches(&values("none")));
        Ok(())
    }

    #[test]
    fn matches_multipliers_literals_and_transform_values() -> Result<(), PropertySyntaxError> {
        let space = syntax("<string>+")?;
        assert!(space.matches(&values("'foo' 'bar'")));
        // `<string>+` accepts one item as well; an empty value never matches.
        assert!(space.matches(&values("'foo'")));
        assert!(!space.matches(&[]));

        let comma = syntax("<string>#")?;
        assert!(comma.matches(&values("'foo', 'bar'")));
        assert!(!comma.matches(&values("'foo' 'bar'")));

        let single_length_comma = syntax("<length>#")?;
        assert!(single_length_comma.matches(&values("1px")));
        assert!(single_length_comma.matches(&values("1px, 2px")));

        let literal = syntax("Red")?;
        assert!(literal.matches(&values("Red")));
        assert!(!literal.matches(&values("red")));
        let alternatives = syntax("big | bigger | BIGGER")?;
        assert!(alternatives.matches(&values("BIGGER")));
        assert!(!alternatives.matches(&values("Bigger")));

        let transform = syntax("<transform-function>")?;
        assert!(transform.matches(&values("rotateX(0deg)")));
        assert!(transform.matches(&values("translate(10px, 20%)")));
        assert!(transform.matches(&values("matrix(1, 0, 0, 1, 0, 0)")));
        assert!(!transform.matches(&values("translate(10px, 20%, 30px)")));
        assert!(transform.matches(&values("translateX(1em)")));
        assert!(!transform.matches(&values("red")));

        let transform_list = syntax("<transform-list>")?;
        assert!(transform_list.matches(&values("rotateX(0deg) translateX(10px)")));
        assert!(transform_list.matches(&values("rotateX(0deg)translateX(10px)")));
        assert!(!transform_list.matches(&values("rotateX(0deg) red")));

        let universal = syntax("*")?;
        assert!(universal.matches(&[]));
        assert!(universal.matches(&values("foo(){} 1px red")));
        Ok(())
    }

    #[test]
    fn accepts_valid_registrations() -> Result<(), PropertyRuleError> {
        let parsed = registration("syntax: '<color>'; inherits: false; initial-value: red;")?;
        assert_eq!(parsed.syntax_text, "<color>");
        assert!(!parsed.inherits);
        assert_eq!(parsed.initial_value, Some(values("red")));
        assert_eq!(parsed.ignored_descriptors, Vec::<String>::new());

        let parsed = registration("syntax: \"*\"; inherits: true;")?;
        assert!(parsed.syntax.is_universal());
        assert!(parsed.inherits);
        assert_eq!(parsed.initial_value, None);

        // `!important` has no effect on descriptors.
        let parsed =
            registration("syntax: '<length>'; inherits: false; initial-value: 1px !important;")?;
        assert_eq!(parsed.initial_value, Some(values("1px")));

        // Unknown descriptors are ignored without invalidating the rule.
        let parsed =
            registration("syntax: '<length>'; inherits: false; initial-value: 0; future: value;")?;
        assert_eq!(parsed.ignored_descriptors, vec!["future".to_owned()]);

        // A single-item comma list and a space-separated list are both valid.
        registration("syntax: '<length>#'; inherits: false; initial-value: 1px;")?;
        registration("syntax: '<color>+'; inherits: false; initial-value: red blue;")?;

        // The last declaration for a descriptor wins, even over an earlier invalid one.
        let parsed = registration(
            "syntax: color; syntax: '<color>'; inherits: 0; inherits: false; initial-value: red;",
        )?;
        assert_eq!(parsed.syntax_text, "<color>");
        assert!(!parsed.inherits);
        Ok(())
    }

    #[test]
    fn rejects_invalid_registrations() {
        assert_eq!(
            registration("inherits: false; initial-value: red;"),
            Err(PropertyRuleError::MissingSyntax)
        );
        assert_eq!(
            registration("syntax: '<color>'; initial-value: red;"),
            Err(PropertyRuleError::MissingInherits)
        );
        assert_eq!(
            registration("syntax: '<color>'; inherits: false;"),
            Err(PropertyRuleError::MissingInitialValue)
        );
        assert_eq!(
            registration("syntax: '<color>'; inherits: false; initial-value: notacolor;"),
            Err(PropertyRuleError::InvalidInitialValue)
        );
        assert_eq!(
            registration("syntax: '<length>'; inherits: false; initial-value: 10em;"),
            Err(PropertyRuleError::NotComputationallyIndependent)
        );
        assert_eq!(
            registration("syntax: '<length>'; inherits: false; initial-value: var(--x);"),
            Err(PropertyRuleError::InvalidInitialValue)
        );
        assert_eq!(
            registration("syntax: '<length>'; inherits: false; initial-value: 2rem;"),
            Err(PropertyRuleError::NotComputationallyIndependent)
        );
        assert_eq!(
            registration("syntax: '<image>'; inherits: false; initial-value: 1px;"),
            Err(PropertyRuleError::InvalidInitialValue)
        );
        assert_eq!(
            registration("syntax: '<color>'; inherits: false; initial-value: currentcolor;"),
            Err(PropertyRuleError::NotComputationallyIndependent)
        );
        assert_eq!(
            registration("syntax: color; inherits: false; initial-value: red;"),
            Err(PropertyRuleError::SyntaxNotString)
        );
        assert_eq!(
            registration("syntax: '<nope>'; inherits: false; initial-value: red;"),
            Err(PropertyRuleError::InvalidSyntax(
                PropertySyntaxError::UnsupportedDataTypeName("nope".to_owned())
            ))
        );
        assert_eq!(
            registration("syntax: '<color>'; inherits: none; initial-value: red;"),
            Err(PropertyRuleError::InvalidInherits)
        );
        assert_eq!(
            registration("syntax: '<color>'; inherits: 0; initial-value: red;"),
            Err(PropertyRuleError::InvalidInherits)
        );
        assert_eq!(
            registration(
                "syntax: '<color>'; inherits: false; initial-value: red; initial-value: 1px;"
            ),
            Err(PropertyRuleError::InvalidInitialValue)
        );
        assert_eq!(
            registration("syntax: '<color>'; syntax: color; inherits: false; initial-value: red;"),
            Err(PropertyRuleError::SyntaxNotString)
        );
        assert_eq!(
            registration("syntax: '<color>'; inherits: false; inherits: none; initial-value: red;"),
            Err(PropertyRuleError::InvalidInherits)
        );
    }

    #[test]
    fn rejects_var_through_nested_calc_and_transform_arguments() {
        assert_eq!(
            registration(
                "syntax: '<length>'; inherits: false; initial-value: calc(1px + var(--y));"
            ),
            Err(PropertyRuleError::InvalidInitialValue)
        );
        assert_eq!(
            registration(
                "syntax: '<transform-function>'; inherits: false; initial-value: translateX(1em);"
            ),
            Err(PropertyRuleError::NotComputationallyIndependent)
        );
        assert_eq!(
            registration(
                "syntax: '<transform-list>'; inherits: false; initial-value: rotate(10deg) translateY(1lh);"
            ),
            Err(PropertyRuleError::NotComputationallyIndependent)
        );
    }
}
