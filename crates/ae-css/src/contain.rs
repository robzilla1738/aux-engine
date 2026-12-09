//! CSS Containment properties: `contain`, `content-visibility`, and
//! `contain-intrinsic-size`.
//!
//! Spec: W3C CSS Containment Module Level 2 §2 (the `contain` property), §4
//! (`content-visibility`), W3C CSS Containment Module Level 3 §2 (`inline-size`
//! containment), and W3C CSS Box Sizing Module Level 4 §5.2 (the
//! `contain-intrinsic-*` properties).

use std::fmt;

use crate::parser::{ComponentValue, trim_whitespace_slice};
use crate::tokenizer::Token;
use crate::values::{LengthPercentage, ValueContext, parse_length};

/// A set of containment types applied to an element's principal box.
///
/// This is the typed form of the `contain` property. Per CSS Containment
/// Level 2 §2, `strict` computes to `size layout paint style`, `content`
/// computes to `layout paint style`, and each individual keyword turns on
/// exactly its own form of containment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Containment(u8);

impl Containment {
    /// No containment (`none`).
    pub const NONE: Self = Self(0);
    /// Size containment (`size`). CSS Containment Level 2 §3.1.
    pub const SIZE: Self = Self(1 << 0);
    /// Inline-size containment (`inline-size`). CSS Containment Level 3 §2.
    pub const INLINE_SIZE: Self = Self(1 << 1);
    /// Layout containment (`layout`). CSS Containment Level 2 §3.3.
    pub const LAYOUT: Self = Self(1 << 2);
    /// Style containment (`style`). CSS Containment Level 2 §3.4.
    pub const STYLE: Self = Self(1 << 3);
    /// Paint containment (`paint`). CSS Containment Level 2 §3.5.
    pub const PAINT: Self = Self(1 << 4);
    /// `strict`: `size layout style paint`. CSS Containment Level 2 §2.
    pub const STRICT: Self = Self(Self::SIZE.0 | Self::LAYOUT.0 | Self::STYLE.0 | Self::PAINT.0);
    /// `content`: `layout style paint`. CSS Containment Level 2 §2.
    pub const CONTENT: Self = Self(Self::LAYOUT.0 | Self::STYLE.0 | Self::PAINT.0);

    /// Returns the empty containment set.
    #[must_use]
    pub const fn empty() -> Self {
        Self::NONE
    }

    /// Returns `true` when no containment is applied.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Returns `true` when every containment type in `other` is present.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Returns the union of two containment sets.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Returns `true` when full size containment is applied.
    #[must_use]
    pub const fn has_size(self) -> bool {
        self.contains(Self::SIZE)
    }

    /// Returns `true` when inline-size containment is applied.
    #[must_use]
    pub const fn has_inline_size(self) -> bool {
        self.contains(Self::INLINE_SIZE)
    }

    /// Returns `true` when layout containment is applied.
    #[must_use]
    pub const fn has_layout(self) -> bool {
        self.contains(Self::LAYOUT)
    }

    /// Returns `true` when style containment is applied.
    #[must_use]
    pub const fn has_style(self) -> bool {
        self.contains(Self::STYLE)
    }

    /// Returns `true` when paint containment is applied.
    #[must_use]
    pub const fn has_paint(self) -> bool {
        self.contains(Self::PAINT)
    }

    /// Returns `true` when the principal box establishes an independent
    /// formatting context.
    ///
    /// Spec: CSS Containment Level 2 §3.3 (layout containment) and §3.5
    /// (paint containment).
    #[must_use]
    pub const fn establishes_formatting_context(self) -> bool {
        self.0 & (Self::LAYOUT.0 | Self::PAINT.0) != 0
    }

    /// Returns `true` when the principal box creates a stacking context.
    ///
    /// Spec: CSS Containment Level 2 §3.3 and §3.5.
    #[must_use]
    pub const fn is_stacking_context(self) -> bool {
        self.0 & (Self::LAYOUT.0 | Self::PAINT.0) != 0
    }

    /// Returns `true` when the principal box establishes an absolute and
    /// fixed positioning containing block.
    ///
    /// Spec: CSS Containment Level 2 §3.3 and §3.5.
    #[must_use]
    pub const fn is_positioning_containing_block(self) -> bool {
        self.0 & (Self::LAYOUT.0 | Self::PAINT.0) != 0
    }
}

