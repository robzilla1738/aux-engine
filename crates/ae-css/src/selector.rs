// Parser dispatch tables are dense by nature: spec grammar branches map 1:1 onto
// long match statements, and splitting them would obscure the spec traceability.
#![allow(clippy::too_many_lines, clippy::match_same_arms)]

//! Selectors Level 4 parser, specificity calculation, nesting selector support,
//! relative selectors, and rightmost-key extraction.
//!
//! The parser operates on CSS Syntax Level 3 component values rather than performing a second
//! tokenization pass. Unknown selectors are hard parse errors in normal selector lists and are
//! dropped only in the explicitly forgiving contexts defined by the standard (`:is()` and
//! `:where()`).
//!
//! Spec: W3C Selectors Level 4 §3 (Selector Syntax and Structure), §4 (Logical Combinations),
//! §5–§13 (selector forms), §14 (Combinators), §15 (Specificity), and §16 (Grammar); W3C CSS
//! Nesting Module Level 1 §3.1, §4, and §5.

use std::fmt;

use crate::parser::{
    AnPlusB, BlockKind, ComponentValue, parse_an_plus_b, parse_component_values_str,
    split_top_level_commas, trim_whitespace_slice,
};
use crate::tokenizer::Token;

/// Namespace qualification attached to a type, universal, or attribute selector.
///
/// Spec: W3C Selectors Level 4 §5.3 and CSS Namespaces §3.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum NamespaceConstraint {
    /// `*|` — any namespace, including no namespace.
    Any,
    /// `|` — explicitly no namespace.
    None,
    /// `prefix|` — namespace resolved through the stylesheet's `@namespace` mappings.
    Prefix(String),
}

/// A CSS combinator connecting two compound selectors.
///
/// Spec: W3C Selectors Level 4 §14.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Combinator {
    /// Descendant combinator (whitespace).
    Descendant,
    /// Child combinator (`>`).
    Child,
    /// Next-sibling combinator (`+`).
    NextSibling,
    /// Subsequent-sibling combinator (`~`).
    SubsequentSibling,
    /// Experimental column combinator (`||`).
    Column,
}

/// Attribute selector matching operator.
///
/// Spec: W3C Selectors Level 4 §6.1–§6.2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AttributeOperator {
    /// `[attr]` — presence only.
    Exists,
    /// `[attr=value]`.
    Exact,
    /// `[attr~=value]` — whitespace-separated list contains value.
    Includes,
    /// `[attr|=value]` — exact or followed by `-`.
    DashMatch,
    /// `[attr^=value]` — string prefix.
    Prefix,
    /// `[attr$=value]` — string suffix.
    Suffix,
    /// `[attr*=value]` — substring.
    Substring,
}

/// Attribute selector case-sensitivity modifier.
///
/// Spec: W3C Selectors Level 4 §6.3.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AttributeCaseSensitivity {
    /// ASCII case-insensitive matching (`i`).
    AsciiCaseInsensitive,
    /// Case-sensitive matching (`s`).
    CaseSensitive,
}

/// Parsed attribute selector.
///
/// Spec: W3C Selectors Level 4 §6.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AttributeSelector {
    /// Optional namespace qualification on the attribute name.
    pub namespace: Option<NamespaceConstraint>,
    /// Attribute local name.
    pub name: String,
    /// Match operator.
    pub operator: AttributeOperator,
    /// Compared value for operators other than [`AttributeOperator::Exists`].
    pub value: Option<String>,
    /// Optional explicit case modifier.
    pub case_sensitivity: Option<AttributeCaseSensitivity>,
}

/// Directionality argument to `:dir()`.
///
/// Spec: W3C Selectors Level 4 §7.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Directionality {
    /// Left-to-right directionality.
    Ltr,
    /// Right-to-left directionality.
    Rtl,
}

/// An `An+B` child-indexed pseudo-class with an optional `of S` selector list.
///
/// Spec: W3C Selectors Level 4 §13.3.1 and CSS Syntax Level 3 §6.
#[derive(Debug, Clone, PartialEq)]
pub struct NthSelector {
    /// Step and offset.
    pub an_plus_b: AnPlusB,
    /// Optional sibling-filter selector list following `of`.
    pub of: Option<SelectorList>,
}

/// A relative selector anchored against an implicit subject element.
///
/// Spec: W3C Selectors Level 4 §3.4.
#[derive(Debug, Clone, PartialEq)]
pub struct RelativeSelector {
    /// Leading combinator; whitespace omission implies [`Combinator::Descendant`].
    pub combinator: Combinator,
    /// Complex selector evaluated relative to the anchor.
    pub selector: ComplexSelector,
}

/// Standard pseudo-class representation.
///
/// Spec: W3C Selectors Level 4 §4–§13.
#[derive(Debug, Clone, PartialEq)]
pub enum PseudoClass {
    /// `:root` (§13.1).
    Root,
    /// `:heading` or `:heading(<integer>#)` (Selectors 5 §8).
    Heading(Option<Vec<i64>>),
    /// `:empty` (§13.2).
    Empty,
    /// `:first-child` (§13.3.3).
    FirstChild,
    /// `:last-child` (§13.3.4).
    LastChild,
    /// `:only-child` (§13.3.5).
    OnlyChild,
    /// `:first-of-type` (§13.4.3).
    FirstOfType,
    /// `:last-of-type` (§13.4.4).
    LastOfType,
    /// `:only-of-type` (§13.4.5).
    OnlyOfType,
    /// `:nth-child()` (§13.3.1).
    NthChild(Box<NthSelector>),
    /// `:nth-last-child()` (§13.3.2).
    NthLastChild(Box<NthSelector>),
    /// `:nth-of-type()` (§13.4.1).
    NthOfType(AnPlusB),
    /// `:nth-last-of-type()` (§13.4.2).
    NthLastOfType(AnPlusB),
    /// `:nth-col()` (at-risk table pseudo-class).
    NthCol(AnPlusB),
    /// `:nth-last-col()` (at-risk table pseudo-class).
    NthLastCol(AnPlusB),

    /// `:is()` (§4.2).
    Is(SelectorList),
    /// `:not()` (§4.3).
    Not(SelectorList),
    /// `:where()` (§4.4).
    Where(SelectorList),
    /// `:has()` (§4.5).
    Has(Vec<RelativeSelector>),

    /// `:defined` (§5.4).
    Defined,
    /// `:dir()` (§7.1).
    Dir(Directionality),
    /// `:lang()` language-range list (§7.2).
    Lang(Vec<String>),

    /// `:any-link` (§8.1).
    AnyLink,
    /// `:link` (§8.2).
    Link,
    /// `:visited` (§8.2).
    Visited,
    /// `:local-link` (§8).
    LocalLink,
    /// `:target` (§8.3).
    Target,
    /// `:target-within` (§8.3).
    TargetWithin,
    /// `:scope` (§8.4).
    Scope,

    /// `:hover` (§9.1).
    Hover,
    /// `:active` (§9.2).
    Active,
    /// `:focus` (§9.3).
    Focus,
    /// `:focus-visible` (§9.4).
    FocusVisible,
    /// `:focus-within` (§9.5).
    FocusWithin,

    /// `:playing` (§10.1).
    Playing,
    /// `:paused` (§10.1).
    Paused,
    /// `:seeking` (§10.1).
    Seeking,
    /// `:buffering` (§10.2).
    Buffering,
    /// `:stalled` (§10.2).
    Stalled,
    /// `:muted` (§10.3).
    Muted,
    /// `:volume-locked` (§10.3).
    VolumeLocked,

    /// `:open` (§11.1).
    Open,
    /// `:closed` (legacy inverse display state retained for compatibility).
    Closed,
    /// `:popover-open` (§11.2).
    PopoverOpen,
    /// `:modal` (§11.3).
    Modal,
    /// `:fullscreen` (§11.4).
    Fullscreen,
    /// `:picture-in-picture` (§11.5).
    PictureInPicture,
    /// `:active-view-transition` (CSS View Transitions Level 1 §4.2).
    ActiveViewTransition,
    /// `:active-view-transition-type(<custom-ident>#)` (CSS View Transitions Level 2 §3.3).
    ActiveViewTransitionType(Vec<String>),
    /// `:xr-overlay` (`WebXR` DOM Overlays pseudo-class).
    XrOverlay,

    /// `:enabled` (§12.1.1).
    Enabled,
    /// `:disabled` (§12.1.1).
    Disabled,
    /// `:read-only` (§12.1.2).
    ReadOnly,
    /// `:read-write` (§12.1.2).
    ReadWrite,
    /// `:placeholder-shown` (§12.1.3).
    PlaceholderShown,
    /// `:autofill` (§12.1.4; includes `:-webkit-autofill` legacy alias).
    Autofill,
    /// `:default` (§12.1.5).
    Default,
    /// `:checked` (§12.2.1).
    Checked,
    /// `:unchecked` (§12.2.1).
    Unchecked,
    /// `:indeterminate` (§12.2.1).
    Indeterminate,
    /// `:valid` (§12.3.1).
    Valid,
    /// `:invalid` (§12.3.1).
    Invalid,
    /// `:in-range` (§12.3.2).
    InRange,
    /// `:out-of-range` (§12.3.2).
    OutOfRange,
    /// `:required` (§12.3.3).
    Required,
    /// `:optional` (§12.3.3).
    Optional,
    /// `:user-valid` (§12.3.4).
    UserValid,
    /// `:user-invalid` (§12.3.4).
    UserInvalid,

    /// `:blank` input-value pseudo-class.
    Blank,
    /// `:current` time-dimensional pseudo-class.
    Current,
    /// `:past` time-dimensional pseudo-class.
    Past,
    /// `:future` time-dimensional pseudo-class.
    Future,

    /// `:has-slotted` and its tentative functional form (CSS Shadow 1 §3.2.5).
    HasSlotted(Option<SelectorList>),
    /// `:host` with no argument (CSS Scoping §3.2).
    Host,
    /// `:host(<compound-selector-list>)` (CSS Scoping §3.2).
    HostSelector(SelectorList),
    /// `:host-context(<selector>)` (CSS Scoping §3.3).
    HostContext(SelectorList),
    /// Custom element state `:state(<ident>)` (Custom State Pseudo-Class).
    CustomState(String),
}

/// Standard pseudo-element representation.
///
/// Spec: W3C Selectors Level 4 §3.6 plus CSS Pseudo-Elements Level 4, CSS Scoping Level 1,
/// CSS View Transitions Level 1, and Selectors Level 4 Appendix B.
#[derive(Debug, Clone, PartialEq)]
pub enum PseudoElement {
    /// `::before` (or legacy `:before`).
    Before,
    /// `::after` (or legacy `:after`).
    After,
    /// `::first-line` (or legacy `:first-line`).
    FirstLine,
    /// `::first-letter` (or legacy `:first-letter`).
    FirstLetter,
    /// `::selection`.
    Selection,
    /// `::marker`.
    Marker,
    /// `::placeholder`.
    Placeholder,
    /// `::backdrop`.
    Backdrop,
    /// `::file-selector-button`.
    FileSelectorButton,
    /// `::target-text`.
    TargetText,
    /// `::search-text`.
    SearchText,
    /// `::spelling-error`.
    SpellingError,
    /// `::grammar-error`.
    GrammarError,
    /// `::highlight(<name>)`.
    Highlight(String),
    /// `::part(<ident>+)`.
    Part(Vec<String>),
    /// `::slotted(<compound-selector>)`.
    Slotted(Box<CompoundSelector>),
    /// `::cue`.
    Cue,
    /// `::cue-region`.
    CueRegion,
    /// `::details-content`.
    DetailsContent,
    /// `::view-transition`.
    ViewTransition,
    /// `::view-transition-group(<name-or-star>)`.
    ViewTransitionGroup(String),
    /// `::view-transition-image-pair(<name-or-star>)`.
    ViewTransitionImagePair(String),
    /// `::view-transition-old(<name-or-star>)`.
    ViewTransitionOld(String),
    /// `::view-transition-new(<name-or-star>)`.
    ViewTransitionNew(String),
    /// `::picker(<ident>)` (CSS UI Level 4).
    Picker(String),
    /// `::picker-icon` (CSS UI Level 4).
    PickerIcon,
    /// `::scroll-marker-group` (CSS Overflow Level 5).
    ScrollMarkerGroup,
    /// `::scroll-marker` (CSS Overflow Level 5).
    ScrollMarker,
    /// `::scroll-button(<direction-or-star>)` (CSS Overflow Level 5).
    ScrollButton(String),
    /// Unknown non-functional `::-webkit-*` pseudo-element. Required by Selectors Level 4
    /// Appendix B to parse successfully and match nothing unless separately implemented.
    UnknownWebkit(String),
}

/// The CSS Nesting selector `&`.
///
/// Spec: W3C CSS Nesting Module Level 1 §2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NestingSelector;

/// A simple selector inside a compound selector.
///
/// Spec: W3C Selectors Level 4 §3.1.
#[derive(Debug, Clone, PartialEq)]
pub enum SimpleSelector {
    /// Universal selector (`*` or namespace-qualified `*`).
    Universal(Option<NamespaceConstraint>),
    /// Type selector (`div` or namespace-qualified `svg|rect`).
    Type {
        /// Optional namespace qualification.
        namespace: Option<NamespaceConstraint>,
        /// Element local name.
        name: String,
    },
    /// Class selector (`.name`).
    Class(String),
    /// Dash-terminated class prefix including the separator (Selectors 5 §2.1).
    ClassPrefix(String),
    /// ID selector (`#name`).
    Id(String),
    /// Attribute selector.
    Attribute(AttributeSelector),
    /// Pseudo-class.
    PseudoClass(PseudoClass),
    /// Pseudo-element.
    PseudoElement(PseudoElement),
    /// CSS Nesting `&`.
    Nesting,
}

/// One compound selector: type/universal plus subclass and pseudo selectors with no combinator.
///
/// Spec: W3C Selectors Level 4 §3.1 and §16.
#[derive(Debug, Clone, PartialEq)]
pub struct CompoundSelector {
    /// Simple selectors in source order. Invariant: never empty for a parsed compound.
    pub simples: Vec<SimpleSelector>,
}

impl CompoundSelector {
    /// Computes this compound's contribution to specificity.
    ///
    /// Spec: W3C Selectors Level 4 §15.
    #[must_use]
    pub fn specificity(&self) -> Specificity {
        self.simples.iter().fold(Specificity::ZERO, |acc, simple| {
            acc + simple_specificity(simple)
        })
    }

    /// Returns `true` if this compound (or any nested selector inside functional
    /// pseudo-classes/pseudo-elements) contains a CSS Nesting selector (`&`).
    ///
    /// Spec: W3C CSS Nesting Module Level 1 §3.3.
    #[must_use]
    pub fn contains_nesting_selector(&self) -> bool {
        self.simples.iter().any(simple_contains_nesting_selector)
    }

