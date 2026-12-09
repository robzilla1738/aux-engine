//! CSS View Transitions syntax: `view-transition-name`, `view-transition-class`, and the
//! view transition pseudo-element selectors.
//!
//! Spec: W3C CSS View Transitions Module Level 1 §2.1 (`view-transition-name`) and §3.2
//! (view transition pseudo-elements); W3C CSS View Transitions Module Level 2 §5.2.1
//! (`<pt-name-selector>`), §10.3 (`view-transition-class`), §10.4
//! (`<pt-name-and-class-selector>`), and §11.3 (`auto`/`match-element` values).
//!
//! View transition pseudo-elements are selected from their *originating* element rather than
//! from their parent pseudo-element (Level 1 §3.2, Level 2 §5.2): `:root::view-transition-group(*)`
//! matches, while `:root::view-transition::view-transition-group(*)` does not. This module
//! therefore models the argument grammar independently of selector chaining; the selector
//! layer keeps its "one pseudo-element per compound" rule.
//!
//! [`ViewTransitionPseudoElement::to_pseudo_element`] and the [`TryFrom`] implementation bridge
//! to [`crate::selector::PseudoElement`], which stores the raw argument string. The selector
//! parser currently accepts only the simple `<pt-name-selector>` argument form, so class
//! selectors survive serialization through this bridge even though the selector layer does not
//! yet parse them itself.

use std::fmt;
use std::str::FromStr;

use crate::parser::{ComponentValue, parse_component_values_str, trim_whitespace_slice};
use crate::selector::{PseudoElement, Specificity};
use crate::tokenizer::Token;

/// Errors parsing a view transition value or pseudo-element selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ViewTransitionParseError {
    /// No value was supplied where one is required.
    Empty,
    /// A token is not a valid `<custom-ident>` (not an identifier, a CSS-wide keyword, or
    /// `default`).
    NotCustomIdent,
    /// A keyword is excluded by the property grammar (`none` inside a class list).
    ReservedIdent,
    /// The input is not one of the five view transition pseudo-elements.
    InvalidPseudoElement,
    /// The pseudo-element is valid but is not a view transition pseudo-element.
    NotAViewTransitionPseudoElement,
    /// The pseudo-element argument is not a `<pt-name-and-class-selector>`.
    InvalidPseudoArgument,
    /// Whitespace appears between the components of `<pt-name-and-class-selector>`.
    ///
    /// Spec: CSS View Transitions Level 2 §10.4 (white space is forbidden between the name
    /// selector and class selector, and between class selector components).
    WhitespaceNotAllowed,
    /// Extra component values follow a complete value.
    UnexpectedValue,
}

impl fmt::Display for ViewTransitionParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("empty CSS view transition value"),
            Self::NotCustomIdent => f.write_str("not a valid <custom-ident>"),
            Self::ReservedIdent => f.write_str("reserved keyword is not allowed here"),
            Self::InvalidPseudoElement => f.write_str("invalid view transition pseudo-element"),
            Self::NotAViewTransitionPseudoElement => {
                f.write_str("not a view transition pseudo-element")
            }
            Self::InvalidPseudoArgument => {
                f.write_str("invalid view transition pseudo-element argument")
            }
            Self::WhitespaceNotAllowed => f.write_str(
                "whitespace is not allowed inside a view transition pseudo-element argument",
            ),
            Self::UnexpectedValue => {
                f.write_str("unexpected CSS value after view transition value")
            }
        }
    }
}

impl std::error::Error for ViewTransitionParseError {}

/// Returns `true` when `ident` can be used as the `<custom-ident>` branch of
/// `view-transition-name`.
///
/// The `none`, `auto`, and `match-element` keywords are excluded from `<custom-ident>` for this
/// property, as are the CSS-wide keywords and `default`.
///
/// Spec: CSS View Transitions Level 1 §2.1; Level 2 §11.3.
#[must_use]
pub fn is_view_transition_name_ident(ident: &str) -> bool {
    is_ident_syntax(ident)
        && !is_reserved_ident(ident)
        && !ident.eq_ignore_ascii_case("none")
        && !ident.eq_ignore_ascii_case("auto")
        && !ident.eq_ignore_ascii_case("match-element")
}

/// Returns `true` when `ident` can be used as one of the `<custom-ident>` values of
/// `view-transition-class`.
///
/// In addition to the generic `<custom-ident>` exclusions, `none` is invalid for this property
/// even when combined with another identifier.
///
/// Spec: CSS View Transitions Level 2 §10.3.
#[must_use]
pub fn is_view_transition_class_ident(ident: &str) -> bool {
    is_ident_syntax(ident) && !is_reserved_ident(ident) && !ident.eq_ignore_ascii_case("none")
}

/// Computed value of the `view-transition-name` property.
///
/// Spec: CSS View Transitions Level 1 §2.1 (`none | <custom-ident>`); Level 2 §11.3 adds the
/// `auto` and `match-element` keywords.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ViewTransitionName {
    /// `none`: the element does not participate independently in a view transition.
    None,
    /// `auto`: resolve to the element's `id`, or a generated `-ua-` name.
    Auto,
    /// `match-element`: resolve to a generated name based on element identity.
    MatchElement,
    /// `<custom-ident>`: an explicit tree-scoped view transition name.
    Custom(String),
}

impl ViewTransitionName {
    /// Parses a `view-transition-name` value from component values.
    ///
    /// # Errors
    /// Returns [`ViewTransitionParseError`] for empty input, reserved identifiers, non-identifier
    /// tokens, or trailing values.
    pub fn parse(values: &[ComponentValue]) -> Result<Self, ViewTransitionParseError> {
        let trimmed = trim_whitespace_slice(values);
        let [single] = trimmed else {
            return Err(if trimmed.is_empty() {
                ViewTransitionParseError::Empty
            } else {
                ViewTransitionParseError::UnexpectedValue
            });
        };
        let ComponentValue::PreservedToken(Token::Ident(ident)) = single else {
            return Err(ViewTransitionParseError::NotCustomIdent);
        };
        if ident.eq_ignore_ascii_case("none") {
            Ok(Self::None)
        } else if ident.eq_ignore_ascii_case("auto") {
            Ok(Self::Auto)
        } else if ident.eq_ignore_ascii_case("match-element") {
            Ok(Self::MatchElement)
        } else if is_view_transition_name_ident(ident) {
            Ok(Self::Custom(ident.clone()))
        } else {
            Err(ViewTransitionParseError::NotCustomIdent)
        }
    }