impl fmt::Display for Containment {
    /// Serializes the computed value of `contain` in canonical order.
    ///
    /// Spec: CSS Containment Level 2 §2 (computed value and canonical order);
    /// the `strict` and `content` shorthands are re-formed when the set is
    /// exactly `size layout style paint` or `layout style paint`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_empty() {
            return f.write_str("none");
        }
        if *self == Self::STRICT {
            return f.write_str("strict");
        }
        if *self == Self::CONTENT {
            return f.write_str("content");
        }
        let mut first = true;
        for (flag, keyword) in [
            (Self::SIZE, "size"),
            (Self::INLINE_SIZE, "inline-size"),
            (Self::LAYOUT, "layout"),
            (Self::STYLE, "style"),
            (Self::PAINT, "paint"),
        ] {
            if self.contains(flag) {
                if !first {
                    f.write_str(" ")?;
                }
                f.write_str(keyword)?;
                first = false;
            }
        }
        Ok(())
    }
}

/// The `content-visibility` property.
///
/// Spec: CSS Containment Module Level 2 §4.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ContentVisibility {
    /// Contents are laid out and painted normally.
    #[default]
    Visible,
    /// Contents may be skipped when the element is not relevant to the user.
    Auto,
    /// Contents are always skipped.
    Hidden,
}

impl ContentVisibility {
    /// Returns the CSS keyword for this value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Visible => "visible",
            Self::Auto => "auto",
            Self::Hidden => "hidden",
        }
    }

    /// Returns the containment forced by this used value, independent of
    /// whether the element currently skips its contents.
    ///
    /// `auto` and `hidden` turn on layout, style, and paint containment even
    /// when `auto` is not skipping its contents, so entering and leaving the
    /// skipped state does not change containment.
    ///
    /// Spec: CSS Containment Module Level 2 §4.
    #[must_use]
    pub const fn containment(self) -> Containment {
        match self {
            Self::Visible => Containment::NONE,
            Self::Auto | Self::Hidden => Containment::CONTENT,
        }
    }

    /// Returns `true` when the element skips its contents.
    ///
    /// `hidden` always skips its contents; `auto` skips them only while the
    /// element is not relevant to the user.
    ///
    /// Spec: CSS Containment Module Level 2 §4.
    #[must_use]
    pub const fn skips_contents(self, relevant_to_user: bool) -> bool {
        match self {
            Self::Visible => false,
            Self::Auto => !relevant_to_user,
            Self::Hidden => true,
        }
    }

    /// Returns the used containment set, adding size containment while the
    /// element skips its contents.
    ///
    /// Spec: CSS Containment Module Level 2 §4 (“When an element skips its
    /// contents, the user agent must change the used value of the `contain`
    /// property so as to turn on layout, style, paint, and size containment”).
    #[must_use]
    pub const fn used_containment(self, relevant_to_user: bool) -> Containment {
        if self.skips_contents(relevant_to_user) {
            self.containment().union(Containment::SIZE)
        } else {
            self.containment()
        }
    }

    /// Returns `true` when skipped contents stay available to user-agent
    /// features such as find-in-page and assistive technology.
    ///
    /// Only `auto` preserves access to skipped contents; `hidden` contents
    /// must not be accessible.
    ///
    /// Spec: CSS Containment Module Level 2 §4.
    #[must_use]
    pub const fn preserves_skipped_content_access(self) -> bool {
        matches!(self, Self::Auto)
    }
}

impl fmt::Display for ContentVisibility {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One axis of the `contain-intrinsic-size` shorthand, i.e. the value of the
/// `contain-intrinsic-width`, `contain-intrinsic-height`,
/// `contain-intrinsic-block-size`, or `contain-intrinsic-inline-size`
/// longhand.
///
/// Spec: CSS Box Sizing Module Level 4 §5.2 (`auto? [ none | <length [0,∞]> ]`).
#[derive(Debug, Clone, PartialEq, Default)]
pub enum IntrinsicSize {
    /// `none`: no explicit intrinsic inner size.
    #[default]
    None,
    /// `<length>`: an explicit intrinsic inner size.
    Length(LengthPercentage),
    /// `auto none`: the last remembered size if one exists, otherwise no
    /// explicit intrinsic inner size.
    AutoNone,
    /// `auto <length>`: the last remembered size if one exists, otherwise the
    /// specified length.
    AutoLength(LengthPercentage),
}

impl IntrinsicSize {
    /// Returns `true` when the `auto` keyword is present.
    #[must_use]
    pub const fn has_auto(&self) -> bool {
        matches!(self, Self::AutoNone | Self::AutoLength(_))
    }