    /// Returns `true` if this compound contains any pseudo-element.
    #[must_use]
    pub fn contains_pseudo_element(&self) -> bool {
        self.simples
            .iter()
            .any(|simple| matches!(simple, SimpleSelector::PseudoElement(_)))
    }

    /// Returns `true` if this compound (or any nested functional selector argument) contains
    /// the `:scope` pseudo-class.
    ///
    /// Spec: W3C Selectors Level 4 §3.4 and §8.4.
    #[must_use]
    pub fn contains_scope_pseudo(&self) -> bool {
        self.simples.iter().any(simple_contains_scope_pseudo)
    }
}

/// A complex selector represented left-to-right. `combinators[i]` connects `compounds[i]`
/// to `compounds[i + 1]`.
///
/// Spec: W3C Selectors Level 4 §3.1.
#[derive(Debug, Clone, PartialEq)]
pub struct ComplexSelector {
    /// Compound selectors in source order.
    pub compounds: Vec<CompoundSelector>,
    /// Combinators between adjacent compounds (`compounds.len() - 1` entries).
    pub combinators: Vec<Combinator>,
}

impl ComplexSelector {
    /// Creates a complex selector after validating representation invariants.
    #[must_use]
    pub fn new(compounds: Vec<CompoundSelector>, combinators: Vec<Combinator>) -> Option<Self> {
        if compounds.is_empty() || combinators.len() + 1 != compounds.len() {
            return None;
        }
        if compounds.iter().any(|compound| compound.simples.is_empty()) {
            return None;
        }
        Some(Self {
            compounds,
            combinators,
        })
    }

    /// Computes selector specificity as the ordered `(a,b,c)` triple.
    ///
    /// Spec: W3C Selectors Level 4 §15.
    #[must_use]
    pub fn specificity(&self) -> Specificity {
        self.compounds
            .iter()
            .fold(Specificity::ZERO, |acc, compound| {
                acc + compound.specificity()
            })
    }

    /// Returns the rightmost (subject) compound selector.
    ///
    /// Parser-produced complex selectors always return `Some`; `None` can only occur if the
    /// public representation is manually constructed in violation of the non-empty invariant.
    #[must_use]
    pub fn subject(&self) -> Option<&CompoundSelector> {
        self.compounds.last()
    }

    /// Returns `true` if any compound contains a pseudo-element.
    #[must_use]
    pub fn contains_pseudo_element(&self) -> bool {
        self.compounds
            .iter()
            .any(CompoundSelector::contains_pseudo_element)
    }

    /// Returns `true` if any compound contains CSS Nesting `&`.
    #[must_use]
    pub fn contains_nesting_selector(&self) -> bool {
        self.compounds
            .iter()
            .any(CompoundSelector::contains_nesting_selector)
    }

    /// Returns `true` when a `:has()` appears inside another `:has()`.
    ///
    /// Nesting substitution can introduce the inner `:has()` after the parser has
    /// already accepted the outer one. Selectors 4 §4.5 makes that result invalid,
    /// including through `:is()`, `:where()`, and `:not()`.
    #[must_use]
    pub fn contains_nested_has(&self) -> bool {
        self.compounds
            .iter()
            .any(|compound| compound_contains_nested_has(compound, false))
    }

    /// Returns `true` if any compound (or nested selector argument) contains `:scope`.
    ///
    /// Spec: W3C Selectors Level 4 §3.4 and §8.4.
    #[must_use]
    pub fn contains_scope_pseudo(&self) -> bool {
        self.compounds
            .iter()
            .any(CompoundSelector::contains_scope_pseudo)
    }

    /// Extracts the strongest rightmost-compound key used for rule indexing.
    ///
    /// IDs are most selective, followed by classes, types, attributes, and pseudo-classes. If no
    /// selective key exists, the universal bucket is returned.
    #[must_use]
    pub fn rightmost_key(&self) -> SelectorKey {
        let Some(subject) = self.subject() else {
            return SelectorKey::Universal;
        };
        for simple in &subject.simples {
            if let SimpleSelector::Id(id) = simple {
                return SelectorKey::Id(id.clone());
            }
        }
        for simple in &subject.simples {
            if let SimpleSelector::Class(class) = simple {
                return SelectorKey::Class(class.clone());
            }
        }
        for simple in &subject.simples {
            if let SimpleSelector::Type { name, .. } = simple {
                return SelectorKey::Type(name.clone());
            }
        }
        for simple in &subject.simples {
            if let SimpleSelector::Attribute(attr) = simple
                && attr.namespace.is_none()
            {
                return SelectorKey::Attribute(attr.name.clone());
            }
        }
        for simple in &subject.simples {
            if let SimpleSelector::PseudoClass(pseudo) = simple {
                return SelectorKey::PseudoClass(pseudo_class_name(pseudo).to_owned());
            }
        }
        SelectorKey::Universal
    }
}

/// Selector-list representation. Individual selectors retain independent specificity.
///
/// Spec: W3C Selectors Level 4 §4.1.
#[derive(Debug, Clone, PartialEq)]
pub struct SelectorList {
    /// Complex selectors in source order.
    pub selectors: Vec<ComplexSelector>,
}

impl SelectorList {
    /// Maximum specificity among all selectors in the list.
    ///
    /// Spec: W3C Selectors Level 4 §15.
    #[must_use]
    pub fn max_specificity(&self) -> Specificity {
        self.selectors
            .iter()
            .map(ComplexSelector::specificity)
            .max()
            .unwrap_or(Specificity::ZERO)
    }

    /// Returns `true` if any selector contains a pseudo-element.
    #[must_use]
    pub fn contains_pseudo_element(&self) -> bool {
        self.selectors
            .iter()
            .any(ComplexSelector::contains_pseudo_element)
    }

    /// Returns `true` if any selector contains the `:scope` pseudo-class.
    ///
    /// Spec: W3C Selectors Level 4 §3.4 and §8.4. Used by `@scope` flattening to distinguish
    /// selectors explicitly anchored at the scoping root from relative scoped selectors.
    #[must_use]
    pub fn contains_scope_pseudo(&self) -> bool {
        self.selectors
            .iter()
            .any(ComplexSelector::contains_scope_pseudo)
    }

    /// Returns `true` if any selector contains the CSS Nesting selector `&`.
    ///
    /// Spec: W3C CSS Nesting Module Level 1 §3.1 and §4.
    #[must_use]
    pub fn contains_nesting_selector(&self) -> bool {
        self.selectors
            .iter()
            .any(ComplexSelector::contains_nesting_selector)
    }
}

/// Ordered selector specificity `(a,b,c)`.
///
/// Spec: W3C Selectors Level 4 §15.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Specificity {
    /// Number of ID selectors.
    pub ids: u32,
    /// Number of class selectors, attribute selectors, and pseudo-classes.
    pub classes: u32,
    /// Number of type selectors and pseudo-elements.
    pub types: u32,
}

impl Specificity {
    /// Zero specificity.
    pub const ZERO: Self = Self {
        ids: 0,
        classes: 0,
        types: 0,
    };

    /// Creates a specificity tuple, saturating each component instead of overflowing.
    #[must_use]
    pub const fn new(ids: u32, classes: u32, types: u32) -> Self {
        Self {
            ids,
            classes,
            types,
        }
    }
}

impl std::ops::Add for Specificity {
    type Output = Self;

    fn add(self, rhs: Self) -> Self::Output {
        Self {
            ids: self.ids.saturating_add(rhs.ids),
            classes: self.classes.saturating_add(rhs.classes),
            types: self.types.saturating_add(rhs.types),
        }
    }
}

/// Rightmost-selector key used for compiled rule indexing and Bloom-filter invalidation.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SelectorKey {
    /// Rightmost compound contains an ID selector.
    Id(String),
    /// Rightmost compound contains a class selector.
    Class(String),
    /// Rightmost compound contains a type selector.
    Type(String),
    /// Rightmost compound contains an attribute selector.
    Attribute(String),
    /// Rightmost compound contains a pseudo-class but no stronger key.
    PseudoClass(String),
    /// Universal/index-everything bucket.
    Universal,
}

/// Kind of selector parse failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectorParseErrorKind {
    /// Empty input where a selector was required.
    Empty,
    /// Unexpected token or component value.
    UnexpectedToken,
    /// Additional trailing input after a complete selector.
    TrailingInput,
    /// Invalid combinator sequence.
    InvalidCombinator,
    /// Invalid attribute selector.
    InvalidAttributeSelector,
    /// Invalid pseudo-class syntax or unknown non-standard pseudo-class.
    InvalidPseudoClass,
    /// Invalid pseudo-element syntax or unknown pseudo-element.
    InvalidPseudoElement,
    /// Pseudo-elements are not allowed in this selector context.
    PseudoElementNotAllowed,
    /// `:has()` may not be nested inside `:has()` (Selectors 4 §4.5).
    NestedHas,
    /// Invalid `An+B` or `of S` argument in a child-indexed pseudo-class.
    InvalidNthExpression,
    /// Invalid selector list argument.
    InvalidSelectorList,
    /// Invalid nesting selector placement.
    InvalidNestingSelector,
    /// Invalid pseudo-element placement or structure.
    InvalidPseudoElementPlacement,
}

/// Selector parse error with a best-effort component-value position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectorParseError {
    /// Failure kind.
    pub kind: SelectorParseErrorKind,
    /// Component-value offset within the selector slice.
    pub position: usize,
}

impl SelectorParseError {
    fn new(kind: SelectorParseErrorKind, position: usize) -> Self {
        Self { kind, position }
    }
}

impl fmt::Display for SelectorParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "selector parse error at component {}: {:?}",
            self.position, self.kind
        )
    }
}

impl std::error::Error for SelectorParseError {}

/// Parser behavior switches for the different selector grammars in Selectors Level 4.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SelectorParseOptions {
    /// Whether pseudo-elements may appear at all.
    pub allow_pseudo_elements: bool,
    /// Whether CSS Nesting `&` may appear.
    pub allow_nesting_selector: bool,
    /// Current `:has()` nesting depth. Values greater than zero reject another `:has()`.
    pub has_depth: u8,
    /// When `true` (`@supports selector(...)` / `CSS.supports`), parse `:is()` and `:where()`
    /// unforgivingly per CSS Conditional Rules Level 4 §2.2.
    pub unforgiving: bool,
}

impl Default for SelectorParseOptions {
    fn default() -> Self {
        Self {
            allow_pseudo_elements: true,
            allow_nesting_selector: true,
            has_depth: 0,
            unforgiving: false,
        }
    }
}

impl SelectorParseOptions {
    /// Options used inside `:is()`, `:where()`, and `:not()` arguments (pseudo-elements invalid).
    const fn selector_argument(self) -> Self {
        Self {
            allow_pseudo_elements: false,
            allow_nesting_selector: self.allow_nesting_selector,
            has_depth: self.has_depth,
            unforgiving: self.unforgiving,
        }
    }

    /// Options used inside a `:has()` argument.
    const fn has_argument(self) -> Self {
        Self {
            allow_pseudo_elements: false,
            allow_nesting_selector: self.allow_nesting_selector,
            has_depth: self.has_depth.saturating_add(1),
            unforgiving: self.unforgiving,
        }
    }
}

/// Parses a strict selector list from CSS source text.
///
/// Spec: W3C Selectors Level 4 §16 and §17.1.
///
/// # Errors
/// Returns [`SelectorParseError`] if any selector in the comma-separated list is invalid.
pub fn parse_selector_list_str(input: &str) -> Result<SelectorList, SelectorParseError> {
    let values = parse_component_values_str(input);
    parse_selector_list(&values, SelectorParseOptions::default())
}

/// Parses a strict comma-separated selector list from component values.
///
/// Spec: W3C Selectors Level 4 §16 (`<selector-list>`).
///
/// # Errors
/// Returns [`SelectorParseError`] if any list item is invalid; normal selector lists are
/// deliberately unforgiving.
pub fn parse_selector_list(
    values: &[ComponentValue],
    options: SelectorParseOptions,
) -> Result<SelectorList, SelectorParseError> {
    let parts = split_top_level_commas(values);
    if parts.len() == 1 && trim_whitespace_slice(parts[0]).is_empty() {
        return Err(SelectorParseError::new(SelectorParseErrorKind::Empty, 0));
    }
    let mut selectors = Vec::new();
    for part in parts {
        selectors.push(parse_complex_selector(part, options)?);
    }
    Ok(SelectorList { selectors })
}

/// Parses a forgiving selector list, returning the valid selectors and per-item errors.
///
/// Spec: W3C Selectors Level 4 §16.1.
#[must_use]
pub fn parse_forgiving_selector_list(
    values: &[ComponentValue],
    options: SelectorParseOptions,
) -> (SelectorList, Vec<SelectorParseError>) {
    let mut selectors = Vec::new();
    let mut errors = Vec::new();
    for part in split_top_level_commas(values) {
        match parse_complex_selector(part, options) {
            Ok(selector) => selectors.push(selector),
            Err(err) => errors.push(err),
        }
    }
    (SelectorList { selectors }, errors)
}

/// Parses a strict relative selector list (`:has()` argument grammar).
///
/// Spec: W3C Selectors Level 4 §3.4, §4.5, and §17.2.
///
/// # Errors
/// Returns [`SelectorParseError`] if any relative selector is invalid.
pub fn parse_relative_selector_list(
    values: &[ComponentValue],
    options: SelectorParseOptions,
) -> Result<Vec<RelativeSelector>, SelectorParseError> {
    let parts = split_top_level_commas(values);
    if parts.len() == 1 && trim_whitespace_slice(parts[0]).is_empty() {
        return Err(SelectorParseError::new(SelectorParseErrorKind::Empty, 0));
    }
    let mut out = Vec::new();
    for part in parts {
        out.push(parse_relative_selector(part, options)?);
    }
    Ok(out)
}

/// Parses one relative selector, assigning the implied descendant combinator when omitted.
///
/// Spec: W3C Selectors Level 4 §3.4.
///
/// # Errors
/// Returns [`SelectorParseError`] on invalid syntax.
pub fn parse_relative_selector(
    values: &[ComponentValue],
    options: SelectorParseOptions,
) -> Result<RelativeSelector, SelectorParseError> {
    reject_unmatched_closer(values)?;
    let trimmed = trim_whitespace_slice(values);
    if trimmed.is_empty() {
        return Err(SelectorParseError::new(SelectorParseErrorKind::Empty, 0));
    }

    let mut cursor = Cursor::new(trimmed);
    cursor.consume_whitespace();
    let leading = cursor.consume_explicit_combinator()?;
    if leading.is_some() {
        cursor.consume_whitespace();
    }
    let combinator = leading.unwrap_or(Combinator::Descendant);
    let mut parser = ComplexParser { cursor, options };
    let selector = parser.parse_complex()?;
    if !parser.cursor.is_eof() {
        return Err(SelectorParseError::new(
            SelectorParseErrorKind::TrailingInput,
            parser.cursor.pos,
        ));
    }
    Ok(RelativeSelector {
        combinator,
        selector,
    })
}

