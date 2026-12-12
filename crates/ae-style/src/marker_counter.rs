//! CSS Counter Styles 3 §§2–6. Resolve references in the originating
//! tree scope before inheritance, then format against the list ordinal.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use ae_css::counter_style::{
    CounterRange, CounterStyleDescriptor as Descriptor, CounterStyleRule, CounterSymbol,
    CounterSystem, RangeBound,
};
use icu_segmenter::GraphemeClusterSegmenter;

/// Spec: CSS Counter Styles 3 §2.1. Only specified predefined names
/// are ASCII case-insensitive. Custom identifiers preserve their case.
pub(crate) fn canonical_name(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    match lower.as_str() {
        "none"
        | "disc"
        | "circle"
        | "square"
        | "disclosure-open"
        | "disclosure-closed"
        | "decimal"
        | "decimal-leading-zero"
        | "arabic-indic"
        | "armenian"
        | "upper-armenian"
        | "lower-armenian"
        | "bengali"
        | "cambodian"
        | "khmer"
        | "cjk-decimal"
        | "devanagari"
        | "georgian"
        | "gujarati"
        | "gurmukhi"
        | "hebrew"
        | "kannada"
        | "lao"
        | "malayalam"
        | "mongolian"
        | "myanmar"
        | "oriya"
        | "persian"
        | "lower-roman"
        | "upper-roman"
        | "tamil"
        | "telugu"
        | "thai"
        | "tibetan"
        | "lower-alpha"
        | "lower-latin"
        | "upper-alpha"
        | "upper-latin"
        | "lower-greek"
        | "hiragana"
        | "hiragana-iroha"
        | "katakana"
        | "katakana-iroha"
        | "cjk-earthly-branch"
        | "cjk-heavenly-stem"
        | "japanese-informal"
        | "japanese-formal"
        | "korean-hangul-formal"
        | "korean-hanja-informal"
        | "korean-hanja-formal"
        | "simp-chinese-informal"
        | "simp-chinese-formal"
        | "trad-chinese-informal"
        | "trad-chinese-formal"
        | "cjk-ideographic"
        | "ethiopic-numeric" => lower,
        _ => name.to_owned(),
    }
}

/// The resolved fallback chain is shared by every inheriting list item.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MarkerCounter(Arc<[Style]>);

#[derive(Debug, PartialEq)]
struct Style {
    algorithm: Algorithm,
    range: CounterRange,
    negative: (String, String),
    prefix: String,
    suffix: String,
    pad: (i64, String),
    fallback: String,
}

#[derive(Debug, PartialEq)]
enum Algorithm {
    Cyclic(Vec<String>),
    Fixed(i64, Vec<String>),
    Symbolic(Vec<String>),
    Numeric(Vec<String>),
    Alphabetic(Vec<String>),
    Additive(Vec<(i64, String)>),
}

