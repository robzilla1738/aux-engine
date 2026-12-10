//! CSS Counter Styles Level 3 `@counter-style` rule model.
//!
//! The `@counter-style` rule defines a named counter style from a declaration list of
//! descriptors: the algorithm (`system`), the symbols it consumes (`symbols` and
//! `additive-symbols`), the negative sign (`negative`), the marker decorations (`prefix` and
//! `suffix`), the supported values (`range`), zero padding (`pad`), the fallback style
//! (`fallback`), and the spoken form (`speak-as`).
//!
//! Spec: W3C CSS Counter Styles Module Level 3 §2.1 (`<counter-style-name>`), §3 (the
//! `@counter-style` rule, its declaration list, and descriptor precedence), and §3.1–§3.9 (the
//! individual descriptors).
//!
//! Two failure classes are kept apart because the specification treats them differently:
//!
//! * The at-rule itself is unusable ([`CounterStyleParseError`]): a missing name, a name that is
//!   not a `<custom-ident>`, `none`, a non-overridable style name, or a missing declaration block.
//!   Such a rule is ignored (§2.1, §3).
//! * The rule is syntactically valid but "does not define a counter style" (§3.1, §3.8): the
//!   selected system requires symbols or additive tuples the rule does not supply. Parsing still
//!   succeeds; [`CounterStyleRule::defines_counter_style`] and
//!   [`CounterStyleRule::no_style_reason`] report the outcome.
//!
//! Descriptors are not properties. An unrecognized descriptor, or a value that does not match its
//! grammar, is ignored in its entirety and does not invalidate the rule (§3). When a descriptor is
//! repeated, only the last valid value is used (§3). The rule records which descriptors were
//! explicitly specified so that an `extends` style can inherit unspecified descriptors from the
//! extended style (§3.1.7).
//!
//! Resolution that needs other counter styles — same-named rule cascade, `extends`, `fallback` and
//! `speak-as` lookups, and `extends` cycle detection (§3.1.7, §3.7, §3.9) — belongs to a
//! counter-style registry, not to this parser.

use std::fmt;

use crate::parser::{
    ComponentValue, RawAtRule, RawDeclaration, RawRule, parse_declaration_list_from_values,
    parse_stylesheet_rules, split_top_level_commas, trim_whitespace_slice,
};
use crate::tokenizer::Token;

/// Non-overridable counter style names.
///
/// Spec: CSS Counter Styles Level 3 §3 — `decimal` and the predefined symbolic styles
/// ([`<symbolic-glyph>`]) cannot be defined by an `@counter-style` rule; a rule that tries is
/// invalid and ignored.
///
/// [`<symbolic-glyph>`]: https://drafts.csswg.org/css-counter-styles-3/#typedef-symbolic-glyph
const NON_OVERRIDABLE_STYLE_NAMES: [&str; 6] = [
    "decimal",
    "disc",
    "circle",
    "square",
    "disclosure-open",
    "disclosure-closed",
];

/// `<image>` function names accepted as counter symbols.
///
/// Spec: CSS Counter Styles Level 3 §3.8 defines `<symbol>` as
/// `<string> | <image> | <custom-ident>`. `<url>` is handled separately; the remaining `<image>`
/// values are functions (gradients, `image-set()`, and the other CSS Images Level 4 productions).
/// The `<image>` branch of `<symbol>` is marked at-risk by the specification.
const IMAGE_FUNCTIONS: [&str; 13] = [
    "linear-gradient",
    "radial-gradient",
    "conic-gradient",
    "repeating-linear-gradient",
    "repeating-radial-gradient",
    "repeating-conic-gradient",
    "image",
    "image-set",
    "-webkit-image-set",
    "cross-fade",
    "element",
    "paint",
    "src",
];

/// CSS-wide keywords and `default`, which a `<custom-ident>` must not be.
///
/// Spec: CSS Values and Units Level 4 §4.2 (`<custom-ident>`).
const RESERVED_CUSTOM_IDENTS: [&str; 6] = [
    "initial",
    "inherit",
    "unset",
    "revert",
    "revert-layer",
    "default",
];

/// Reason an `@counter-style` at-rule could not be parsed.
///
/// Spec: CSS Counter Styles Level 3 §2.1, §3, and CSS Syntax Level 3 §5.4.2 — an at-rule with an
/// invalid prelude or a missing block has no meaning and is dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CounterStyleParseError {
    /// The at-rule keyword is not `@counter-style`.
    NotCounterStyleRule,
    /// The prelude does not contain a name.
    MissingName,
    /// The prelude is not a single `<custom-ident>`.
    InvalidName,
    /// The name is `none`, which is not a `<counter-style-name>` (§2.1).
    NoCounterStyleName,
    /// The name is `decimal` or a `<symbolic-glyph>`, which cannot be redefined (§3).
    NonOverridableName,
    /// The at-rule is a statement rather than a declaration block.
    MissingBlock,
}

impl CounterStyleParseError {
    /// Spec-oriented diagnostic text for [`crate::stylesheet::StylesheetDiagnostic`].
    #[must_use]
    pub const fn message(self) -> &'static str {
        match self {
            Self::NotCounterStyleRule => "not an @counter-style rule",
            Self::MissingName => "@counter-style requires a counter style name",
            Self::InvalidName => "@counter-style name is not a valid <custom-ident>",
            Self::NoCounterStyleName => "none is not a valid counter style name",
            Self::NonOverridableName => {
                "@counter-style cannot redefine decimal or a predefined symbolic counter style"
            }
            Self::MissingBlock => "@counter-style requires a declaration block",
        }
    }
}

impl fmt::Display for CounterStyleParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for CounterStyleParseError {}

/// Why a syntactically valid `@counter-style` rule does not define a counter style.
///
/// Spec: CSS Counter Styles Level 3 §3.1 (minimum symbol counts per system) and §3.8 (symbol
/// descriptor requirements). The at-rule is still valid; it simply has no effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NoCounterStyleReason {
    /// `cyclic` needs at least one symbol.
    CyclicRequiresSymbol,
    /// `fixed` needs at least one symbol.
    FixedRequiresSymbol,
    /// `symbolic` needs at least one symbol.
    SymbolicRequiresSymbol,
    /// `numeric` needs at least two symbols.
    NumericRequiresTwoSymbols,
    /// `alphabetic` needs at least two symbols.
    AlphabeticRequiresTwoSymbols,
    /// `additive` needs at least one additive tuple.
    AdditiveRequiresTuple,
    /// `extends` must not define `symbols` or `additive-symbols`.
    ExtendsMustNotDefineSymbols,
}

impl NoCounterStyleReason {
    /// Spec-oriented diagnostic text for [`crate::stylesheet::StylesheetDiagnostic`].
    #[must_use]
    pub const fn message(self) -> &'static str {
        match self {
            Self::CyclicRequiresSymbol => {
                "cyclic counter styles require a symbols descriptor with at least one symbol"
            }
            Self::FixedRequiresSymbol => {
                "fixed counter styles require a symbols descriptor with at least one symbol"
            }
            Self::SymbolicRequiresSymbol => {
                "symbolic counter styles require a symbols descriptor with at least one symbol"
            }
            Self::NumericRequiresTwoSymbols => {
                "numeric counter styles require a symbols descriptor with at least two symbols"
            }
            Self::AlphabeticRequiresTwoSymbols => {
                "alphabetic counter styles require a symbols descriptor with at least two symbols"
            }
            Self::AdditiveRequiresTuple => {
                "additive counter styles require an additive-symbols descriptor with at least one tuple"
            }
            Self::ExtendsMustNotDefineSymbols => {
                "extends counter styles must not define symbols or additive-symbols"
            }
        }
    }
}

impl fmt::Display for NoCounterStyleReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for NoCounterStyleReason {}

/// Outcome of a parsed `@counter-style` rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CounterStyleStatus {
    /// The rule defines a usable counter style.
    DefinesStyle,
    /// The rule is valid but has no effect (§3.1, §3.8).
    DoesNotDefineStyle(NoCounterStyleReason),
}

impl CounterStyleStatus {
    /// Returns `true` when the rule defines a counter style.
    #[must_use]
    pub const fn defines_style(self) -> bool {
        matches!(self, Self::DefinesStyle)
    }
}

