//! Full W3C `webref` CSS property registry emitter (`crates/ae-style/src/generated_properties.rs`).
//!
//! Reads every `*.json` file in a `webref/ed/css` directory, resolves multi-spec
//! definitions deterministically, expands simple value-definition grammar terms,
//! and emits one sorted Rust lookup table carrying property ID, CSSOM camelCase
//! name, initial value, inheritance, shorthand/descriptor status, animation kind,
//! invalidation class, legacy alias, spec citation, and compiled grammar class.
//!
//! Spec: CSS Cascading and Inheritance Level 5, CSSOM §6.6.2, CSS Values & Units Level 4 §1.4.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use crate::emit::{GeneratedFile, SpecGenError};
use crate::json::{JsonValue, parse_json};
use crate::sha256::{Sha256, sha256_hex};

/// Engine-internal or `@font-face` descriptor entries retained for compatibility
/// with existing `ae-style` validation when not defined as CSS properties in `webref`.
const EXTRA_ENTRIES: &[ExtraProperty] = &[
    ExtraProperty {
        name: "-webkit-backdrop-filter",
        initial: "none",
        inherited: false,
        is_shorthand: false,
        is_descriptor: false,
        animation: "Custom",
        invalidation: "Compositor",
        syntax: "none | <filter-value-list>",
        spec: "filter-effects-2",
        legacy_alias_of: Some("backdrop-filter"),
    },
    ExtraProperty {
        name: "ascent-override",
        initial: "normal",
        inherited: false,
        is_shorthand: false,
        is_descriptor: true,
        animation: "NotAnimatable",
        invalidation: "None",
        syntax: "normal | <percentage [0,∞]>",
        spec: "css-fonts-4",
        legacy_alias_of: None,
    },
    ExtraProperty {
        name: "border-spacing-x",
        initial: "0",
        inherited: true,
        is_shorthand: false,
        is_descriptor: false,
        animation: "ByComputedValue",
        invalidation: "Layout",
        syntax: "<length>",
        spec: "css-tables-3",
        legacy_alias_of: None,
    },
    ExtraProperty {
        name: "border-spacing-y",
        initial: "0",
        inherited: true,
        is_shorthand: false,
        is_descriptor: false,
        animation: "ByComputedValue",
        invalidation: "Layout",
        syntax: "<length>",
        spec: "css-tables-3",
        legacy_alias_of: None,
    },
    ExtraProperty {
        name: "descent-override",
        initial: "normal",
        inherited: false,
        is_shorthand: false,
        is_descriptor: true,
        animation: "NotAnimatable",
        invalidation: "None",
        syntax: "normal | <percentage [0,∞]>",
        spec: "css-fonts-4",
        legacy_alias_of: None,
    },
    ExtraProperty {
        name: "display-visibility",
        initial: "normal",
        inherited: false,
        is_shorthand: false,
        is_descriptor: false,
        animation: "Discrete",
        invalidation: "Layout",
        syntax: "normal | none",
        spec: "css-display-4",
        legacy_alias_of: None,
    },
    ExtraProperty {
        name: "font-display",
        initial: "auto",
        inherited: false,
        is_shorthand: false,
        is_descriptor: true,
        animation: "NotAnimatable",
        invalidation: "None",
        syntax: "auto | block | swap | fallback | optional",
        spec: "css-fonts-4",
        legacy_alias_of: None,
    },
    ExtraProperty {
        name: "hue-rotate",
        initial: "0deg",
        inherited: false,
        is_shorthand: false,
        is_descriptor: false,
        animation: "ByComputedValue",
        invalidation: "Compositor",
        syntax: "<angle>",
        spec: "filter-effects-1",
        legacy_alias_of: None,
    },
    ExtraProperty {
        name: "line-gap-override",
        initial: "normal",
        inherited: false,
        is_shorthand: false,
        is_descriptor: true,
        animation: "NotAnimatable",
        invalidation: "None",
        syntax: "normal | <percentage [0,∞]>",
        spec: "css-fonts-4",
        legacy_alias_of: None,
    },
    ExtraProperty {
        name: "size-adjust",
        initial: "100%",
        inherited: false,
        is_shorthand: false,
        is_descriptor: true,
        animation: "NotAnimatable",
        invalidation: "None",
        syntax: "<percentage [0,∞]>",
        spec: "css-fonts-5",
        legacy_alias_of: None,
    },
    ExtraProperty {
        name: "src",
        initial: "",
        inherited: false,
        is_shorthand: false,
        is_descriptor: true,
        animation: "NotAnimatable",
        invalidation: "None",
        syntax: "<url> [format(<string>)]?",
        spec: "css-fonts-4",
        legacy_alias_of: None,
    },
    ExtraProperty {
        name: "unicode-range",
        initial: "U+0-10FFFF",
        inherited: false,
        is_shorthand: false,
        is_descriptor: true,
        animation: "NotAnimatable",
        invalidation: "None",
        syntax: "<urange>#",
        spec: "css-fonts-4",
        legacy_alias_of: None,
    },
];

