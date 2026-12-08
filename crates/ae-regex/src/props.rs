//! Unicode property lookup for `\p{...}` / `\P{...}` property escapes.
//!
//! Spec: ECMA-262 §22.2.1 (`UnicodePropertyValueExpression`, `UnicodeMatchProperty`,
//! `UnicodeMatchPropertyValue`) and the tables of binary Unicode properties,
//! binary Unicode properties of strings, and enumerated property names. Property
//! and value spellings are matched exactly as written in PropertyAliases.txt and
//! PropertyValueAliases.txt — loose matching is not permitted, so the ICU4X
//! strict parsers are used throughout.
//!
//! Binary properties of strings are only valid with the `v` flag
//! (`UnicodeSetsMode`). `RGI_Emoji` is the union of the other six properties of
//! strings (Unicode UTS #51 ED-27); `Basic_Emoji` comes from ICU4X compiled data
//! and the remaining five sequence properties are tabulated in
//! [`crate::emoji_sequences`].
//!
//! Property data follows Unicode 17.0.0, the version the conformance corpus is
//! generated from. ICU4X 2.4 shipped older tables, so every resolved set is
//! corrected with the generated deltas in [`crate::unicode17`].

use icu_collections::codepointinvlist::CodePointInversionList;
use icu_properties::props::{
    Alphabetic, AsciiHexDigit, BasicEmoji, BidiControl, BidiMirrored, CaseIgnorable, Cased,
    ChangesWhenCasefolded, ChangesWhenCasemapped, ChangesWhenLowercased, ChangesWhenNfkcCasefolded,
    ChangesWhenTitlecased, ChangesWhenUppercased, Dash, DefaultIgnorableCodePoint, Deprecated,
    Diacritic, Emoji, EmojiComponent, EmojiModifier, EmojiModifierBase, EmojiPresentation,
    ExtendedPictographic, Extender, GeneralCategory, GeneralCategoryGroup, GraphemeBase,
    GraphemeExtend, HexDigit, IdContinue, IdStart, Ideographic, IdsBinaryOperator,
    IdsTrinaryOperator, JoinControl, LogicalOrderException, Lowercase, Math, NoncharacterCodePoint,
    PatternSyntax, PatternWhiteSpace, QuotationMark, Radical, RegionalIndicator, Script,
    SentenceTerminal, SoftDotted, TerminalPunctuation, UnifiedIdeograph, Uppercase,
    VariationSelector, WhiteSpace, XidContinue, XidStart,
};
use icu_properties::script::ScriptWithExtensions;
use icu_properties::{
    CodePointMapData, CodePointSetData, EmojiSetData, PropertyNamesShort, PropertyParser,
};

use crate::emoji_sequences as sequences;
use crate::unicode17;

/// One resolved Unicode property value: the characters and strings whose
/// character database definition includes the property.
///
/// Spec: ECMA-262 §22.2.2 (`CharSet`). Characters are normalized inclusive
/// code-point ranges. Strings hold the sequences of two or more code points of
/// the binary properties of strings; no property contains the empty string or
/// contributes one-code-point entries to `strings` (those are characters and
/// live in `ranges`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PropertySet {
    /// Sorted, disjoint, merged inclusive code-point ranges.
    pub(crate) ranges: Vec<(u32, u32)>,
    /// Sequences of two or more code points, lexicographically sorted.
    pub(crate) strings: Vec<Vec<u32>>,
    /// True when the source text is one of the seven binary properties of
    /// strings. This is the syntactic test used by `MayContainStrings`
    /// (ECMA-262 §22.2.1.1), which is a property of the parse node rather
    /// than of the resulting set.
    pub(crate) is_string_property: bool,
}

fn inversion_list_ranges(list: &CodePointInversionList<'_>) -> Vec<(u32, u32)> {
    list.iter_ranges()
        .map(|range| (*range.start(), *range.end()))
        .collect()
}

macro_rules! binary_property {
    ($name:ident, $canonical:literal) => {
        (
            $canonical,
            CodePointSetData::new::<$name>()
                .iter_ranges()
                .map(|range| (*range.start(), *range.end()))
                .collect::<Vec<(u32, u32)>>(),
        )
    };
}