/// The lookup starts at an absolute depth and returns the depth of
/// the definition, counted from the original referring tree.
type Lookup<'scope, 'rules> =
    dyn Fn(usize, &str) -> Option<(usize, &'rules CounterStyleRule)> + 'scope;

/// Spec: CSS Counter Styles 3 §§2, 3.7. Resolve the entire fallback chain
/// without recursion. A missing name or fallback loop ends at decimal.
pub(crate) fn resolve(name: &str, find: &Lookup<'_, '_>) -> Option<MarkerCounter> {
    let mut name = canonical_name(name);
    if matches!(name.as_str(), "none" | "disc" | "square") {
        return None;
    }
    let mut styles = Vec::new();
    let mut visited = BTreeSet::new();
    let mut depth = 0;
    while name != "decimal" {
        let rule = find(depth, &name).filter(|(_, rule)| rule.defines_counter_style());
        let Some((origin, rule)) = rule else {
            styles.push(predefined(&name));
            break;
        };
        if !visited.insert((origin, name)) {
            break;
        }
        let (style, fallback_scope) = resolve_style(origin, rule, find)?;
        name = canonical_name(&style.fallback);
        depth = fallback_scope;
        styles.push(style);
    }
    Some(MarkerCounter(styles.into()))
}

impl MarkerCounter {
    /// Spec: CSS Counter Styles 3 §2 and CSS Lists 3 §3. Preserve the
    /// originally requested style's affixes even when its digits fall back.
    pub(crate) fn text(&self, ordinal: i32) -> String {
        let representation = self
            .0
            .iter()
            .find_map(|style| style.represent(i64::from(ordinal)))
            .unwrap_or_else(|| ordinal.to_string());
        match self.0.first() {
            Some(style) => format!("{}{}{}", style.prefix, representation, style.suffix),
            None => format!("{representation}. "),
        }
    }
}

/// Spec: CSS Counter Styles 3 §3.1.7. Each participant in an extends
/// cycle inherits directly from decimal. A dependent outside the cycle
/// still inherits the explicitly specified descriptors of its base.
/// CSS Shadow 1, “Shadow DOM and CSS Names”. Each name starts its
/// lookup at the rule declaring the reference. An inherited fallback
/// therefore retains its own tree scope, independent of the derived style.
fn resolve_style<'a>(
    mut depth: usize,
    mut rule: &'a CounterStyleRule,
    find: &Lookup<'_, 'a>,
) -> Option<(Style, usize)> {
    let mut chain = Vec::new();
    let mut seen = BTreeMap::new();
    let mut style = loop {
        let identity = (depth, canonical_name(&rule.name));
        if let Some(index) = seen.insert(identity, chain.len()) {
            chain.truncate(index + 1);
            break Style::decimal();
        }
        chain.push((depth, rule));
        let CounterSystem::Extends { name } = &rule.system else {
            let mut style = Style::decimal();
            style.algorithm = Algorithm::from_rule(rule)?;
            break style;
        };
        let name = canonical_name(name);
        let Some(base) = find(depth, &name).filter(|(_, base)| base.defines_counter_style()) else {
            break predefined(&name);
        };
        (depth, rule) = base;
    };
    let mut fallback_scope = depth;
    for (origin, rule) in chain.into_iter().rev() {
        style.apply(rule)?;
        if rule.is_specified(Descriptor::Fallback) {
            fallback_scope = origin;
        }
    }
    Some((style, fallback_scope))
}

fn symbol(value: &CounterSymbol) -> Option<String> {
    match value {
        CounterSymbol::String(text) | CounterSymbol::Ident(text) => Some(text.clone()),
        CounterSymbol::Image { .. } | CounterSymbol::Url(_) => None,
    }
}

impl Style {
    fn decimal() -> Self {
        Self {
            algorithm: Algorithm::Numeric(symbols("0123456789")),
            range: CounterRange::Auto,
            negative: ("-".to_owned(), String::new()),
            prefix: String::new(),
            suffix: ". ".to_owned(),
            pad: (0, String::new()),
            fallback: "decimal".to_owned(),
        }
    }

    fn apply(&mut self, rule: &CounterStyleRule) -> Option<()> {
        if rule.is_specified(Descriptor::Range) {
            self.range = rule.range.clone();
        }
        if rule.is_specified(Descriptor::Negative) {
            self.negative = (
                symbol(&rule.negative.prefix)?,
                rule.negative
                    .suffix
                    .as_ref()
                    .map_or_else(|| Some(String::new()), symbol)?,
            );
        }
        if rule.is_specified(Descriptor::Prefix) {
            self.prefix = symbol(&rule.prefix)?;
        }
        if rule.is_specified(Descriptor::Suffix) {
            self.suffix = symbol(&rule.suffix)?;
        }
        if rule.is_specified(Descriptor::Pad) {
            self.pad = (rule.pad.length, symbol(&rule.pad.symbol)?);
        }
        if rule.is_specified(Descriptor::Fallback) {
            self.fallback.clone_from(&rule.fallback);
        }
        Some(())
    }

    /// Spec: CSS Counter Styles 3 §§2, 3.2, 3.5, 3.6. Count signs
    /// toward padding and wrap the padded value with them afterwards.
    fn represent(&self, value: i64) -> Option<String> {
        let in_range = match &self.range {
            CounterRange::Auto => match self.algorithm {
                Algorithm::Alphabetic(_) | Algorithm::Symbolic(_) => value >= 1,
                Algorithm::Additive(_) => value >= 0,
                _ => true,
            },
            CounterRange::Ranges(ranges) => ranges
                .iter()
                .any(|range| bound(range.lower) <= value && value <= bound(range.upper)),
        };
        if !in_range {
            return None;
        }
        let signed =
            value < 0 && !matches!(self.algorithm, Algorithm::Cyclic(_) | Algorithm::Fixed(..));
        let initial = self.algorithm.format(if signed { -value } else { value })?;
        let (before, after) = if signed {
            (self.negative.0.as_str(), self.negative.1.as_str())
        } else {
            ("", "")
        };
        let mut output = before.to_owned();
        if self.pad.0 > 0 {
            let count = |text: &str| {
                GraphemeClusterSegmenter::new()
                    .segment_str(text)
                    .count()
                    .saturating_sub(1)
            };
            let length = count(before) + count(after) + count(&initial);
            let padding = usize::try_from(self.pad.0).ok()?.saturating_sub(length);
            append_repeated(&mut output, &self.pad.1, padding)?;
        }
        output.push_str(&initial);
        output.push_str(after);
        Some(output)
    }
}