/// One of the descriptors accepted by `@counter-style`.
///
/// Spec: CSS Counter Styles Level 3 §3.1–§3.9.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CounterStyleDescriptor {
    /// `system` (§3.1).
    System,
    /// `symbols` (§3.8).
    Symbols,
    /// `additive-symbols` (§3.8).
    AdditiveSymbols,
    /// `negative` (§3.2).
    Negative,
    /// `prefix` (§3.3).
    Prefix,
    /// `suffix` (§3.4).
    Suffix,
    /// `range` (§3.5).
    Range,
    /// `pad` (§3.6).
    Pad,
    /// `fallback` (§3.7).
    Fallback,
    /// `speak-as` (§3.9).
    SpeakAs,
}

impl CounterStyleDescriptor {
    /// Maps a descriptor name to its identifier, ASCII case-insensitively.
    ///
    /// Spec: CSS Syntax Level 3 §5.4 — descriptor names are ASCII case-insensitive.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        let descriptor = match name.to_ascii_lowercase().as_str() {
            "system" => Self::System,
            "symbols" => Self::Symbols,
            "additive-symbols" => Self::AdditiveSymbols,
            "negative" => Self::Negative,
            "prefix" => Self::Prefix,
            "suffix" => Self::Suffix,
            "range" => Self::Range,
            "pad" => Self::Pad,
            "fallback" => Self::Fallback,
            "speak-as" => Self::SpeakAs,
            _ => return None,
        };
        Some(descriptor)
    }

    /// Bit identifying this descriptor in [`SpecifiedDescriptors`].
    const fn bit(self) -> u16 {
        match self {
            Self::System => 1 << 0,
            Self::Symbols => 1 << 1,
            Self::AdditiveSymbols => 1 << 2,
            Self::Negative => 1 << 3,
            Self::Prefix => 1 << 4,
            Self::Suffix => 1 << 5,
            Self::Range => 1 << 6,
            Self::Pad => 1 << 7,
            Self::Fallback => 1 << 8,
            Self::SpeakAs => 1 << 9,
        }
    }
}

/// Set of descriptors explicitly specified by a rule.
///
/// Spec: CSS Counter Styles Level 3 §3 — descriptors not given in the rule take their initial
/// value; §3.1.7 — an `extends` style instead takes unspecified descriptors from the extended
/// style, which requires knowing which were specified.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct SpecifiedDescriptors(u16);

impl SpecifiedDescriptors {
    /// Returns `true` when the descriptor was explicitly specified with a valid value.
    #[must_use]
    pub const fn contains(self, descriptor: CounterStyleDescriptor) -> bool {
        self.0 & descriptor.bit() != 0
    }

    /// Marks a descriptor as explicitly specified.
    const fn insert(&mut self, descriptor: CounterStyleDescriptor) {
        self.0 |= descriptor.bit();
    }
}

/// Counter algorithm selected by the `system` descriptor.
///
/// Spec: CSS Counter Styles Level 3 §3.1. The initial value is `symbolic`; `fixed` takes an
/// optional first symbol value (default `1`), and `extends` names the style whose algorithm and
/// unspecified descriptors are reused (§3.1.7).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub enum CounterSystem {
    /// `cyclic`: repeat the symbol list (§3.1.1).
    Cyclic,
    /// `numeric`: positional digits, first symbol is zero (§3.1.5).
    Numeric,
    /// `alphabetic`: bijective base-N numbering, first symbol is one (§3.1.4).
    Alphabetic,
    /// `symbolic`: repeat each symbol on successive passes (§3.1.3).
    #[default]
    Symbolic,
    /// `additive`: sign-value numbering from additive tuples (§3.1.6).
    Additive,
    /// `fixed [<integer>?]`: exhaustible symbol list (§3.1.2).
    Fixed {
        /// Counter value represented by the first symbol; defaults to `1`.
        first_symbol_value: i64,
    },
    /// `extends <counter-style-name>` (§3.1.7).
    Extends {
        /// Name of the counter style to extend.
        name: String,
    },
}

/// A counter symbol value.
///
/// Spec: CSS Counter Styles Level 3 §3.8 — `<symbol> = <string> | <image> | <custom-ident>`.
/// Strings and identifiers concatenate their characters into the representation; images render as
/// inline replaced elements. The `<image>` branch is at-risk in the specification.
#[derive(Debug, Clone, PartialEq)]
pub enum CounterSymbol {
    /// A `<string>` symbol; escaped sequences are already decoded.
    String(String),
    /// A `<custom-ident>` symbol, rendered as the identifier's characters.
    Ident(String),
    /// A `<url>` symbol from a `<url-token>` or `url("<string>")`.
    Url(String),
    /// Any other `<image>` symbol, preserved as its function name and arguments.
    Image {
        /// Lowercase-insensitive function name as written, e.g. `linear-gradient`.
        name: String,
        /// Function arguments as component values.
        arguments: Vec<ComponentValue>,
    },
}

/// One `additive-symbols` entry.
///
/// Spec: CSS Counter Styles Level 3 §3.8 — `[ <integer [0,∞]> && <symbol> ]#`, where weights are
/// non-negative and listed in strictly descending order.
#[derive(Debug, Clone, PartialEq)]
pub struct AdditiveTuple {
    /// Non-negative weight of the symbol.
    pub weight: i64,
    /// Symbol rendered for this weight.
    pub symbol: CounterSymbol,
}

/// Value of the `negative` descriptor.
///
/// Spec: CSS Counter Styles Level 3 §3.2 — `<symbol> <symbol>?`; the first symbol is prepended to
/// the representation of a negative value and the second, if present, is appended. The initial
/// value is the hyphen-minus string `"-"`.
#[derive(Debug, Clone, PartialEq)]
pub struct Negative {
    /// Symbol prepended to a negative representation.
    pub prefix: CounterSymbol,
    /// Symbol appended to a negative representation, when specified.
    pub suffix: Option<CounterSymbol>,
}

impl Default for Negative {
    fn default() -> Self {
        Self {
            prefix: CounterSymbol::String("-".to_owned()),
            suffix: None,
        }
    }
}

/// One inclusive range of counter values.
///
/// Spec: CSS Counter Styles Level 3 §3.5 — `[ [ <integer> | infinite ]{2} ]#`; the first bound is
/// the lower bound, the second the upper bound.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CounterRangeValue {
    /// Lower bound of the inclusive range.
    pub lower: RangeBound,
    /// Upper bound of the inclusive range.
    pub upper: RangeBound,
}

/// One bound of a [`CounterRangeValue`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RangeBound {
    /// `infinite` as the first value: negative infinity.
    NegativeInfinity,
    /// A finite `<integer>` bound.
    Integer(i64),
    /// `infinite` as the second value: positive infinity.
    PositiveInfinity,
}

/// Value of the `range` descriptor.
///
/// Spec: CSS Counter Styles Level 3 §3.5 — `[ [ <integer> | infinite ]{2} ]# | auto`; the initial
/// value is `auto`, which derives the range from the counter system.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub enum CounterRange {
    /// `auto`: the system-defined range.
    #[default]
    Auto,
    /// Explicit inclusive ranges; the style's range is their union.
    Ranges(Vec<CounterRangeValue>),
}

/// Value of the `pad` descriptor.
///
/// Spec: CSS Counter Styles Level 3 §3.6 — `<integer [0,∞]> && <symbol>`; representations shorter
/// than `length` grapheme clusters are prefixed with copies of `symbol`. The initial value is
/// `0 ""`.
#[derive(Debug, Clone, PartialEq)]
pub struct Pad {
    /// Minimum representation length in grapheme clusters; never negative.
    pub length: i64,
    /// Symbol used for padding.
    pub symbol: CounterSymbol,
}

impl Default for Pad {
    fn default() -> Self {
        Self {
            length: 0,
            symbol: CounterSymbol::String(String::new()),
        }
    }
}

/// Value of the `speak-as` descriptor.
///
/// Spec: CSS Counter Styles Level 3 §3.9 — `auto | bullets | numbers | words | spell-out |
/// <counter-style-name>`; the initial value is `auto`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub enum SpeakAs {
    /// `auto`: derived from the counter system.
    #[default]
    Auto,
    /// `bullets`: speak a bullet cue.
    Bullets,
    /// `numbers`: speak the numeric value.
    Numbers,
    /// `words`: speak the generated representation as text.
    Words,
    /// `spell-out`: spell the generated representation.
    SpellOut,
    /// `<counter-style-name>`: speak using another counter style.
    CounterStyle(String),
}