/// Resolves a binary Unicode property name or alias to its code-point ranges.
///
/// The accepted spellings are exactly the “Property name and aliases” column of
/// the ECMA-262 binary-properties table. `Any`, `ASCII`, and `Assigned` have no
/// ICU4X binary property and are derived here: `Assigned` is every code point
/// whose General_Category is not `Unassigned` (`Cn`).
///
/// ICU4X 2.4 data predates Unicode 17.0.0; each arm names its property so the
/// [`crate::unicode17`] delta for that property can be applied afterwards.
fn binary_property_ranges(name: &str) -> Option<Vec<(u32, u32)>> {
    let (canonical, mut ranges) = match name {
        "ASCII_Hex_Digit" | "AHex" => binary_property!(AsciiHexDigit, "ASCII_Hex_Digit"),
        "Alphabetic" | "Alpha" => binary_property!(Alphabetic, "Alphabetic"),
        "Any" => ("Any", vec![(0, 0x10_FFFF)]),
        "ASCII" => ("ASCII", vec![(0, 0x7F)]),
        "Assigned" => ("Assigned", assigned_ranges()),
        "Bidi_Control" | "Bidi_C" => binary_property!(BidiControl, "Bidi_Control"),
        "Bidi_Mirrored" | "Bidi_M" => binary_property!(BidiMirrored, "Bidi_Mirrored"),
        "Case_Ignorable" | "CI" => binary_property!(CaseIgnorable, "Case_Ignorable"),
        "Cased" => binary_property!(Cased, "Cased"),
        "Changes_When_Casefolded" | "CWCF" => {
            binary_property!(ChangesWhenCasefolded, "Changes_When_Casefolded")
        }
        "Changes_When_Casemapped" | "CWCM" => {
            binary_property!(ChangesWhenCasemapped, "Changes_When_Casemapped")
        }
        "Changes_When_Lowercased" | "CWL" => {
            binary_property!(ChangesWhenLowercased, "Changes_When_Lowercased")
        }
        "Changes_When_NFKC_Casefolded" | "CWKCF" => {
            binary_property!(ChangesWhenNfkcCasefolded, "Changes_When_NFKC_Casefolded")
        }
        "Changes_When_Titlecased" | "CWT" => {
            binary_property!(ChangesWhenTitlecased, "Changes_When_Titlecased")
        }
        "Changes_When_Uppercased" | "CWU" => {
            binary_property!(ChangesWhenUppercased, "Changes_When_Uppercased")
        }
        "Dash" => binary_property!(Dash, "Dash"),
        "Default_Ignorable_Code_Point" | "DI" => {
            binary_property!(DefaultIgnorableCodePoint, "Default_Ignorable_Code_Point")
        }
        "Deprecated" | "Dep" => binary_property!(Deprecated, "Deprecated"),
        "Diacritic" | "Dia" => binary_property!(Diacritic, "Diacritic"),
        "Emoji" => binary_property!(Emoji, "Emoji"),
        "Emoji_Component" | "EComp" => binary_property!(EmojiComponent, "Emoji_Component"),
        "Emoji_Modifier" | "EMod" => binary_property!(EmojiModifier, "Emoji_Modifier"),
        "Emoji_Modifier_Base" | "EBase" => {
            binary_property!(EmojiModifierBase, "Emoji_Modifier_Base")
        }
        "Emoji_Presentation" | "EPres" => {
            binary_property!(EmojiPresentation, "Emoji_Presentation")
        }
        "Extended_Pictographic" | "ExtPict" => {
            binary_property!(ExtendedPictographic, "Extended_Pictographic")
        }
        "Extender" | "Ext" => binary_property!(Extender, "Extender"),
        "Grapheme_Base" | "Gr_Base" => binary_property!(GraphemeBase, "Grapheme_Base"),
        "Grapheme_Extend" | "Gr_Ext" => binary_property!(GraphemeExtend, "Grapheme_Extend"),
        "Hex_Digit" | "Hex" => binary_property!(HexDigit, "Hex_Digit"),
        "ID_Continue" | "IDC" => binary_property!(IdContinue, "ID_Continue"),
        "ID_Start" | "IDS" => binary_property!(IdStart, "ID_Start"),
        "Ideographic" | "Ideo" => binary_property!(Ideographic, "Ideographic"),
        "IDS_Binary_Operator" | "IDSB" => {
            binary_property!(IdsBinaryOperator, "IDS_Binary_Operator")
        }
        "IDS_Trinary_Operator" | "IDST" => {
            binary_property!(IdsTrinaryOperator, "IDS_Trinary_Operator")
        }
        "Join_Control" | "Join_C" => binary_property!(JoinControl, "Join_Control"),
        "Logical_Order_Exception" | "LOE" => {
            binary_property!(LogicalOrderException, "Logical_Order_Exception")
        }
        "Lowercase" | "Lower" => binary_property!(Lowercase, "Lowercase"),
        "Math" => binary_property!(Math, "Math"),
        "Noncharacter_Code_Point" | "NChar" => {
            binary_property!(NoncharacterCodePoint, "Noncharacter_Code_Point")
        }
        "Pattern_Syntax" | "Pat_Syn" => binary_property!(PatternSyntax, "Pattern_Syntax"),
        "Pattern_White_Space" | "Pat_WS" => {
            binary_property!(PatternWhiteSpace, "Pattern_White_Space")
        }
        "Quotation_Mark" | "QMark" => binary_property!(QuotationMark, "Quotation_Mark"),
        "Radical" => binary_property!(Radical, "Radical"),
        "Regional_Indicator" | "RI" => binary_property!(RegionalIndicator, "Regional_Indicator"),
        "Sentence_Terminal" | "STerm" => binary_property!(SentenceTerminal, "Sentence_Terminal"),
        "Soft_Dotted" | "SD" => binary_property!(SoftDotted, "Soft_Dotted"),
        "Terminal_Punctuation" | "Term" => {
            binary_property!(TerminalPunctuation, "Terminal_Punctuation")
        }
        "Unified_Ideograph" | "UIdeo" => binary_property!(UnifiedIdeograph, "Unified_Ideograph"),
        "Uppercase" | "Upper" => binary_property!(Uppercase, "Uppercase"),
        "Variation_Selector" | "VS" => binary_property!(VariationSelector, "Variation_Selector"),
        "White_Space" | "space" => binary_property!(WhiteSpace, "White_Space"),
        "XID_Continue" | "XIDC" => binary_property!(XidContinue, "XID_Continue"),
        "XID_Start" | "XIDS" => binary_property!(XidStart, "XID_Start"),
        _ => return None,
    };
    if let Some(delta) = unicode17::binary_delta(canonical) {
        unicode17::apply(&mut ranges, delta);
    }
    Some(ranges)
}