    /// Resolves the explicit intrinsic inner size for one axis.
    ///
    /// `remembered` is the element's last remembered size for this axis; per
    /// CSS Box Sizing Level 4 §5.2.1 it only applies while the element is
    /// currently skipping its contents, so callers pass `None` otherwise.
    ///
    /// Returns `None` when the axis has no explicit intrinsic inner size.
    #[must_use]
    pub fn resolve(&self, remembered: Option<f64>, ctx: &ValueContext) -> Option<f64> {
        match self {
            Self::None => None,
            Self::Length(length) => length.resolve(ctx),
            Self::AutoNone => remembered,
            Self::AutoLength(length) => remembered.or_else(|| length.resolve(ctx)),
        }
    }
}

/// A parsed `contain-intrinsic-size` shorthand value.
///
/// Spec: CSS Box Sizing Module Level 4 §5.2.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ContainIntrinsicSize {
    /// `contain-intrinsic-width` value.
    pub width: IntrinsicSize,
    /// `contain-intrinsic-height` value.
    pub height: IntrinsicSize,
}

impl ContainIntrinsicSize {
    /// Creates a size with the same value on both axes.
    #[must_use]
    pub fn uniform(value: IntrinsicSize) -> Self {
        Self {
            width: value.clone(),
            height: value,
        }
    }

    /// Resolves both axes, returning `(width, height)` explicit intrinsic inner
    /// sizes.
    ///
    /// See [`IntrinsicSize::resolve`] for the meaning of the remembered sizes.
    #[must_use]
    pub fn resolve(
        &self,
        ctx: &ValueContext,
        remembered_width: Option<f64>,
        remembered_height: Option<f64>,
    ) -> (Option<f64>, Option<f64>) {
        (
            self.width.resolve(remembered_width, ctx),
            self.height.resolve(remembered_height, ctx),
        )
    }
}

/// Errors produced when parsing containment property values.
///
/// Invalid CSS declarations are dropped by the cascade, so every variant is
/// treated the same way there; the variants exist for diagnostics and tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainParseError {
    /// Empty input where a value was required.
    Empty,
    /// Token sequence that does not match the property grammar.
    InvalidSyntax,
    /// An identifier that is not a keyword of the property.
    UnknownKeyword,
    /// A keyword was repeated.
    DuplicateKeyword,
    /// `size` and `inline-size` were both specified.
    ConflictingKeywords,
    /// Too many values for the property (e.g. more than two
    /// `contain-intrinsic-size` entries).
    TooManyValues,
    /// A value that is not a `<length>` (e.g. a percentage or number).
    InvalidLength,
    /// A literal negative `<length>`.
    NegativeLength,
}

impl fmt::Display for ContainParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Empty => "empty containment property value",
            Self::InvalidSyntax => "invalid containment property syntax",
            Self::UnknownKeyword => "unknown containment property keyword",
            Self::DuplicateKeyword => "duplicate containment property keyword",
            Self::ConflictingKeywords => "conflicting containment keywords",
            Self::TooManyValues => "too many containment property values",
            Self::InvalidLength => "invalid contain-intrinsic-size length",
            Self::NegativeLength => "negative contain-intrinsic-size length",
        })
    }
}

impl std::error::Error for ContainParseError {}