struct ExtraProperty {
    name: &'static str,
    initial: &'static str,
    inherited: bool,
    is_shorthand: bool,
    is_descriptor: bool,
    animation: &'static str,
    invalidation: &'static str,
    syntax: &'static str,
    spec: &'static str,
    legacy_alias_of: Option<&'static str>,
}

#[derive(Debug, Clone)]
struct PropertyRecord {
    rank: i32,
    camel_case: String,
    initial: String,
    inherited: bool,
    is_shorthand: bool,
    is_descriptor: bool,
    animation: &'static str,
    invalidation: &'static str,
    syntax: String,
    spec: String,
    legacy_alias_of: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CompiledGrammar {
    CssWideOnly,
    Color,
    Length,
    LengthPercentage,
    Number,
    NonNegativeNumber,
    Integer,
    Angle,
    Time,
    Keywords(Vec<String>),
    KeywordList(Vec<String>),
    Structural,
}

/// Generates `generated_properties.rs` deterministically from a W3C `webref/ed/css` directory.
///
/// # Errors
/// Returns [`SpecGenError`] if the directory cannot be read, any JSON file is
/// malformed, or the merged property count exceeds `u16::MAX`.
pub fn emit_webref_property_registry(webref_css_dir: &Path) -> Result<GeneratedFile, SpecGenError> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(webref_css_dir).map_err(|err| {
        SpecGenError::Io(format!(
            "failed to read {}: {err}",
            webref_css_dir.display()
        ))
    })? {
        let entry = entry.map_err(|err| SpecGenError::Io(err.to_string()))?;
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("json") {
            let name = entry.file_name().to_string_lossy().into_owned();
            entries.push((name, path));
        }
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    if entries.is_empty() {
        return Err(SpecGenError::Schema(format!(
            "no *.json files found in {}",
            webref_css_dir.display()
        )));
    }

    let mut hasher = Sha256::new();
    let mut records: BTreeMap<String, PropertyRecord> = BTreeMap::new();
    let mut value_defs: BTreeMap<String, (i32, String)> = BTreeMap::new();

    for (filename, path) in &entries {
        let content = fs::read_to_string(path)
            .map_err(|err| SpecGenError::Io(format!("failed to read {}: {err}", path.display())))?;
        hasher.update(filename.as_bytes());
        hasher.update(&[0]);
        hasher.update(content.as_bytes());
        hasher.update(&[0]);

        let root = parse_json(&content)?;
        let spec_short = root
            .get("spec")
            .and_then(|s| s.get("shortname"))
            .and_then(JsonValue::as_str)
            .unwrap_or_else(|| filename.strip_suffix(".json").unwrap_or(filename));
        let rank = spec_rank(filename, spec_short);

        if let Some(vals) = root.get("values").and_then(JsonValue::as_array) {
            collect_value_defs(vals, rank, &mut value_defs);
        }
        if let Some(props) = root.get("properties").and_then(JsonValue::as_array) {
            for prop in props {
                ingest_property(prop, spec_short, rank, &mut records);
            }
        }
    }

    for extra in EXTRA_ENTRIES {
        records
            .entry(extra.name.to_owned())
            .or_insert_with(|| PropertyRecord {
                rank: -1,
                camel_case: css_name_to_camel_case(extra.name),
                initial: extra.initial.to_owned(),
                inherited: extra.inherited,
                is_shorthand: extra.is_shorthand,
                is_descriptor: extra.is_descriptor,
                animation: extra.animation,
                invalidation: extra.invalidation,
                syntax: extra.syntax.to_owned(),
                spec: extra.spec.to_owned(),
                legacy_alias_of: extra.legacy_alias_of.map(str::to_owned),
            });
    }

    resolve_legacy_aliases(&mut records);

    if u16::try_from(records.len()).is_err() {
        return Err(SpecGenError::Schema(format!(
            "property count {} exceeds u16::MAX",
            records.len()
        )));
    }

    let prop_syntaxes: BTreeMap<String, String> = records
        .iter()
        .map(|(k, v)| (k.clone(), v.syntax.clone()))
        .collect();
    let flat_values: BTreeMap<String, String> =
        value_defs.into_iter().map(|(k, (_, v))| (k, v)).collect();
    let mut input_sha256 = String::with_capacity(64);
    for byte in hasher.finalize() {
        let _ = write!(input_sha256, "{byte:02x}");
    }
    let spec_citation = "W3C webref/ed/css (CSS Cascade 5, CSSOM §6.6.2, CSS Values 4 §1.4)";
    let source = render_registry_rs(
        spec_citation,
        &input_sha256,
        &records,
        &flat_values,
        &prop_syntaxes,
    );
    let output_sha256 = sha256_hex(source.as_bytes());
    Ok(GeneratedFile {
        filename: "generated_properties.rs".to_owned(),
        spec_citation: spec_citation.to_owned(),
        input_sha256,
        output_sha256,
        source,
    })
}

fn collect_value_defs(values: &[JsonValue], rank: i32, out: &mut BTreeMap<String, (i32, String)>) {
    for val in values {
        if let (Some(name), Some(def)) = (
            val.get("name").and_then(JsonValue::as_str),
            val.get("value").and_then(JsonValue::as_str),
        ) && name.starts_with('<')
            && name.ends_with('>')
            && !def.trim().is_empty()
        {
            let replace = out
                .get(name)
                .is_none_or(|(prev_rank, _)| rank >= *prev_rank);
            if replace {
                out.insert(name.to_owned(), (rank, def.trim().to_owned()));
            }
        }
        if let Some(nested) = val.get("values").and_then(JsonValue::as_array) {
            collect_value_defs(nested, rank, out);
        }
    }
}

fn ingest_property(
    prop: &JsonValue,
    spec_short: &str,
    rank: i32,
    records: &mut BTreeMap<String, PropertyRecord>,
) {
    let Some(raw_name) = prop.get("name").and_then(JsonValue::as_str) else {
        return;
    };
    let name = raw_name.trim().to_ascii_lowercase();
    if name.is_empty() || name.starts_with("--") {
        return;
    }

    let initial = prop
        .get("initial")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    let inherited_raw = prop
        .get("inherited")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let syntax = prop
        .get("value")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    let applies_to = prop
        .get("appliesTo")
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    let anim_raw = prop
        .get("animationType")
        .or_else(|| prop.get("animatable"))
        .or_else(|| prop.get("animatableType"))
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    let legacy_alias_of = prop
        .get("legacyAliasOf")
        .and_then(JsonValue::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    let inherited = inherited_raw.starts_with("yes");
    let computed_raw = prop
        .get("computedValue")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let is_shorthand = initial.to_ascii_lowercase().contains("see individual")
        || inherited_raw.contains("see individual")
        || computed_raw.contains("see individual")
        || computed_raw.starts_with("per side,")
        || applies_to.to_ascii_lowercase().contains("see individual")
        || name == "all";
    let camel_case = pick_camel_case(&name, prop.get("styleDeclaration"));
    let animation = classify_animation(anim_raw, is_shorthand);
    let invalidation = classify_invalidation(&name, inherited, applies_to);

    let replace = records.get(&name).is_none_or(|prev| {
        let cur_complete = !syntax.is_empty() && !initial.is_empty();
        let prev_complete = !prev.syntax.is_empty() && !prev.initial.is_empty();
        if cur_complete != prev_complete {
            return cur_complete;
        }
        if rank != prev.rank {
            return rank > prev.rank;
        }
        !syntax.is_empty() && prev.syntax.is_empty()
    });
    if !replace {
        return;
    }

    records.insert(
        name,
        PropertyRecord {
            rank,
            camel_case,
            initial,
            inherited,
            is_shorthand,
            is_descriptor: false,
            animation,
            invalidation,
            syntax,
            spec: spec_short.to_owned(),
            legacy_alias_of,
        },
    );
}

fn pick_camel_case(name: &str, style_decl: Option<&JsonValue>) -> String {
    if name == "float" {
        return "cssFloat".to_owned();
    }
    if let Some(list) = style_decl.and_then(JsonValue::as_array) {
        for item in list {
            if let Some(s) = item.as_str()
                && !s.contains('-')
                && !s.is_empty()
            {
                return s.to_owned();
            }
        }
    }
    css_name_to_camel_case(name)
}

/// Converts a CSS property name to its CSSOM IDL attribute name (CSSOM §6.6.2).
fn css_name_to_camel_case(name: &str) -> String {
    if name == "float" {
        return "cssFloat".to_owned();
    }
    let trimmed = name.strip_prefix('-').unwrap_or(name);
    let mut out = String::with_capacity(trimmed.len());
    let mut upper_next = false;
    for ch in trimmed.chars() {
        if ch == '-' {
            upper_next = true;
        } else if upper_next {
            out.push(ch.to_ascii_uppercase());
            upper_next = false;
        } else {
            out.push(ch);
        }
    }
    out
}

fn spec_rank(filename: &str, shortname: &str) -> i32 {
    if filename == "CSS.json" {
        return 0;
    }
    if filename == "compat.json" {
        return 5;
    }
    let level = trailing_level(shortname).unwrap_or(1);
    10 + level.min(20) * 10
}

fn trailing_level(shortname: &str) -> Option<i32> {
    let (_, tail) = shortname.rsplit_once('-')?;
    tail.parse::<i32>().ok()
}

fn classify_animation(raw: &str, is_shorthand: bool) -> &'static str {
    let lower = raw.trim().to_ascii_lowercase();
    if is_shorthand || lower.contains("see individual") {
        return "Custom";
    }
    if lower.is_empty() || lower == "n/a" || lower == "none" || lower == "not animatable" {
        return "NotAnimatable";
    }
    if lower == "discrete" || lower.starts_with("discrete;") || lower.starts_with("discrete (") {
        return "Discrete";
    }
    if lower.starts_with("by computed")
        || lower.starts_with("repeatable list")
        || lower.starts_with("as ")
        || lower == "yes"
    {
        return "ByComputedValue";
    }
    "Custom"
}

fn classify_invalidation(name: &str, inherited: bool, _applies_to: &str) -> &'static str {
    if name.starts_with("transform")
        || matches!(
            name,
            "opacity"
                | "translate"
                | "rotate"
                | "scale"
                | "perspective"
                | "perspective-origin"
                | "backface-visibility"
                | "filter"
                | "backdrop-filter"
                | "-webkit-backdrop-filter"
                | "mix-blend-mode"
                | "isolation"
                | "clip"
                | "clip-path"
                | "will-change"
                | "offset-path"
                | "offset-distance"
                | "offset-rotate"
                | "offset-anchor"
                | "offset-position"
                | "offset"
        )
        || name.starts_with("mask")
        || name.starts_with("-webkit-mask")
    {
        return "Compositor";
    }
    if name.starts_with("font")
        || matches!(
            name,
            "line-height" | "letter-spacing" | "word-spacing" | "text-size-adjust"
        )
    {
        return "Font";
    }
    if name.starts_with("background")
        || name.starts_with("outline")
        || name.starts_with("text-decoration")
        || name.starts_with("text-emphasis")
        || name.starts_with("scrollbar-color")
        || name.starts_with("fill")
        || name.starts_with("stroke")
        || name.ends_with("-color")
        || name.ends_with("-style")
        || name.ends_with("radius")
        || matches!(
            name,
            "box-shadow"
                | "text-shadow"
                | "color-scheme"
                | "forced-color-adjust"
                | "image-rendering"
                | "accent-color"
                | "caret-color"
                | "flood-color"
                | "flood-opacity"
                | "stop-color"
                | "stop-opacity"
                | "lighting-color"
                | "color-interpolation"
                | "color-interpolation-filters"
                | "mix-blend-mode"
        )
    {
        return if inherited { "Inheritance" } else { "Paint" };
    }
    if inherited {
        return "Inheritance";
    }
    "Layout"
}