    /// Parses a `view-transition-name` value from a string.
    ///
    /// # Errors
    /// Returns [`ViewTransitionParseError`] under the same conditions as
    /// [`Self::parse`].
    pub fn parse_str(input: &str) -> Result<Self, ViewTransitionParseError> {
        Self::parse(&parse_component_values_str(input))
    }

    /// Returns the explicit name for the [`Self::Custom`] variant.
    #[must_use]
    pub fn custom_ident(&self) -> Option<&str> {
        match self {
            Self::Custom(name) => Some(name),
            Self::None | Self::Auto | Self::MatchElement => None,
        }
    }

    /// Returns `true` for [`Self::None`].
    #[must_use]
    pub const fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }
}

impl fmt::Display for ViewTransitionName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => f.write_str("none"),
            Self::Auto => f.write_str("auto"),
            Self::MatchElement => f.write_str("match-element"),
            Self::Custom(name) => f.write_str(name),
        }
    }
}

impl FromStr for ViewTransitionName {
    type Err = ViewTransitionParseError;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        Self::parse_str(input)
    }
}

/// Computed value of the `view-transition-class` property.
///
/// Spec: CSS View Transitions Level 2 §10.3 (`none | <custom-ident>+`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ViewTransitionClass {
    /// `none`: no classes apply to the named view transition pseudo-elements.
    None,
    /// One or more `<custom-ident>` values, in source order. Invariant: never empty.
    Classes(Vec<String>),
}

impl ViewTransitionClass {
    /// Parses a `view-transition-class` value from component values.
    ///
    /// # Errors
    /// Returns [`ViewTransitionParseError`] for empty input, non-identifier tokens, the
    /// CSS-wide keywords or `default`, or `none` combined with other identifiers.
    pub fn parse(values: &[ComponentValue]) -> Result<Self, ViewTransitionParseError> {
        let trimmed = trim_whitespace_slice(values);
        let mut idents = Vec::new();
        for value in trimmed {
            match value {
                ComponentValue::PreservedToken(Token::Whitespace) => {}
                ComponentValue::PreservedToken(Token::Ident(ident)) => idents.push(ident),
                _ => return Err(ViewTransitionParseError::NotCustomIdent),
            }
        }
        if idents.is_empty() {
            return Err(ViewTransitionParseError::Empty);
        }
        if idents.len() == 1 && idents[0].eq_ignore_ascii_case("none") {
            return Ok(Self::None);
        }
        if idents
            .iter()
            .any(|ident| ident.eq_ignore_ascii_case("none"))
        {
            return Err(ViewTransitionParseError::ReservedIdent);
        }
        let mut classes = Vec::with_capacity(idents.len());
        for ident in idents {
            if !is_view_transition_class_ident(ident) {
                return Err(ViewTransitionParseError::NotCustomIdent);
            }
            classes.push(ident.clone());
        }
        Ok(Self::Classes(classes))
    }

    /// Parses a `view-transition-class` value from a string.
    ///
    /// # Errors
    /// Returns [`ViewTransitionParseError`] under the same conditions as
    /// [`Self::parse`].
    pub fn parse_str(input: &str) -> Result<Self, ViewTransitionParseError> {
        Self::parse(&parse_component_values_str(input))
    }

    /// Returns the class identifiers, or an empty slice for [`Self::None`].
    #[must_use]
    pub fn classes(&self) -> &[String] {
        match self {
            Self::None => &[],
            Self::Classes(classes) => classes,
        }
    }

    /// Returns `true` for [`Self::None`].
    #[must_use]
    pub const fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }
}

impl fmt::Display for ViewTransitionClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => f.write_str("none"),
            Self::Classes(classes) => f.write_str(&classes.join(" ")),
        }
    }
}

impl FromStr for ViewTransitionClass {
    type Err = ViewTransitionParseError;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        Self::parse_str(input)
    }
}

/// The `<pt-name-selector>` argument of a named view transition pseudo-element.
///
/// Spec: CSS View Transitions Level 2 §5.2.1 (`<pt-name-selector> = '*' | <custom-ident>`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ViewTransitionPseudoName {
    /// `*`: matches every view transition name.
    All,
    /// `<custom-ident>`: matches that exact, case-sensitive view transition name.
    Named(String),
}

impl ViewTransitionPseudoName {
    /// Parses a `<pt-name-selector>` from component values.
    ///
    /// # Errors
    /// Returns [`ViewTransitionParseError`] for empty input, non-identifier tokens, the
    /// CSS-wide keywords or `default`, or trailing values.
    pub fn parse(values: &[ComponentValue]) -> Result<Self, ViewTransitionParseError> {
        let trimmed = trim_whitespace_slice(values);
        let [single] = trimmed else {
            return Err(if trimmed.is_empty() {
                ViewTransitionParseError::Empty
            } else {
                ViewTransitionParseError::InvalidPseudoArgument
            });
        };
        match single {
            ComponentValue::PreservedToken(Token::Delim('*')) => Ok(Self::All),
            ComponentValue::PreservedToken(Token::Ident(ident)) if !is_reserved_ident(ident) => {
                Ok(Self::Named(ident.clone()))
            }
            ComponentValue::PreservedToken(Token::Ident(_)) => {
                Err(ViewTransitionParseError::NotCustomIdent)
            }
            _ => Err(ViewTransitionParseError::InvalidPseudoArgument),
        }
    }

    /// Parses a `<pt-name-selector>` from a string.
    ///
    /// # Errors
    /// Returns [`ViewTransitionParseError`] under the same conditions as
    /// [`Self::parse`].
    pub fn parse_str(input: &str) -> Result<Self, ViewTransitionParseError> {
        Self::parse(&parse_component_values_str(input))
    }

    /// Returns `true` when this selector matches `name`; `*` matches every name.
    ///
    /// View transition names are tree-scoped `<custom-ident>` values, so comparison is
    /// case-sensitive.
    #[must_use]
    pub fn matches(&self, name: &str) -> bool {
        match self {
            Self::All => true,
            Self::Named(expected) => expected == name,
        }
    }
}

impl fmt::Display for ViewTransitionPseudoName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::All => f.write_str("*"),
            Self::Named(name) => f.write_str(name),
        }
    }
}

/// The `<pt-name-and-class-selector>` argument of a named view transition pseudo-element.
///
/// The grammar is `<pt-name-selector> <pt-class-selector>? | <pt-class-selector>`, where
/// `<pt-class-selector> = ['.' <custom-ident>]+` and white space is forbidden between
/// components. A class-only argument is represented as [`ViewTransitionPseudoName::All`] with a
/// non-empty class list and serializes without the `*`, e.g. `.card`.
///
/// Spec: CSS View Transitions Level 2 §5.2.1 and §10.4.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ViewTransitionPseudoSelector {
    name: ViewTransitionPseudoName,
    classes: Vec<String>,
}