/// `Assigned` — all code points whose General_Category is not `Unassigned`.
///
/// Spec: Unicode UAX #44 — `Assigned` is exactly the complement of `gc=Cn`;
/// private-use code points (`gc=Co`) are assigned.
fn assigned_ranges() -> Vec<(u32, u32)> {
    crate::classset::complement_ranges(&general_category_set(GeneralCategoryGroup::Unassigned))
}

/// Resolves a General_Category value or value alias, including the grouping
/// values (`L`, `LC`, `M`, `N`, `P`, `S`, `Z`, `C` and their long forms) that
/// ECMA-262 admits through PropertyValueAliases.txt.
///
/// ICU4X parses the individual categories into the single-bit masks of
/// [`GeneralCategoryGroup`], so one strict lookup covers both.
fn general_category_ranges(value: &str) -> Option<Vec<(u32, u32)>> {
    let group = PropertyParser::<GeneralCategoryGroup>::new().get_strict(value)?;
    Some(general_category_set(group))
}

/// The code-point set of a [`GeneralCategoryGroup`] under Unicode 17.0.0.
///
/// ICU4X 2.4 assigns a number of code points that Unicode 17.0.0 leaves
/// unassigned; [`unicode17::UNASSIGNED`] moves them into `Cn` (and, because the
/// group is a set of categories, every other group loses them).
fn general_category_set(group: GeneralCategoryGroup) -> Vec<(u32, u32)> {
    let set = CodePointMapData::<GeneralCategory>::new().get_set_for_value_group(group);
    let mut ranges = inversion_list_ranges(&set.to_code_point_inversion_list());
    if group.contains(GeneralCategory::Unassigned) {
        crate::classset::union_ranges(&mut ranges, unicode17::UNASSIGNED);
    } else {
        ranges = crate::classset::subtract_ranges(&ranges, unicode17::UNASSIGNED);
    }
    ranges
}

/// Resolves a `Script` or `Script_Extensions` value or value alias.
fn script_ranges(value: &str, extensions: bool) -> Option<Vec<(u32, u32)>> {
    let script = PropertyParser::<Script>::new().get_strict(value)?;
    let mut ranges = if extensions {
        let list = ScriptWithExtensions::new().get_script_extensions_set(script);
        inversion_list_ranges(&list)
    } else {
        let set = CodePointMapData::<Script>::new().get_set_for_value(script);
        inversion_list_ranges(&set.to_code_point_inversion_list())
    };
    // ICU4X 2.4 script data disagrees with Unicode 17.0.0 for a few code
    // points; the tables are keyed by ISO 15924 code, which is how ICU4X
    // spells script values.
    if let Some(code) = PropertyNamesShort::<Script>::new().get(script) {
        let delta = if extensions {
            unicode17::script_extensions_delta(code)
        } else {
            unicode17::script_delta(code)
        };
        if let Some(delta) = delta {
            unicode17::apply(&mut ranges, delta);
        }
    }
    Some(ranges)
}

fn strings_of(source: &[&str]) -> Vec<Vec<u32>> {
    source
        .iter()
        .map(|text| text.chars().map(u32::from).collect())
        .collect()
}