/// Parses one complex selector from component values.
///
/// Spec: W3C Selectors Level 4 §16 (`<complex-selector>`).
///
/// # Errors
/// Returns [`SelectorParseError`] on invalid syntax or disallowed constructs.
pub fn parse_complex_selector(
    values: &[ComponentValue],
    options: SelectorParseOptions,
) -> Result<ComplexSelector, SelectorParseError> {
    reject_unmatched_closer(values)?;
    let trimmed = trim_whitespace_slice(values);
    if trimmed.is_empty() {
        return Err(SelectorParseError::new(SelectorParseErrorKind::Empty, 0));
    }
    let mut parser = ComplexParser {
        cursor: Cursor::new(trimmed),
        options,
    };
    let selector = parser.parse_complex()?;
    if !parser.cursor.is_eof() {
        return Err(SelectorParseError::new(
            SelectorParseErrorKind::TrailingInput,
            parser.cursor.pos,
        ));
    }
    validate_pseudo_element_placement(&selector, options.unforgiving)?;
    Ok(selector)
}

#[derive(Debug, Clone, Copy)]
struct Cursor<'a> {
    values: &'a [ComponentValue],
    pos: usize,
}

impl<'a> Cursor<'a> {
    const fn new(values: &'a [ComponentValue]) -> Self {
        Self { values, pos: 0 }
    }

    fn peek(&self) -> Option<&'a ComponentValue> {
        self.values.get(self.pos)
    }

    fn peek_at(&self, offset: usize) -> Option<&'a ComponentValue> {
        self.values.get(self.pos + offset)
    }

    fn consume(&mut self) -> Option<&'a ComponentValue> {
        let value = self.peek()?;
        self.pos += 1;
        Some(value)
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.values.len()
    }

    fn consume_whitespace(&mut self) -> bool {
        let mut consumed = false;
        while matches!(
            self.peek(),
            Some(ComponentValue::PreservedToken(Token::Whitespace))
        ) {
            self.pos += 1;
            consumed = true;
        }
        consumed
    }

    fn consume_explicit_combinator(&mut self) -> Result<Option<Combinator>, SelectorParseError> {
        match self.peek() {
            Some(ComponentValue::PreservedToken(Token::Delim('>'))) => {
                self.pos += 1;
                Ok(Some(Combinator::Child))
            }
            Some(ComponentValue::PreservedToken(Token::Delim('+'))) => {
                self.pos += 1;
                Ok(Some(Combinator::NextSibling))
            }
            Some(ComponentValue::PreservedToken(Token::Delim('~'))) => {
                self.pos += 1;
                Ok(Some(Combinator::SubsequentSibling))
            }
            Some(ComponentValue::PreservedToken(Token::Delim('|')))
                if matches!(
                    self.peek_at(1),
                    Some(ComponentValue::PreservedToken(Token::Delim('|')))
                ) =>
            {
                self.pos += 2;
                Ok(Some(Combinator::Column))
            }
            Some(ComponentValue::PreservedToken(Token::Delim('|'))) => Err(
                SelectorParseError::new(SelectorParseErrorKind::InvalidCombinator, self.pos),
            ),
            _ => Ok(None),
        }
    }
}

struct ComplexParser<'a> {
    cursor: Cursor<'a>,
    options: SelectorParseOptions,
}

impl ComplexParser<'_> {
    fn parse_complex(&mut self) -> Result<ComplexSelector, SelectorParseError> {
        let mut compounds = Vec::new();
        let mut combinators = Vec::new();
        compounds.push(self.parse_compound()?);

        loop {
            let whitespace = self.cursor.consume_whitespace();
            if self.cursor.is_eof() {
                break;
            }

            let explicit = self.cursor.consume_explicit_combinator()?;
            let combinator = if let Some(combinator) = explicit {
                self.cursor.consume_whitespace();
                combinator
            } else if whitespace {
                Combinator::Descendant
            } else {
                return Err(SelectorParseError::new(
                    SelectorParseErrorKind::UnexpectedToken,
                    self.cursor.pos,
                ));
            };

            if self.cursor.is_eof() {
                return Err(SelectorParseError::new(
                    SelectorParseErrorKind::InvalidCombinator,
                    self.cursor.pos,
                ));
            }
            combinators.push(combinator);
            compounds.push(self.parse_compound()?);
        }

        ComplexSelector::new(compounds, combinators).ok_or_else(|| {
            SelectorParseError::new(SelectorParseErrorKind::InvalidSelectorList, self.cursor.pos)
        })
    }

    fn parse_compound(&mut self) -> Result<CompoundSelector, SelectorParseError> {
        let start = self.cursor.pos;
        let mut simples = Vec::new();
        if let Some(type_selector) = self.parse_type_selector()? {
            simples.push(type_selector);
        }
        // Selectors Level 4 §16 `<compound-selector>`: a pseudo-element must be the last simple
        // selector, optionally followed by pseudo-classes only. This also makes `::before&` (and
        // `::before.bar`) invalid, so a nesting selector can never follow a pseudo-element.
        let mut pseudo_element_seen = false;

        loop {
            if pseudo_element_seen
                && !matches!(
                    self.cursor.peek(),
                    Some(ComponentValue::PreservedToken(Token::Colon))
                )
            {
                break;
            }
            match self.cursor.peek() {
                Some(ComponentValue::PreservedToken(Token::Hash { value, is_id })) if *is_id => {
                    simples.push(SimpleSelector::Id(value.clone()));
                    self.cursor.consume();
                }
                Some(ComponentValue::PreservedToken(Token::Delim('.')))
                    if matches!(
                        self.cursor.peek_at(1),
                        Some(ComponentValue::PreservedToken(Token::Ident(_)))
                    ) =>
                {
                    self.cursor.consume();
                    let Some(ComponentValue::PreservedToken(Token::Ident(class))) =
                        self.cursor.consume()
                    else {
                        return Err(SelectorParseError::new(
                            SelectorParseErrorKind::UnexpectedToken,
                            self.cursor.pos,
                        ));
                    };
                    // Selectors 5 §2.1. Whitespace starts a descendant
                    // combinator, so inspect the immediate token only.
                    if class.ends_with('-')
                        && matches!(
                            self.cursor.peek(),
                            Some(ComponentValue::PreservedToken(Token::Delim('*')))
                        )
                    {
                        self.cursor.consume();
                        simples.push(SimpleSelector::ClassPrefix(class.clone()));
                    } else {
                        simples.push(SimpleSelector::Class(class.clone()));
                    }
                }
                Some(ComponentValue::SimpleBlock {
                    kind: BlockKind::Square,
                    value,
                }) => {
                    simples.push(SimpleSelector::Attribute(parse_attribute_selector(
                        value,
                        self.cursor.pos,
                    )?));
                    self.cursor.consume();
                }
                Some(ComponentValue::PreservedToken(Token::Colon)) => {
                    let simple = self.parse_pseudo()?;
                    pseudo_element_seen |= matches!(simple, SimpleSelector::PseudoElement(_));
                    simples.push(simple);
                }
                Some(ComponentValue::PreservedToken(Token::Delim('&'))) => {
                    if !self.options.allow_nesting_selector {
                        return Err(SelectorParseError::new(
                            SelectorParseErrorKind::InvalidNestingSelector,
                            self.cursor.pos,
                        ));
                    }
                    self.cursor.consume();
                    simples.push(SimpleSelector::Nesting);
                }
                _ => break,
            }
        }

        if simples.is_empty() {
            return Err(SelectorParseError::new(
                SelectorParseErrorKind::UnexpectedToken,
                start,
            ));
        }
        Ok(CompoundSelector { simples })
    }

    fn parse_type_selector(&mut self) -> Result<Option<SimpleSelector>, SelectorParseError> {
        enum TypeHead {
            Named {
                namespace: Option<NamespaceConstraint>,
                name: String,
            },
            Universal {
                namespace: Option<NamespaceConstraint>,
            },
        }

        fn local_type(
            cursor: &Cursor<'_>,
            pipe_pos: usize,
        ) -> Result<(bool, String), SelectorParseError> {
            match cursor.values.get(pipe_pos + 1) {
                Some(ComponentValue::PreservedToken(Token::Ident(name))) => {
                    Ok((false, name.clone()))
                }
                Some(ComponentValue::PreservedToken(Token::Delim('*'))) => {
                    Ok((true, String::new()))
                }
                _ => Err(SelectorParseError::new(
                    SelectorParseErrorKind::UnexpectedToken,
                    pipe_pos,
                )),
            }
        }

        let head = match self.cursor.peek() {
            Some(ComponentValue::PreservedToken(Token::Ident(first))) => {
                if matches!(
                    self.cursor.peek_at(1),
                    Some(ComponentValue::PreservedToken(Token::Delim('|')))
                ) {
                    let namespace = NamespaceConstraint::Prefix(first.clone());
                    let (universal, name) = local_type(&self.cursor, self.cursor.pos + 1)?;
                    self.cursor.pos += 3;
                    if universal {
                        TypeHead::Universal {
                            namespace: Some(namespace),
                        }
                    } else {
                        TypeHead::Named {
                            namespace: Some(namespace),
                            name,
                        }
                    }
                } else {
                    let name = first.clone();
                    self.cursor.consume();
                    TypeHead::Named {
                        namespace: None,
                        name,
                    }
                }
            }
            Some(ComponentValue::PreservedToken(Token::Delim('*'))) => {
                if matches!(
                    self.cursor.peek_at(1),
                    Some(ComponentValue::PreservedToken(Token::Delim('|')))
                ) {
                    let (universal, name) = local_type(&self.cursor, self.cursor.pos + 1)?;
                    self.cursor.pos += 3;
                    if universal {
                        TypeHead::Universal {
                            namespace: Some(NamespaceConstraint::Any),
                        }
                    } else {
                        TypeHead::Named {
                            namespace: Some(NamespaceConstraint::Any),
                            name,
                        }
                    }
                } else {
                    self.cursor.consume();
                    TypeHead::Universal { namespace: None }
                }
            }
            Some(ComponentValue::PreservedToken(Token::Delim('|'))) => {
                // A single leading pipe is explicit no-namespace. `||` is a combinator, not a type.
                if matches!(
                    self.cursor.peek_at(1),
                    Some(ComponentValue::PreservedToken(Token::Delim('|')))
                ) {
                    return Ok(None);
                }
                let (universal, name) = local_type(&self.cursor, self.cursor.pos)?;
                self.cursor.pos += 2;
                if universal {
                    TypeHead::Universal {
                        namespace: Some(NamespaceConstraint::None),
                    }
                } else {
                    TypeHead::Named {
                        namespace: Some(NamespaceConstraint::None),
                        name,
                    }
                }
            }
            _ => return Ok(None),
        };

        Ok(Some(match head {
            TypeHead::Named { namespace, name } => SimpleSelector::Type { namespace, name },
            TypeHead::Universal { namespace } => SimpleSelector::Universal(namespace),
        }))
    }

    fn parse_pseudo(&mut self) -> Result<SimpleSelector, SelectorParseError> {
        let colon_pos = self.cursor.pos;
        self.cursor.consume();
        let double_colon = matches!(
            self.cursor.peek(),
            Some(ComponentValue::PreservedToken(Token::Colon))
        );
        if double_colon {
            self.cursor.consume();
        }

        let (name, args) = match self.cursor.consume() {
            Some(ComponentValue::PreservedToken(Token::Ident(name))) => (name.clone(), None),
            Some(ComponentValue::Function { name, value }) => (name.clone(), Some(value.clone())),
            _ => {
                return Err(SelectorParseError::new(
                    if double_colon {
                        SelectorParseErrorKind::InvalidPseudoElement
                    } else {
                        SelectorParseErrorKind::InvalidPseudoClass
                    },
                    colon_pos,
                ));
            }
        };

        if double_colon {
            if !self.options.allow_pseudo_elements {
                return Err(SelectorParseError::new(
                    SelectorParseErrorKind::PseudoElementNotAllowed,
                    colon_pos,
                ));
            }
            return parse_pseudo_element(&name, args.as_deref(), colon_pos)
                .map(SimpleSelector::PseudoElement);
        }

        // Selectors Level 4 §16: four Level 2 pseudo-elements may use legacy single-colon syntax.
        if args.is_none()
            && matches!(
                name.to_ascii_lowercase().as_str(),
                "before" | "after" | "first-line" | "first-letter"
            )
        {
            if !self.options.allow_pseudo_elements {
                return Err(SelectorParseError::new(
                    SelectorParseErrorKind::PseudoElementNotAllowed,
                    colon_pos,
                ));
            }
            return parse_pseudo_element(&name, None, colon_pos).map(SimpleSelector::PseudoElement);
        }

        parse_pseudo_class(&name, args.as_deref(), colon_pos, self.options)
            .map(SimpleSelector::PseudoClass)
    }
}