/// Parsed `@counter-style` rule with every descriptor resolved to its initial value.
///
/// Spec: CSS Counter Styles Level 3 §3 — every descriptor has an initial value; unknown or invalid
/// descriptors are ignored and the last valid declaration of a descriptor wins.
#[derive(Debug, Clone, PartialEq)]
pub struct CounterStyleRule {
    /// Counter style name, preserving source case for custom identifiers.
    pub name: String,
    /// Counter algorithm; initial value `symbolic`.
    pub system: CounterSystem,
    /// `symbols` descriptor, if one was specified with a valid value.
    pub symbols: Option<Vec<CounterSymbol>>,
    /// `additive-symbols` descriptor, if specified with a valid value.
    pub additive_symbols: Option<Vec<AdditiveTuple>>,
    /// Negative sign; initial value `"-"`.
    pub negative: Negative,
    /// Marker prefix; initial value `""`.
    pub prefix: CounterSymbol,
    /// Marker suffix; initial value `". "`.
    pub suffix: CounterSymbol,
    /// Supported counter values; initial value `auto`.
    pub range: CounterRange,
    /// Zero padding; initial value `0 ""`.
    pub pad: Pad,
    /// Fallback counter style name; initial value `decimal`.
    pub fallback: String,
    /// Spoken form; initial value `auto`.
    pub speak_as: SpeakAs,
    specified: SpecifiedDescriptors,
    status: CounterStyleStatus,
}

impl CounterStyleRule {
    /// Parses an `@counter-style` at-rule.
    ///
    /// # Errors
    /// Returns [`CounterStyleParseError`] when the at-rule keyword is not `@counter-style`, when
    /// the prelude is not a usable `<counter-style-name>`, or when the declaration block is
    /// missing. Invalid descriptor values are ignored rather than reported, per §3.
    pub fn parse(at: &RawAtRule) -> Result<Self, CounterStyleParseError> {
        if !at.name.eq_ignore_ascii_case("counter-style") {
            return Err(CounterStyleParseError::NotCounterStyleRule);
        }
        let prelude = trim_whitespace_slice(&at.prelude);
        let [ComponentValue::PreservedToken(Token::Ident(name))] = prelude else {
            return Err(if prelude.is_empty() {
                CounterStyleParseError::MissingName
            } else {
                CounterStyleParseError::InvalidName
            });
        };
        if !is_custom_ident(name) {
            return Err(CounterStyleParseError::InvalidName);
        }
        if name.eq_ignore_ascii_case("none") {
            return Err(CounterStyleParseError::NoCounterStyleName);
        }
        if is_non_overridable_style_name(name) {
            return Err(CounterStyleParseError::NonOverridableName);
        }
        let Some(block) = at.block.as_ref() else {
            return Err(CounterStyleParseError::MissingBlock);
        };
        let declarations = parse_declaration_list_from_values(block);
        Ok(Self::from_declarations(name.clone(), &declarations))
    }

    /// Parses a standalone `@counter-style` rule from CSS text.
    ///
    /// The input must contain exactly one rule and it must be an `@counter-style` at-rule.
    ///
    /// # Errors
    /// Returns [`CounterStyleParseError`] under the same conditions as
    /// [`CounterStyleRule::parse`], and [`CounterStyleParseError::NotCounterStyleRule`] when the
    /// input is not exactly one `@counter-style` rule.
    pub fn parse_str(input: &str) -> Result<Self, CounterStyleParseError> {
        let mut rules = parse_stylesheet_rules(input);
        if rules.len() != 1 {
            return Err(CounterStyleParseError::NotCounterStyleRule);
        }
        let RawRule::At(at) = rules.remove(0) else {
            return Err(CounterStyleParseError::NotCounterStyleRule);
        };
        Self::parse(&at)
    }

    /// Returns `true` when the rule defines a usable counter style.
    ///
    /// Spec: CSS Counter Styles Level 3 §3.1 and §3.8 — a rule whose system cannot be satisfied by
    /// its symbols is valid but has no effect.
    #[must_use]
    pub const fn defines_counter_style(&self) -> bool {
        self.status.defines_style()
    }

    /// Returns why the rule does not define a counter style, if it does not.
    #[must_use]
    pub const fn no_style_reason(&self) -> Option<NoCounterStyleReason> {
        match self.status {
            CounterStyleStatus::DefinesStyle => None,
            CounterStyleStatus::DoesNotDefineStyle(reason) => Some(reason),
        }
    }

    /// Returns `true` when the descriptor was explicitly specified with a valid value.
    #[must_use]
    pub const fn is_specified(&self, descriptor: CounterStyleDescriptor) -> bool {
        self.specified.contains(descriptor)
    }

    fn from_declarations(name: String, declarations: &[RawDeclaration]) -> Self {
        let mut rule = Self {
            name,
            system: CounterSystem::default(),
            symbols: None,
            additive_symbols: None,
            negative: Negative::default(),
            prefix: CounterSymbol::String(String::new()),
            suffix: CounterSymbol::String(". ".to_owned()),
            range: CounterRange::default(),
            pad: Pad::default(),
            fallback: "decimal".to_owned(),
            speak_as: SpeakAs::default(),
            specified: SpecifiedDescriptors::default(),
            status: CounterStyleStatus::DefinesStyle,
        };
        for declaration in declarations {
            let Some(descriptor) = CounterStyleDescriptor::from_name(&declaration.name) else {
                continue;
            };
            if rule.apply_descriptor(descriptor, &declaration.value) {
                rule.specified.insert(descriptor);
            }
        }
        rule.status = rule.evaluate_status();
        rule
    }

    /// Applies one declaration value, returning `false` when the value is invalid and ignored.
    fn apply_descriptor(
        &mut self,
        descriptor: CounterStyleDescriptor,
        value: &[ComponentValue],
    ) -> bool {
        match descriptor {
            CounterStyleDescriptor::System => {
                let Ok(system) = parse_system(value) else {
                    return false;
                };
                self.system = system;
            }
            CounterStyleDescriptor::Symbols => {
                let Ok(symbols) = parse_symbols(value) else {
                    return false;
                };
                self.symbols = Some(symbols);
            }
            CounterStyleDescriptor::AdditiveSymbols => {
                let Ok(tuples) = parse_additive_symbols(value) else {
                    return false;
                };
                self.additive_symbols = Some(tuples);
            }
            CounterStyleDescriptor::Negative => {
                let Ok(negative) = parse_negative(value) else {
                    return false;
                };
                self.negative = negative;
            }
            CounterStyleDescriptor::Prefix => {
                let Ok(prefix) = parse_symbol(value) else {
                    return false;
                };
                self.prefix = prefix;
            }
            CounterStyleDescriptor::Suffix => {
                let Ok(suffix) = parse_symbol(value) else {
                    return false;
                };
                self.suffix = suffix;
            }
            CounterStyleDescriptor::Range => {
                let Ok(range) = parse_range(value) else {
                    return false;
                };
                self.range = range;
            }
            CounterStyleDescriptor::Pad => {
                let Ok(pad) = parse_pad(value) else {
                    return false;
                };
                self.pad = pad;
            }
            CounterStyleDescriptor::Fallback => {
                let Ok(fallback) = parse_counter_style_name(value) else {
                    return false;
                };
                self.fallback = fallback;
            }
            CounterStyleDescriptor::SpeakAs => {
                let Ok(speak_as) = parse_speak_as(value) else {
                    return false;
                };
                self.speak_as = speak_as;
            }
        }
        true
    }