/// Resolves one of the seven binary properties of strings (ECMA-262 §22.2.1,
/// only valid with `UnicodeSetsMode`). `Basic_Emoji` includes code points and
/// strings from ICU4X; `RGI_Emoji` is the union of the other six properties.
fn string_property(name: &str) -> Option<PropertySet> {
    match name {
        "Basic_Emoji" => {
            let owned = EmojiSetData::new::<BasicEmoji>().static_to_owned();
            let list = owned.to_code_point_inversion_list_string_list();
            // The code-point component of `Basic_Emoji` is a subset of
            // `Emoji_Presentation`; ICU4X data keeps code points that Unicode
            // 17.0.0 dropped from that property.
            let ranges = crate::classset::subtract_ranges(
                &inversion_list_ranges(list.code_points()),
                unicode17::BASIC_EMOJI_REMOVED,
            );
            let mut strings: Vec<Vec<u32>> = list
                .strings()
                .iter()
                .map(|text| text.chars().map(u32::from).collect())
                .collect();
            strings.sort();
            strings.dedup();
            Some(PropertySet {
                ranges,
                strings,
                is_string_property: true,
            })
        }
        "Emoji_Keycap_Sequence" => Some(PropertySet {
            ranges: Vec::new(),
            strings: strings_of(sequences::EMOJI_KEYCAP_SEQUENCE),
            is_string_property: true,
        }),
        "RGI_Emoji_Modifier_Sequence" => Some(PropertySet {
            ranges: Vec::new(),
            strings: strings_of(sequences::RGI_EMOJI_MODIFIER_SEQUENCE),
            is_string_property: true,
        }),
        "RGI_Emoji_Flag_Sequence" => Some(PropertySet {
            ranges: Vec::new(),
            strings: strings_of(sequences::RGI_EMOJI_FLAG_SEQUENCE),
            is_string_property: true,
        }),
        "RGI_Emoji_Tag_Sequence" => Some(PropertySet {
            ranges: Vec::new(),
            strings: strings_of(sequences::RGI_EMOJI_TAG_SEQUENCE),
            is_string_property: true,
        }),
        "RGI_Emoji_ZWJ_Sequence" => Some(PropertySet {
            ranges: Vec::new(),
            strings: strings_of(sequences::RGI_EMOJI_ZWJ_SEQUENCE),
            is_string_property: true,
        }),
        "RGI_Emoji" => {
            let mut set = string_property("Basic_Emoji")?;
            for other in [
                "Emoji_Keycap_Sequence",
                "RGI_Emoji_Modifier_Sequence",
                "RGI_Emoji_Flag_Sequence",
                "RGI_Emoji_Tag_Sequence",
                "RGI_Emoji_ZWJ_Sequence",
            ] {
                let extra = string_property(other)?;
                crate::classset::union_ranges(&mut set.ranges, &extra.ranges);
                set.strings.extend(extra.strings);
            }
            set.strings.sort();
            set.strings.dedup();
            Some(set)
        }
        _ => None,
    }
}

/// Implements `LoneUnicodePropertyNameOrValue` resolution order.
///
/// Spec: ECMA-262 §22.2.2 (`CompileToCharSet` for
/// `UnicodePropertyValueExpression :: LoneUnicodePropertyNameOrValue`) — a lone
/// name is first a General_Category value, then a binary property, then (with
/// `UnicodeSetsMode`) a binary property of strings. The early error in
/// §22.2.1.1 rejects everything else, and rejects properties of strings when
/// the `v` flag is absent.
pub(crate) fn lone_property(name: &str, unicode_sets: bool) -> Result<PropertySet, String> {
    if let Some(ranges) = general_category_ranges(name) {
        return Ok(PropertySet {
            ranges,
            strings: Vec::new(),
            is_string_property: false,
        });
    }
    if unicode_sets && let Some(set) = string_property(name) {
        return Ok(set);
    }
    if !unicode_sets && string_property(name).is_some() {
        return Err(format!(
            "property of strings '{name}' requires the unicodeSets (v) flag"
        ));
    }
    if let Some(ranges) = binary_property_ranges(name) {
        return Ok(PropertySet {
            ranges,
            strings: Vec::new(),
            is_string_property: false,
        });
    }
    Err(format!("invalid property name '{name}'"))
}

/// Implements `UnicodePropertyName = UnicodePropertyValue` resolution.
///
/// Spec: ECMA-262 §22.2.1 — the only enumerated properties are
/// `General_Category`/`gc`, `Script`/`sc`, and `Script_Extensions`/`scx`.
/// Everything else, including binary properties used with `=`, is a syntax
/// error.
pub(crate) fn name_value_property(name: &str, value: &str) -> Result<PropertySet, String> {
    let ranges = match name {
        "General_Category" | "gc" => general_category_ranges(value),
        "Script" | "sc" => script_ranges(value, false),
        "Script_Extensions" | "scx" => script_ranges(value, true),
        _ => None,
    };
    match ranges {
        Some(ranges) => Ok(PropertySet {
            ranges,
            strings: Vec::new(),
            is_string_property: false,
        }),
        None => Err(format!("invalid property assignment '{name}={value}'")),
    }
}