fn parse_attribute_selector(
    values: &[ComponentValue],
    error_position: usize,
) -> Result<AttributeSelector, SelectorParseError> {
    let values = trim_whitespace_slice(values);
    let mut pos = 0;
    let mut namespace = None;
    let mut name = None;

    while pos < values.len() {
        match values.get(pos) {
            Some(ComponentValue::PreservedToken(Token::Ident(ident))) => {
                // `prefix|name` is a namespace-qualified attribute name, but `name|=value`
                // is the dash-match operator: the `|` only introduces a namespace when an
                // identifier follows it (Selectors 4 §6.1 and §6.4).
                if matches!(
                    values.get(pos + 1),
                    Some(ComponentValue::PreservedToken(Token::Delim('|')))
                ) && matches!(
                    values.get(pos + 2),
                    Some(ComponentValue::PreservedToken(Token::Ident(_)))
                ) {
                    namespace = Some(NamespaceConstraint::Prefix(ident.clone()));
                    pos += 2;
                    match values.get(pos) {
                        Some(ComponentValue::PreservedToken(Token::Ident(local))) => {
                            name = Some(local.clone());
                            pos += 1;
                        }
                        _ => {
                            return Err(SelectorParseError::new(
                                SelectorParseErrorKind::InvalidAttributeSelector,
                                error_position,
                            ));
                        }
                    }
                } else {
                    name = Some(ident.clone());
                    pos += 1;
                }
                break;
            }
            Some(ComponentValue::PreservedToken(Token::Delim('|'))) => {
                namespace = Some(NamespaceConstraint::None);
                pos += 1;
                let Some(ComponentValue::PreservedToken(Token::Ident(local))) = values.get(pos)
                else {
                    return Err(SelectorParseError::new(
                        SelectorParseErrorKind::InvalidAttributeSelector,
                        error_position,
                    ));
                };
                name = Some(local.clone());
                pos += 1;
                break;
            }
            Some(ComponentValue::PreservedToken(Token::Delim('*')))
                if matches!(
                    values.get(pos + 1),
                    Some(ComponentValue::PreservedToken(Token::Delim('|')))
                ) =>
            {
                namespace = Some(NamespaceConstraint::Any);
                pos += 2;
                let Some(ComponentValue::PreservedToken(Token::Ident(local))) = values.get(pos)
                else {
                    return Err(SelectorParseError::new(
                        SelectorParseErrorKind::InvalidAttributeSelector,
                        error_position,
                    ));
                };
                name = Some(local.clone());
                pos += 1;
                break;
            }
            Some(ComponentValue::PreservedToken(Token::Whitespace)) => pos += 1,
            _ => {
                return Err(SelectorParseError::new(
                    SelectorParseErrorKind::InvalidAttributeSelector,
                    error_position,
                ));
            }
        }
    }

    let Some(name) = name else {
        return Err(SelectorParseError::new(
            SelectorParseErrorKind::InvalidAttributeSelector,
            error_position,
        ));
    };

    while matches!(
        values.get(pos),
        Some(ComponentValue::PreservedToken(Token::Whitespace))
    ) {
        pos += 1;
    }
    if pos >= values.len() {
        return Ok(AttributeSelector {
            namespace,
            name,
            operator: AttributeOperator::Exists,
            value: None,
            case_sensitivity: None,
        });
    }

    let operator = match values.get(pos) {
        Some(ComponentValue::PreservedToken(Token::Delim('='))) => {
            pos += 1;
            AttributeOperator::Exact
        }
        Some(ComponentValue::PreservedToken(Token::Delim('~')))
            if matches!(
                values.get(pos + 1),
                Some(ComponentValue::PreservedToken(Token::Delim('=')))
            ) =>
        {
            pos += 2;
            AttributeOperator::Includes
        }
        Some(ComponentValue::PreservedToken(Token::Delim('|')))
            if matches!(
                values.get(pos + 1),
                Some(ComponentValue::PreservedToken(Token::Delim('=')))
            ) =>
        {
            pos += 2;
            AttributeOperator::DashMatch
        }
        Some(ComponentValue::PreservedToken(Token::Delim('^')))
            if matches!(
                values.get(pos + 1),
                Some(ComponentValue::PreservedToken(Token::Delim('=')))
            ) =>
        {
            pos += 2;
            AttributeOperator::Prefix
        }
        Some(ComponentValue::PreservedToken(Token::Delim('$')))
            if matches!(
                values.get(pos + 1),
                Some(ComponentValue::PreservedToken(Token::Delim('=')))
            ) =>
        {
            pos += 2;
            AttributeOperator::Suffix
        }
        Some(ComponentValue::PreservedToken(Token::Delim('*')))
            if matches!(
                values.get(pos + 1),
                Some(ComponentValue::PreservedToken(Token::Delim('=')))
            ) =>
        {
            pos += 2;
            AttributeOperator::Substring
        }
        _ => {
            return Err(SelectorParseError::new(
                SelectorParseErrorKind::InvalidAttributeSelector,
                error_position,
            ));
        }
    };

    while matches!(
        values.get(pos),
        Some(ComponentValue::PreservedToken(Token::Whitespace))
    ) {
        pos += 1;
    }
    let value = match values.get(pos) {
        Some(ComponentValue::PreservedToken(Token::String(s) | Token::Ident(s))) => {
            pos += 1;
            s.clone()
        }
        _ => {
            return Err(SelectorParseError::new(
                SelectorParseErrorKind::InvalidAttributeSelector,
                error_position,
            ));
        }
    };

    while matches!(
        values.get(pos),
        Some(ComponentValue::PreservedToken(Token::Whitespace))
    ) {
        pos += 1;
    }
    let case_sensitivity = match values.get(pos) {
        Some(ComponentValue::PreservedToken(Token::Ident(modifier)))
            if modifier.eq_ignore_ascii_case("i") =>
        {
            pos += 1;
            Some(AttributeCaseSensitivity::AsciiCaseInsensitive)
        }
        Some(ComponentValue::PreservedToken(Token::Ident(modifier)))
            if modifier.eq_ignore_ascii_case("s") =>
        {
            pos += 1;
            Some(AttributeCaseSensitivity::CaseSensitive)
        }
        None => None,
        _ => {
            return Err(SelectorParseError::new(
                SelectorParseErrorKind::InvalidAttributeSelector,
                error_position,
            ));
        }
    };
    while matches!(
        values.get(pos),
        Some(ComponentValue::PreservedToken(Token::Whitespace))
    ) {
        pos += 1;
    }
    if pos != values.len() {
        return Err(SelectorParseError::new(
            SelectorParseErrorKind::InvalidAttributeSelector,
            error_position,
        ));
    }

    Ok(AttributeSelector {
        namespace,
        name,
        operator,
        value: Some(value),
        case_sensitivity,
    })
}

/// Rejects a component-value list that contains an unmatched closing delimiter.
///
/// Spec: W3C CSS Syntax Level 3 §8.2 — `<any-value>`, and every selector grammar that
/// embeds it, excludes unmatched `)`, `]`, and `}`. The tokenizer closes an unterminated
/// block at EOF (a recoverable parse error), but a closer that does not match its opener is
/// preserved as a plain token and makes the surrounding selector invalid, including inside a
/// forgiving list: `:is(# foo[bar)` is invalid, not `:is()`.
fn reject_unmatched_closer(values: &[ComponentValue]) -> Result<(), SelectorParseError> {
    fn contains_closer(values: &[ComponentValue]) -> bool {
        values.iter().any(|value| match value {
            ComponentValue::PreservedToken(
                Token::CloseParen | Token::CloseSquare | Token::CloseCurly,
            ) => true,
            ComponentValue::SimpleBlock { value, .. } | ComponentValue::Function { value, .. } => {
                contains_closer(value)
            }
            ComponentValue::PreservedToken(_) => false,
        })
    }
    if contains_closer(values) {
        return Err(SelectorParseError::new(
            SelectorParseErrorKind::UnexpectedToken,
            0,
        ));
    }
    Ok(())
}

fn parse_pseudo_class(
    name: &str,
    args: Option<&[ComponentValue]>,
    position: usize,
    options: SelectorParseOptions,
) -> Result<PseudoClass, SelectorParseError> {
    let lower = name.to_ascii_lowercase();
    let err = |kind| Err(SelectorParseError::new(kind, position));
    if args.is_none() {
        return match lower.as_str() {
            "root" => Ok(PseudoClass::Root),
            "heading" => Ok(PseudoClass::Heading(None)),
            "empty" => Ok(PseudoClass::Empty),
            "first-child" => Ok(PseudoClass::FirstChild),
            "last-child" => Ok(PseudoClass::LastChild),
            "only-child" => Ok(PseudoClass::OnlyChild),
            "first-of-type" => Ok(PseudoClass::FirstOfType),
            "last-of-type" => Ok(PseudoClass::LastOfType),
            "only-of-type" => Ok(PseudoClass::OnlyOfType),
            "defined" => Ok(PseudoClass::Defined),
            "any-link" => Ok(PseudoClass::AnyLink),
            "link" => Ok(PseudoClass::Link),
            "visited" => Ok(PseudoClass::Visited),
            "local-link" => Ok(PseudoClass::LocalLink),
            "target" => Ok(PseudoClass::Target),
            "target-within" => Ok(PseudoClass::TargetWithin),
            "scope" => Ok(PseudoClass::Scope),
            "hover" => Ok(PseudoClass::Hover),
            "active" => Ok(PseudoClass::Active),
            "focus" => Ok(PseudoClass::Focus),
            "focus-visible" => Ok(PseudoClass::FocusVisible),
            "focus-within" => Ok(PseudoClass::FocusWithin),
            "playing" => Ok(PseudoClass::Playing),
            "paused" => Ok(PseudoClass::Paused),
            "seeking" => Ok(PseudoClass::Seeking),
            "buffering" => Ok(PseudoClass::Buffering),
            "stalled" => Ok(PseudoClass::Stalled),
            "muted" => Ok(PseudoClass::Muted),
            "volume-locked" => Ok(PseudoClass::VolumeLocked),
            "open" => Ok(PseudoClass::Open),
            "closed" => Ok(PseudoClass::Closed),
            "popover-open" => Ok(PseudoClass::PopoverOpen),
            "modal" => Ok(PseudoClass::Modal),
            "fullscreen" => Ok(PseudoClass::Fullscreen),
            "picture-in-picture" => Ok(PseudoClass::PictureInPicture),
            "active-view-transition" => Ok(PseudoClass::ActiveViewTransition),
            "xr-overlay" => Ok(PseudoClass::XrOverlay),
            "enabled" => Ok(PseudoClass::Enabled),
            "disabled" => Ok(PseudoClass::Disabled),
            "read-only" => Ok(PseudoClass::ReadOnly),
            "read-write" => Ok(PseudoClass::ReadWrite),
            "placeholder-shown" => Ok(PseudoClass::PlaceholderShown),
            "autofill" | "-webkit-autofill" => Ok(PseudoClass::Autofill),
            "default" => Ok(PseudoClass::Default),
            "checked" => Ok(PseudoClass::Checked),
            "unchecked" => Ok(PseudoClass::Unchecked),
            "indeterminate" => Ok(PseudoClass::Indeterminate),
            "valid" => Ok(PseudoClass::Valid),
            "invalid" => Ok(PseudoClass::Invalid),
            "in-range" => Ok(PseudoClass::InRange),
            "out-of-range" => Ok(PseudoClass::OutOfRange),
            "required" => Ok(PseudoClass::Required),
            "optional" => Ok(PseudoClass::Optional),
            "user-valid" => Ok(PseudoClass::UserValid),
            "user-invalid" | "user-error" => Ok(PseudoClass::UserInvalid),
            "blank" => Ok(PseudoClass::Blank),
            "current" => Ok(PseudoClass::Current),
            "past" => Ok(PseudoClass::Past),
            "future" => Ok(PseudoClass::Future),
            "has-slotted" => Ok(PseudoClass::HasSlotted(None)),
            "host" => Ok(PseudoClass::Host),
            _ => err(SelectorParseErrorKind::InvalidPseudoClass),
        };
    }

    let Some(args) = args else {
        return err(SelectorParseErrorKind::InvalidPseudoClass);
    };
    match lower.as_str() {
        "heading" => {
            // Selectors 5 §8. Numeric value alone cannot distinguish
            // integer tokens from decimals such as `1.0`.
            let mut levels = Vec::new();
            for part in split_top_level_commas(args) {
                let [
                    ComponentValue::PreservedToken(Token::Number {
                        int_value: Some(level),
                        ..
                    }),
                ] = trim_whitespace_slice(part)
                else {
                    return err(SelectorParseErrorKind::InvalidPseudoClass);
                };
                levels.push(*level);
            }
            if levels.is_empty() {
                return err(SelectorParseErrorKind::InvalidPseudoClass);
            }
            Ok(PseudoClass::Heading(Some(levels)))
        }
        "is" | "matches" | "-moz-any" | "-webkit-any" => {
            let nested = options.selector_argument();
            let list = if options.unforgiving {
                parse_selector_list(args, nested)?
            } else {
                parse_forgiving_selector_list(args, nested).0
            };
            Ok(PseudoClass::Is(list))
        }
        "where" => {
            let nested = options.selector_argument();
            let list = if options.unforgiving {
                parse_selector_list(args, nested)?
            } else {
                parse_forgiving_selector_list(args, nested).0
            };
            Ok(PseudoClass::Where(list))
        }
        "not" => {
            let nested = options.selector_argument();
            let list = parse_selector_list(args, nested)?;
            Ok(PseudoClass::Not(list))
        }
        "has-slotted" => {
            // CSS Shadow 1 §3.2.5 (tentative functional form). The subject
            // and any siblings are direct slottables. Descendant conditions
            // belong inside a selector argument such as `:has(> span)`.
            let list = parse_selector_list(args, options.selector_argument())?;
            if list
                .selectors
                .iter()
                .flat_map(|selector| &selector.combinators)
                .any(|combinator| {
                    !matches!(
                        combinator,
                        Combinator::NextSibling | Combinator::SubsequentSibling
                    )
                })
            {
                return err(SelectorParseErrorKind::InvalidSelectorList);
            }
            Ok(PseudoClass::HasSlotted(Some(list)))
        }
        "has" => {
            if options.has_depth > 0 {
                return err(SelectorParseErrorKind::NestedHas);
            }
            let nested = options.has_argument();
            let relatives = parse_relative_selector_list(args, nested)?;
            Ok(PseudoClass::Has(relatives))
        }
        "nth-child" => Ok(PseudoClass::NthChild(Box::new(parse_nth_selector(
            args, position, true, options,
        )?))),
        "nth-last-child" => Ok(PseudoClass::NthLastChild(Box::new(parse_nth_selector(
            args, position, true, options,
        )?))),
        "nth-of-type" => Ok(PseudoClass::NthOfType(parse_plain_nth(args, position)?)),
        "nth-last-of-type" => Ok(PseudoClass::NthLastOfType(parse_plain_nth(args, position)?)),
        "nth-col" => Ok(PseudoClass::NthCol(parse_plain_nth(args, position)?)),
        "nth-last-col" => Ok(PseudoClass::NthLastCol(parse_plain_nth(args, position)?)),
        "dir" => {
            let trimmed = trim_whitespace_slice(args);
            let [ComponentValue::PreservedToken(Token::Ident(direction))] = trimmed else {
                return err(SelectorParseErrorKind::InvalidPseudoClass);
            };
            match direction.to_ascii_lowercase().as_str() {
                "ltr" => Ok(PseudoClass::Dir(Directionality::Ltr)),
                "rtl" => Ok(PseudoClass::Dir(Directionality::Rtl)),
                _ => err(SelectorParseErrorKind::InvalidPseudoClass),
            }
        }
        "lang" => {
            let mut ranges = Vec::new();
            for part in split_top_level_commas(args) {
                let trimmed = trim_whitespace_slice(part);
                let range = match trimmed {
                    [ComponentValue::PreservedToken(Token::Ident(s) | Token::String(s))] => {
                        s.clone()
                    }
                    _ => return err(SelectorParseErrorKind::InvalidPseudoClass),
                };
                if range.is_empty() {
                    return err(SelectorParseErrorKind::InvalidPseudoClass);
                }
                ranges.push(range);
            }
            if ranges.is_empty() {
                return err(SelectorParseErrorKind::InvalidPseudoClass);
            }
            Ok(PseudoClass::Lang(ranges))
        }
        "host" => {
            let nested = SelectorParseOptions {
                allow_pseudo_elements: false,
                allow_nesting_selector: false,
                has_depth: options.has_depth,
                unforgiving: options.unforgiving,
            };
            let list = parse_selector_list(args, nested)?;
            // CSS Shadow Parts §3.2.3: the argument is a `<compound-selector>`. The
            // compound restriction propagates into logical combination pseudo-classes,
            // so `:host(:not(.a .b))` is invalid even though the outer unit is one compound.
            if !selector_list_is_single_compound(&list) {
                return err(SelectorParseErrorKind::InvalidSelectorList);
            }
            Ok(PseudoClass::HostSelector(list))
        }
        "host-context" => {
            let nested = options.selector_argument();
            let list = parse_selector_list(args, nested)?;
            if !selector_list_is_single_compound(&list) {
                return err(SelectorParseErrorKind::InvalidSelectorList);
            }
            Ok(PseudoClass::HostContext(list))
        }
        "active-view-transition-type" => {
            let mut types = Vec::new();
            for part in split_top_level_commas(args) {
                let trimmed = trim_whitespace_slice(part);
                let [ComponentValue::PreservedToken(Token::Ident(kind))] = trimmed else {
                    return err(SelectorParseErrorKind::InvalidPseudoClass);
                };
                types.push(kind.clone());
            }
            if types.is_empty() {
                return err(SelectorParseErrorKind::InvalidPseudoClass);
            }
            Ok(PseudoClass::ActiveViewTransitionType(types))
        }
        "state" => {
            let trimmed = trim_whitespace_slice(args);
            let [ComponentValue::PreservedToken(Token::Ident(state))] = trimmed else {
                return err(SelectorParseErrorKind::InvalidPseudoClass);
            };
            Ok(PseudoClass::CustomState(state.clone()))
        }
        _ => err(SelectorParseErrorKind::InvalidPseudoClass),
    }
}