    fn evaluate_status(&self) -> CounterStyleStatus {
        let symbol_count = self.symbols.as_ref().map_or(0, Vec::len);
        let additive_count = self.additive_symbols.as_ref().map_or(0, Vec::len);
        let reason = match &self.system {
            CounterSystem::Cyclic if symbol_count == 0 => {
                Some(NoCounterStyleReason::CyclicRequiresSymbol)
            }
            CounterSystem::Fixed { .. } if symbol_count == 0 => {
                Some(NoCounterStyleReason::FixedRequiresSymbol)
            }
            CounterSystem::Symbolic if symbol_count == 0 => {
                Some(NoCounterStyleReason::SymbolicRequiresSymbol)
            }
            CounterSystem::Numeric if symbol_count < 2 => {
                Some(NoCounterStyleReason::NumericRequiresTwoSymbols)
            }
            CounterSystem::Alphabetic if symbol_count < 2 => {
                Some(NoCounterStyleReason::AlphabeticRequiresTwoSymbols)
            }
            CounterSystem::Additive if additive_count == 0 => {
                Some(NoCounterStyleReason::AdditiveRequiresTuple)
            }
            CounterSystem::Extends { .. } if symbol_count != 0 || additive_count != 0 => {
                Some(NoCounterStyleReason::ExtendsMustNotDefineSymbols)
            }
            _ => None,
        };
        reason.map_or(
            CounterStyleStatus::DefinesStyle,
            CounterStyleStatus::DoesNotDefineStyle,
        )
    }
}

/// Errors from parsing one counter style descriptor value.
///
/// The `@counter-style` rule ignores invalid descriptor values (§3), so these errors are only
/// reported by the individual descriptor parsers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CounterStyleDescriptorError {
    /// No component value was supplied.
    Empty,
    /// The value does not match the descriptor grammar.
    InvalidValue,
    /// The value is not a `<custom-ident>`, or is `none`.
    InvalidCounterStyleName,
    /// Additive weights are not in strictly descending order.
    ///
    /// Spec: CSS Counter Styles Level 3 §3.8.
    NonDescendingAdditiveWeights,
    /// A range lower bound exceeds its upper bound.
    ///
    /// Spec: CSS Counter Styles Level 3 §3.5.
    InvalidRange,
}

impl fmt::Display for CounterStyleDescriptorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("empty counter style descriptor value"),
            Self::InvalidValue => f.write_str("invalid counter style descriptor value"),
            Self::InvalidCounterStyleName => f.write_str("not a valid counter style name"),
            Self::NonDescendingAdditiveWeights => {
                f.write_str("additive-symbols weights are not strictly descending")
            }
            Self::InvalidRange => f.write_str("range lower bound exceeds its upper bound"),
        }
    }
}

impl std::error::Error for CounterStyleDescriptorError {}

/// Parses a `<counter-style-name>` reference (`fallback`, `extends`, `speak-as`).
///
/// Spec: CSS Counter Styles Level 3 §2.1 — a `<custom-ident>` that is not `none`.
///
/// # Errors
/// Returns [`CounterStyleDescriptorError::Empty`] for empty input and
/// [`CounterStyleDescriptorError::InvalidCounterStyleName`] when the value is not exactly one
/// usable name.
pub fn parse_counter_style_name(
    values: &[ComponentValue],
) -> Result<String, CounterStyleDescriptorError> {
    let items = non_whitespace_values(values);
    match items.as_slice() {
        [single] => counter_style_name(single),
        [] => Err(CounterStyleDescriptorError::Empty),
        _ => Err(CounterStyleDescriptorError::InvalidValue),
    }
}

/// Parses the `system` descriptor.
///
/// Spec: CSS Counter Styles Level 3 §3.1 — `cyclic | numeric | alphabetic | symbolic | additive |
/// [fixed <integer>?] | [extends <counter-style-name>]`; the initial value is `symbolic`.
///
/// # Errors
/// Returns [`CounterStyleDescriptorError`] when the value does not match the grammar.
pub fn parse_system(
    values: &[ComponentValue],
) -> Result<CounterSystem, CounterStyleDescriptorError> {
    let items = non_whitespace_values(values);
    match items.as_slice() {
        [single] => system_keyword(single),
        [first, second] => system_with_argument(first, second),
        [] => Err(CounterStyleDescriptorError::Empty),
        _ => Err(CounterStyleDescriptorError::InvalidValue),
    }
}

/// Parses the `symbols` descriptor.
///
/// Spec: CSS Counter Styles Level 3 §3.8 — `<symbol>+`, one or more whitespace-separated symbols
/// with no commas.
///
/// # Errors
/// Returns [`CounterStyleDescriptorError`] when the list is empty or any entry is not a `<symbol>`.
pub fn parse_symbols(
    values: &[ComponentValue],
) -> Result<Vec<CounterSymbol>, CounterStyleDescriptorError> {
    let items = non_whitespace_values(values);
    if items.is_empty() {
        return Err(CounterStyleDescriptorError::Empty);
    }
    items.into_iter().map(parse_symbol_value).collect()
}

/// Parses one `<symbol>` value, used by `prefix` and `suffix`.
///
/// Spec: CSS Counter Styles Level 3 §3.3, §3.4, and §3.8.
///
/// # Errors
/// Returns [`CounterStyleDescriptorError`] when the value is not exactly one `<symbol>`.
pub fn parse_symbol(
    values: &[ComponentValue],
) -> Result<CounterSymbol, CounterStyleDescriptorError> {
    let items = non_whitespace_values(values);
    match items.as_slice() {
        [single] => parse_symbol_value(single),
        [] => Err(CounterStyleDescriptorError::Empty),
        _ => Err(CounterStyleDescriptorError::InvalidValue),
    }
}

/// Parses the `additive-symbols` descriptor.
///
/// Spec: CSS Counter Styles Level 3 §3.8 — `[ <integer [0,∞]> && <symbol> ]#`; each part holds one
/// non-negative integer weight and one symbol in either order, and weights must be strictly
/// descending.
///
/// # Errors
/// Returns [`CounterStyleDescriptorError`] for an empty list, a malformed tuple, a negative or
/// fractional weight, or weights that are not strictly descending.
pub fn parse_additive_symbols(
    values: &[ComponentValue],
) -> Result<Vec<AdditiveTuple>, CounterStyleDescriptorError> {
    let trimmed = trim_whitespace_slice(values);
    if trimmed.is_empty() {
        return Err(CounterStyleDescriptorError::Empty);
    }
    let mut tuples = Vec::new();
    let mut previous_weight: Option<i64> = None;
    for part in split_top_level_commas(trimmed) {
        let items = non_whitespace_values(part);
        let [first, second] = items.as_slice() else {
            return Err(CounterStyleDescriptorError::InvalidValue);
        };
        let (weight, symbol_component) = match (integer_value(first), integer_value(second)) {
            (Some(weight), None) => (weight, second),
            (None, Some(weight)) => (weight, first),
            _ => return Err(CounterStyleDescriptorError::InvalidValue),
        };
        if weight < 0 {
            return Err(CounterStyleDescriptorError::InvalidValue);
        }
        if previous_weight.is_some_and(|previous| weight >= previous) {
            return Err(CounterStyleDescriptorError::NonDescendingAdditiveWeights);
        }
        previous_weight = Some(weight);
        tuples.push(AdditiveTuple {
            weight,
            symbol: parse_symbol_value(symbol_component)?,
        });
    }
    Ok(tuples)
}

/// Parses the `negative` descriptor.
///
/// Spec: CSS Counter Styles Level 3 §3.2 — `<symbol> <symbol>?`.
///
/// # Errors
/// Returns [`CounterStyleDescriptorError`] when zero, three, or more symbols are supplied, or any
/// entry is not a `<symbol>`.
pub fn parse_negative(values: &[ComponentValue]) -> Result<Negative, CounterStyleDescriptorError> {
    let items = non_whitespace_values(values);
    match items.as_slice() {
        [prefix] => Ok(Negative {
            prefix: parse_symbol_value(prefix)?,
            suffix: None,
        }),
        [prefix, suffix] => Ok(Negative {
            prefix: parse_symbol_value(prefix)?,
            suffix: Some(parse_symbol_value(suffix)?),
        }),
        [] => Err(CounterStyleDescriptorError::Empty),
        _ => Err(CounterStyleDescriptorError::InvalidValue),
    }
}