impl ViewTransitionPseudoSelector {
    /// Parses a `<pt-name-and-class-selector>` from component values (the contents of the
    /// pseudo-element's parentheses, without the parentheses themselves).
    ///
    /// # Errors
    /// Returns [`ViewTransitionParseError`] for an empty argument, a missing identifier after
    /// `.`, an unexpected token, an invalid class identifier, or internal whitespace.
    pub fn parse(values: &[ComponentValue]) -> Result<Self, ViewTransitionParseError> {
        let trimmed = trim_whitespace_slice(values);
        if trimmed.is_empty() {
            return Err(ViewTransitionParseError::Empty);
        }
        let mut position = 0;
        let name = match &trimmed[0] {
            ComponentValue::PreservedToken(Token::Ident(ident)) => {
                if is_reserved_ident(ident) {
                    return Err(ViewTransitionParseError::NotCustomIdent);
                }
                position = 1;
                ViewTransitionPseudoName::Named(ident.clone())
            }
            ComponentValue::PreservedToken(Token::Delim('*')) => {
                position = 1;
                ViewTransitionPseudoName::All
            }
            // A leading `.` is the class-only form of the grammar; leave it for the loop.
            ComponentValue::PreservedToken(Token::Delim('.')) => ViewTransitionPseudoName::All,
            _ => return Err(ViewTransitionParseError::InvalidPseudoArgument),
        };

        let mut classes = Vec::new();
        while let Some(value) = trimmed.get(position) {
            match value {
                ComponentValue::PreservedToken(Token::Whitespace) => {
                    return Err(ViewTransitionParseError::WhitespaceNotAllowed);
                }
                ComponentValue::PreservedToken(Token::Delim('.')) => {
                    let Some(next) = trimmed.get(position + 1) else {
                        return Err(ViewTransitionParseError::InvalidPseudoArgument);
                    };
                    match next {
                        ComponentValue::PreservedToken(Token::Ident(ident)) => {
                            if is_reserved_ident(ident) {
                                return Err(ViewTransitionParseError::NotCustomIdent);
                            }
                            classes.push(ident.clone());
                        }
                        ComponentValue::PreservedToken(Token::Whitespace) => {
                            return Err(ViewTransitionParseError::WhitespaceNotAllowed);
                        }
                        _ => return Err(ViewTransitionParseError::InvalidPseudoArgument),
                    }
                    position += 2;
                }
                _ => return Err(ViewTransitionParseError::InvalidPseudoArgument),
            }
        }
        Ok(Self { name, classes })
    }

    /// Parses a `<pt-name-and-class-selector>` from a string.
    ///
    /// # Errors
    /// Returns [`ViewTransitionParseError`] under the same conditions as
    /// [`Self::parse`].
    pub fn parse_str(input: &str) -> Result<Self, ViewTransitionParseError> {
        Self::parse(&parse_component_values_str(input))
    }

    /// Returns the name selector (`*` or an identifier).
    #[must_use]
    pub const fn name(&self) -> &ViewTransitionPseudoName {
        &self.name
    }

    /// Returns the class selector identifiers, in source order.
    #[must_use]
    pub fn classes(&self) -> &[String] {
        &self.classes
    }

    /// Returns `true` when this selector matches a pseudo-element generated for `name` and
    /// carrying all of `classes`.
    ///
    /// Spec: CSS View Transitions Level 2 §5.2.1 and §10.4.
    #[must_use]
    pub fn matches(&self, name: &str, classes: &[String]) -> bool {
        self.name.matches(name) && self.classes.iter().all(|class| classes.contains(class))
    }

    /// Specificity of this pseudo-element selector.
    ///
    /// A `<pt-name-selector>` containing a `<custom-ident>`, or a `<pt-class-selector>`
    /// containing at least one identifier, contributes type-selector specificity; `*` with an
    /// empty class selector contributes zero.
    ///
    /// Spec: CSS View Transitions Level 2 §5.2.1 and §10.4.
    #[must_use]
    pub fn specificity(&self) -> Specificity {
        if matches!(self.name, ViewTransitionPseudoName::Named(_)) || !self.classes.is_empty() {
            Specificity::new(0, 0, 1)
        } else {
            Specificity::ZERO
        }
    }
}

impl fmt::Display for ViewTransitionPseudoSelector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let ViewTransitionPseudoName::Named(name) = &self.name {
            f.write_str(name)?;
        } else if self.classes.is_empty() {
            f.write_str("*")?;
        }
        for class in &self.classes {
            f.write_str(".")?;
            f.write_str(class)?;
        }
        Ok(())
    }
}

impl FromStr for ViewTransitionPseudoSelector {
    type Err = ViewTransitionParseError;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        Self::parse_str(input)
    }
}

/// Kind of a view transition pseudo-element, and its position in the pseudo-element tree.
///
/// Spec: CSS View Transitions Level 1 §3.2 and Level 2 §5.2:
///
/// ```text
/// ::view-transition
/// └─ ::view-transition-group(name)
///    └─ ::view-transition-image-pair(name)
///       ├─ ::view-transition-old(name)
///       └─ ::view-transition-new(name)
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ViewTransitionPseudoElementKind {
    /// `::view-transition`, the tree root.
    Root,
    /// `::view-transition-group()`, the named subtree root.
    Group,
    /// `::view-transition-image-pair()`.
    ImagePair,
    /// `::view-transition-old()`.
    Old,
    /// `::view-transition-new()`.
    New,
}

impl ViewTransitionPseudoElementKind {
    /// Returns the pseudo-element name without the `::` prefix or parentheses.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Root => "view-transition",
            Self::Group => "view-transition-group",
            Self::ImagePair => "view-transition-image-pair",
            Self::Old => "view-transition-old",
            Self::New => "view-transition-new",
        }
    }

    /// Returns `true` for the four named kinds that take a `<pt-name-selector>` argument.
    #[must_use]
    pub const fn is_named(self) -> bool {
        !matches!(self, Self::Root)
    }

    /// Returns the kind of this pseudo-element's parent in the view transition tree.
    #[must_use]
    pub const fn parent(self) -> Option<Self> {
        match self {
            Self::Root => None,
            Self::Group => Some(Self::Root),
            Self::ImagePair => Some(Self::Group),
            Self::Old | Self::New => Some(Self::ImagePair),
        }
    }
}