/// Parses the `contain` property.
///
/// Grammar (CSS Containment Level 2 §2, Level 3 §2):
/// `none | strict | content | [ [ size | inline-size ] || layout || style || paint ]`.
///
/// # Errors
/// Returns [`ContainParseError`] when the value does not match the grammar,
/// including duplicate keywords and `size` combined with `inline-size`.
pub fn parse_contain(values: &[ComponentValue]) -> Result<Containment, ContainParseError> {
    let idents = collect_idents(values)?;
    match idents.as_slice() {
        [] => Err(ContainParseError::Empty),
        [keyword] if keyword.eq_ignore_ascii_case("none") => Ok(Containment::NONE),
        [keyword] if keyword.eq_ignore_ascii_case("strict") => Ok(Containment::STRICT),
        [keyword] if keyword.eq_ignore_ascii_case("content") => Ok(Containment::CONTENT),
        keywords => {
            let mut containment = Containment::NONE;
            let mut saw_size = false;
            let mut saw_inline_size = false;
            for keyword in keywords {
                let flag = if keyword.eq_ignore_ascii_case("size") {
                    saw_size = true;
                    Containment::SIZE
                } else if keyword.eq_ignore_ascii_case("inline-size") {
                    saw_inline_size = true;
                    Containment::INLINE_SIZE
                } else if keyword.eq_ignore_ascii_case("layout") {
                    Containment::LAYOUT
                } else if keyword.eq_ignore_ascii_case("style") {
                    Containment::STYLE
                } else if keyword.eq_ignore_ascii_case("paint") {
                    Containment::PAINT
                } else if keyword.eq_ignore_ascii_case("none")
                    || keyword.eq_ignore_ascii_case("strict")
                    || keyword.eq_ignore_ascii_case("content")
                {
                    // `none`, `strict`, and `content` cannot be combined.
                    return Err(ContainParseError::InvalidSyntax);
                } else {
                    return Err(ContainParseError::UnknownKeyword);
                };
                if containment.contains(flag) {
                    return Err(ContainParseError::DuplicateKeyword);
                }
                containment = containment.union(flag);
            }
            if saw_size && saw_inline_size {
                return Err(ContainParseError::ConflictingKeywords);
            }
            Ok(containment)
        }
    }
}

/// Parses the `content-visibility` property.
///
/// Grammar: `visible | auto | hidden` (CSS Containment Level 2 §4).
///
/// # Errors
/// Returns [`ContainParseError`] when the value is empty, has more than one
/// component, or is not one of the three keywords.
pub fn parse_content_visibility(
    values: &[ComponentValue],
) -> Result<ContentVisibility, ContainParseError> {
    match collect_idents(values)?.as_slice() {
        [] => Err(ContainParseError::Empty),
        [keyword] if keyword.eq_ignore_ascii_case("visible") => Ok(ContentVisibility::Visible),
        [keyword] if keyword.eq_ignore_ascii_case("auto") => Ok(ContentVisibility::Auto),
        [keyword] if keyword.eq_ignore_ascii_case("hidden") => Ok(ContentVisibility::Hidden),
        [_] => Err(ContainParseError::UnknownKeyword),
        _ => Err(ContainParseError::InvalidSyntax),
    }
}

/// Parses the `contain-intrinsic-size` shorthand.
///
/// Grammar: `[ auto? [ none | <length [0,∞]> ] ]{1,2}` (CSS Box Sizing Level 4
/// §5.2). A single value applies to both axes.
///
/// # Errors
/// Returns [`ContainParseError`] for empty input, more than two entries,
/// percentages, non-length values, literal negative lengths, and a bare
/// `auto` with no following `none` or `<length>`.
pub fn parse_contain_intrinsic_size(
    values: &[ComponentValue],
) -> Result<ContainIntrinsicSize, ContainParseError> {
    let mut entries = parse_intrinsic_size_entries(values)?.into_iter();
    let Some(width) = entries.next() else {
        return Err(ContainParseError::Empty);
    };
    let height = entries.next();
    if entries.next().is_some() {
        return Err(ContainParseError::TooManyValues);
    }
    Ok(match height {
        Some(height) => ContainIntrinsicSize { width, height },
        None => ContainIntrinsicSize::uniform(width),
    })
}

/// Parses a single axis of `contain-intrinsic-size`.
///
/// This is the grammar shared by `contain-intrinsic-width`,
/// `contain-intrinsic-height`, `contain-intrinsic-block-size`, and
/// `contain-intrinsic-inline-size` (CSS Box Sizing Level 4 §5.2).
///
/// # Errors
/// Returns [`ContainParseError`] when the value is not exactly one
/// `auto? [ none | <length [0,∞]> ]` entry.
pub fn parse_intrinsic_size_axis(
    values: &[ComponentValue],
) -> Result<IntrinsicSize, ContainParseError> {
    let mut entries = parse_intrinsic_size_entries(values)?.into_iter();
    let value = entries.next().ok_or(ContainParseError::Empty)?;
    if entries.next().is_some() {
        return Err(ContainParseError::InvalidSyntax);
    }
    Ok(value)
}