/// Parses the `range` descriptor.
///
/// Spec: CSS Counter Styles Level 3 §3.5 — `[ [ <integer> | infinite ]{2} ]# | auto`, with an
/// `infinite` first value meaning negative infinity and an `infinite` second value meaning
/// positive infinity; a range whose lower bound exceeds its upper bound invalidates the descriptor.
///
/// # Errors
/// Returns [`CounterStyleDescriptorError`] for an empty or malformed value, or
/// [`CounterStyleDescriptorError::InvalidRange`] when a lower bound exceeds its upper bound.
pub fn parse_range(values: &[ComponentValue]) -> Result<CounterRange, CounterStyleDescriptorError> {
    let trimmed = trim_whitespace_slice(values);
    if trimmed.is_empty() {
        return Err(CounterStyleDescriptorError::Empty);
    }
    if let [ComponentValue::PreservedToken(Token::Ident(keyword))] = trimmed {
        if keyword.eq_ignore_ascii_case("auto") {
            return Ok(CounterRange::Auto);
        }
        return Err(CounterStyleDescriptorError::InvalidValue);
    }
    let mut ranges = Vec::new();
    for part in split_top_level_commas(trimmed) {
        let items = non_whitespace_values(part);
        let [lower, upper] = items.as_slice() else {
            return Err(CounterStyleDescriptorError::InvalidValue);
        };
        let lower = range_lower_bound(lower)?;
        let upper = range_upper_bound(upper)?;
        if let (RangeBound::Integer(lower), RangeBound::Integer(upper)) = (&lower, &upper)
            && lower > upper
        {
            return Err(CounterStyleDescriptorError::InvalidRange);
        }
        ranges.push(CounterRangeValue { lower, upper });
    }
    Ok(CounterRange::Ranges(ranges))
}

/// Parses the `pad` descriptor.
///
/// Spec: CSS Counter Styles Level 3 §3.6 — `<integer [0,∞]> && <symbol>`, in either order.
///
/// # Errors
/// Returns [`CounterStyleDescriptorError`] when the value is not one non-negative integer plus one
/// symbol.
pub fn parse_pad(values: &[ComponentValue]) -> Result<Pad, CounterStyleDescriptorError> {
    let items = non_whitespace_values(values);
    let [first, second] = items.as_slice() else {
        return Err(if items.is_empty() {
            CounterStyleDescriptorError::Empty
        } else {
            CounterStyleDescriptorError::InvalidValue
        });
    };
    let (length, symbol_component) = match (integer_value(first), integer_value(second)) {
        (Some(length), None) => (length, second),
        (None, Some(length)) => (length, first),
        _ => return Err(CounterStyleDescriptorError::InvalidValue),
    };
    if length < 0 {
        return Err(CounterStyleDescriptorError::InvalidValue);
    }
    Ok(Pad {
        length,
        symbol: parse_symbol_value(symbol_component)?,
    })
}

/// Parses the `speak-as` descriptor.
///
/// Spec: CSS Counter Styles Level 3 §3.9 — `auto | bullets | numbers | words | spell-out |
/// <counter-style-name>`, with keywords matched ASCII case-insensitively.
///
/// # Errors
/// Returns [`CounterStyleDescriptorError`] when the value is not a keyword or usable counter style
/// name.
pub fn parse_speak_as(values: &[ComponentValue]) -> Result<SpeakAs, CounterStyleDescriptorError> {
    let items = non_whitespace_values(values);
    let [single] = items.as_slice() else {
        return Err(if items.is_empty() {
            CounterStyleDescriptorError::Empty
        } else {
            CounterStyleDescriptorError::InvalidValue
        });
    };
    let Some(keyword) = ident_value(single) else {
        return Err(CounterStyleDescriptorError::InvalidValue);
    };
    let speak_as = match keyword.to_ascii_lowercase().as_str() {
        "auto" => SpeakAs::Auto,
        "bullets" => SpeakAs::Bullets,
        "numbers" => SpeakAs::Numbers,
        "words" => SpeakAs::Words,
        "spell-out" => SpeakAs::SpellOut,
        _ => SpeakAs::CounterStyle(counter_style_name(single)?),
    };
    Ok(speak_as)
}

fn system_keyword(value: &ComponentValue) -> Result<CounterSystem, CounterStyleDescriptorError> {
    let Some(keyword) = ident_value(value) else {
        return Err(CounterStyleDescriptorError::InvalidValue);
    };
    let system = match keyword.to_ascii_lowercase().as_str() {
        "cyclic" => CounterSystem::Cyclic,
        "numeric" => CounterSystem::Numeric,
        "alphabetic" => CounterSystem::Alphabetic,
        "symbolic" => CounterSystem::Symbolic,
        "additive" => CounterSystem::Additive,
        "fixed" => CounterSystem::Fixed {
            first_symbol_value: 1,
        },
        _ => return Err(CounterStyleDescriptorError::InvalidValue),
    };
    Ok(system)
}

fn system_with_argument(
    first: &ComponentValue,
    second: &ComponentValue,
) -> Result<CounterSystem, CounterStyleDescriptorError> {
    let Some(keyword) = ident_value(first) else {
        return Err(CounterStyleDescriptorError::InvalidValue);
    };
    if keyword.eq_ignore_ascii_case("fixed") {
        let Some(first_symbol_value) = integer_value(second) else {
            return Err(CounterStyleDescriptorError::InvalidValue);
        };
        return Ok(CounterSystem::Fixed { first_symbol_value });
    }
    if keyword.eq_ignore_ascii_case("extends") {
        return Ok(CounterSystem::Extends {
            name: counter_style_name(second)?,
        });
    }
    Err(CounterStyleDescriptorError::InvalidValue)
}

fn counter_style_name(value: &ComponentValue) -> Result<String, CounterStyleDescriptorError> {
    let Some(name) = ident_value(value) else {
        return Err(CounterStyleDescriptorError::InvalidCounterStyleName);
    };
    if !is_custom_ident(name) || name.eq_ignore_ascii_case("none") {
        return Err(CounterStyleDescriptorError::InvalidCounterStyleName);
    }
    Ok(name.to_owned())
}

fn parse_symbol_value(
    value: &ComponentValue,
) -> Result<CounterSymbol, CounterStyleDescriptorError> {
    match value {
        ComponentValue::PreservedToken(Token::String(text)) => {
            Ok(CounterSymbol::String(text.clone()))
        }
        ComponentValue::PreservedToken(Token::Url(url)) => Ok(CounterSymbol::Url(url.clone())),
        ComponentValue::PreservedToken(Token::Ident(ident)) if is_custom_ident(ident) => {
            Ok(CounterSymbol::Ident(ident.clone()))
        }
        ComponentValue::Function { name, value } if name.eq_ignore_ascii_case("url") => {
            Ok(CounterSymbol::Url(url_function_argument(value)?))
        }
        ComponentValue::Function { name, value } if is_image_function(name) => {
            Ok(CounterSymbol::Image {
                name: name.clone(),
                arguments: value.clone(),
            })
        }
        _ => Err(CounterStyleDescriptorError::InvalidValue),
    }
}

fn url_function_argument(values: &[ComponentValue]) -> Result<String, CounterStyleDescriptorError> {
    let items = non_whitespace_values(values);
    match items.as_slice() {
        [ComponentValue::PreservedToken(Token::String(url))] => Ok(url.clone()),
        _ => Err(CounterStyleDescriptorError::InvalidValue),
    }
}

fn range_lower_bound(value: &ComponentValue) -> Result<RangeBound, CounterStyleDescriptorError> {
    if is_keyword(value, "infinite") {
        return Ok(RangeBound::NegativeInfinity);
    }
    integer_value(value)
        .map(RangeBound::Integer)
        .ok_or(CounterStyleDescriptorError::InvalidValue)
}

fn range_upper_bound(value: &ComponentValue) -> Result<RangeBound, CounterStyleDescriptorError> {
    if is_keyword(value, "infinite") {
        return Ok(RangeBound::PositiveInfinity);
    }
    integer_value(value)
        .map(RangeBound::Integer)
        .ok_or(CounterStyleDescriptorError::InvalidValue)
}

fn non_whitespace_values(values: &[ComponentValue]) -> Vec<&ComponentValue> {
    values
        .iter()
        .filter(|value| !matches!(value, ComponentValue::PreservedToken(Token::Whitespace)))
        .collect()
}

fn ident_value(value: &ComponentValue) -> Option<&str> {
    match value {
        ComponentValue::PreservedToken(Token::Ident(ident)) => Some(ident),
        _ => None,
    }
}

fn integer_value(value: &ComponentValue) -> Option<i64> {
    match value {
        ComponentValue::PreservedToken(Token::Number {
            int_value: Some(value),
            ..
        }) => Some(*value),
        _ => None,
    }
}

fn is_keyword(value: &ComponentValue, keyword: &str) -> bool {
    ident_value(value).is_some_and(|ident| ident.eq_ignore_ascii_case(keyword))
}