fn parse_plain_nth(
    args: &[ComponentValue],
    position: usize,
) -> Result<AnPlusB, SelectorParseError> {
    parse_an_plus_b(args).ok_or_else(|| {
        SelectorParseError::new(SelectorParseErrorKind::InvalidNthExpression, position)
    })
}

fn parse_nth_selector(
    args: &[ComponentValue],
    position: usize,
    allow_of: bool,
    options: SelectorParseOptions,
) -> Result<NthSelector, SelectorParseError> {
    let mut of_index = None;
    for (idx, value) in args.iter().enumerate() {
        if matches!(
            value,
            ComponentValue::PreservedToken(Token::Ident(ident)) if ident.eq_ignore_ascii_case("of")
        ) {
            of_index = Some(idx);
            break;
        }
    }

    let (anb_values, of_values) = if let Some(idx) = of_index {
        if !allow_of {
            return Err(SelectorParseError::new(
                SelectorParseErrorKind::InvalidNthExpression,
                position,
            ));
        }
        (&args[..idx], Some(&args[idx + 1..]))
    } else {
        (args, None)
    };
    let an_plus_b = parse_an_plus_b(anb_values).ok_or_else(|| {
        SelectorParseError::new(SelectorParseErrorKind::InvalidNthExpression, position)
    })?;
    let of = if let Some(of_values) = of_values {
        let nested = options.selector_argument();
        Some(parse_selector_list(of_values, nested)?)
    } else {
        None
    };
    Ok(NthSelector { an_plus_b, of })
}

fn parse_pseudo_element(
    name: &str,
    args: Option<&[ComponentValue]>,
    position: usize,
) -> Result<PseudoElement, SelectorParseError> {
    let lower = name.to_ascii_lowercase();
    let err = || {
        Err(SelectorParseError::new(
            SelectorParseErrorKind::InvalidPseudoElement,
            position,
        ))
    };

    if args.is_none() {
        return match lower.as_str() {
            "before" => Ok(PseudoElement::Before),
            "after" => Ok(PseudoElement::After),
            "first-line" => Ok(PseudoElement::FirstLine),
            "first-letter" => Ok(PseudoElement::FirstLetter),
            "selection" => Ok(PseudoElement::Selection),
            "marker" => Ok(PseudoElement::Marker),
            "placeholder" => Ok(PseudoElement::Placeholder),
            "backdrop" => Ok(PseudoElement::Backdrop),
            "file-selector-button" => Ok(PseudoElement::FileSelectorButton),
            "target-text" => Ok(PseudoElement::TargetText),
            "search-text" => Ok(PseudoElement::SearchText),
            "spelling-error" => Ok(PseudoElement::SpellingError),
            "grammar-error" => Ok(PseudoElement::GrammarError),
            "cue" => Ok(PseudoElement::Cue),
            "cue-region" => Ok(PseudoElement::CueRegion),
            "details-content" => Ok(PseudoElement::DetailsContent),
            "picker-icon" => Ok(PseudoElement::PickerIcon),
            "scroll-marker-group" => Ok(PseudoElement::ScrollMarkerGroup),
            "scroll-marker" => Ok(PseudoElement::ScrollMarker),
            "view-transition" => Ok(PseudoElement::ViewTransition),
            _ if lower.starts_with("-webkit-") => {
                Ok(PseudoElement::UnknownWebkit(lower.to_ascii_lowercase()))
            }
            _ => err(),
        };
    }

    let Some(args) = args else { return err() };
    match lower.as_str() {
        "highlight" => {
            let name = parse_single_ident_argument(args).ok_or_else(|| {
                SelectorParseError::new(SelectorParseErrorKind::InvalidPseudoElement, position)
            })?;
            Ok(PseudoElement::Highlight(name))
        }
        "part" => {
            let mut parts = Vec::new();
            for value in trim_whitespace_slice(args) {
                match value {
                    ComponentValue::PreservedToken(Token::Ident(part)) => parts.push(part.clone()),
                    ComponentValue::PreservedToken(Token::Whitespace) => {}
                    _ => {
                        return Err(SelectorParseError::new(
                            SelectorParseErrorKind::InvalidPseudoElement,
                            position,
                        ));
                    }
                }
            }
            if parts.is_empty() {
                return err();
            }
            Ok(PseudoElement::Part(parts))
        }
        "slotted" => {
            let list = parse_selector_list(args, SelectorParseOptions::default())?;
            if !selector_list_is_single_compound(&list) {
                return err();
            }
            let Some(selector) = list.selectors.into_iter().next() else {
                return err();
            };
            let Some(compound) = selector.compounds.into_iter().next() else {
                return err();
            };
            Ok(PseudoElement::Slotted(Box::new(compound)))
        }
        "view-transition-group" => Ok(PseudoElement::ViewTransitionGroup(
            parse_view_transition_name(args, position)?,
        )),
        "view-transition-image-pair" => Ok(PseudoElement::ViewTransitionImagePair(
            parse_view_transition_name(args, position)?,
        )),
        "view-transition-old" => Ok(PseudoElement::ViewTransitionOld(
            parse_view_transition_name(args, position)?,
        )),
        "view-transition-new" => Ok(PseudoElement::ViewTransitionNew(
            parse_view_transition_name(args, position)?,
        )),
        "picker" => {
            let name = parse_single_ident_argument(args).ok_or_else(|| {
                SelectorParseError::new(SelectorParseErrorKind::InvalidPseudoElement, position)
            })?;
            if !name.eq_ignore_ascii_case("select") {
                return err();
            }
            Ok(PseudoElement::Picker(name.to_ascii_lowercase()))
        }
        "scroll-button" => {
            let dir = parse_scroll_button_direction(args, position)?;
            Ok(PseudoElement::ScrollButton(dir))
        }
        _ => err(),
    }
}

fn parse_single_ident_argument(args: &[ComponentValue]) -> Option<String> {
    let trimmed = trim_whitespace_slice(args);
    let [ComponentValue::PreservedToken(Token::Ident(name))] = trimmed else {
        return None;
    };
    Some(name.clone())
}

fn parse_view_transition_name(
    args: &[ComponentValue],
    position: usize,
) -> Result<String, SelectorParseError> {
    let trimmed = trim_whitespace_slice(args);
    match trimmed {
        [ComponentValue::PreservedToken(Token::Ident(name))] => Ok(name.clone()),
        [ComponentValue::PreservedToken(Token::Delim('*'))] => Ok("*".to_owned()),
        _ => Err(SelectorParseError::new(
            SelectorParseErrorKind::InvalidPseudoElement,
            position,
        )),
    }
}

fn parse_scroll_button_direction(
    args: &[ComponentValue],
    position: usize,
) -> Result<String, SelectorParseError> {
    let trimmed = trim_whitespace_slice(args);
    match trimmed {
        [ComponentValue::PreservedToken(Token::Delim('*'))] => Ok("*".to_owned()),
        [ComponentValue::PreservedToken(Token::Ident(name))] => {
            let lower = name.to_ascii_lowercase();
            if matches!(
                lower.as_str(),
                "up" | "down"
                    | "left"
                    | "right"
                    | "block-start"
                    | "block-end"
                    | "inline-start"
                    | "inline-end"
                    | "prev"
                    | "next"
            ) {
                Ok(lower)
            } else {
                Err(SelectorParseError::new(
                    SelectorParseErrorKind::InvalidPseudoElement,
                    position,
                ))
            }
        }
        _ => Err(SelectorParseError::new(
            SelectorParseErrorKind::InvalidPseudoElement,
            position,
        )),
    }
}

fn validate_pseudo_element_placement(
    selector: &ComplexSelector,
    unforgiving: bool,
) -> Result<(), SelectorParseError> {
    // Selectors 4 §3.6.5: a pseudo-element only generates boxes inside the subject of the
    // selector, so no other compound may carry one.
    for compound in selector
        .compounds
        .iter()
        .take(selector.compounds.len().saturating_sub(1))
    {
        if compound.contains_pseudo_element() {
            return Err(SelectorParseError::new(
                SelectorParseErrorKind::InvalidPseudoElementPlacement,
                0,
            ));
        }
    }
    if let Some(subject) = selector.compounds.last() {
        validate_pseudo_element_chain(&subject.simples, unforgiving)?;
    }
    Ok(())
}

/// Pseudo-classes that may follow any pseudo-element (Selectors 4 §3.6.3): the logical
/// combination pseudo-classes and the user action pseudo-classes.
fn pseudo_class_follows_any_pseudo_element(pseudo: &PseudoClass) -> bool {
    matches!(
        pseudo,
        PseudoClass::Is(_)
            | PseudoClass::Where(_)
            | PseudoClass::Not(_)
            | PseudoClass::Hover
            | PseudoClass::Active
            | PseudoClass::Focus
            | PseudoClass::FocusVisible
            | PseudoClass::FocusWithin
    )
}

/// Pseudo-classes that may follow `::part()`. CSS Shadow Parts allows any pseudo-class
/// there; `:has()` is excluded because a pseudo-element has no subtree to anchor it, and
/// the host pseudo-classes only make sense against a shadow host.
fn pseudo_class_follows_part(pseudo: &PseudoClass) -> bool {
    match pseudo {
        // CSS Shadow 1 §5.4: a part pseudo-element has no tree structure of its
        // own. Structural, scoping, host, and relational tree queries cannot be
        // chained after it. `:not()` is unforgiving, so those constraints apply
        // inside its argument too; `:is()` and `:where()` are forgiving and keep
        // only their valid branches instead of invalidating the outer selector.
        PseudoClass::Root
        | PseudoClass::Empty
        | PseudoClass::FirstChild
        | PseudoClass::LastChild
        | PseudoClass::OnlyChild
        | PseudoClass::FirstOfType
        | PseudoClass::LastOfType
        | PseudoClass::OnlyOfType
        | PseudoClass::NthChild(_)
        | PseudoClass::NthLastChild(_)
        | PseudoClass::NthOfType(_)
        | PseudoClass::NthLastOfType(_)
        | PseudoClass::NthCol(_)
        | PseudoClass::NthLastCol(_)
        | PseudoClass::Scope
        | PseudoClass::Has(_)
        | PseudoClass::HasSlotted(_)
        | PseudoClass::Host
        | PseudoClass::HostSelector(_)
        | PseudoClass::HostContext(_) => false,
        PseudoClass::Not(list) => list.selectors.iter().all(selector_valid_inside_part_not),
        _ => true,
    }
}

/// Whether every pseudo-class in `selector` can apply to the element represented
/// by `::part()` when the selector appears inside unforgiving `:not()`.
fn selector_valid_inside_part_not(selector: &ComplexSelector) -> bool {
    selector.compounds.iter().all(|compound| {
        compound.simples.iter().all(|simple| match simple {
            SimpleSelector::PseudoClass(pseudo) => pseudo_class_follows_part(pseudo),
            _ => true,
        })
    })
}

/// Pseudo-elements that may be the sub-pseudo-element of `::part()` (CSS Shadow Parts §5.4:
/// the part pseudo-element may be followed by a pseudo-element that can apply to an element).
fn sub_pseudo_element_of_part(pseudo: &PseudoElement) -> bool {
    matches!(
        pseudo,
        PseudoElement::Before
            | PseudoElement::After
            | PseudoElement::Marker
            | PseudoElement::Placeholder
            | PseudoElement::FirstLine
            | PseudoElement::FirstLetter
            | PseudoElement::Selection
            | PseudoElement::Backdrop
            | PseudoElement::FileSelectorButton
            | PseudoElement::TargetText
            | PseudoElement::SearchText
            | PseudoElement::ViewTransition
            | PseudoElement::ViewTransitionGroup(_)
            | PseudoElement::ViewTransitionImagePair(_)
            | PseudoElement::ViewTransitionOld(_)
            | PseudoElement::ViewTransitionNew(_)
            | PseudoElement::SpellingError
            | PseudoElement::GrammarError
            | PseudoElement::Cue
            | PseudoElement::CueRegion
            | PseudoElement::DetailsContent
            | PseudoElement::Picker(_)
            | PseudoElement::PickerIcon
            | PseudoElement::ScrollMarkerGroup
            | PseudoElement::ScrollMarker
            | PseudoElement::ScrollButton(_)
            | PseudoElement::Highlight(_)
    )
}

/// Pseudo-classes that may follow a view-transition pseudo-element, which is tree-abiding
/// and therefore supports the child-indexed structural states.
///
/// Spec: CSS View Transitions Level 1 §5 (the pseudo-element tree) and Selectors 4 §3.6.5.
fn pseudo_class_follows_view_transition(pseudo: &PseudoClass) -> bool {
    matches!(
        pseudo,
        PseudoClass::FirstChild
            | PseudoClass::LastChild
            | PseudoClass::OnlyChild
            | PseudoClass::NthChild(_)
            | PseudoClass::NthLastChild(_)
            | PseudoClass::Empty
    ) || pseudo_class_follows_any_pseudo_element(pseudo)
}