fn bound(value: RangeBound) -> i64 {
    match value {
        RangeBound::NegativeInfinity => i64::MIN,
        RangeBound::Integer(n) => n,
        RangeBound::PositiveInfinity => i64::MAX,
    }
}

impl Algorithm {
    fn from_rule(rule: &CounterStyleRule) -> Option<Self> {
        let list = || {
            rule.symbols
                .as_ref()?
                .iter()
                .map(symbol)
                .collect::<Option<Vec<_>>>()
        };
        Some(match rule.system {
            CounterSystem::Cyclic => Self::Cyclic(list()?),
            CounterSystem::Fixed { first_symbol_value } => Self::Fixed(first_symbol_value, list()?),
            CounterSystem::Symbolic => Self::Symbolic(list()?),
            CounterSystem::Numeric => Self::Numeric(list()?),
            CounterSystem::Alphabetic => Self::Alphabetic(list()?),
            CounterSystem::Additive => Self::Additive(
                rule.additive_symbols
                    .as_ref()?
                    .iter()
                    .map(|tuple| Some((tuple.weight, symbol(&tuple.symbol)?)))
                    .collect::<Option<Vec<_>>>()?,
            ),
            CounterSystem::Extends { .. } => return None,
        })
    }

    /// Spec: CSS Counter Styles 3 §3.1.1–§3.1.6.
    fn format(&self, value: i64) -> Option<String> {
        match self {
            Self::Cyclic(symbols) => {
                let radix = i64::try_from(symbols.len()).ok()?;
                let index = (value - 1).checked_rem_euclid(radix)?;
                symbols.get(usize::try_from(index).ok()?).cloned()
            }
            Self::Fixed(first, symbols) => {
                let index = usize::try_from(value.checked_sub(*first)?).ok()?;
                symbols.get(index).cloned()
            }
            Self::Symbolic(symbols) => {
                let index = usize::try_from(value.checked_sub(1)?).ok()?;
                let symbol = symbols.get(index.checked_rem(symbols.len())?)?;
                let mut text = String::new();
                append_repeated(&mut text, symbol, index / symbols.len() + 1)?;
                Some(text)
            }
            Self::Numeric(symbols) => positional(value, symbols, false),
            Self::Alphabetic(symbols) => positional(value, symbols, true),
            Self::Additive(tuples) => additive(value, tuples),
        }
    }
}

/// Spec: CSS Counter Styles 3 §2 permits fallback for excessively long
/// generated representations. Bound expansion before allocating from a
/// stylesheet-supplied pad length or counter value.
fn append_repeated(output: &mut String, symbol: &str, count: usize) -> Option<()> {
    const MAX_BYTES: usize = 4096;
    if symbol.is_empty() || count == 0 {
        return Some(());
    }
    if symbol.len().checked_mul(count)?.checked_add(output.len())? > MAX_BYTES {
        return None;
    }
    output.push_str(&symbol.repeat(count));
    Some(())
}

fn positional(value: i64, symbols: &[String], bijective: bool) -> Option<String> {
    let base = usize::from(bijective);
    let mut value = usize::try_from(value).ok()?;
    if value < base || symbols.len() < 2 {
        return None;
    }
    let mut parts = Vec::new();
    loop {
        value -= base;
        parts.push(symbols.get(value % symbols.len())?.as_str());
        value /= symbols.len();
        if value == 0 {
            break;
        }
    }
    parts.reverse();
    Some(parts.concat())
}