fn is_image_function(name: &str) -> bool {
    IMAGE_FUNCTIONS
        .iter()
        .any(|function| name.eq_ignore_ascii_case(function))
}

fn is_custom_ident(ident: &str) -> bool {
    !RESERVED_CUSTOM_IDENTS
        .iter()
        .any(|keyword| ident.eq_ignore_ascii_case(keyword))
}

fn is_non_overridable_style_name(name: &str) -> bool {
    NON_OVERRIDABLE_STYLE_NAMES
        .iter()
        .any(|style| name.eq_ignore_ascii_case(style))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_component_values_str;

    fn cv(input: &str) -> Vec<ComponentValue> {
        parse_component_values_str(input)
    }

    fn parsed(input: &str) -> Option<CounterStyleRule> {
        CounterStyleRule::parse_str(input).ok()
    }

    fn text(value: &str) -> CounterSymbol {
        CounterSymbol::String(value.to_owned())
    }

    fn ident(value: &str) -> CounterSymbol {
        CounterSymbol::Ident(value.to_owned())
    }

    // U+2680..U+2685 (die faces) are outside the CSS Syntax Level 3 §4.2 non-ASCII ident ranges,
    // so a `<custom-ident>` spelling them must escape the code point.
    const COMPLETE: &str = r#"
        @counter-style dice {
          system: additive;
          additive-symbols: 6 \2685, 5 \2684, 4 \2683, 3 \2682, 2 \2681, 1 \2680;
          negative: "(" ")";
          prefix: "(";
          suffix: ") ";
          range: 1 13;
          pad: 2 "0";
          fallback: upper-roman;
          speak-as: numbers;
        }
    "#;

    #[test]
    fn parses_complete_rule_with_every_descriptor() {
        let rule = parsed(COMPLETE);
        assert_eq!(rule.as_ref().map(|rule| rule.name.as_str()), Some("dice"));
        assert_eq!(
            rule.as_ref().map(|rule| rule.system.clone()),
            Some(CounterSystem::Additive)
        );
        assert_eq!(
            rule.as_ref().and_then(|rule| rule.additive_symbols.clone()),
            Some(vec![
                AdditiveTuple {
                    weight: 6,
                    symbol: ident("⚅"),
                },
                AdditiveTuple {
                    weight: 5,
                    symbol: ident("⚄"),
                },
                AdditiveTuple {
                    weight: 4,
                    symbol: ident("⚃"),
                },
                AdditiveTuple {
                    weight: 3,
                    symbol: ident("⚂"),
                },
                AdditiveTuple {
                    weight: 2,
                    symbol: ident("⚁"),
                },
                AdditiveTuple {
                    weight: 1,
                    symbol: ident("⚀"),
                },
            ])
        );
        assert_eq!(
            rule.as_ref().map(|rule| rule.negative.clone()),
            Some(Negative {
                prefix: text("("),
                suffix: Some(text(")")),
            })
        );
        assert_eq!(
            rule.as_ref().map(|rule| rule.prefix.clone()),
            Some(text("("))
        );
        assert_eq!(
            rule.as_ref().map(|rule| rule.suffix.clone()),
            Some(text(") "))
        );
        assert_eq!(
            rule.as_ref().map(|rule| rule.range.clone()),
            Some(CounterRange::Ranges(vec![CounterRangeValue {
                lower: RangeBound::Integer(1),
                upper: RangeBound::Integer(13),
            }]))
        );
        assert_eq!(
            rule.as_ref().map(|rule| rule.pad.clone()),
            Some(Pad {
                length: 2,
                symbol: text("0"),
            })
        );
        assert_eq!(
            rule.as_ref().map(|rule| rule.fallback.as_str()),
            Some("upper-roman")
        );
        assert_eq!(
            rule.as_ref().map(|rule| rule.speak_as.clone()),
            Some(SpeakAs::Numbers)
        );
        assert_eq!(
            rule.as_ref().map(CounterStyleRule::defines_counter_style),
            Some(true)
        );
        assert_eq!(
            rule.as_ref().map(CounterStyleRule::no_style_reason),
            Some(None)
        );
        for descriptor in [
            CounterStyleDescriptor::System,
            CounterStyleDescriptor::Symbols,
            CounterStyleDescriptor::AdditiveSymbols,
            CounterStyleDescriptor::Negative,
            CounterStyleDescriptor::Prefix,
            CounterStyleDescriptor::Suffix,
            CounterStyleDescriptor::Range,
            CounterStyleDescriptor::Pad,
            CounterStyleDescriptor::Fallback,
            CounterStyleDescriptor::SpeakAs,
        ] {
            assert_eq!(
                rule.as_ref().map(|rule| rule.is_specified(descriptor)),
                Some(descriptor != CounterStyleDescriptor::Symbols),
                "{descriptor:?}"
            );
        }
    }

    #[test]
    fn defaults_match_the_initial_descriptor_values() {
        let rule = parsed(r#"@counter-style base { symbols: "*"; }"#);
        assert_eq!(
            rule.as_ref().map(|rule| rule.system.clone()),
            Some(CounterSystem::Symbolic)
        );
        assert_eq!(
            rule.as_ref().and_then(|rule| rule.symbols.clone()),
            Some(vec![text("*")])
        );
        assert_eq!(
            rule.as_ref().and_then(|rule| rule.additive_symbols.clone()),
            None
        );
        assert_eq!(
            rule.as_ref().map(|rule| rule.negative.clone()),
            Some(Negative {
                prefix: text("-"),
                suffix: None,
            })
        );
        assert_eq!(
            rule.as_ref().map(|rule| rule.prefix.clone()),
            Some(text(""))
        );
        assert_eq!(
            rule.as_ref().map(|rule| rule.suffix.clone()),
            Some(text(". "))
        );
        assert_eq!(
            rule.as_ref().map(|rule| rule.range.clone()),
            Some(CounterRange::Auto)
        );
        assert_eq!(
            rule.as_ref().map(|rule| rule.pad.clone()),
            Some(Pad {
                length: 0,
                symbol: text(""),
            })
        );
        assert_eq!(
            rule.as_ref().map(|rule| rule.fallback.as_str()),
            Some("decimal")
        );
        assert_eq!(
            rule.as_ref().map(|rule| rule.speak_as.clone()),
            Some(SpeakAs::Auto)
        );
        assert_eq!(
            rule.as_ref()
                .map(|rule| rule.is_specified(CounterStyleDescriptor::Symbols)),
            Some(true)
        );
        for descriptor in [
            CounterStyleDescriptor::System,
            CounterStyleDescriptor::AdditiveSymbols,
            CounterStyleDescriptor::Negative,
            CounterStyleDescriptor::Prefix,
            CounterStyleDescriptor::Suffix,
            CounterStyleDescriptor::Range,
            CounterStyleDescriptor::Pad,
            CounterStyleDescriptor::Fallback,
            CounterStyleDescriptor::SpeakAs,
        ] {
            assert_eq!(
                rule.as_ref().map(|rule| rule.is_specified(descriptor)),
                Some(false),
                "{descriptor:?}"
            );
        }
    }

    #[test]
    fn parses_every_system_and_ignores_invalid_values() {
        let systems = [
            ("cyclic", CounterSystem::Cyclic),
            ("numeric", CounterSystem::Numeric),
            ("alphabetic", CounterSystem::Alphabetic),
            ("symbolic", CounterSystem::Symbolic),
            ("additive", CounterSystem::Additive),
            (
                "fixed",
                CounterSystem::Fixed {
                    first_symbol_value: 1,
                },
            ),
            (
                "fixed 3",
                CounterSystem::Fixed {
                    first_symbol_value: 3,
                },
            ),
            (
                "fixed -2",
                CounterSystem::Fixed {
                    first_symbol_value: -2,
                },
            ),
            (
                "extends decimal",
                CounterSystem::Extends {
                    name: "decimal".to_owned(),
                },
            ),
        ];
        for (input, system) in systems {
            assert_eq!(parse_system(&cv(input)), Ok(system), "{input}");
        }
        assert_eq!(parse_system(&cv("SYMBOLIC")), Ok(CounterSystem::Symbolic));
        for input in [
            "",
            "fixed 1.5",
            "fixed 1 2",
            "extends",
            "extends none",
            "extends decimal 1",
            "cyclic 2",
            "unknown",
        ] {
            assert!(parse_system(&cv(input)).is_err(), "{input}");
        }
    }

    #[test]
    fn parses_symbols_of_every_kind() {
        assert_eq!(
            parse_symbols(&cv(
                r#""*" star url(star.svg) url("star.svg") linear-gradient(red, blue)"#
            )),
            Ok(vec![
                text("*"),
                ident("star"),
                CounterSymbol::Url("star.svg".to_owned()),
                CounterSymbol::Url("star.svg".to_owned()),
                CounterSymbol::Image {
                    name: "linear-gradient".to_owned(),
                    arguments: cv("red, blue"),
                },
            ])
        );
        // Function names are ASCII case-insensitive (CSS Syntax Level 3 §4.3.4).
        assert_eq!(
            parse_symbols(&cv(r#"URL("star.svg")"#)),
            Ok(vec![CounterSymbol::Url("star.svg".to_owned())])
        );
    }

    #[test]
    fn rejects_values_that_are_not_symbols() {
        for input in [
            "42",
            "50%",
            "12px",
            r#""a", "b""#,
            "{ x }",
            r#"url("a" "b")"#,
        ] {
            assert_eq!(
                parse_symbols(&cv(input)),
                Err(CounterStyleDescriptorError::InvalidValue),
                "{input}"
            );
        }
        assert_eq!(
            parse_symbols(&cv("")),
            Err(CounterStyleDescriptorError::Empty)
        );
    }

    #[test]
    fn decodes_string_escapes_and_preserves_empty_symbols() {
        assert_eq!(parse_symbols(&cv(r#""\2022""#)), Ok(vec![text("•")]));
        assert_eq!(parse_symbols(&cv(r"\25E6")), Ok(vec![ident("◦")]));
        assert_eq!(
            parse_symbols(&cv("\"\"")),
            Ok(vec![CounterSymbol::String(String::new())])
        );
    }

    #[test]
    fn additive_symbols_require_non_negative_descending_weights() {
        assert_eq!(
            parse_additive_symbols(&cv(r#""x" 2, "y" 1"#)),
            Ok(vec![
                AdditiveTuple {
                    weight: 2,
                    symbol: text("x"),
                },
                AdditiveTuple {
                    weight: 1,
                    symbol: text("y"),
                },
            ])
        );
        assert_eq!(
            parse_additive_symbols(&cv("0 \"z\"")),
            Ok(vec![AdditiveTuple {
                weight: 0,
                symbol: text("z"),
            }])
        );
        assert_eq!(
            parse_additive_symbols(&cv("")),
            Err(CounterStyleDescriptorError::Empty)
        );
        let invalid = [
            (
                r#"1 "a", 2 "b""#,
                CounterStyleDescriptorError::NonDescendingAdditiveWeights,
            ),
            (
                r#"2 "a", 2 "b""#,
                CounterStyleDescriptorError::NonDescendingAdditiveWeights,
            ),
            (r#"-1 "a""#, CounterStyleDescriptorError::InvalidValue),
            (r#"1.5 "a""#, CounterStyleDescriptorError::InvalidValue),
            ("1", CounterStyleDescriptorError::InvalidValue),
            ("1 2", CounterStyleDescriptorError::InvalidValue),
            (r#""a" "b""#, CounterStyleDescriptorError::InvalidValue),
            (r#"1 "a","#, CounterStyleDescriptorError::InvalidValue),
        ];
        for (input, error) in invalid {
            assert_eq!(parse_additive_symbols(&cv(input)), Err(error), "{input}");
        }
    }

    #[test]
    fn parses_negative_symbols() {
        assert_eq!(
            parse_negative(&cv(r#""(" ")""#)),
            Ok(Negative {
                prefix: text("("),
                suffix: Some(text(")")),
            })
        );
        assert_eq!(
            parse_negative(&cv("'−'")),
            Ok(Negative {
                prefix: text("−"),
                suffix: None,
            })
        );
        assert_eq!(
            parse_negative(&cv("")),
            Err(CounterStyleDescriptorError::Empty)
        );
        assert_eq!(
            parse_negative(&cv(r#""a" "b" "c""#)),
            Err(CounterStyleDescriptorError::InvalidValue)
        );
    }

    #[test]
    fn parses_range_lists_and_rejects_inverted_bounds() {
        assert_eq!(parse_range(&cv("auto")), Ok(CounterRange::Auto));
        assert_eq!(parse_range(&cv("AUTO")), Ok(CounterRange::Auto));
        assert_eq!(
            parse_range(&cv("1 10")),
            Ok(CounterRange::Ranges(vec![CounterRangeValue {
                lower: RangeBound::Integer(1),
                upper: RangeBound::Integer(10),
            }]))
        );
        assert_eq!(
            parse_range(&cv("infinite 10, 20 infinite")),
            Ok(CounterRange::Ranges(vec![
                CounterRangeValue {
                    lower: RangeBound::NegativeInfinity,
                    upper: RangeBound::Integer(10),
                },
                CounterRangeValue {
                    lower: RangeBound::Integer(20),
                    upper: RangeBound::PositiveInfinity,
                },
            ]))
        );
        assert_eq!(
            parse_range(&cv("infinite infinite")),
            Ok(CounterRange::Ranges(vec![CounterRangeValue {
                lower: RangeBound::NegativeInfinity,
                upper: RangeBound::PositiveInfinity,
            }]))
        );
        assert_eq!(
            parse_range(&cv("10 1")),
            Err(CounterStyleDescriptorError::InvalidRange)
        );
        assert_eq!(
            parse_range(&cv("1 10, 30 20")),
            Err(CounterStyleDescriptorError::InvalidRange)
        );
        for input in ["", "1", "1 2 3", "1.5 10", "auto 1", "1 10,"] {
            assert!(parse_range(&cv(input)).is_err(), "{input}");
        }
    }

    #[test]
    fn parses_pad_in_either_order() {
        let expected = Ok(Pad {
            length: 3,
            symbol: text("0"),
        });
        assert_eq!(parse_pad(&cv(r#"3 "0""#)), expected);
        assert_eq!(parse_pad(&cv(r#""0" 3"#)), expected);
        assert_eq!(
            parse_pad(&cv(r#"0 """#)),
            Ok(Pad {
                length: 0,
                symbol: text(""),
            })
        );
        assert_eq!(parse_pad(&cv("")), Err(CounterStyleDescriptorError::Empty));
        for input in [r#"-1 "0""#, r#"1.5 "0""#, "\"0\"", r"1 2", r#""a" "b""#] {
            assert_eq!(
                parse_pad(&cv(input)),
                Err(CounterStyleDescriptorError::InvalidValue),
                "{input}"
            );
        }
    }

    #[test]
    fn parses_fallback_and_speak_as() {
        assert_eq!(
            parse_counter_style_name(&cv("upper-roman")),
            Ok("upper-roman".to_owned())
        );
        assert_eq!(
            parse_counter_style_name(&cv("custom-Style")),
            Ok("custom-Style".to_owned())
        );
        assert_eq!(
            parse_counter_style_name(&cv("decimal")),
            Ok("decimal".to_owned())
        );
        for input in ["none", "NONE", "initial", "\"decimal\"", "a b"] {
            assert!(parse_counter_style_name(&cv(input)).is_err(), "{input}");
        }
        assert_eq!(
            parse_counter_style_name(&cv("")),
            Err(CounterStyleDescriptorError::Empty)
        );

        let keywords = [
            ("auto", SpeakAs::Auto),
            ("BULLETS", SpeakAs::Bullets),
            ("numbers", SpeakAs::Numbers),
            ("words", SpeakAs::Words),
            ("spell-out", SpeakAs::SpellOut),
            (
                "lower-greek",
                SpeakAs::CounterStyle("lower-greek".to_owned()),
            ),
        ];
        for (input, speak_as) in keywords {
            assert_eq!(parse_speak_as(&cv(input)), Ok(speak_as), "{input}");
        }
        for input in ["none", "2", "spell-out words"] {
            assert!(parse_speak_as(&cv(input)).is_err(), "{input}");
        }
        assert_eq!(
            parse_speak_as(&cv("")),
            Err(CounterStyleDescriptorError::Empty)
        );
    }

    #[test]
    fn rule_names_follow_counter_style_name_rules() {
        assert_eq!(
            parsed("@COUNTER-STYLE My-Style { symbols: \"*\"; }").map(|rule| rule.name),
            Some("My-Style".to_owned())
        );
        let invalid = [
            (
                "@counter-style none { symbols: \"*\"; }",
                CounterStyleParseError::NoCounterStyleName,
            ),
            (
                "@counter-style NONE { symbols: \"*\"; }",
                CounterStyleParseError::NoCounterStyleName,
            ),
            (
                "@counter-style decimal { symbols: \"*\"; }",
                CounterStyleParseError::NonOverridableName,
            ),
            (
                "@counter-style DISC { symbols: \"*\"; }",
                CounterStyleParseError::NonOverridableName,
            ),
            (
                "@counter-style disclosure-closed { symbols: \"*\"; }",
                CounterStyleParseError::NonOverridableName,
            ),
            (
                "@counter-style initial { symbols: \"*\"; }",
                CounterStyleParseError::InvalidName,
            ),
            (
                "@counter-style default { symbols: \"*\"; }",
                CounterStyleParseError::InvalidName,
            ),
            (
                "@counter-style 2024 { symbols: \"*\"; }",
                CounterStyleParseError::InvalidName,
            ),
            (
                "@counter-style a b { symbols: \"*\"; }",
                CounterStyleParseError::InvalidName,
            ),
            (
                "@counter-style { symbols: \"*\"; }",
                CounterStyleParseError::MissingName,
            ),
            ("@counter-style foo;", CounterStyleParseError::MissingBlock),
            (
                "@font-face { symbols: \"*\"; }",
                CounterStyleParseError::NotCounterStyleRule,
            ),
            ("", CounterStyleParseError::NotCounterStyleRule),
            (
                "@counter-style a { symbols: \"*\"; } @counter-style b { symbols: \"*\"; }",
                CounterStyleParseError::NotCounterStyleRule,
            ),
        ];
        for (input, error) in invalid {
            assert_eq!(CounterStyleRule::parse_str(input), Err(error), "{input}");
        }
    }

    #[test]
    fn parses_at_rules_through_the_at_rule_entry_point() {
        let missing_block = match parse_stylesheet_rules("@counter-style foo;").as_slice() {
            [RawRule::At(at)] => CounterStyleRule::parse(at),
            _ => Err(CounterStyleParseError::NotCounterStyleRule),
        };
        assert_eq!(missing_block, Err(CounterStyleParseError::MissingBlock));

        let uppercase =
            match parse_stylesheet_rules("@COUNTER-STYLE foo { symbols: \"*\"; }").as_slice() {
                [RawRule::At(at)] => CounterStyleRule::parse(at),
                _ => Err(CounterStyleParseError::NotCounterStyleRule),
            };
        assert_eq!(uppercase.map(|rule| rule.name), Ok("foo".to_owned()));
    }

    #[test]
    fn last_valid_declaration_wins_and_unknown_descriptors_are_ignored() {
        let rule = parsed(
            r#"@counter-style tracked {
                system: numeric;
                system: cyclic;
                unknown: 1;
                symbols: 0 "1";
                symbols: "*";
                prefix: "a";
                prefix: 42;
                range: 10 1;
            }"#,
        );
        assert_eq!(
            rule.as_ref().map(|rule| rule.system.clone()),
            Some(CounterSystem::Cyclic)
        );
        assert_eq!(
            rule.as_ref().and_then(|rule| rule.symbols.clone()),
            Some(vec![text("*")])
        );
        assert_eq!(
            rule.as_ref().map(|rule| rule.prefix.clone()),
            Some(text("a"))
        );
        assert_eq!(
            rule.as_ref().map(|rule| rule.range.clone()),
            Some(CounterRange::Auto)
        );
        assert_eq!(
            rule.as_ref()
                .map(|rule| rule.is_specified(CounterStyleDescriptor::Range)),
            Some(false)
        );
        assert_eq!(
            rule.as_ref().map(CounterStyleRule::defines_counter_style),
            Some(true)
        );
    }

    #[test]
    fn rules_without_required_symbols_do_not_define_a_style() {
        let cases = [
            (
                "@counter-style empty { }",
                NoCounterStyleReason::SymbolicRequiresSymbol,
            ),
            (
                "@counter-style cyclic { system: cyclic; }",
                NoCounterStyleReason::CyclicRequiresSymbol,
            ),
            (
                "@counter-style fixed { system: fixed 3; }",
                NoCounterStyleReason::FixedRequiresSymbol,
            ),
            (
                "@counter-style numeric { system: numeric; symbols: \"0\"; }",
                NoCounterStyleReason::NumericRequiresTwoSymbols,
            ),
            (
                "@counter-style alphabetic { system: alphabetic; symbols: \"a\"; }",
                NoCounterStyleReason::AlphabeticRequiresTwoSymbols,
            ),
            (
                "@counter-style additive { system: additive; }",
                NoCounterStyleReason::AdditiveRequiresTuple,
            ),
            (
                "@counter-style extended { system: extends decimal; symbols: \"*\"; }",
                NoCounterStyleReason::ExtendsMustNotDefineSymbols,
            ),
            (
                "@counter-style extended { system: extends decimal; additive-symbols: 1 \"*\"; }",
                NoCounterStyleReason::ExtendsMustNotDefineSymbols,
            ),
        ];
        for (input, reason) in cases {
            let rule = parsed(input);
            assert_eq!(
                rule.as_ref().map(CounterStyleRule::defines_counter_style),
                Some(false),
                "{input}"
            );
            assert_eq!(
                rule.as_ref().map(CounterStyleRule::no_style_reason),
                Some(Some(reason)),
                "{input}"
            );
        }
        // The system requirements are boundaries, not strict inequalities.
        assert_eq!(
            parsed("@counter-style numeric { system: numeric; symbols: \"0\" \"1\"; }")
                .map(|rule| rule.defines_counter_style()),
            Some(true)
        );
    }

    #[test]
    fn extends_rules_may_omit_symbols_and_track_specified_descriptors() {
        let rule =
            parsed(r#"@counter-style decimal-paren { system: extends decimal; suffix: ") "; }"#);
        assert_eq!(
            rule.as_ref().map(CounterStyleRule::defines_counter_style),
            Some(true)
        );
        assert_eq!(
            rule.as_ref()
                .map(|rule| rule.is_specified(CounterStyleDescriptor::System)),
            Some(true)
        );
        assert_eq!(
            rule.as_ref()
                .map(|rule| rule.is_specified(CounterStyleDescriptor::Symbols)),
            Some(false)
        );
        assert_eq!(
            rule.as_ref()
                .map(|rule| rule.is_specified(CounterStyleDescriptor::Suffix)),
            Some(true)
        );
        assert_eq!(
            rule.as_ref().map(|rule| rule.suffix.clone()),
            Some(text(") "))
        );
    }

    #[test]
    fn descriptor_mappings_and_messages_are_spec_oriented() {
        let descriptors = [
            ("system", CounterStyleDescriptor::System),
            ("SYMBOLS", CounterStyleDescriptor::Symbols),
            ("additive-symbols", CounterStyleDescriptor::AdditiveSymbols),
            ("negative", CounterStyleDescriptor::Negative),
            ("prefix", CounterStyleDescriptor::Prefix),
            ("suffix", CounterStyleDescriptor::Suffix),
            ("range", CounterStyleDescriptor::Range),
            ("pad", CounterStyleDescriptor::Pad),
            ("fallback", CounterStyleDescriptor::Fallback),
            ("speak-as", CounterStyleDescriptor::SpeakAs),
        ];
        for (name, descriptor) in descriptors {
            assert_eq!(CounterStyleDescriptor::from_name(name), Some(descriptor));
        }
        assert_eq!(CounterStyleDescriptor::from_name("source"), None);

        assert_eq!(
            CounterStyleParseError::MissingBlock.message(),
            "@counter-style requires a declaration block"
        );
        assert_eq!(
            CounterStyleParseError::NonOverridableName.to_string(),
            "@counter-style cannot redefine decimal or a predefined symbolic counter style"
        );
        assert_eq!(
            NoCounterStyleReason::NumericRequiresTwoSymbols.message(),
            "numeric counter styles require a symbols descriptor with at least two symbols"
        );
        assert_eq!(
            CounterStyleDescriptorError::InvalidRange.to_string(),
            "range lower bound exceeds its upper bound"
        );
    }
}