fn compile_grammar(
    syntax: &str,
    value_defs: &BTreeMap<String, String>,
    prop_syntaxes: &BTreeMap<String, String>,
) -> CompiledGrammar {
    let trimmed = syntax.trim();
    if trimmed.is_empty() || trimmed == "initial" {
        return CompiledGrammar::CssWideOnly;
    }
    let normalized = trimmed.strip_suffix("| inherit").map_or(trimmed, str::trim);
    match normalized {
        "<color>" => return CompiledGrammar::Color,
        "<length>" => return CompiledGrammar::Length,
        "<length-percentage>" => return CompiledGrammar::LengthPercentage,
        "<number>" => return CompiledGrammar::Number,
        "<number [0,∞]>" | "<number [0,inf]>" => return CompiledGrammar::NonNegativeNumber,
        "<integer>" => return CompiledGrammar::Integer,
        "<angle>" => return CompiledGrammar::Angle,
        "<time>" => return CompiledGrammar::Time,
        _ => {}
    }

    if let Some(inner) = strip_hash(normalized)
        && let Some(kws) = expand_keyword_alternation(inner, value_defs, prop_syntaxes, 0)
    {
        return CompiledGrammar::KeywordList(kws);
    }
    if let Some(kws) = expand_keyword_alternation(normalized, value_defs, prop_syntaxes, 0) {
        return CompiledGrammar::Keywords(kws);
    }
    CompiledGrammar::Structural
}