fn additive(mut value: i64, tuples: &[(i64, String)]) -> Option<String> {
    if value == 0 {
        return tuples
            .iter()
            .find(|(weight, _)| *weight == 0)
            .map(|(_, text)| text.clone());
    }
    let mut output = String::new();
    for (weight, text) in tuples {
        if *weight > 0 && value >= *weight {
            append_repeated(&mut output, text, usize::try_from(value / weight).ok()?)?;
            value %= weight;
        }
    }
    (value == 0).then_some(output)
}

fn symbols(set: &str) -> Vec<String> {
    set.chars().map(|ch| ch.to_string()).collect()
}

/// Spec: CSS Counter Styles 3 §6.1. Positional decimal systems
/// whose digits are contiguous Unicode decimal-number characters.
fn decimal_digits(name: &str) -> Option<Vec<String>> {
    let zero = match name {
        "arabic-indic" => '٠',
        "bengali" => '০',
        "cambodian" | "khmer" => '០',
        "devanagari" => '०',
        "gujarati" => '૦',
        "gurmukhi" => '੦',
        "kannada" => '೦',
        "lao" => '໐',
        "malayalam" => '൦',
        "mongolian" => '᠐',
        "myanmar" => '၀',
        "oriya" => '୦',
        "persian" => '۰',
        "tamil" => '௦',
        "telugu" => '౦',
        "thai" => '๐',
        "tibetan" => '༠',
        _ => return None,
    };
    (0..10)
        .map(|digit| char::from_u32(u32::from(zero) + digit).map(|ch| ch.to_string()))
        .collect()
}

/// Spec: CSS Counter Styles 3 §6.1–§6.3. Representation uses the same
/// algorithms for predefined styles and for authors' extensions.
fn predefined(name: &str) -> Style {
    let mut style = Style::decimal();
    style.algorithm = match name {
        "decimal-leading-zero" => {
            style.pad = (2, "0".to_owned());
            return style;
        }
        "cjk-decimal" => {
            "、".clone_into(&mut style.suffix);
            style.range = CounterRange::Ranges(vec![ae_css::counter_style::CounterRangeValue {
                lower: RangeBound::Integer(0),
                upper: RangeBound::PositiveInfinity,
            }]);
            Algorithm::Numeric(symbols("〇一二三四五六七八九"))
        }
        "lower-roman" | "upper-roman" => {
            style.range = CounterRange::Ranges(vec![ae_css::counter_style::CounterRangeValue {
                lower: RangeBound::Integer(1),
                upper: RangeBound::Integer(3999),
            }]);
            let roman = [
                (1000, "M"),
                (900, "CM"),
                (500, "D"),
                (400, "CD"),
                (100, "C"),
                (90, "XC"),
                (50, "L"),
                (40, "XL"),
                (10, "X"),
                (9, "IX"),
                (5, "V"),
                (4, "IV"),
                (1, "I"),
            ];
            Algorithm::Additive(
                roman
                    .into_iter()
                    .map(|(weight, text)| {
                        let symbol = if name == "upper-roman" {
                            text.to_owned()
                        } else {
                            text.to_ascii_lowercase()
                        };
                        (weight, symbol)
                    })
                    .collect(),
            )
        }
        "lower-alpha" | "lower-latin" => {
            Algorithm::Alphabetic(symbols("abcdefghijklmnopqrstuvwxyz"))
        }
        "upper-alpha" | "upper-latin" => {
            Algorithm::Alphabetic(symbols("ABCDEFGHIJKLMNOPQRSTUVWXYZ"))
        }
        "lower-greek" => Algorithm::Alphabetic(symbols("αβγδεζηθικλμνξοπρστυφχψω")),
        "disc" | "circle" | "square" | "disclosure-open" | "disclosure-closed" => {
            " ".clone_into(&mut style.suffix);
            Algorithm::Cyclic(symbols(match name {
                "disc" => "•",
                "circle" => "◦",
                "square" => "▪",
                "disclosure-open" => "▾",
                _ => "▸",
            }))
        }
        _ => match decimal_digits(name) {
            Some(digits) => Algorithm::Numeric(digits),
            None => return style,
        },
    };
    style
}

#[cfg(test)]
mod tests {
    use super::{CounterStyleRule, canonical_name, resolve};
    use std::collections::BTreeMap;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn marker(
        name: &str,
        ordinal: i32,
        rules: &[&str],
    ) -> Result<String, Box<dyn std::error::Error>> {
        scoped_marker(name, ordinal, &[rules])
    }