/// A parsed view transition pseudo-element selector.
///
/// The five pseudo-elements are selected directly from their originating element, not from
/// their parent pseudo-element, so they never form a selector chain.
///
/// Spec: CSS View Transitions Level 1 §3.2 and Level 2 §5.2.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ViewTransitionPseudoElement {
    /// `::view-transition`.
    Root,
    /// `::view-transition-group(<pt-name-and-class-selector>)`.
    Group(ViewTransitionPseudoSelector),
    /// `::view-transition-image-pair(<pt-name-and-class-selector>)`.
    ImagePair(ViewTransitionPseudoSelector),
    /// `::view-transition-old(<pt-name-and-class-selector>)`.
    Old(ViewTransitionPseudoSelector),
    /// `::view-transition-new(<pt-name-and-class-selector>)`.
    New(ViewTransitionPseudoSelector),
}

impl ViewTransitionPseudoElement {
    /// Parses a full view transition pseudo-element selector from component values, e.g.
    /// `[Colon, Colon, Function { name: "view-transition-old", .. }]`.
    ///
    /// # Errors
    /// Returns [`ViewTransitionParseError::InvalidPseudoElement`] when the input is not one of
    /// the five view transition pseudo-elements, and an argument error when the parentheses
    /// contain something other than a `<pt-name-and-class-selector>`.
    pub fn parse(values: &[ComponentValue]) -> Result<Self, ViewTransitionParseError> {
        let trimmed = trim_whitespace_slice(values);
        let [
            ComponentValue::PreservedToken(Token::Colon),
            ComponentValue::PreservedToken(Token::Colon),
            rest @ ..,
        ] = trimmed
        else {
            return Err(ViewTransitionParseError::InvalidPseudoElement);
        };
        let (name, arguments) = match rest {
            [ComponentValue::PreservedToken(Token::Ident(name))] => (name.as_str(), None),
            [ComponentValue::Function { name, value }] => (name.as_str(), Some(value.as_slice())),
            _ => return Err(ViewTransitionParseError::InvalidPseudoElement),
        };
        let lower = name.to_ascii_lowercase();
        match (lower.as_str(), arguments) {
            ("view-transition", None) => Ok(Self::Root),
            ("view-transition-group", Some(args)) => {
                Ok(Self::Group(ViewTransitionPseudoSelector::parse(args)?))
            }
            ("view-transition-image-pair", Some(args)) => {
                Ok(Self::ImagePair(ViewTransitionPseudoSelector::parse(args)?))
            }
            ("view-transition-old", Some(args)) => {
                Ok(Self::Old(ViewTransitionPseudoSelector::parse(args)?))
            }
            ("view-transition-new", Some(args)) => {
                Ok(Self::New(ViewTransitionPseudoSelector::parse(args)?))
            }
            _ => Err(ViewTransitionParseError::InvalidPseudoElement),
        }
    }

    /// Parses a full view transition pseudo-element selector from a string.
    ///
    /// # Errors
    /// Returns [`ViewTransitionParseError`] under the same conditions as
    /// [`Self::parse`].
    pub fn parse_str(input: &str) -> Result<Self, ViewTransitionParseError> {
        Self::parse(&parse_component_values_str(input))
    }

    /// Returns the pseudo-element kind.
    #[must_use]
    pub const fn kind(&self) -> ViewTransitionPseudoElementKind {
        match self {
            Self::Root => ViewTransitionPseudoElementKind::Root,
            Self::Group(_) => ViewTransitionPseudoElementKind::Group,
            Self::ImagePair(_) => ViewTransitionPseudoElementKind::ImagePair,
            Self::Old(_) => ViewTransitionPseudoElementKind::Old,
            Self::New(_) => ViewTransitionPseudoElementKind::New,
        }
    }

    /// Returns the name/class selector, or `None` for `::view-transition`.
    #[must_use]
    pub fn selector(&self) -> Option<&ViewTransitionPseudoSelector> {
        match self {
            Self::Root => None,
            Self::Group(selector)
            | Self::ImagePair(selector)
            | Self::Old(selector)
            | Self::New(selector) => Some(selector),
        }
    }

    /// Returns `true` when this selector matches the pseudo-element generated for the view
    /// transition name `name` carrying all of `classes`.
    ///
    /// `::view-transition` matches no named pseudo-element and always returns `false`.
    /// Spec: CSS View Transitions Level 2 §5.2.1 and §10.4.
    #[must_use]
    pub fn matches(&self, name: &str, classes: &[String]) -> bool {
        self.selector()
            .is_some_and(|selector| selector.matches(name, classes))
    }

    /// Specificity of this pseudo-element selector.
    ///
    /// Spec: CSS View Transitions Level 2 §5.2.1 and §10.4.
    #[must_use]
    pub fn specificity(&self) -> Specificity {
        self.selector()
            .map_or(Specificity::ZERO, ViewTransitionPseudoSelector::specificity)
    }

    /// Converts to the selector layer's pseudo-element representation, storing the canonical
    /// argument string.
    #[must_use]
    pub fn to_pseudo_element(&self) -> PseudoElement {
        match self {
            Self::Root => PseudoElement::ViewTransition,
            Self::Group(selector) => PseudoElement::ViewTransitionGroup(selector.to_string()),
            Self::ImagePair(selector) => {
                PseudoElement::ViewTransitionImagePair(selector.to_string())
            }
            Self::Old(selector) => PseudoElement::ViewTransitionOld(selector.to_string()),
            Self::New(selector) => PseudoElement::ViewTransitionNew(selector.to_string()),
        }
    }
}

impl fmt::Display for ViewTransitionPseudoElement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("::")?;
        f.write_str(self.kind().name())?;
        if let Some(selector) = self.selector() {
            f.write_str("(")?;
            selector.fmt(f)?;
            f.write_str(")")?;
        }
        Ok(())
    }
}

impl FromStr for ViewTransitionPseudoElement {
    type Err = ViewTransitionParseError;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        Self::parse_str(input)
    }
}

impl TryFrom<&PseudoElement> for ViewTransitionPseudoElement {
    type Error = ViewTransitionParseError;

    /// Parses the selector layer's pseudo-element, including any `<pt-name-and-class-selector>`
    /// stored in its argument string.
    ///
    /// # Errors
    /// Returns [`ViewTransitionParseError::NotAViewTransitionPseudoElement`] for any other
    /// pseudo-element, and an argument error when a view transition pseudo-element carries an
    /// invalid argument.
    fn try_from(pseudo: &PseudoElement) -> Result<Self, Self::Error> {
        match pseudo {
            PseudoElement::ViewTransition => Ok(Self::Root),
            PseudoElement::ViewTransitionGroup(argument) => Ok(Self::Group(
                ViewTransitionPseudoSelector::parse_str(argument)?,
            )),
            PseudoElement::ViewTransitionImagePair(argument) => Ok(Self::ImagePair(
                ViewTransitionPseudoSelector::parse_str(argument)?,
            )),
            PseudoElement::ViewTransitionOld(argument) => Ok(Self::Old(
                ViewTransitionPseudoSelector::parse_str(argument)?,
            )),
            PseudoElement::ViewTransitionNew(argument) => Ok(Self::New(
                ViewTransitionPseudoSelector::parse_str(argument)?,
            )),
            _ => Err(ViewTransitionParseError::NotAViewTransitionPseudoElement),
        }
    }
}