fn strip_hash(s: &str) -> Option<&str> {
    if let Some(inner) = s.strip_prefix('[').and_then(|rest| rest.strip_suffix("]#")) {
        return Some(inner.trim());
    }
    let inner = s.strip_suffix('#')?.trim();
    if inner.starts_with('<') && inner.ends_with('>') {
        return Some(inner);
    }
    None
}

fn expand_keyword_alternation(
    expr: &str,
    value_defs: &BTreeMap<String, String>,
    prop_syntaxes: &BTreeMap<String, String>,
    depth: usize,
) -> Option<Vec<String>> {
    if depth > 4 {
        return None;
    }
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for raw_part in expr.split('|') {
        let part = raw_part.trim();
        if part.is_empty() {
            return None;
        }
        if let Some(prop_name) = part.strip_prefix("<'").and_then(|s| s.strip_suffix("'>")) {
            let expanded = prop_syntaxes.get(prop_name)?;
            let nested =
                expand_keyword_alternation(expanded, value_defs, prop_syntaxes, depth + 1)?;
            for kw in nested {
                if seen.insert(kw.clone()) {
                    out.push(kw);
                }
            }
        } else if part.starts_with('<') && part.ends_with('>') {
            let expanded = value_defs.get(part)?;
            let nested =
                expand_keyword_alternation(expanded, value_defs, prop_syntaxes, depth + 1)?;
            for kw in nested {
                if seen.insert(kw.clone()) {
                    out.push(kw);
                }
            }
        } else if is_css_keyword(part) {
            let lower = part.to_ascii_lowercase();
            if seen.insert(lower.clone()) {
                out.push(lower);
            }
        } else {
            return None;
        }
    }
    (!out.is_empty()).then_some(out)
}