    fn scoped_marker(
        name: &str,
        ordinal: i32,
        scopes: &[&[&str]],
    ) -> Result<String, Box<dyn std::error::Error>> {
        let mut registries = Vec::new();
        for rules in scopes {
            let mut registry = BTreeMap::new();
            for css in *rules {
                let rule = CounterStyleRule::parse_str(css)?;
                registry.insert(canonical_name(&rule.name), rule);
            }
            registries.push(registry);
        }
        let counter = resolve(name, &|start, key| {
            registries
                .iter()
                .enumerate()
                .skip(start)
                .find_map(|(depth, map)| map.get(key).map(|rule| (depth, rule)))
        })
        .ok_or("not a text marker")?;
        Ok(counter.text(ordinal))
    }

    #[test]
    fn nested_extends_uses_definition_scope_and_distinguishes_same_named_bases() -> TestResult {
        let local = [
            "@counter-style badge { system: extends bridge; prefix: '['; }",
            "@counter-style base { system: cyclic; symbols: 'local'; }",
        ];
        let parent = [
            "@counter-style bridge { system: extends badge; suffix: ']'; }",
            "@counter-style base { system: cyclic; symbols: 'parent'; }",
        ];
        let outer = [
            "@counter-style badge { system: extends base; }",
            "@counter-style base { system: cyclic; symbols: 'outer'; }",
        ];
        let scopes: &[&[&str]] = &[&local, &parent, &outer];
        assert_eq!(scoped_marker("badge", 1, scopes)?, "[outer]");
        assert_eq!(scoped_marker("bridge", 2, scopes)?, "outer]");
        assert_eq!(scoped_marker("base", 3, scopes)?, "local. ");
        Ok(())
    }

    #[test]
    fn inherited_fallback_uses_its_own_scope_until_explicitly_overridden() -> TestResult {
        let local = [
            "@counter-style base { system: cyclic; symbols: 'local'; }",
            "@counter-style derived { system: extends bridge; suffix: '!'; }",
            "@counter-style changed { system: extends bridge; fallback: base; suffix: '?'; }",
        ];
        let parent = ["@counter-style bridge { system: fixed; symbols: 'first'; fallback: base; }"];
        let outer = ["@counter-style base { system: cyclic; symbols: 'outer'; }"];
        let scopes: &[&[&str]] = &[&local, &parent, &outer];
        assert_eq!(scoped_marker("derived", 1, scopes)?, "first!");
        assert_eq!(scoped_marker("derived", 2, scopes)?, "outer!");
        assert_eq!(scoped_marker("changed", 2, scopes)?, "local?");
        Ok(())
    }

    #[test]
    fn fallback_cycle_detection_keys_on_definition_scope_and_name() -> TestResult {
        let local = ["@counter-style item { system: fixed; symbols: 'A'; fallback: next; }"];
        let outer = [
            "@counter-style next { system: fixed; symbols: 'B'; fallback: item; }",
            "@counter-style item { system: fixed 2; symbols: 'C'; fallback: next; }",
        ];
        let scopes: &[&[&str]] = &[&local, &outer];
        assert_eq!(scoped_marker("item", 1, scopes)?, "A. ");
        assert_eq!(scoped_marker("item", 2, scopes)?, "C. ");
        assert_eq!(scoped_marker("item", 3, scopes)?, "3. ");
        Ok(())
    }

    #[test]
    fn scoped_custom_names_override_roman_and_follow_the_lookup_chain() -> TestResult {
        let outer =
            CounterStyleRule::parse_str("@counter-style lower-roman { system: extends disc; }")?;
        let local = CounterStyleRule::parse_str(
            "@counter-style lower-roman { system: cyclic; symbols: 'X' 'O'; }",
        )?;
        let extended = CounterStyleRule::parse_str(
            "@counter-style Badge {system: extends lower-roman; suffix: '!';}",
        )?;
        let find = |_, name: &str| match name {
            "lower-roman" => Some((0, &local)),
            "Badge" => Some((0, &extended)),
            _ => None,
        };
        let counter = resolve("LOWER-ROMAN", &find).ok_or("unresolved scoped name")?;
        assert_eq!(counter.text(1), "X. ");
        assert_eq!(counter.text(0), "O. ");
        assert_eq!(counter.text(-1), "X. ");
        assert_eq!(
            resolve("Badge", &find)
                .ok_or("unresolved extension")?
                .text(2),
            "O!"
        );
        assert_eq!(
            resolve("badge", &find).ok_or("missing decimal")?.text(2),
            "2. "
        );
        assert_eq!(
            resolve("lower-roman", &|_, name| (name == "lower-roman")
                .then_some((1, &outer)))
            .ok_or("missing outer")?
            .text(1),
            "• "
        );
        for name in ["none", "disc", "square"] {
            assert!(resolve(name, &find).is_none());
        }
        Ok(())
    }