/// Parses a `view-transition-name` value from a string.
///
/// # Errors
/// Returns [`ViewTransitionParseError`] under the same conditions as
/// [`ViewTransitionName::parse`].
pub fn parse_view_transition_name(
    input: &str,
) -> Result<ViewTransitionName, ViewTransitionParseError> {
    ViewTransitionName::parse_str(input)
}

/// Parses a `view-transition-class` value from a string.
///
/// # Errors
/// Returns [`ViewTransitionParseError`] under the same conditions as
/// [`ViewTransitionClass::parse`].
pub fn parse_view_transition_class(
    input: &str,
) -> Result<ViewTransitionClass, ViewTransitionParseError> {
    ViewTransitionClass::parse_str(input)
}

/// Parses a view transition pseudo-element selector from a string.
///
/// # Errors
/// Returns [`ViewTransitionParseError`] under the same conditions as
/// [`ViewTransitionPseudoElement::parse`].
pub fn parse_view_transition_pseudo_element(
    input: &str,
) -> Result<ViewTransitionPseudoElement, ViewTransitionParseError> {
    ViewTransitionPseudoElement::parse_str(input)
}

/// Returns `true` for the CSS-wide keywords and `default`, which every `<custom-ident>`
/// excludes.
///
/// Spec: W3C CSS Values and Units Module Level 4 §3.3.
fn is_reserved_ident(ident: &str) -> bool {
    ident.eq_ignore_ascii_case("initial")
        || ident.eq_ignore_ascii_case("inherit")
        || ident.eq_ignore_ascii_case("unset")
        || ident.eq_ignore_ascii_case("revert")
        || ident.eq_ignore_ascii_case("revert-layer")
        || ident.eq_ignore_ascii_case("default")
}