fn is_css_keyword(token: &str) -> bool {
    !token.is_empty()
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && !token.as_bytes()[0].is_ascii_digit()
}

const REGISTRY_HEADER: &str = concat!(
    "\n/// Dense canonical identifier for one CSS property in [`PROPERTY_SPECS`].\n",
    "#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]\n",
    "pub struct PropertyId(pub u16);\n\n",
    "/// Animation interpolation classification derived from W3C `webref`.\n",
    "#[derive(Debug, Clone, Copy, PartialEq, Eq)]\n",
    "pub enum AnimationKind {\n",
    "    /// Property is not animatable.\n",
    "    NotAnimatable,\n",
    "    /// Property switches discretely at 50% progress.\n",
    "    Discrete,\n",
    "    /// Property interpolates by computed value type.\n",
    "    ByComputedValue,\n",
    "    /// Property has spec-specific interpolation or shorthand expansion.\n",
    "    Custom,\n",
    "}\n\n",
    "/// Coarse invalidation class for style, layout, paint, and compositor updates.\n",
    "#[derive(Debug, Clone, Copy, PartialEq, Eq)]\n",
    "pub enum InvalidationClass {\n",
    "    /// Descriptor-only entry that triggers no element invalidation.\n",
    "    None,\n",
    "    /// Triggers repaint without relayout.\n",
    "    Paint,\n",
    "    /// Triggers layout and repaint.\n",
    "    Layout,\n",
    "    /// Eligible for compositor-only transform/effect updates.\n",
    "    Compositor,\n",
    "    /// Inherited property requiring descendant restyle.\n",
    "    Inheritance,\n",
    "    /// Affects font matching, metrics, or shaping.\n",
    "    Font,\n",
    "}\n\n",
    "/// Simple grammar form compiled directly from `webref` value definitions.\n",
    "#[derive(Debug, Clone, Copy, PartialEq, Eq)]\n",
    "pub enum GeneratedGrammar {\n",
    "    /// Accepts only CSS-wide keywords (and well-formed `var()`).\n",
    "    CssWideOnly,\n",
    "    /// Accepts `<color>`.\n",
    "    Color,\n",
    "    /// Accepts `<length>`.\n",
    "    Length,\n",
    "    /// Accepts `<length-percentage>`.\n",
    "    LengthPercentage,\n",
    "    /// Accepts `<number>`.\n",
    "    Number,\n",
    "    /// Accepts `<number [0,∞]>`.\n",
    "    NonNegativeNumber,\n",
    "    /// Accepts `<integer>`.\n",
    "    Integer,\n",
    "    /// Accepts `<angle>`.\n",
    "    Angle,\n",
    "    /// Accepts `<time>`.\n",
    "    Time,\n",
    "    /// Accepts one keyword from the closed set.\n",
    "    Keywords(&'static [&'static str]),\n",
    "    /// Accepts a comma-separated list of keywords from the closed set.\n",
    "    KeywordList(&'static [&'static str]),\n",
    "    /// Complex grammar requiring a dedicated parser or structural check.\n",
    "    Structural,\n",
    "}\n\n",
    "/// Spec-derived metadata row for one CSS property or descriptor.\n",
    "#[derive(Debug, Clone, Copy, PartialEq, Eq)]\n",
    "#[allow(clippy::struct_excessive_bools)]\n",
    "pub struct PropertySpec {\n",
    "    /// Dense table index.\n",
    "    pub id: PropertyId,\n",
    "    /// Canonical lowercase CSS property name.\n",
    "    pub name: &'static str,\n",
    "    /// CSSOM IDL attribute name (CSSOM §6.6.2).\n",
    "    pub camel_case: &'static str,\n",
    "    /// Spec initial value text.\n",
    "    pub initial: &'static str,\n",
    "    /// Whether the property inherits by default.\n",
    "    pub inherited: bool,\n",
    "    /// Whether the property is a shorthand.\n",
    "    pub is_shorthand: bool,\n",
    "    /// Whether the entry is an at-rule descriptor rather than a style property.\n",
    "    pub is_descriptor: bool,\n",
    "    /// Whether `all` excludes this property (CSS Cascade 5 §3.3).\n",
    "    pub excluded_from_all: bool,\n",
    "    /// Animation interpolation class.\n",
    "    pub animation: AnimationKind,\n",
    "    /// Style/layout/paint/compositor invalidation class.\n",
    "    pub invalidation: InvalidationClass,\n",
    "    /// Canonical `webref` value-definition syntax.\n",
    "    pub syntax: &'static str,\n",
    "    /// Source specification shortname.\n",
    "    pub spec: &'static str,\n",
    "    /// Canonical property name if this entry is a legacy alias.\n",
    "    pub legacy_alias_of: Option<&'static str>,\n",
    "    /// Simple grammar compiled from `syntax`.\n",
    "    pub grammar: GeneratedGrammar,\n",
    "}\n\n",
    "/// Sorted canonical CSS property table generated from W3C `webref/ed/css`.\n",
    "#[rustfmt::skip]\n",
    "#[allow(clippy::too_many_lines)]\n",
    "pub const PROPERTY_SPECS: &[PropertySpec] = &[\n",
);