    #[test]
    fn predefined_counters_and_boundaries() -> TestResult {
        assert_eq!(marker("lower-roman", 944, &[])?, "cmxliv. ");
        assert_eq!(marker("upper-roman", 3999, &[])?, "MMMCMXCIX. ");
        assert_eq!(marker("upper-roman", 4000, &[])?, "4000. ");
        assert_eq!(marker("lower-alpha", 27, &[])?, "aa. ");
        assert_eq!(marker("upper-latin", 0, &[])?, "0. ");
        assert_eq!(marker("decimal-leading-zero", 7, &[])?, "07. ");
        assert_eq!(marker("arabic-indic", 123, &[])?, "١٢٣. ");
        assert_eq!(marker("cjk-decimal", 204, &[])?, "二〇四、");
        assert_eq!(marker("decimal", i32::MIN, &[])?, "-2147483648. ");
        Ok(())
    }

    #[test]
    fn range_padding_negative_and_fallback_maintain_marker_affixes() -> TestResult {
        let rules = [
            "@counter-style base { system:numeric; symbols:'0' '1'; negative:'(' ')'; pad:6 '0'; suffix:'!'; }",
            "@counter-style sign { system:extends base; prefix:'$'; range:-5 5; fallback:lower-roman; }",
            "@counter-style joined { system:cyclic; symbols:'e\u{301}'; pad:2 'x'; }",
        ];
        assert_eq!(marker("sign", -3, &rules)?, "$(0011)!");
        assert_eq!(marker("sign", 6, &rules)?, "$vi!");
        assert_eq!(marker("joined", 1, &rules)?, "xe\u{301}. ");
        Ok(())
    }

    #[test]
    fn fixed_symbolic_and_additive_systems_have_distinct_zero_behavior() -> TestResult {
        let rules = [
            "@counter-style fixedSet {system:fixed -1;symbols:'L' 'C' 'R'}",
            "@counter-style symbolicSet {system:symbolic;symbols:'*' '+'}",
            "@counter-style additiveSet {system:additive;additive-symbols:5 'V',2 'B',0 'Z'}",
        ];
        assert_eq!(marker("fixedSet", -1, &rules)?, "L. ");
        assert_eq!(marker("fixedSet", 0, &rules)?, "C. ");
        assert_eq!(marker("fixedSet", 2, &rules)?, "2. ");
        assert_eq!(marker("symbolicSet", 4, &rules)?, "++. ");
        assert_eq!(marker("symbolicSet", 0, &rules)?, "0. ");
        assert_eq!(marker("additiveSet", 0, &rules)?, "Z. ");
        assert_eq!(marker("additiveSet", 9, &rules)?, "VBB. ");
        assert_eq!(marker("additiveSet", 6, &rules)?, "6. ");
        Ok(())
    }

    #[test]
    fn cycles_and_excessive_expansions_fall_back_without_recursion() -> TestResult {
        let rules = [
            "@counter-style one {system:extends two; prefix:'A'}",
            "@counter-style two {system:extends one; suffix:'B'}",
            "@counter-style via {system:extends one; suffix:'!'}",
            "@counter-style loop {system:fixed; symbols:'Z'; fallback:cycle}",
            "@counter-style cycle {system:fixed; symbols:'Y'; fallback:loop}",
            "@counter-style long {system:symbolic;symbols:'*'}",
        ];
        assert_eq!(marker("one", 5, &rules)?, "A5. ");
        assert_eq!(marker("two", 5, &rules)?, "5B");
        assert_eq!(marker("via", 5, &rules)?, "A5!");
        assert_eq!(marker("loop", 7, &rules)?, "7. ");
        assert_eq!(marker("long", i32::MAX, &rules)?, "2147483647. ");
        Ok(())
    }
}