/// Returns `true` when `input` consists of exactly one CSS `<ident-token>`.
fn is_ident_syntax(input: &str) -> bool {
    matches!(
        crate::tokenizer::tokenize(input).as_slice(),
        [Token::Ident(value), Token::Eof] if value == input
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::selector::parse_selector_list_str;

    fn component_values(input: &str) -> Vec<ComponentValue> {
        parse_component_values_str(input)
    }

    fn named(name: &str) -> ViewTransitionPseudoSelector {
        ViewTransitionPseudoSelector {
            name: ViewTransitionPseudoName::Named(name.to_owned()),
            classes: Vec::new(),
        }
    }

    fn with_classes(name: Option<&str>, classes: &[&str]) -> ViewTransitionPseudoSelector {
        ViewTransitionPseudoSelector {
            name: name.map_or(ViewTransitionPseudoName::All, |name| {
                ViewTransitionPseudoName::Named(name.to_owned())
            }),
            classes: classes.iter().map(|class| (*class).to_owned()).collect(),
        }
    }

    #[test]
    fn parses_name_keywords_case_insensitively() {
        assert_eq!(
            ViewTransitionName::parse_str("none"),
            Ok(ViewTransitionName::None)
        );
        assert_eq!(
            ViewTransitionName::parse_str("NONE"),
            Ok(ViewTransitionName::None)
        );
        assert_eq!(
            ViewTransitionName::parse_str(" Auto "),
            Ok(ViewTransitionName::Auto)
        );
        assert_eq!(
            ViewTransitionName::parse_str("Match-Element"),
            Ok(ViewTransitionName::MatchElement)
        );
        assert_eq!(
            ViewTransitionName::parse(&component_values(" none ")),
            Ok(ViewTransitionName::None)
        );
    }

    #[test]
    fn parses_and_preserves_custom_names() {
        assert_eq!(
            ViewTransitionName::parse_str("root"),
            Ok(ViewTransitionName::Custom("root".to_owned()))
        );
        assert_eq!(
            ViewTransitionName::parse_str("Root"),
            Ok(ViewTransitionName::Custom("Root".to_owned()))
        );
        assert_eq!(
            ViewTransitionName::parse_str("--card"),
            Ok(ViewTransitionName::Custom("--card".to_owned()))
        );
        let name = ViewTransitionName::parse_str("main-header");
        assert_eq!(
            name.as_ref()
                .ok()
                .and_then(ViewTransitionName::custom_ident),
            Some("main-header")
        );
        assert_eq!(
            ViewTransitionName::parse_str("none").map(|value| value.is_none()),
            Ok(true)
        );
    }

    #[test]
    fn rejects_invalid_names() {
        assert_eq!(
            ViewTransitionName::parse_str(""),
            Err(ViewTransitionParseError::Empty)
        );
        assert_eq!(
            ViewTransitionName::parse_str("   "),
            Err(ViewTransitionParseError::Empty)
        );
        assert_eq!(
            ViewTransitionName::parse_str("initial"),
            Err(ViewTransitionParseError::NotCustomIdent)
        );
        assert_eq!(
            ViewTransitionName::parse_str("revert-layer"),
            Err(ViewTransitionParseError::NotCustomIdent)
        );
        assert_eq!(
            ViewTransitionName::parse_str("default"),
            Err(ViewTransitionParseError::NotCustomIdent)
        );
        assert_eq!(
            ViewTransitionName::parse_str("10px"),
            Err(ViewTransitionParseError::NotCustomIdent)
        );
        assert_eq!(
            ViewTransitionName::parse_str("\"root\""),
            Err(ViewTransitionParseError::NotCustomIdent)
        );
        assert_eq!(
            ViewTransitionName::parse_str("url(root)"),
            Err(ViewTransitionParseError::NotCustomIdent)
        );
        assert_eq!(
            ViewTransitionName::parse_str("none root"),
            Err(ViewTransitionParseError::UnexpectedValue)
        );
        assert_eq!(
            ViewTransitionName::parse_str("root, other"),
            Err(ViewTransitionParseError::UnexpectedValue)
        );
    }

    #[test]
    fn validates_name_and_class_identifiers() {
        assert!(is_view_transition_name_ident("root"));
        assert!(is_view_transition_name_ident("--card"));
        assert!(!is_view_transition_name_ident("none"));
        assert!(!is_view_transition_name_ident("Auto"));
        assert!(!is_view_transition_name_ident("match-element"));
        assert!(!is_view_transition_name_ident("inherit"));
        assert!(!is_view_transition_name_ident("default"));
        assert!(is_view_transition_class_ident("card"));
        assert!(!is_view_transition_class_ident("none"));
        assert!(!is_view_transition_class_ident("UNSET"));
        assert!(!is_view_transition_class_ident("10px"));
    }

    #[test]
    fn parses_class_lists() {
        assert_eq!(
            ViewTransitionClass::parse_str("none"),
            Ok(ViewTransitionClass::None)
        );
        assert_eq!(
            ViewTransitionClass::parse_str("None"),
            Ok(ViewTransitionClass::None)
        );
        assert_eq!(
            ViewTransitionClass::parse_str(" card   wide "),
            Ok(ViewTransitionClass::Classes(vec![
                "card".to_owned(),
                "wide".to_owned()
            ]))
        );
        assert_eq!(
            ViewTransitionClass::parse_str("card card"),
            Ok(ViewTransitionClass::Classes(vec![
                "card".to_owned(),
                "card".to_owned()
            ]))
        );
        assert_eq!(
            ViewTransitionClass::parse_str("Card"),
            Ok(ViewTransitionClass::Classes(vec!["Card".to_owned()]))
        );
        let class = ViewTransitionClass::parse_str("card wide");
        assert_eq!(
            class.as_ref().ok().map(ViewTransitionClass::classes),
            Some(["card".to_owned(), "wide".to_owned()].as_slice())
        );
    }

    #[test]
    fn rejects_invalid_class_lists() {
        assert_eq!(
            ViewTransitionClass::parse_str(""),
            Err(ViewTransitionParseError::Empty)
        );
        assert_eq!(
            ViewTransitionClass::parse_str("none wide"),
            Err(ViewTransitionParseError::ReservedIdent)
        );
        assert_eq!(
            ViewTransitionClass::parse_str("wide none"),
            Err(ViewTransitionParseError::ReservedIdent)
        );
        assert_eq!(
            ViewTransitionClass::parse_str("initial"),
            Err(ViewTransitionParseError::NotCustomIdent)
        );
        assert_eq!(
            ViewTransitionClass::parse_str("10px"),
            Err(ViewTransitionParseError::NotCustomIdent)
        );
        assert_eq!(
            ViewTransitionClass::parse_str("card, wide"),
            Err(ViewTransitionParseError::NotCustomIdent)
        );
        assert_eq!(
            ViewTransitionClass::parse_str("card; wide"),
            Err(ViewTransitionParseError::NotCustomIdent)
        );
    }

    #[test]
    fn parses_root_pseudo_element() {
        assert_eq!(
            ViewTransitionPseudoElement::parse_str("::view-transition"),
            Ok(ViewTransitionPseudoElement::Root)
        );
        assert_eq!(
            ViewTransitionPseudoElement::parse_str("  ::VIEW-TRANSITION  "),
            Ok(ViewTransitionPseudoElement::Root)
        );
        assert_eq!(
            ViewTransitionPseudoElement::parse(&component_values("::view-transition")),
            Ok(ViewTransitionPseudoElement::Root)
        );
        assert_eq!(
            ViewTransitionPseudoElement::parse_str("::view-transition()"),
            Err(ViewTransitionParseError::InvalidPseudoElement)
        );
        assert_eq!(
            ViewTransitionPseudoElement::parse_str(":view-transition"),
            Err(ViewTransitionParseError::InvalidPseudoElement)
        );
        assert_eq!(
            ViewTransitionPseudoElement::parse_str("::view-transition foo"),
            Err(ViewTransitionParseError::InvalidPseudoElement)
        );
        assert_eq!(
            ViewTransitionPseudoElement::parse_str("::before"),
            Err(ViewTransitionParseError::InvalidPseudoElement)
        );
        assert_eq!(
            ViewTransitionPseudoElement::parse_str("::view-transition-group"),
            Err(ViewTransitionParseError::InvalidPseudoElement)
        );
    }

    #[test]
    fn parses_named_pseudo_elements() {
        assert_eq!(
            ViewTransitionPseudoElement::parse_str("::view-transition-group(root)"),
            Ok(ViewTransitionPseudoElement::Group(named("root")))
        );
        assert_eq!(
            ViewTransitionPseudoElement::parse_str("::view-transition-image-pair(foo-bar)"),
            Ok(ViewTransitionPseudoElement::ImagePair(named("foo-bar")))
        );
        assert_eq!(
            ViewTransitionPseudoElement::parse_str("::view-transition-old(*)"),
            Ok(ViewTransitionPseudoElement::Old(with_classes(None, &[])))
        );
        assert_eq!(
            ViewTransitionPseudoElement::parse_str("::VIEW-TRANSITION-NEW(Root)"),
            Ok(ViewTransitionPseudoElement::New(named("Root")))
        );
    }

    #[test]
    fn parses_class_selectors_inside_pseudo_arguments() {
        assert_eq!(
            ViewTransitionPseudoElement::parse_str("::view-transition-group(root.card.wide)"),
            Ok(ViewTransitionPseudoElement::Group(with_classes(
                Some("root"),
                &["card", "wide"]
            )))
        );
        assert_eq!(
            ViewTransitionPseudoElement::parse_str("::view-transition-old(.card)"),
            Ok(ViewTransitionPseudoElement::Old(with_classes(
                None,
                &["card"]
            )))
        );
        assert_eq!(
            ViewTransitionPseudoElement::parse_str("::view-transition-new(*.card)"),
            Ok(ViewTransitionPseudoElement::New(with_classes(
                None,
                &["card"]
            )))
        );
        assert_eq!(
            ViewTransitionPseudoElement::parse_str("::view-transition-new(*.card.wide)"),
            Ok(ViewTransitionPseudoElement::New(with_classes(
                None,
                &["card", "wide"]
            )))
        );
        assert_eq!(
            ViewTransitionPseudoElement::parse_str("::view-transition-group(root.Card)"),
            Ok(ViewTransitionPseudoElement::Group(with_classes(
                Some("root"),
                &["Card"]
            )))
        );
        // Outer whitespace inside the parentheses is tolerated; the grammar only forbids
        // whitespace *between* the name and class selector components.
        assert_eq!(
            ViewTransitionPseudoElement::parse_str("::view-transition-group( root )"),
            Ok(ViewTransitionPseudoElement::Group(named("root")))
        );
    }

    #[test]
    fn rejects_whitespace_inside_pseudo_arguments() {
        assert_eq!(
            ViewTransitionPseudoElement::parse_str("::view-transition-group(root .card)"),
            Err(ViewTransitionParseError::WhitespaceNotAllowed)
        );
        assert_eq!(
            ViewTransitionPseudoElement::parse_str("::view-transition-group(root. card)"),
            Err(ViewTransitionParseError::WhitespaceNotAllowed)
        );
        assert_eq!(
            ViewTransitionPseudoElement::parse_str("::view-transition-group(. card)"),
            Err(ViewTransitionParseError::WhitespaceNotAllowed)
        );
        assert_eq!(
            ViewTransitionPseudoSelector::parse_str("root .card"),
            Err(ViewTransitionParseError::WhitespaceNotAllowed)
        );
    }

    #[test]
    fn rejects_malformed_pseudo_arguments() {
        assert_eq!(
            ViewTransitionPseudoElement::parse_str("::view-transition-group()"),
            Err(ViewTransitionParseError::Empty)
        );
        assert_eq!(
            ViewTransitionPseudoElement::parse_str("::view-transition-group(.)"),
            Err(ViewTransitionParseError::InvalidPseudoArgument)
        );
        assert_eq!(
            ViewTransitionPseudoElement::parse_str("::view-transition-group(root.)"),
            Err(ViewTransitionParseError::InvalidPseudoArgument)
        );
        assert_eq!(
            ViewTransitionPseudoElement::parse_str("::view-transition-group(.card.)"),
            Err(ViewTransitionParseError::InvalidPseudoArgument)
        );
        assert_eq!(
            ViewTransitionPseudoElement::parse_str("::view-transition-group(root..card)"),
            Err(ViewTransitionParseError::InvalidPseudoArgument)
        );
        assert_eq!(
            ViewTransitionPseudoElement::parse_str("::view-transition-group(*card)"),
            Err(ViewTransitionParseError::InvalidPseudoArgument)
        );
        assert_eq!(
            ViewTransitionPseudoElement::parse_str("::view-transition-group(root*)"),
            Err(ViewTransitionParseError::InvalidPseudoArgument)
        );
        assert_eq!(
            ViewTransitionPseudoElement::parse_str("::view-transition-group(root,)"),
            Err(ViewTransitionParseError::InvalidPseudoArgument)
        );
        assert_eq!(
            ViewTransitionPseudoElement::parse_str("::view-transition-group(10)"),
            Err(ViewTransitionParseError::InvalidPseudoArgument)
        );
        assert_eq!(
            ViewTransitionPseudoElement::parse_str("::view-transition-group(initial)"),
            Err(ViewTransitionParseError::NotCustomIdent)
        );
        assert_eq!(
            ViewTransitionPseudoElement::parse_str("::view-transition-group(root.initial)"),
            Err(ViewTransitionParseError::NotCustomIdent)
        );
        // `none` is a valid `<custom-ident>` in the pseudo-element grammar; it simply never
        // matches because `view-transition-name: none` generates no pseudo-element.
        assert_eq!(
            ViewTransitionPseudoElement::parse_str("::view-transition-group(none)"),
            Ok(ViewTransitionPseudoElement::Group(named("none")))
        );
        assert_eq!(
            ViewTransitionPseudoElement::parse_str("::view-transition-group(.none)"),
            Ok(ViewTransitionPseudoElement::Group(with_classes(
                None,
                &["none"]
            )))
        );
    }

    #[test]
    fn serializes_and_reparses_pseudo_elements() {
        let cases = [
            "::view-transition",
            "::view-transition-group(root)",
            "::view-transition-group(*)",
            "::view-transition-group(root.card)",
            "::view-transition-group(root.card.wide)",
            "::view-transition-image-pair(--pair)",
            "::view-transition-old(root)",
            "::view-transition-new(*)",
            "::view-transition-new(.card)",
        ];
        for case in cases {
            let parsed = ViewTransitionPseudoElement::parse_str(case);
            assert!(parsed.is_ok(), "{case} did not parse");
            if let Ok(parsed) = parsed {
                assert_eq!(parsed.to_string(), case);
                assert_eq!(
                    ViewTransitionPseudoElement::parse_str(&parsed.to_string()),
                    Ok(parsed)
                );
            }
        }
        // `*.card` canonicalizes to the equivalent class-only form.
        let parsed = ViewTransitionPseudoElement::parse_str("::view-transition-new(*.card)");
        assert_eq!(
            parsed.map(|element| element.to_string()),
            Ok("::view-transition-new(.card)".to_owned())
        );
    }

    #[test]
    fn serializes_property_values() {
        let names = [
            (ViewTransitionName::None, "none"),
            (ViewTransitionName::Auto, "auto"),
            (ViewTransitionName::MatchElement, "match-element"),
            (
                ViewTransitionName::Custom("main-header".to_owned()),
                "main-header",
            ),
        ];
        for (value, text) in names {
            assert_eq!(value.to_string(), text);
            assert_eq!(ViewTransitionName::parse_str(text), Ok(value));
        }
        let classes = [
            (ViewTransitionClass::None, "none"),
            (
                ViewTransitionClass::Classes(vec!["card".to_owned(), "wide".to_owned()]),
                "card wide",
            ),
        ];
        for (value, text) in classes {
            assert_eq!(value.to_string(), text);
            assert_eq!(ViewTransitionClass::parse_str(text), Ok(value));
        }
        assert_eq!(ViewTransitionClass::None.classes().len(), 0);
        assert_eq!(
            ViewTransitionName::parse_str("root").map(|name| name.to_string()),
            Ok("root".to_owned())
        );
    }

    #[test]
    fn converts_between_selector_and_view_transition_pseudo_elements() {
        let cases = [
            ("::view-transition", ViewTransitionPseudoElement::Root),
            (
                "::view-transition-group(root)",
                ViewTransitionPseudoElement::Group(named("root")),
            ),
            (
                "::view-transition-image-pair(*.card)",
                ViewTransitionPseudoElement::ImagePair(with_classes(None, &["card"])),
            ),
            (
                "::view-transition-old(foo.bar)",
                ViewTransitionPseudoElement::Old(with_classes(Some("foo"), &["bar"])),
            ),
            (
                "::view-transition-new(*)",
                ViewTransitionPseudoElement::New(with_classes(None, &[])),
            ),
        ];
        for (text, expected) in cases {
            let pseudo = expected.to_pseudo_element();
            assert_eq!(
                ViewTransitionPseudoElement::try_from(&pseudo),
                Ok(expected.clone())
            );
            let direct = ViewTransitionPseudoElement::parse_str(text);
            assert_eq!(direct, Ok(expected));
        }
        assert_eq!(
            ViewTransitionPseudoElement::try_from(&PseudoElement::Before),
            Err(ViewTransitionParseError::NotAViewTransitionPseudoElement)
        );
    }

    #[test]
    fn integrates_with_selector_parser() {
        let parsed = parse_selector_list_str("::view-transition-new(root):only-child");
        assert!(parsed.is_ok());
        if let Ok(list) = parsed {
            let pseudo = list
                .selectors
                .first()
                .and_then(|selector| selector.compounds.last())
                .and_then(|compound| {
                    compound.simples.iter().find_map(|simple| match simple {
                        crate::selector::SimpleSelector::PseudoElement(pseudo) => Some(pseudo),
                        _ => None,
                    })
                });
            assert_eq!(
                pseudo.and_then(|pseudo| ViewTransitionPseudoElement::try_from(pseudo).ok()),
                Some(ViewTransitionPseudoElement::New(named("root")))
            );
        }

        let parsed = parse_selector_list_str("::view-transition-old(*)");
        assert!(parsed.is_ok());
        if let Ok(list) = parsed {
            assert_eq!(
                list.selectors
                    .first()
                    .and_then(|selector| selector.compounds.last())
                    .and_then(|compound| compound.simples.first())
                    .and_then(|simple| match simple {
                        crate::selector::SimpleSelector::PseudoElement(pseudo) =>
                            Some(pseudo.clone()),
                        _ => None,
                    }),
                Some(PseudoElement::ViewTransitionOld("*".to_owned()))
            );
        }
    }

    #[test]
    fn matches_names_and_classes() {
        let selector = with_classes(Some("root"), &["card"]);
        assert!(selector.matches("root", &["card".to_owned(), "wide".to_owned()]));
        assert!(selector.matches("root", &["card".to_owned()]));
        assert!(!selector.matches("Root", &["card".to_owned()]));
        assert!(!selector.matches("root", &["wide".to_owned()]));
        assert!(!selector.matches("root", &[]));

        let all = with_classes(None, &["card"]);
        assert!(all.matches("anything", &["card".to_owned()]));
        assert!(!all.matches("anything", &[]));

        let any = with_classes(None, &[]);
        assert!(any.matches("anything", &[]));

        let element = ViewTransitionPseudoElement::Group(with_classes(Some("root"), &["card"]));
        assert!(element.matches("root", &["card".to_owned()]));
        assert!(!ViewTransitionPseudoElement::Root.matches("root", &[]));
    }

    #[test]
    fn reports_specificity() {
        assert_eq!(named("root").specificity(), Specificity::new(0, 0, 1));
        assert_eq!(with_classes(None, &[]).specificity(), Specificity::ZERO);
        assert_eq!(
            with_classes(None, &["card"]).specificity(),
            Specificity::new(0, 0, 1)
        );
        assert_eq!(
            with_classes(Some("root"), &["card"]).specificity(),
            Specificity::new(0, 0, 1)
        );
        assert_eq!(
            ViewTransitionPseudoElement::Root.specificity(),
            Specificity::ZERO
        );
        assert_eq!(
            ViewTransitionPseudoElement::Old(named("root")).specificity(),
            Specificity::new(0, 0, 1)
        );
    }

    #[test]
    fn models_pseudo_element_tree() {
        use ViewTransitionPseudoElementKind as Kind;
        assert_eq!(Kind::Root.parent(), None);
        assert_eq!(Kind::Group.parent(), Some(Kind::Root));
        assert_eq!(Kind::ImagePair.parent(), Some(Kind::Group));
        assert_eq!(Kind::Old.parent(), Some(Kind::ImagePair));
        assert_eq!(Kind::New.parent(), Some(Kind::ImagePair));
        assert!(!Kind::Root.is_named());
        assert!(Kind::Group.is_named());
        assert!(Kind::ImagePair.is_named());
        assert!(Kind::Old.is_named());
        assert!(Kind::New.is_named());
        assert_eq!(Kind::ImagePair.name(), "view-transition-image-pair");
        assert_eq!(
            ViewTransitionPseudoElement::New(named("root")).kind(),
            Kind::New
        );
        assert_eq!(
            ViewTransitionPseudoElement::parse_str("::view-transition-group(root)")
                .map(|element| element.kind()),
            Ok(Kind::Group)
        );
    }

    #[test]
    fn parses_pseudo_names_directly() {
        assert_eq!(
            ViewTransitionPseudoName::parse(&component_values("*")),
            Ok(ViewTransitionPseudoName::All)
        );
        assert_eq!(
            ViewTransitionPseudoName::parse(&component_values(" root ")),
            Ok(ViewTransitionPseudoName::Named("root".to_owned()))
        );
        assert_eq!(
            ViewTransitionPseudoName::parse_str(""),
            Err(ViewTransitionParseError::Empty)
        );
        assert_eq!(
            ViewTransitionPseudoName::parse(&component_values("root *")),
            Err(ViewTransitionParseError::InvalidPseudoArgument)
        );
        assert_eq!(
            ViewTransitionPseudoName::parse(&component_values("initial")),
            Err(ViewTransitionParseError::NotCustomIdent)
        );
        assert_eq!(
            ViewTransitionPseudoName::parse(&component_values("10")),
            Err(ViewTransitionParseError::InvalidPseudoArgument)
        );
        assert!(ViewTransitionPseudoName::All.matches("anything"));
        assert!(!ViewTransitionPseudoName::Named("root".to_owned()).matches("Root"));
    }

    #[test]
    fn free_functions_match_inherent_parsers() {
        assert_eq!(
            parse_view_transition_name("root"),
            ViewTransitionName::parse_str("root")
        );
        assert_eq!(
            parse_view_transition_class("card wide"),
            ViewTransitionClass::parse_str("card wide")
        );
        assert_eq!(
            parse_view_transition_pseudo_element("::view-transition-old(root)"),
            ViewTransitionPseudoElement::parse_str("::view-transition-old(root)")
        );
        assert_eq!(
            "auto".parse::<ViewTransitionName>(),
            Ok(ViewTransitionName::Auto)
        );
        assert_eq!(
            "card".parse::<ViewTransitionClass>(),
            Ok(ViewTransitionClass::Classes(vec!["card".to_owned()]))
        );
        assert_eq!(
            "root.card".parse::<ViewTransitionPseudoSelector>(),
            Ok(with_classes(Some("root"), &["card"]))
        );
        assert_eq!(
            "::view-transition".parse::<ViewTransitionPseudoElement>(),
            Ok(ViewTransitionPseudoElement::Root)
        );
    }
}