fn resolve_legacy_aliases(records: &mut BTreeMap<String, PropertyRecord>) {
    let snapshot = records.clone();
    for rec in records.values_mut() {
        if let Some(target_name) = rec.legacy_alias_of.as_deref()
            && let Some(target) = snapshot.get(target_name)
        {
            if rec.syntax.is_empty() {
                rec.syntax.clone_from(&target.syntax);
            }
            if rec.initial.is_empty() {
                rec.initial.clone_from(&target.initial);
                rec.inherited = target.inherited;
                rec.is_shorthand = target.is_shorthand;
            }
            if rec.animation == "NotAnimatable" && target.animation != "NotAnimatable" {
                rec.animation = target.animation;
            }
            if rec.invalidation == "Layout" && target.invalidation != "Layout" {
                rec.invalidation = target.invalidation;
            }
        }
    }
}

fn render_registry_rs(
    spec_citation: &str,
    input_sha256: &str,
    records: &BTreeMap<String, PropertyRecord>,
    value_defs: &BTreeMap<String, String>,
    prop_syntaxes: &BTreeMap<String, String>,
) -> String {
    let mut out = String::with_capacity(128 * 1024);
    let _ = writeln!(out, "// @generated by ae-specgen — DO NOT EDIT.");
    let _ = writeln!(out, "//! Spec: {spec_citation}");
    let _ = writeln!(out, "//! Input SHA-256: {input_sha256}");
    out.push_str(
        "\n/// SHA-256 fingerprint of the sorted W3C `webref/ed/css` snapshot directory.\n",
    );
    let _ = writeln!(
        out,
        "pub const SPEC_INPUT_SHA256: &str =\n    {input_sha256:?};"
    );
    out.push_str(REGISTRY_HEADER);

    for (idx, (name, rec)) in records.iter().enumerate() {
        let excluded = rec.is_shorthand
            || rec.is_descriptor
            || matches!(name.as_str(), "all" | "direction" | "unicode-bidi");
        let grammar = compile_grammar(&rec.syntax, value_defs, prop_syntaxes);
        let grammar_expr = format_grammar(&grammar);
        let alias_expr = match &rec.legacy_alias_of {
            Some(target) => format!("Some({target:?})"),
            None => "None".to_owned(),
        };
        let _ = writeln!(
            out,
            "    PropertySpec {{ id: PropertyId({idx}), name: {name:?}, camel_case: {:?}, initial: {:?}, inherited: {}, is_shorthand: {}, is_descriptor: {}, excluded_from_all: {excluded}, animation: AnimationKind::{}, invalidation: InvalidationClass::{}, syntax: {:?}, spec: {:?}, legacy_alias_of: {alias_expr}, grammar: {grammar_expr} }},",
            rec.camel_case,
            rec.initial,
            rec.inherited,
            rec.is_shorthand,
            rec.is_descriptor,
            rec.animation,
            rec.invalidation,
            rec.syntax,
            rec.spec,
        );
    }

    out.push_str(concat!(
        "];\n\n",
        "/// Binary-searches [`PROPERTY_SPECS`] by canonical lowercase property name.\n",
        "#[must_use]\n",
        "pub fn lookup_property_spec(name: &str) -> Option<&'static PropertySpec> {\n",
        "    PROPERTY_SPECS\n",
        "        .binary_search_by_key(&name, |spec| spec.name)\n",
        "        .ok()\n",
        "        .map(|idx| &PROPERTY_SPECS[idx])\n",
        "}\n\n",
        "/// Looks up a property row in O(1) by its dense [`PropertyId`].\n",
        "#[must_use]\n",
        "pub fn property_spec_by_id(id: PropertyId) -> Option<&'static PropertySpec> {\n",
        "    PROPERTY_SPECS.get(usize::from(id.0))\n",
        "}\n\n",
        "/// Looks up a property row by its CSSOM camelCase attribute name.\n",
        "#[must_use]\n",
        "pub fn lookup_property_by_camel_case(camel: &str) -> Option<&'static PropertySpec> {\n",
        "    PROPERTY_SPECS.iter().find(|spec| spec.camel_case == camel)\n",
        "}\n",
    ));
    out
}