/// Collects the identifier keywords in a component-value slice.
///
/// Whitespace is ignored; any non-identifier component value is a syntax
/// error.
fn collect_idents(values: &[ComponentValue]) -> Result<Vec<&str>, ContainParseError> {
    let mut idents = Vec::new();
    for value in values {
        match value {
            ComponentValue::PreservedToken(Token::Whitespace) => {}
            ComponentValue::PreservedToken(Token::Ident(ident)) => idents.push(ident.as_str()),
            _ => return Err(ContainParseError::InvalidSyntax),
        }
    }
    Ok(idents)
}

/// Returns `true` when `value` is the identifier `keyword` (ASCII
/// case-insensitive).
fn is_keyword(value: &ComponentValue, keyword: &str) -> bool {
    matches!(
        value,
        ComponentValue::PreservedToken(Token::Ident(ident))
            if ident.eq_ignore_ascii_case(keyword)
    )
}

/// Returns `true` when `value` is a whitespace component value.
fn is_whitespace(value: &ComponentValue) -> bool {
    matches!(value, ComponentValue::PreservedToken(Token::Whitespace))
}

/// Parses the whitespace-separated `auto? [ none | <length [0,∞]> ]` entries of
/// `contain-intrinsic-size`.
fn parse_intrinsic_size_entries(
    values: &[ComponentValue],
) -> Result<Vec<IntrinsicSize>, ContainParseError> {
    let values = trim_whitespace_slice(values);
    if values.is_empty() {
        return Err(ContainParseError::Empty);
    }
    let mut entries = Vec::new();
    let mut index = 0;
    while index < values.len() {
        if is_whitespace(&values[index]) {
            index += 1;
            continue;
        }
        let auto = is_keyword(&values[index], "auto");
        if auto {
            index += 1;
            while index < values.len() && is_whitespace(&values[index]) {
                index += 1;
            }
        }
        let Some(value) = values.get(index) else {
            // `auto` must be followed by `none` or a `<length>`.
            return Err(ContainParseError::InvalidSyntax);
        };
        let entry = if is_keyword(value, "none") {
            if auto {
                IntrinsicSize::AutoNone
            } else {
                IntrinsicSize::None
            }
        } else if matches!(value, ComponentValue::PreservedToken(Token::Ident(_))) {
            return Err(ContainParseError::UnknownKeyword);
        } else {
            let length = parse_length(std::slice::from_ref(value))
                .map_err(|_| ContainParseError::InvalidLength)?;
            if let LengthPercentage::Length(value, _) = length
                && value < 0.0
            {
                return Err(ContainParseError::NegativeLength);
            }
            if auto {
                IntrinsicSize::AutoLength(length)
            } else {
                IntrinsicSize::Length(length)
            }
        };
        entries.push(entry);
        index += 1;
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_component_values_str;
    use crate::values::LengthUnit;

    fn contain(input: &str) -> Result<Containment, ContainParseError> {
        parse_contain(&parse_component_values_str(input))
    }

    fn content_visibility(input: &str) -> Result<ContentVisibility, ContainParseError> {
        parse_content_visibility(&parse_component_values_str(input))
    }

    fn intrinsic_size(input: &str) -> Result<ContainIntrinsicSize, ContainParseError> {
        parse_contain_intrinsic_size(&parse_component_values_str(input))
    }

    fn intrinsic_size_axis(input: &str) -> Result<IntrinsicSize, ContainParseError> {
        parse_intrinsic_size_axis(&parse_component_values_str(input))
    }

    #[test]
    fn parses_contain_keywords_and_shorthands() {
        assert_eq!(contain("none"), Ok(Containment::NONE));
        assert_eq!(contain("strict"), Ok(Containment::STRICT));
        assert_eq!(contain("content"), Ok(Containment::CONTENT));

        assert_eq!(contain("size"), Ok(Containment::SIZE));
        assert_eq!(contain("inline-size"), Ok(Containment::INLINE_SIZE));
        assert_eq!(contain("layout"), Ok(Containment::LAYOUT));
        assert_eq!(contain("style"), Ok(Containment::STYLE));
        assert_eq!(contain("paint"), Ok(Containment::PAINT));

        // Keyword order is free; the computed value uses canonical order.
        assert_eq!(
            contain("layout size"),
            Ok(Containment::SIZE.union(Containment::LAYOUT))
        );
        assert_eq!(
            contain("paint style"),
            Ok(Containment::STYLE.union(Containment::PAINT))
        );
        assert_eq!(
            contain("inline-size layout"),
            Ok(Containment::INLINE_SIZE.union(Containment::LAYOUT))
        );
    }

    #[test]
    fn expands_strict_and_content_from_combinations() {
        assert_eq!(contain("size layout style paint"), Ok(Containment::STRICT));
        assert_eq!(contain("layout style paint"), Ok(Containment::CONTENT));
        // `strict` does not include `inline-size`; the flags stay distinct.
        assert!(Containment::STRICT.has_size());
        assert!(!Containment::STRICT.has_inline_size());
        assert!(!Containment::CONTENT.has_size());
        assert!(Containment::CONTENT.has_layout());
        assert!(Containment::CONTENT.has_style());
        assert!(Containment::CONTENT.has_paint());
    }

    #[test]
    fn serializes_contain_in_canonical_order() -> Result<(), ContainParseError> {
        assert_eq!(Containment::NONE.to_string(), "none");
        assert_eq!(Containment::STRICT.to_string(), "strict");
        assert_eq!(Containment::CONTENT.to_string(), "content");
        assert_eq!(Containment::SIZE.to_string(), "size");
        assert_eq!(Containment::INLINE_SIZE.to_string(), "inline-size");
        assert_eq!(
            Containment::SIZE.union(Containment::LAYOUT).to_string(),
            "size layout"
        );
        assert_eq!(contain("layout paint style size")?.to_string(), "strict");
        assert_eq!(contain("style layout paint")?.to_string(), "content");
        Ok(())
    }

    #[test]
    fn rejects_invalid_contain_values() {
        assert_eq!(contain(""), Err(ContainParseError::Empty));
        assert_eq!(contain("auto"), Err(ContainParseError::UnknownKeyword));
        assert_eq!(contain("legacy"), Err(ContainParseError::UnknownKeyword));
        assert_eq!(
            contain("layout layout"),
            Err(ContainParseError::DuplicateKeyword)
        );
        assert_eq!(
            contain("size layout size"),
            Err(ContainParseError::DuplicateKeyword)
        );
        assert_eq!(
            contain("size inline-size"),
            Err(ContainParseError::ConflictingKeywords)
        );
        assert_eq!(
            contain("inline-size size"),
            Err(ContainParseError::ConflictingKeywords)
        );
        assert_eq!(
            contain("strict layout"),
            Err(ContainParseError::InvalidSyntax)
        );
        assert_eq!(contain("none none"), Err(ContainParseError::InvalidSyntax));
        assert_eq!(
            contain("content paint"),
            Err(ContainParseError::InvalidSyntax)
        );
        assert_eq!(contain("10px"), Err(ContainParseError::InvalidSyntax));
    }

    #[test]
    fn is_case_insensitive() {
        assert_eq!(
            contain("SIZE Layout"),
            Ok(Containment::SIZE.union(Containment::LAYOUT))
        );
        assert_eq!(content_visibility("HIDDEN"), Ok(ContentVisibility::Hidden));
        assert_eq!(intrinsic_size("AUTO 1PX"), intrinsic_size("auto 1px"));
    }

    #[test]
    fn reports_containment_effects() {
        assert!(!Containment::SIZE.establishes_formatting_context());
        assert!(!Containment::INLINE_SIZE.establishes_formatting_context());
        assert!(Containment::LAYOUT.establishes_formatting_context());
        assert!(Containment::PAINT.establishes_formatting_context());
        assert!(Containment::LAYOUT.is_stacking_context());
        assert!(Containment::PAINT.is_stacking_context());
        assert!(!Containment::STYLE.is_stacking_context());
        assert!(Containment::LAYOUT.is_positioning_containing_block());
        assert!(Containment::PAINT.is_positioning_containing_block());
        assert!(!Containment::SIZE.is_positioning_containing_block());
        assert!(Containment::NONE.is_empty());
        assert_eq!(Containment::empty(), Containment::NONE);
    }

    #[test]
    fn parses_content_visibility() {
        assert_eq!(
            content_visibility("visible"),
            Ok(ContentVisibility::Visible)
        );
        assert_eq!(content_visibility("auto"), Ok(ContentVisibility::Auto));
        assert_eq!(content_visibility("hidden"), Ok(ContentVisibility::Hidden));
        assert_eq!(ContentVisibility::default(), ContentVisibility::Visible);
        assert_eq!(ContentVisibility::Hidden.to_string(), "hidden");
    }

    #[test]
    fn rejects_invalid_content_visibility_values() {
        assert_eq!(content_visibility(""), Err(ContainParseError::Empty));
        assert_eq!(
            content_visibility("none"),
            Err(ContainParseError::UnknownKeyword)
        );
        assert_eq!(
            content_visibility("visible hidden"),
            Err(ContainParseError::InvalidSyntax)
        );
        assert_eq!(
            content_visibility("1"),
            Err(ContainParseError::InvalidSyntax)
        );
    }

    #[test]
    fn content_visibility_skipping_and_containment() {
        // `visible` never skips and applies no containment.
        assert!(!ContentVisibility::Visible.skips_contents(true));
        assert!(!ContentVisibility::Visible.skips_contents(false));
        assert_eq!(
            ContentVisibility::Visible.used_containment(true),
            Containment::NONE
        );

        // `auto` keeps layout/style/paint containment while relevant and adds
        // size containment while skipping.
        assert_eq!(ContentVisibility::Auto.containment(), Containment::CONTENT);
        assert!(!ContentVisibility::Auto.skips_contents(true));
        assert_eq!(
            ContentVisibility::Auto.used_containment(true),
            Containment::CONTENT
        );
        assert!(ContentVisibility::Auto.skips_contents(false));
        assert_eq!(
            ContentVisibility::Auto.used_containment(false),
            Containment::CONTENT.union(Containment::SIZE)
        );
        assert!(ContentVisibility::Auto.preserves_skipped_content_access());

        // `hidden` always skips, so size containment is always on.
        assert!(ContentVisibility::Hidden.skips_contents(true));
        assert!(ContentVisibility::Hidden.skips_contents(false));
        assert_eq!(
            ContentVisibility::Hidden.used_containment(true),
            Containment::CONTENT.union(Containment::SIZE)
        );
        assert!(!ContentVisibility::Hidden.preserves_skipped_content_access());
        assert!(!ContentVisibility::Visible.preserves_skipped_content_access());
    }

    #[test]
    fn parses_contain_intrinsic_size_entries() -> Result<(), ContainParseError> {
        let ctx = ValueContext::default();

        let none = intrinsic_size("none")?;
        assert_eq!(none.width, IntrinsicSize::None);
        assert_eq!(none.height, IntrinsicSize::None);
        assert_eq!(none.resolve(&ctx, None, None), (None, None));

        let one = intrinsic_size("1px")?;
        assert_eq!(one.resolve(&ctx, None, None), (Some(1.0), Some(1.0)));

        let two = intrinsic_size("2em 3px")?;
        assert_eq!(two.resolve(&ctx, None, None), (Some(32.0), Some(3.0)));

        let zero = intrinsic_size("0")?;
        assert_eq!(zero.resolve(&ctx, None, None), (Some(0.0), Some(0.0)));

        assert_eq!(
            intrinsic_size("1px auto 2px")?,
            ContainIntrinsicSize {
                width: IntrinsicSize::Length(LengthPercentage::Length(1.0, LengthUnit::Px)),
                height: IntrinsicSize::AutoLength(LengthPercentage::Length(2.0, LengthUnit::Px)),
            }
        );
        assert_eq!(intrinsic_size("5px 5px"), intrinsic_size("5px"));
        Ok(())
    }

    #[test]
    fn resolves_auto_against_last_remembered_size() -> Result<(), ContainParseError> {
        let ctx = ValueContext::default();
        let auto_length = intrinsic_size("auto 10px")?;
        assert!(auto_length.width.has_auto());
        assert_eq!(
            auto_length.resolve(&ctx, None, None),
            (Some(10.0), Some(10.0))
        );
        assert_eq!(
            auto_length.resolve(&ctx, Some(120.0), Some(45.0)),
            (Some(120.0), Some(45.0))
        );

        let auto_none = intrinsic_size("auto none")?;
        assert_eq!(auto_none.width, IntrinsicSize::AutoNone);
        assert_eq!(auto_none.resolve(&ctx, None, None), (None, None));
        assert_eq!(
            auto_none.resolve(&ctx, Some(80.0), Some(60.0)),
            (Some(80.0), Some(60.0))
        );
        Ok(())
    }

    #[test]
    fn resolves_one_sided_entries() -> Result<(), ContainParseError> {
        let ctx = ValueContext::default();
        let mixed = intrinsic_size("none auto 4px")?;
        assert_eq!(mixed.width, IntrinsicSize::None);
        assert_eq!(mixed.resolve(&ctx, Some(9.0), Some(9.0)), (None, Some(9.0)));
        assert_eq!(mixed.resolve(&ctx, None, None), (None, Some(4.0)));
        Ok(())
    }

    #[test]
    fn resolves_calc_lengths() -> Result<(), ContainParseError> {
        let ctx = ValueContext::default();
        let calc = intrinsic_size("calc(1px + 2px)")?;
        assert_eq!(calc.resolve(&ctx, None, None), (Some(3.0), Some(3.0)));
        Ok(())
    }

    #[test]
    fn parses_intrinsic_size_longhand() {
        assert_eq!(intrinsic_size_axis("none"), Ok(IntrinsicSize::None));
        assert_eq!(
            intrinsic_size_axis("auto 4px"),
            Ok(IntrinsicSize::AutoLength(LengthPercentage::Length(
                4.0,
                crate::values::LengthUnit::Px
            )))
        );
        assert_eq!(
            intrinsic_size_axis("12px"),
            Ok(IntrinsicSize::Length(LengthPercentage::Length(
                12.0,
                crate::values::LengthUnit::Px
            )))
        );
        assert_eq!(intrinsic_size_axis(""), Err(ContainParseError::Empty));
        assert_eq!(
            intrinsic_size_axis("1px none"),
            Err(ContainParseError::InvalidSyntax)
        );
        assert_eq!(
            intrinsic_size_axis("none auto"),
            Err(ContainParseError::InvalidSyntax)
        );
    }

    #[test]
    fn rejects_invalid_contain_intrinsic_size_values() {
        assert_eq!(intrinsic_size(""), Err(ContainParseError::Empty));
        assert_eq!(
            intrinsic_size("legacy"),
            Err(ContainParseError::UnknownKeyword)
        );
        assert_eq!(intrinsic_size("10%"), Err(ContainParseError::InvalidLength));
        assert_eq!(
            intrinsic_size("1px 1%"),
            Err(ContainParseError::InvalidLength)
        );
        assert_eq!(
            intrinsic_size("2em 3px 5px"),
            Err(ContainParseError::TooManyValues)
        );
        assert_eq!(
            intrinsic_size("-1px"),
            Err(ContainParseError::NegativeLength)
        );
        assert_eq!(
            intrinsic_size("auto"),
            Err(ContainParseError::InvalidSyntax)
        );
        assert_eq!(
            intrinsic_size("auto legacy"),
            Err(ContainParseError::UnknownKeyword)
        );
        assert_eq!(
            intrinsic_size("auto -2px"),
            Err(ContainParseError::NegativeLength)
        );
        assert_eq!(
            intrinsic_size("1px auto"),
            Err(ContainParseError::InvalidSyntax)
        );
        assert_eq!(
            intrinsic_size("auto 1px 1px auto"),
            Err(ContainParseError::InvalidSyntax)
        );
    }

    #[test]
    fn defaults_to_no_intrinsic_size() {
        let default = ContainIntrinsicSize::default();
        assert_eq!(default.width, IntrinsicSize::None);
        assert_eq!(default.height, IntrinsicSize::None);
        assert_eq!(IntrinsicSize::default(), IntrinsicSize::None);
    }
}