/// Validates the simple-selector chain of one compound against the pseudo-element rules.
///
/// Spec: Selectors 4 §3.6.1 (a pseudo-element is followed only by the pseudo-classes its
/// definition allows), §3.6.4 (`::before::marker` is the one sub-pseudo-element relationship),
/// §3.6.5 (no other selectors after a pseudo-element), and CSS Shadow Parts §5.4.
fn unforgiving_list_valid_after_slotted(list: &SelectorList) -> bool {
    !list.selectors.is_empty()
        && list.selectors.iter().all(|sel| {
            sel.compounds.len() == 1
                && !sel.compounds[0].simples.is_empty()
                && sel.compounds[0].simples.iter().all(|s| match s {
                    SimpleSelector::PseudoClass(
                        PseudoClass::Is(inner) | PseudoClass::Where(inner),
                    ) => unforgiving_list_valid_after_slotted(inner),
                    _ => false,
                })
        })
}

fn validate_pseudo_element_chain(
    simples: &[SimpleSelector],
    unforgiving: bool,
) -> Result<(), SelectorParseError> {
    let mut last_pseudo_element: Option<&PseudoElement> = None;
    for simple in simples {
        match simple {
            SimpleSelector::PseudoElement(pseudo) => {
                let allowed = match last_pseudo_element {
                    None => true,
                    // CSS Shadow Parts §5.4 — `::part(name)::before` and friends.
                    Some(PseudoElement::Part(_)) => sub_pseudo_element_of_part(pseudo),
                    // CSS Shadow 1 §3.2.4 permits tree-abiding pseudo-elements.
                    Some(PseudoElement::Slotted(_)) => matches!(
                        pseudo,
                        PseudoElement::Before
                            | PseudoElement::After
                            | PseudoElement::Marker
                            | PseudoElement::DetailsContent
                            | PseudoElement::Placeholder
                            | PseudoElement::FileSelectorButton
                            | PseudoElement::Picker(_)
                            | PseudoElement::PickerIcon
                            | PseudoElement::ScrollMarkerGroup
                            | PseudoElement::ScrollMarker
                            | PseudoElement::ScrollButton(_)
                    ),
                    // Selectors 4 §3.6.4 — the marker sub-pseudo-element of `::before`
                    // and `::after` when they are list items.
                    Some(PseudoElement::Before | PseudoElement::After) => {
                        matches!(pseudo, PseudoElement::Marker)
                    }
                    // CSS Pseudo 4 §5 — element-backed pseudo-elements interact
                    // syntactically like real elements. `::part()` still cannot be
                    // nested below one, but ordinary sub-pseudos such as
                    // `::details-content::before` can.
                    Some(PseudoElement::DetailsContent | PseudoElement::FileSelectorButton) => {
                        !matches!(pseudo, PseudoElement::Part(_))
                    }
                    Some(_) => false,
                };
                if !allowed {
                    return Err(SelectorParseError::new(
                        SelectorParseErrorKind::InvalidPseudoElementPlacement,
                        0,
                    ));
                }
                last_pseudo_element = Some(pseudo);
            }
            SimpleSelector::PseudoClass(pseudo) => {
                let allowed = match last_pseudo_element {
                    None => true,
                    Some(PseudoElement::Part(_)) => match pseudo {
                        // `:is()`/`:where()` are forgiving in a selector being matched, but
                        // CSS Conditional 4 §2.2 parses them unforgivingly inside
                        // `selector()`: branches structurally invalid after `::part()` then
                        // invalidate the feature query instead of silently disappearing.
                        PseudoClass::Is(list) | PseudoClass::Where(list) if unforgiving => {
                            list.selectors.iter().all(selector_valid_inside_part_not)
                        }
                        _ => pseudo_class_follows_part(pseudo),
                    },
                    // CSS Shadow 1 §3.2.4 & Selectors 4 §4.2: `:is()` and `:where()` parse
                    // forgivingly after `::slotted()`, while unforgiving `@supports selector()`
                    // rejects branches invalid after `::slotted()`.
                    Some(PseudoElement::Slotted(_)) => match pseudo {
                        PseudoClass::Is(list) | PseudoClass::Where(list) => {
                            !unforgiving || unforgiving_list_valid_after_slotted(list)
                        }
                        _ => false,
                    },
                    Some(
                        PseudoElement::ViewTransitionGroup(_)
                        | PseudoElement::ViewTransitionImagePair(_)
                        | PseudoElement::ViewTransitionOld(_)
                        | PseudoElement::ViewTransitionNew(_),
                    ) => pseudo_class_follows_view_transition(pseudo),
                    // CSS Pseudo 4 §5 — all pseudo-classes are syntactically
                    // allowed after an element-backed pseudo-element. Structural
                    // and host queries simply never match it.
                    Some(PseudoElement::DetailsContent | PseudoElement::FileSelectorButton) => true,
                    Some(_) => pseudo_class_follows_any_pseudo_element(pseudo),
                };
                if !allowed {
                    return Err(SelectorParseError::new(
                        SelectorParseErrorKind::InvalidPseudoElementPlacement,
                        0,
                    ));
                }
            }
            _ => {
                // Type, universal, id, class, attribute, and `&` selectors precede the
                // pseudo-element; the grammar allows only pseudo-classes after it.
                if last_pseudo_element.is_some() {
                    return Err(SelectorParseError::new(
                        SelectorParseErrorKind::InvalidPseudoElementPlacement,
                        0,
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Whether a selector list is one compound selector at every logical-combination level.
///
/// Spec: Selectors 4 §3.1 and the `<compound-selector>` grammar — used by `:host()`,
/// `:host-context()`, and `::slotted()`, whose arguments are compound selectors and whose
/// logical combination pseudo-classes pass that restriction to their own arguments.
fn selector_list_is_compound_deep(list: &SelectorList) -> bool {
    list.selectors.iter().all(selector_is_compound_deep)
}

fn selector_is_compound_deep(selector: &ComplexSelector) -> bool {
    selector.compounds.len() == 1
        && selector.compounds.iter().all(|compound| {
            compound.simples.iter().all(|simple| match simple {
                SimpleSelector::PseudoClass(
                    PseudoClass::Is(inner) | PseudoClass::Where(inner) | PseudoClass::Not(inner),
                ) => selector_list_is_compound_deep(inner),
                _ => true,
            })
        })
}

/// Whether the argument is exactly one compound selector, the grammar of `:host()`,
/// `:host-context()`, and `::slotted()`.
fn selector_list_is_single_compound(list: &SelectorList) -> bool {
    list.selectors.len() == 1 && selector_list_is_compound_deep(list)
}

fn simple_specificity(simple: &SimpleSelector) -> Specificity {
    match simple {
        SimpleSelector::Id(_) => Specificity::new(1, 0, 0),
        SimpleSelector::Class(_)
        | SimpleSelector::ClassPrefix(_)
        | SimpleSelector::Attribute(_) => Specificity::new(0, 1, 0),
        SimpleSelector::Type { .. } => Specificity::new(0, 0, 1),
        SimpleSelector::Universal(_) | SimpleSelector::Nesting => Specificity::ZERO,
        // CSS Scoping §3.2.4. Both the pseudo-element and its argument count.
        SimpleSelector::PseudoElement(PseudoElement::Slotted(argument)) => {
            Specificity::new(0, 0, 1) + argument.specificity()
        }
        SimpleSelector::PseudoElement(_) => Specificity::new(0, 0, 1),
        SimpleSelector::PseudoClass(pseudo) => pseudo_class_specificity(pseudo),
    }
}

fn pseudo_class_specificity(pseudo: &PseudoClass) -> Specificity {
    match pseudo {
        PseudoClass::Where(_) => Specificity::ZERO,
        PseudoClass::Is(list) | PseudoClass::Not(list) => list.max_specificity(),
        // CSS Shadow 1 §3.2.3, §3.2.5. For tentative functional slot matching,
        // use the same additive specificity as functional host matching.
        PseudoClass::HostSelector(list)
        | PseudoClass::HostContext(list)
        | PseudoClass::HasSlotted(Some(list)) => Specificity::new(0, 1, 0) + list.max_specificity(),
        PseudoClass::Has(relatives) => relatives
            .iter()
            .map(|relative| relative.selector.specificity())
            .max()
            .unwrap_or(Specificity::ZERO),
        PseudoClass::NthChild(nth) | PseudoClass::NthLastChild(nth) => {
            Specificity::new(0, 1, 0)
                + nth
                    .of
                    .as_ref()
                    .map_or(Specificity::ZERO, SelectorList::max_specificity)
        }
        _ => Specificity::new(0, 1, 0),
    }
}

/// Returns the canonical lowercase pseudo-class name for indexing buckets.
#[must_use]
pub fn pseudo_class_name(pseudo: &PseudoClass) -> &'static str {
    match pseudo {
        PseudoClass::Root => "root",
        PseudoClass::Heading(_) => "heading",
        PseudoClass::Empty => "empty",
        PseudoClass::FirstChild => "first-child",
        PseudoClass::LastChild => "last-child",
        PseudoClass::OnlyChild => "only-child",
        PseudoClass::FirstOfType => "first-of-type",
        PseudoClass::LastOfType => "last-of-type",
        PseudoClass::OnlyOfType => "only-of-type",
        PseudoClass::NthChild(_) => "nth-child",
        PseudoClass::NthLastChild(_) => "nth-last-child",
        PseudoClass::NthOfType(_) => "nth-of-type",
        PseudoClass::NthLastOfType(_) => "nth-last-of-type",
        PseudoClass::NthCol(_) => "nth-col",
        PseudoClass::NthLastCol(_) => "nth-last-col",
        PseudoClass::Is(_) => "is",
        PseudoClass::Not(_) => "not",
        PseudoClass::Where(_) => "where",
        PseudoClass::Has(_) => "has",
        PseudoClass::HasSlotted(_) => "has-slotted",
        PseudoClass::Defined => "defined",
        PseudoClass::Dir(_) => "dir",
        PseudoClass::Lang(_) => "lang",
        PseudoClass::AnyLink => "any-link",
        PseudoClass::Link => "link",
        PseudoClass::Visited => "visited",
        PseudoClass::LocalLink => "local-link",
        PseudoClass::Target => "target",
        PseudoClass::TargetWithin => "target-within",
        PseudoClass::Scope => "scope",
        PseudoClass::Hover => "hover",
        PseudoClass::Active => "active",
        PseudoClass::Focus => "focus",
        PseudoClass::FocusVisible => "focus-visible",
        PseudoClass::FocusWithin => "focus-within",
        PseudoClass::Playing => "playing",
        PseudoClass::Paused => "paused",
        PseudoClass::Seeking => "seeking",
        PseudoClass::Buffering => "buffering",
        PseudoClass::Stalled => "stalled",
        PseudoClass::Muted => "muted",
        PseudoClass::VolumeLocked => "volume-locked",
        PseudoClass::Open => "open",
        PseudoClass::Closed => "closed",
        PseudoClass::PopoverOpen => "popover-open",
        PseudoClass::Modal => "modal",
        PseudoClass::Fullscreen => "fullscreen",
        PseudoClass::PictureInPicture => "picture-in-picture",
        PseudoClass::ActiveViewTransition => "active-view-transition",
        PseudoClass::ActiveViewTransitionType(_) => "active-view-transition-type",
        PseudoClass::XrOverlay => "xr-overlay",
        PseudoClass::Enabled => "enabled",
        PseudoClass::Disabled => "disabled",
        PseudoClass::ReadOnly => "read-only",
        PseudoClass::ReadWrite => "read-write",
        PseudoClass::PlaceholderShown => "placeholder-shown",
        PseudoClass::Autofill => "autofill",
        PseudoClass::Default => "default",
        PseudoClass::Checked => "checked",
        PseudoClass::Unchecked => "unchecked",
        PseudoClass::Indeterminate => "indeterminate",
        PseudoClass::Valid => "valid",
        PseudoClass::Invalid => "invalid",
        PseudoClass::InRange => "in-range",
        PseudoClass::OutOfRange => "out-of-range",
        PseudoClass::Required => "required",
        PseudoClass::Optional => "optional",
        PseudoClass::UserValid => "user-valid",
        PseudoClass::UserInvalid => "user-invalid",
        PseudoClass::Blank => "blank",
        PseudoClass::Current => "current",
        PseudoClass::Past => "past",
        PseudoClass::Future => "future",
        PseudoClass::Host | PseudoClass::HostSelector(_) => "host",
        PseudoClass::HostContext(_) => "host-context",
        PseudoClass::CustomState(_) => "state",
    }
}

fn simple_contains_nesting_selector(simple: &SimpleSelector) -> bool {
    match simple {
        SimpleSelector::Nesting => true,
        SimpleSelector::PseudoClass(pseudo) => match pseudo {
            PseudoClass::Is(list)
            | PseudoClass::Not(list)
            | PseudoClass::Where(list)
            | PseudoClass::HostSelector(list)
            | PseudoClass::HasSlotted(Some(list))
            | PseudoClass::HostContext(list) => list
                .selectors
                .iter()
                .any(ComplexSelector::contains_nesting_selector),
            PseudoClass::Has(relatives) => relatives
                .iter()
                .any(|rel| rel.selector.contains_nesting_selector()),
            PseudoClass::NthChild(nth) | PseudoClass::NthLastChild(nth) => {
                nth.of.as_ref().is_some_and(|of| {
                    of.selectors
                        .iter()
                        .any(ComplexSelector::contains_nesting_selector)
                })
            }
            _ => false,
        },
        SimpleSelector::PseudoElement(PseudoElement::Slotted(compound)) => {
            compound.contains_nesting_selector()
        }
        _ => false,
    }
}

/// Returns `true` when `simple` is `:scope` or contains `:scope` in a nested selector argument.
///
/// Spec: W3C Selectors Level 4 §3.4 and §8.4.
fn compound_contains_nested_has(compound: &CompoundSelector, inside_has: bool) -> bool {
    compound
        .simples
        .iter()
        .any(|simple| simple_contains_nested_has(simple, inside_has))
}

fn simple_contains_nested_has(simple: &SimpleSelector, inside_has: bool) -> bool {
    match simple {
        SimpleSelector::PseudoClass(pseudo) => pseudo_contains_nested_has(pseudo, inside_has),
        SimpleSelector::PseudoElement(PseudoElement::Slotted(inner)) => {
            compound_contains_nested_has(inner, inside_has)
        }
        _ => false,
    }
}

fn list_contains_nested_has(list: &SelectorList, inside_has: bool) -> bool {
    list.selectors.iter().any(|selector| {
        selector
            .compounds
            .iter()
            .any(|compound| compound_contains_nested_has(compound, inside_has))
    })
}

fn pseudo_contains_nested_has(pseudo: &PseudoClass, inside_has: bool) -> bool {
    match pseudo {
        PseudoClass::Has(relatives) => {
            inside_has
                || relatives.iter().any(|relative| {
                    relative
                        .selector
                        .compounds
                        .iter()
                        .any(|compound| compound_contains_nested_has(compound, true))
                })
        }
        PseudoClass::Is(list)
        | PseudoClass::Not(list)
        | PseudoClass::Where(list)
        | PseudoClass::HostSelector(list)
        | PseudoClass::HasSlotted(Some(list))
        | PseudoClass::HostContext(list) => list_contains_nested_has(list, inside_has),
        PseudoClass::NthChild(nth) | PseudoClass::NthLastChild(nth) => nth
            .of
            .as_ref()
            .is_some_and(|of| list_contains_nested_has(of, inside_has)),
        _ => false,
    }
}

fn simple_contains_scope_pseudo(simple: &SimpleSelector) -> bool {
    match simple {
        SimpleSelector::PseudoClass(PseudoClass::Scope) => true,
        SimpleSelector::PseudoClass(pseudo) => match pseudo {
            PseudoClass::Is(list)
            | PseudoClass::Not(list)
            | PseudoClass::Where(list)
            | PseudoClass::HostSelector(list)
            | PseudoClass::HasSlotted(Some(list))
            | PseudoClass::HostContext(list) => list.contains_scope_pseudo(),
            PseudoClass::Has(relatives) => relatives
                .iter()
                .any(|rel| rel.selector.contains_scope_pseudo()),
            PseudoClass::NthChild(nth) | PseudoClass::NthLastChild(nth) => nth
                .of
                .as_ref()
                .is_some_and(SelectorList::contains_scope_pseudo),
            _ => false,
        },
        SimpleSelector::PseudoElement(PseudoElement::Slotted(compound)) => {
            compound.contains_scope_pseudo()
        }
        _ => false,
    }
}

fn substitute_nesting_in_list(list: &SelectorList, parent: &SelectorList) -> SelectorList {
    SelectorList {
        selectors: list
            .selectors
            .iter()
            .map(|sel| substitute_nesting_selector_with_parent(sel, parent))
            .collect(),
    }
}

fn substitute_nesting_in_compound(
    compound: &CompoundSelector,
    parent: &SelectorList,
) -> CompoundSelector {
    let mut simples = Vec::with_capacity(compound.simples.len());
    for simple in &compound.simples {
        match simple {
            SimpleSelector::Nesting => {
                simples.push(SimpleSelector::PseudoClass(PseudoClass::Is(parent.clone())));
            }
            SimpleSelector::PseudoClass(pseudo) => {
                let replaced = match pseudo {
                    PseudoClass::Is(list) => {
                        PseudoClass::Is(substitute_nesting_in_list(list, parent))
                    }
                    PseudoClass::Not(list) => {
                        PseudoClass::Not(substitute_nesting_in_list(list, parent))
                    }
                    PseudoClass::Where(list) => {
                        PseudoClass::Where(substitute_nesting_in_list(list, parent))
                    }
                    PseudoClass::Has(relatives) => PseudoClass::Has(
                        relatives
                            .iter()
                            .map(|rel| RelativeSelector {
                                combinator: rel.combinator,
                                selector: substitute_nesting_selector_with_parent(
                                    &rel.selector,
                                    parent,
                                ),
                            })
                            .collect(),
                    ),
                    PseudoClass::NthChild(nth) => PseudoClass::NthChild(Box::new(NthSelector {
                        an_plus_b: nth.an_plus_b,
                        of: nth
                            .of
                            .as_ref()
                            .map(|of| substitute_nesting_in_list(of, parent)),
                    })),
                    PseudoClass::NthLastChild(nth) => {
                        PseudoClass::NthLastChild(Box::new(NthSelector {
                            an_plus_b: nth.an_plus_b,
                            of: nth
                                .of
                                .as_ref()
                                .map(|of| substitute_nesting_in_list(of, parent)),
                        }))
                    }
                    PseudoClass::HasSlotted(Some(list)) => {
                        PseudoClass::HasSlotted(Some(substitute_nesting_in_list(list, parent)))
                    }
                    PseudoClass::HostSelector(list) => {
                        PseudoClass::HostSelector(substitute_nesting_in_list(list, parent))
                    }
                    PseudoClass::HostContext(list) => {
                        PseudoClass::HostContext(substitute_nesting_in_list(list, parent))
                    }
                    other => other.clone(),
                };
                simples.push(SimpleSelector::PseudoClass(replaced));
            }
            SimpleSelector::PseudoElement(PseudoElement::Slotted(inner)) => {
                simples.push(SimpleSelector::PseudoElement(PseudoElement::Slotted(
                    Box::new(substitute_nesting_in_compound(inner, parent)),
                )));
            }
            other => simples.push(other.clone()),
        }
    }
    CompoundSelector { simples }
}

/// Replaces each CSS Nesting `&` in `nested` (including recursively inside functional
/// pseudo-classes such as `:not(&)`, `:is(&)`, `:where(&)`, `:has(&)`, and
/// `:nth-child(... of &)`) with `:is(parent)`.
///
/// This is the syntactic core of CSS Nesting desugaring. It deliberately uses `:is()` so that a
/// multi-compound parent selector remains one logical compound at the nesting position. Parent
/// arms whose subject compound carries a pseudo-element are excluded, because the nesting
/// selector cannot represent pseudo-elements (identical to `:is()`).
///
/// Spec: W3C CSS Nesting Module Level 1 §4.
#[must_use]
pub fn substitute_nesting_selector(
    nested: &ComplexSelector,
    parent: &SelectorList,
) -> ComplexSelector {
    let parent = representable_nesting_parent(parent);
    substitute_nesting_selector_with_parent(nested, &parent)
}

/// Substitutes `&` against an already-filtered parent selector list.
fn substitute_nesting_selector_with_parent(
    nested: &ComplexSelector,
    parent: &SelectorList,
) -> ComplexSelector {
    let compounds = nested
        .compounds
        .iter()
        .map(|compound| substitute_nesting_in_compound(compound, parent))
        .collect();
    ComplexSelector {
        compounds,
        combinators: nested.combinators.clone(),
    }
}

/// Returns the parent selector list reduced to the complex selectors that the nesting selector
/// can represent for matching and specificity.
///
/// Spec: W3C CSS Nesting Module Level 1 §4 — `&` cannot represent pseudo-elements, exactly like
/// the `:is()` pseudo-class it desugars to (Selectors Level 4 §4.2 excludes pseudo-elements from
/// `:is()` arguments). Excluding pseudo-element arms from the substituted `:is()` keeps matching
/// correct: `&` must not match `.foo::before` when the parent rule is `.foo, .foo::before`.
/// Specificity follows the same desugaring, so an excluded arm contributes nothing, mirroring the
/// `:is()` equivalence the specification defines.
#[must_use]
pub fn representable_nesting_parent(parent: &SelectorList) -> SelectorList {
    SelectorList {
        selectors: parent
            .selectors
            .iter()
            .filter(|selector| !selector.contains_pseudo_element())
            .cloned()
            .collect(),
    }
}

/// Returns `true` if the raw component values contain an `&` delimiter at any depth, including
/// inside simple blocks and function arguments that failed to parse as selectors.
///
/// Spec: W3C CSS Nesting Module Level 1 §3.1 — "A selector is said to contain the nesting
/// selector if, when it was parsed as any type of selector, a `<delim-token>` with the value `&`
/// was encountered." The definition deliberately ignores whether the construct containing the `&`
/// is otherwise valid, so a nested selector like `:is(.ok, & .invalid .)` is still interpreted as
/// non-relative rather than implicitly nested.
#[must_use]
pub fn component_values_contain_nesting_selector(values: &[ComponentValue]) -> bool {
    values.iter().any(|value| match value {
        ComponentValue::PreservedToken(Token::Delim('&')) => true,
        ComponentValue::SimpleBlock { value, .. } | ComponentValue::Function { value, .. } => {
            component_values_contain_nesting_selector(value)
        }
        ComponentValue::PreservedToken(_) => false,
    })
}

/// Prepends an implicit parent compound and combinator to a nested selector without an explicit `&`.
///
/// The implied nesting selector carries the same specificity as an explicit `&`: the largest
/// specificity among the representable parent arms. Parent arms containing pseudo-elements are
/// excluded, because the nesting selector cannot represent them.
///
/// Spec: W3C CSS Nesting Module Level 1 §3.1 and §4.
#[must_use]
pub fn nest_selector_implicitly(
    nested: &ComplexSelector,
    parent: &SelectorList,
    combinator: Combinator,
) -> ComplexSelector {
    let nesting_compound = CompoundSelector {
        simples: vec![SimpleSelector::PseudoClass(PseudoClass::Is(
            representable_nesting_parent(parent),
        ))],
    };
    let mut compounds = Vec::with_capacity(nested.compounds.len() + 1);
    compounds.push(nesting_compound);
    compounds.extend(nested.compounds.iter().cloned());
    let mut combinators = Vec::with_capacity(nested.combinators.len() + 1);
    combinators.push(combinator);
    combinators.extend(nested.combinators.iter().copied());
    ComplexSelector {
        compounds,
        combinators,
    }
}

/// Prepends an explicit `:scope` compound and combinator to a scoped selector, absolutizing a
/// relative selector against the scoping root.
///
/// `@scope` style rules are evaluated relative to the scoping root: `> .x` means
/// `:scope > .x`, and a `<scope-end>` arm like `.limit` behaves like `:scope .limit`.
/// Specificity of `:scope` is `(0,1,0)` per Selectors Level 4 §15, matching the explicit
/// `:scope` form authors would have to write.
///
/// Spec: W3C CSS Cascade Level 6 §3.5.3 and §3.5.4; W3C Selectors Level 4 §3.4.
#[must_use]
pub fn absolutize_relative_selector(
    selector: &ComplexSelector,
    combinator: Combinator,
) -> ComplexSelector {
    let scope_compound = CompoundSelector {
        simples: vec![SimpleSelector::PseudoClass(PseudoClass::Scope)],
    };
    let mut compounds = Vec::with_capacity(selector.compounds.len() + 1);
    compounds.push(scope_compound);
    compounds.extend(selector.compounds.iter().cloned());
    let mut combinators = Vec::with_capacity(selector.combinators.len() + 1);
    combinators.push(combinator);
    combinators.extend(selector.combinators.iter().copied());
    ComplexSelector {
        compounds,
        combinators,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(input: &str) -> Result<SelectorList, SelectorParseError> {
        parse_selector_list_str(input)
    }

    #[test]
    fn parses_type_class_id_attribute_and_combinators() -> Result<(), SelectorParseError> {
        let list = parse("main article#intro.feature[data-kind~=news i] > p + aside ~ footer")?;
        assert_eq!(list.selectors.len(), 1);
        let selector = &list.selectors[0];
        assert_eq!(selector.compounds.len(), 5);
        assert_eq!(
            selector.combinators,
            vec![
                Combinator::Descendant,
                Combinator::Child,
                Combinator::NextSibling,
                Combinator::SubsequentSibling
            ]
        );
        assert_eq!(selector.specificity(), Specificity::new(1, 2, 5));
        assert!(
            matches!(selector.rightmost_key(), SelectorKey::Type(ref name) if name == "footer")
        );
        Ok(())
    }

    #[test]
    fn parses_namespaced_type_and_attribute_selectors() -> Result<(), SelectorParseError> {
        let list = parse("svg|rect, *|*, |div[html|data-x='a b' s]")?;
        assert_eq!(list.selectors.len(), 3);
        let first = &list.selectors[0].compounds[0].simples[0];
        assert!(matches!(
            first,
            SimpleSelector::Type {
                namespace: Some(NamespaceConstraint::Prefix(_)),
                ..
            }
        ));
        Ok(())
    }

    #[test]
    fn dash_match_operator_is_not_a_namespace_prefix() -> Result<(), SelectorParseError> {
        // `[att|=val]` is the dash-match operator (Selectors 4 §6.1); only `prefix|name`
        // with an identifier after the `|` is a namespace-qualified attribute name.
        let list = parse("[att|=val], a[hreflang|='en'], [*|b], [|c]")?;
        assert_eq!(list.selectors.len(), 4);
        let Some(SimpleSelector::Attribute(first)) = list.selectors[0]
            .compounds
            .first()
            .and_then(|compound| compound.simples.first())
        else {
            return Err(SelectorParseError::new(
                SelectorParseErrorKind::InvalidAttributeSelector,
                0,
            ));
        };
        assert_eq!(first.operator, AttributeOperator::DashMatch);
        assert_eq!(first.namespace, None);
        assert_eq!(first.name, "att");
        Ok(())
    }

    #[test]
    fn has_slotted_accepts_complex_element_selectors() -> Result<(), SelectorParseError> {
        let bare = parse(":has-slotted")?;
        assert_eq!(bare.max_specificity(), Specificity::new(0, 1, 0));
        let functional = parse("slot:has-slotted(div + .item, #target)")?;
        assert_eq!(functional.max_specificity(), Specificity::new(1, 1, 1));
        assert!(parse(":has-slotted()").is_err());
        assert!(parse(":has-slotted(> span)").is_err());
        assert!(parse(":has-slotted(div, ::before)").is_err());
        assert!(parse(":has-slotted(a, )").is_err());
        assert!(parse(":has-slotted(section > span)").is_err());
        assert!(parse(":has-slotted(span:has(> i))").is_ok());
        assert!(parse(":has-slotted(:scope + i)")?.contains_scope_pseudo());
        Ok(())
    }

    #[test]
    fn host_and_slotted_arguments_are_single_compounds() {
        // CSS Shadow Parts §3.2.3: `:host( <compound-selector> )`; the restriction passes
        // into logical combination pseudo-classes, so a complex `:not()` argument is invalid.
        assert!(parse(":host(.a)").is_ok());
        assert!(parse(":host(:not(.a))").is_ok());
        assert!(parse(":host(:not(.a, .b))").is_ok());
        assert!(parse(":host(.a .b)").is_err());
        assert!(parse(":host(.a, .b)").is_err());
        assert!(parse(":host(:not(.a .b))").is_err());
        assert!(parse(":host-context(.a .b)").is_err());
        assert!(parse("::slotted(.a)").is_ok());
        assert!(parse("::slotted(.a .b)").is_err());
    }

    #[test]
    fn pseudo_element_chaining_follows_pseudo_classing_rules() {
        // Selectors 4 §3.6.3-§3.6.5, CSS Shadow Parts §5.4, CSS Scoping §3.2.4.
        assert!(parse("::part(foo):focus").is_ok());
        assert!(parse("::part(foo):hover").is_ok());
        assert!(parse("::part(foo)::before").is_ok());
        assert!(parse("::part(inner):state(bar)::after").is_ok());
        assert!(parse("::before:hover").is_ok());
        assert!(parse("::before::marker").is_ok());
        assert!(parse("::details-content::before").is_ok());
        assert!(parse("::details-content::first-line").is_ok());
        assert!(parse("::part(foo)::details-content::before").is_ok());
        assert!(parse("::details-content::part(foo)").is_err());
        // CSS Shadow 1 §3.2.4 permits only tree-abiding pseudos after `::slotted()`.
        assert!(parse("::part(foo):has(li)").is_err());
        assert!(parse("::part(foo):first-child").is_err());
        assert!(parse("::part(foo):nth-child(1)").is_err());
        assert!(parse("::part(foo):empty").is_err());
        assert!(parse("::part(foo):scope").is_err());
        assert!(parse("::part(foo):not(:first-child)").is_err());
        assert!(parse("::part(foo):not(:hover)").is_ok());
        assert!(parse("::part(foo):is(:first-child)").is_ok());
        assert!(parse("::part(foo):where(:first-child)").is_ok());
        assert!(parse("::slotted(foo):hover").is_err());
        assert!(parse("::slotted(foo)::before").is_ok());
        assert!(parse("::slotted(foo)::after").is_ok());
        assert!(parse("::slotted(foo)::first-line").is_err());
        assert!(parse("::slotted(foo)::selection").is_err());
        assert!(parse("::slotted(foo)::before::slotted(*)").is_err());
        // Pseudo-classes that do not apply to pseudo-elements.
        assert!(parse("my-input::after:state(foo)").is_err());
        assert!(parse("::part(inner):state(bar)::before:state(foo)").is_err());
        // A pseudo-element still may not appear outside the subject compound.
        assert!(parse("::before div").is_err());
        // A class after a pseudo-element is not part of the compound grammar.
        assert!(parse("::before.foo").is_err());
    }

    #[test]
    fn unmatched_closer_invalidates_even_a_forgiving_list() {
        // CSS Syntax 3 §8.2: `<any-value>` excludes unmatched closers, so the argument is
        // not a valid forgiving selector list.
        assert!(parse(":is(# foo[bar)").is_err());
        assert!(parse("div)").is_err());
        assert!(parse(":is([) , .a)").is_err());
    }

    #[test]
    fn specificity_uses_is_not_has_and_nth_of_rules() -> Result<(), SelectorParseError> {
        assert_eq!(
            parse(":is(em, #foo)")?.selectors[0].specificity(),
            Specificity::new(1, 0, 0)
        );
        assert_eq!(
            parse(".qux:where(em, #foo#bar#baz)")?.selectors[0].specificity(),
            Specificity::new(0, 1, 0)
        );
        assert_eq!(
            parse(":nth-child(even of li, .item)")?.selectors[0].specificity(),
            Specificity::new(0, 2, 0)
        );
        assert_eq!(
            parse(":not(em, strong#foo)")?.selectors[0].specificity(),
            Specificity::new(1, 0, 1)
        );
        assert_eq!(
            parse("section:has(> img.thumb)")?.selectors[0].specificity(),
            Specificity::new(0, 1, 2)
        );
        Ok(())
    }

    #[test]
    fn forgiving_is_and_where_drop_invalid_items_but_not_does_not() -> Result<(), SelectorParseError>
    {
        let list = parse(":is(.valid, :unknown-pseudo, #id)")?;
        let SimpleSelector::PseudoClass(PseudoClass::Is(inner)) =
            &list.selectors[0].compounds[0].simples[0]
        else {
            return Err(SelectorParseError::new(
                SelectorParseErrorKind::InvalidSelectorList,
                0,
            ));
        };
        assert_eq!(inner.selectors.len(), 2);
        assert!(parse(":not(.valid, :unknown-pseudo)").is_err());
        Ok(())
    }

    #[test]
    fn parses_has_relative_selectors_and_rejects_nested_has() -> Result<(), SelectorParseError> {
        let list = parse("section:has(> img, ~ aside .note)")?;
        let SimpleSelector::PseudoClass(PseudoClass::Has(relative)) =
            &list.selectors[0].compounds[0].simples[1]
        else {
            return Err(SelectorParseError::new(
                SelectorParseErrorKind::InvalidSelectorList,
                0,
            ));
        };
        assert_eq!(relative.len(), 2);
        assert_eq!(relative[0].combinator, Combinator::Child);
        assert_eq!(relative[1].combinator, Combinator::SubsequentSibling);
        assert!(parse("div:has(span:has(a))").is_err());
        Ok(())
    }

    #[test]
    fn parses_an_plus_b_of_selector_list() -> Result<(), SelectorParseError> {
        let list = parse("li:nth-child(-n+3 of .important, li.item)")?;
        let SimpleSelector::PseudoClass(PseudoClass::NthChild(nth)) =
            &list.selectors[0].compounds[0].simples[1]
        else {
            return Err(SelectorParseError::new(
                SelectorParseErrorKind::InvalidSelectorList,
                0,
            ));
        };
        assert_eq!(nth.an_plus_b, AnPlusB::new(-1, 3));
        assert!(nth.of.as_ref().is_some_and(|of| of.selectors.len() == 2));
        Ok(())
    }

    #[test]
    fn parses_modern_state_linguistic_and_shadow_pseudo_classes() -> Result<(), SelectorParseError>
    {
        parse("input:user-valid:autofill, video:buffering, details:open, :fullscreen")?;
        parse(":dir(rtl), :lang(en, 'fr-CA'), :host(.card), :host-context(main), :state(open)")?;
        Ok(())
    }

    #[test]
    fn parses_pseudo_elements_and_webkit_parse_quirk() -> Result<(), SelectorParseError> {
        parse("p::first-line, input::file-selector-button, ::highlight(search)")?;
        parse("::-webkit-scrollbar, ::-webkit-asdf")?;
        assert!(parse("::-webkit-jkl()").is_err());
        assert!(parse("div::before span").is_err());
        Ok(())
    }

    #[test]
    fn nesting_desugaring_uses_is_parent_compound() -> Result<(), SelectorParseError> {
        let parent = parse(".card > .body")?;
        let nested = parse("& .title")?.selectors[0].clone();
        let flattened = substitute_nesting_selector(&nested, &parent);
        assert!(matches!(
            flattened.compounds[0].simples[0],
            SimpleSelector::PseudoClass(PseudoClass::Is(_))
        ));
        assert_eq!(
            flattened.specificity(),
            parent.max_specificity() + Specificity::new(0, 1, 0)
        );

        let implicit = parse(".title")?.selectors[0].clone();
        let flattened = nest_selector_implicitly(&implicit, &parent, Combinator::Descendant);
        assert_eq!(flattened.combinators[0], Combinator::Descendant);
        assert_eq!(flattened.compounds.len(), 2);
        Ok(())
    }

    #[test]
    fn absolutize_relative_selector_prefixes_scope() -> Result<(), SelectorParseError> {
        let selector = parse(".b > .c")?.selectors[0].clone();
        let absolutized = absolutize_relative_selector(&selector, Combinator::Child);
        assert_eq!(absolutized.compounds.len(), 3);
        assert_eq!(
            absolutized.combinators,
            vec![Combinator::Child, Combinator::Child]
        );
        assert!(matches!(
            absolutized.compounds[0].simples.as_slice(),
            [SimpleSelector::PseudoClass(PseudoClass::Scope)]
        ));
        // `:scope` contributes class specificity, matching the explicit form authors write.
        assert_eq!(
            absolutized.specificity(),
            selector.specificity() + Specificity::new(0, 1, 0)
        );

        let descendant = absolutize_relative_selector(&selector, Combinator::Descendant);
        assert_eq!(descendant.combinators[0], Combinator::Descendant);
        Ok(())
    }

    #[test]
    fn detects_scope_pseudo_in_nested_selector_arguments() -> Result<(), SelectorParseError> {
        assert!(!parse(".a > .b")?.contains_scope_pseudo());
        assert!(parse(":scope > .b")?.contains_scope_pseudo());
        assert!(parse(":is(.a, :scope .b)")?.contains_scope_pseudo());
        assert!(parse(":not(:has(:scope))")?.contains_scope_pseudo());
        assert!(parse(":nth-child(1 of :scope .x)")?.contains_scope_pseudo());
        assert!(!parse(":is(.a, .b)")?.contains_scope_pseudo());
        assert!(!parse(":root .b")?.contains_scope_pseudo());
        Ok(())
    }

    #[test]
    fn nesting_desugaring_recurses_into_functional_pseudos() -> Result<(), SelectorParseError> {
        let parent = parse(".card")?;
        for input in [
            ":not(&)",
            ":is(&)",
            ":where(&)",
            ":has(> &)",
            ":nth-child(2n of &)",
        ] {
            let nested = parse(input)?.selectors[0].clone();
            assert!(
                nested.contains_nesting_selector(),
                "{input} must report contains_nesting_selector"
            );
            let flattened = substitute_nesting_selector(&nested, &parent);
            assert!(
                !flattened.contains_nesting_selector(),
                "{input} must have no remaining `&` after substitution"
            );
        }
        Ok(())
    }

    #[test]
    fn invalid_normal_list_is_not_forgiven() {
        assert!(parse(".valid, :unknown-pseudo").is_err());
        assert!(parse("div >").is_err());
        assert!(parse("[attr=value q]").is_err());
        assert!(parse("#").is_err());
    }

    #[test]
    fn nesting_selector_parses_in_compound_and_suffix_positions() -> Result<(), SelectorParseError>
    {
        // CSS Nesting 1 §4: `&` is a simple selector; its position inside a compound selector does
        // not change behavior (`&.foo` and `.foo&` match the same elements), and it may repeat.
        for input in [
            "&", "&.bar", ".bar&", "div&", "*&", ":hover&", "&&", ".x &", "& .x &",
        ] {
            let list = parse(input)?;
            assert!(
                list.contains_nesting_selector(),
                "{input} must report the nesting selector"
            );
        }
        // A type selector must come first in a compound selector, so `&div` is illegal while
        // `div&` is the valid spelling.
        assert!(parse("&div").is_err());
        Ok(())
    }

    #[test]
    fn nesting_selector_cannot_follow_a_pseudo_element() {
        // Selectors Level 4 §16: only pseudo-classes may follow a pseudo-element in a compound.
        assert!(parse("div::before&").is_err());
        assert!(parse("div::before.x").is_err());
        assert!(parse("div::before:hover&").is_err());
        assert!(parse("div::before:hover").is_ok());
        assert!(parse("::part(icon):hover").is_ok());
    }

    #[test]
    fn substitution_follows_the_spec_specificity_examples() -> Result<(), SelectorParseError> {
        // CSS Nesting 1 §4: the nesting selector's specificity is the largest specificity among
        // the complex selectors in the parent's selector list, identical to `:is()`.
        let parent = parse("#a, b")?;
        let nested = parse("& c")?;
        let flattened = substitute_nesting_selector(&nested.selectors[0], &parent);
        assert_eq!(flattened.specificity(), Specificity::new(1, 0, 1));

        // `&&` doubles the parent contribution.
        let parent = parse(".a")?;
        let nested = parse("&&")?;
        let flattened = substitute_nesting_selector(&nested.selectors[0], &parent);
        assert_eq!(flattened.specificity(), Specificity::new(0, 2, 0));

        // `:where()` wraps the nesting selector with zero specificity.
        let parent = parse("#a, b")?;
        let nested = parse(":where(&)")?;
        let flattened = substitute_nesting_selector(&nested.selectors[0], &parent);
        assert_eq!(flattened.specificity(), Specificity::ZERO);
        Ok(())
    }

    #[test]
    fn substitution_never_represents_pseudo_element_parent_arms() -> Result<(), SelectorParseError>
    {
        // CSS Nesting 1 §4: the nesting selector cannot represent pseudo-elements, exactly like
        // the `:is()` it desugars to, so `.foo::before` is not part of `&`'s `:is()`.
        let parent = parse(".foo, .foo::before")?;
        let nested = parse("&:hover")?;
        let flattened = substitute_nesting_selector(&nested.selectors[0], &parent);
        let SimpleSelector::PseudoClass(PseudoClass::Is(list)) = &flattened.compounds[0].simples[0]
        else {
            return Err(SelectorParseError::new(
                SelectorParseErrorKind::InvalidSelectorList,
                0,
            ));
        };
        assert_eq!(list.selectors.len(), 1);
        assert!(
            !list
                .selectors
                .iter()
                .any(ComplexSelector::contains_pseudo_element)
        );
        assert_eq!(flattened.specificity(), Specificity::new(0, 2, 0));

        // When every parent arm carries a pseudo-element, `&` represents nothing.
        let only_pseudo = parse(".foo::before")?;
        let flattened = substitute_nesting_selector(&nested.selectors[0], &only_pseudo);
        let SimpleSelector::PseudoClass(PseudoClass::Is(list)) = &flattened.compounds[0].simples[0]
        else {
            return Err(SelectorParseError::new(
                SelectorParseErrorKind::InvalidSelectorList,
                0,
            ));
        };
        assert_eq!(list.selectors.len(), 0);
        Ok(())
    }

    #[test]
    fn implicit_nesting_uses_the_representable_parent_specificity() -> Result<(), SelectorParseError>
    {
        let parent = parse(".foo, #bar::before")?;
        let nested = parse(".baz")?;
        let flattened = nest_selector_implicitly(&nested.selectors[0], &parent, Combinator::Child);
        assert_eq!(flattened.combinators[0], Combinator::Child);
        assert_eq!(flattened.specificity(), Specificity::new(0, 2, 0));

        // The filtered parent list is what the implied `:is()` contains.
        let SimpleSelector::PseudoClass(PseudoClass::Is(list)) = &flattened.compounds[0].simples[0]
        else {
            return Err(SelectorParseError::new(
                SelectorParseErrorKind::InvalidSelectorList,
                0,
            ));
        };
        assert_eq!(list.selectors.len(), 1);
        Ok(())
    }

    #[test]
    fn raw_component_values_report_nesting_selector_anywhere() {
        // CSS Nesting 1 §3.1: "contain the nesting selector" is a property of the encountered `&`
        // delimiter, so it survives invalid or unknown constructs that never parse as selectors.
        let values = parse_component_values_str(":is(.ok, & .invalid .)");
        assert!(component_values_contain_nesting_selector(&values));
        let values = parse_component_values_str(":unknown(&)");
        assert!(component_values_contain_nesting_selector(&values));
        let values = parse_component_values_str("a[data-x] > .b");
        assert!(!component_values_contain_nesting_selector(&values));
        // An ampersand inside a string is not a delim token, while a bare `&` is.
        let values = parse_component_values_str("[data-x='&']");
        assert!(!component_values_contain_nesting_selector(&values));
        assert!(component_values_contain_nesting_selector(
            &parse_component_values_str("&")
        ));
    }
}

#[cfg(test)]
mod pseudo_element_grammar_tests {
    use super::*;

    #[test]
    fn multiple_pseudo_elements_rejected_per_selectors_grammar() {
        // Selectors 4 §7: at most one pseudo-element per complex selector.
        assert!(parse_selector_list_str("div::before::after").is_err());
        assert!(parse_selector_list_str("div::before").is_ok());
        assert!(parse_selector_list_str("div::before:hover").is_ok());
    }
}