fn format_grammar(grammar: &CompiledGrammar) -> String {
    match grammar {
        CompiledGrammar::CssWideOnly => "GeneratedGrammar::CssWideOnly".to_owned(),
        CompiledGrammar::Color => "GeneratedGrammar::Color".to_owned(),
        CompiledGrammar::Length => "GeneratedGrammar::Length".to_owned(),
        CompiledGrammar::LengthPercentage => "GeneratedGrammar::LengthPercentage".to_owned(),
        CompiledGrammar::Number => "GeneratedGrammar::Number".to_owned(),
        CompiledGrammar::NonNegativeNumber => "GeneratedGrammar::NonNegativeNumber".to_owned(),
        CompiledGrammar::Integer => "GeneratedGrammar::Integer".to_owned(),
        CompiledGrammar::Angle => "GeneratedGrammar::Angle".to_owned(),
        CompiledGrammar::Time => "GeneratedGrammar::Time".to_owned(),
        CompiledGrammar::Keywords(kws) => {
            let items: Vec<String> = kws.iter().map(|k| format!("{k:?}")).collect();
            format!("GeneratedGrammar::Keywords(&[{}])", items.join(", "))
        }
        CompiledGrammar::KeywordList(kws) => {
            let items: Vec<String> = kws.iter().map(|k| format!("{k:?}")).collect();
            format!("GeneratedGrammar::KeywordList(&[{}])", items.join(", "))
        }
        CompiledGrammar::Structural => "GeneratedGrammar::Structural".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_value_refs_and_handles_camel_case() {
        let mut defs = BTreeMap::new();
        defs.insert(
            "<blend-mode>".to_owned(),
            "normal | multiply | screen".to_owned(),
        );
        let mut props = BTreeMap::new();
        props.insert(
            "mix-blend-mode".to_owned(),
            "<blend-mode> | plus-lighter".to_owned(),
        );
        assert_eq!(
            compile_grammar("<blend-mode> | plus-lighter", &defs, &props),
            CompiledGrammar::Keywords(vec![
                "normal".to_owned(),
                "multiply".to_owned(),
                "screen".to_owned(),
                "plus-lighter".to_owned(),
            ])
        );
        assert_eq!(
            compile_grammar("<'mix-blend-mode'>#", &defs, &props),
            CompiledGrammar::KeywordList(vec![
                "normal".to_owned(),
                "multiply".to_owned(),
                "screen".to_owned(),
                "plus-lighter".to_owned(),
            ])
        );
        assert_eq!(
            compile_grammar("[ auto | none ]#", &defs, &props),
            CompiledGrammar::KeywordList(vec!["auto".to_owned(), "none".to_owned()])
        );
        assert_eq!(css_name_to_camel_case("float"), "cssFloat");
        assert_eq!(css_name_to_camel_case("mix-blend-mode"), "mixBlendMode");
        assert_eq!(
            css_name_to_camel_case("-webkit-line-clamp"),
            "webkitLineClamp"
        );
    }
}
