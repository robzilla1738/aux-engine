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
use icu_properties::{CodePointMapData, CodePointSetData, EmojiSetData, PropertyParser};

use crate::emoji_sequences as sequences;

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
    ($name:ident) => {
        CodePointSetData::new::<$name>()
            .iter_ranges()
            .map(|range| (*range.start(), *range.end()))
            .collect()
    };
}

/// Resolves a binary Unicode property name or alias to its code-point ranges.
///
/// The accepted spellings are exactly the “Property name and aliases” column of
/// the ECMA-262 binary-properties table. `Any`, `ASCII`, and `Assigned` have no
/// ICU4X binary property and are derived here: `Assigned` is every code point
/// whose General_Category is not `Unassigned` (`Cn`).
fn binary_property_ranges(name: &str) -> Option<Vec<(u32, u32)>> {
    let ranges = match name {
        "ASCII_Hex_Digit" | "AHex" => binary_property!(AsciiHexDigit),
        "Alphabetic" | "Alpha" => binary_property!(Alphabetic),
        "Any" => vec![(0, 0x10_FFFF)],
        "ASCII" => vec![(0, 0x7F)],
        "Assigned" => assigned_ranges(),
        "Bidi_Control" | "Bidi_C" => binary_property!(BidiControl),
        "Bidi_Mirrored" | "Bidi_M" => binary_property!(BidiMirrored),
        "Case_Ignorable" | "CI" => binary_property!(CaseIgnorable),
        "Cased" => binary_property!(Cased),
        "Changes_When_Casefolded" | "CWCF" => binary_property!(ChangesWhenCasefolded),
        "Changes_When_Casemapped" | "CWCM" => binary_property!(ChangesWhenCasemapped),
        "Changes_When_Lowercased" | "CWL" => binary_property!(ChangesWhenLowercased),
        "Changes_When_NFKC_Casefolded" | "CWKCF" => binary_property!(ChangesWhenNfkcCasefolded),
        "Changes_When_Titlecased" | "CWT" => binary_property!(ChangesWhenTitlecased),
        "Changes_When_Uppercased" | "CWU" => binary_property!(ChangesWhenUppercased),
        "Dash" => binary_property!(Dash),
        "Default_Ignorable_Code_Point" | "DI" => binary_property!(DefaultIgnorableCodePoint),
        "Deprecated" | "Dep" => binary_property!(Deprecated),
        "Diacritic" | "Dia" => binary_property!(Diacritic),
        "Emoji" => binary_property!(Emoji),
        "Emoji_Component" | "EComp" => binary_property!(EmojiComponent),
        "Emoji_Modifier" | "EMod" => binary_property!(EmojiModifier),
        "Emoji_Modifier_Base" | "EBase" => binary_property!(EmojiModifierBase),
        "Emoji_Presentation" | "EPres" => binary_property!(EmojiPresentation),
        "Extended_Pictographic" | "ExtPict" => binary_property!(ExtendedPictographic),
        "Extender" | "Ext" => binary_property!(Extender),
        "Grapheme_Base" | "Gr_Base" => binary_property!(GraphemeBase),
        "Grapheme_Extend" | "Gr_Ext" => binary_property!(GraphemeExtend),
        "Hex_Digit" | "Hex" => binary_property!(HexDigit),
        "ID_Continue" | "IDC" => binary_property!(IdContinue),
        "ID_Start" | "IDS" => binary_property!(IdStart),
        "Ideographic" | "Ideo" => binary_property!(Ideographic),
        "IDS_Binary_Operator" | "IDSB" => binary_property!(IdsBinaryOperator),
        "IDS_Trinary_Operator" | "IDST" => binary_property!(IdsTrinaryOperator),
        "Join_Control" | "Join_C" => binary_property!(JoinControl),
        "Logical_Order_Exception" | "LOE" => binary_property!(LogicalOrderException),
        "Lowercase" | "Lower" => binary_property!(Lowercase),
        "Math" => binary_property!(Math),
        "Noncharacter_Code_Point" | "NChar" => binary_property!(NoncharacterCodePoint),
        "Pattern_Syntax" | "Pat_Syn" => binary_property!(PatternSyntax),
        "Pattern_White_Space" | "Pat_WS" => binary_property!(PatternWhiteSpace),
        "Quotation_Mark" | "QMark" => binary_property!(QuotationMark),
        "Radical" => binary_property!(Radical),
        "Regional_Indicator" | "RI" => binary_property!(RegionalIndicator),
        "Sentence_Terminal" | "STerm" => binary_property!(SentenceTerminal),
        "Soft_Dotted" | "SD" => binary_property!(SoftDotted),
        "Terminal_Punctuation" | "Term" => binary_property!(TerminalPunctuation),
        "Unified_Ideograph" | "UIdeo" => binary_property!(UnifiedIdeograph),
        "Uppercase" | "Upper" => binary_property!(Uppercase),
        "Variation_Selector" | "VS" => binary_property!(VariationSelector),
        "White_Space" | "space" => binary_property!(WhiteSpace),
        "XID_Continue" | "XIDC" => binary_property!(XidContinue),
        "XID_Start" | "XIDS" => binary_property!(XidStart),
        _ => return None,
    };
    Some(ranges)
}

/// `Assigned` — all code points whose General_Category is not `Unassigned`.
///
/// Spec: Unicode UAX #44 — `Assigned` is exactly the complement of `gc=Cn`;
/// private-use code points (`gc=Co`) are assigned. ICU4X reports `Unassigned`
/// for code points without another category.
fn assigned_ranges() -> Vec<(u32, u32)> {
    let unassigned = inversion_list_ranges(
        &CodePointMapData::<GeneralCategory>::new()
            .get_set_for_value(GeneralCategory::Unassigned)
            .to_code_point_inversion_list(),
    );
    crate::classset::complement_ranges(&unassigned)
}

/// Resolves a General_Category value or value alias, including the grouping
/// values (`L`, `LC`, `M`, `N`, `P`, `S`, `Z`, `C` and their long forms) that
/// ECMA-262 admits through PropertyValueAliases.txt.
///
/// ICU4X parses the individual categories into the single-bit masks of
/// [`GeneralCategoryGroup`], so one strict lookup covers both.
fn general_category_ranges(value: &str) -> Option<Vec<(u32, u32)>> {
    let group = PropertyParser::<GeneralCategoryGroup>::new().get_strict(value)?;
    let set = CodePointMapData::<GeneralCategory>::new().get_set_for_value_group(group);
    Some(inversion_list_ranges(&set.to_code_point_inversion_list()))
}

/// Resolves a `Script` or `Script_Extensions` value or value alias.
fn script_ranges(value: &str, extensions: bool) -> Option<Vec<(u32, u32)>> {
    let script = PropertyParser::<Script>::new().get_strict(value)?;
    if extensions {
        let list = ScriptWithExtensions::new().get_script_extensions_set(script);
        Some(inversion_list_ranges(&list))
    } else {
        let set = CodePointMapData::<Script>::new().get_set_for_value(script);
        Some(inversion_list_ranges(&set.to_code_point_inversion_list()))
    }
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
            let ranges = inversion_list_ranges(list.code_points());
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
