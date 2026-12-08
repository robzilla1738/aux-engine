//! Unicode 17.0.0 property data overrides for `\p{...}` / `\P{...}`.
//!
//! The `icu_properties` crate (2.4, the latest on crates.io) ships compiled
//! property data that differs from the Unicode 17.0.0 character database the
//! ECMAScript conformance corpus is generated from. Its assignment data covers
//! 13,007 code points that Unicode 17.0.0 leaves unassigned, and a
//! handful of property values changed definition outright. [`UNASSIGNED`] and
//! the [`RangeDelta`] tables below carry exactly those differences, so property
//! escapes follow Unicode 17.0.0 without a newer ICU4X release.
//!
//! Generated data, do not edit by hand. Derived from the Unicode 17.0.0
//! character database (<https://www.unicode.org/Public/17.0.0/ucd/>):
//!
//! * `ucd/UnicodeData.txt` — sha256 `2e1efc1dcb59c575eedf5ccae60f95229f706ee6d031835247d843c11d96470c`
//! * `ucd/PropList.txt` — sha256 `130dcddcaadaf071008bdfce1e7743e04fdfbc910886f017d9f9ac931d8c64dd`
//! * `ucd/DerivedCoreProperties.txt` — sha256 `24c7fed1195c482faaefd5c1e7eb821c5ee1fb6de07ecdbaa64b56a99da22c08`
//! * `ucd/DerivedNormalizationProps.txt` — sha256 `71fd6a206a2c0cdd41feb6b7f656aa31091db45e9cedc926985d718397f9e488`
//! * `ucd/Scripts.txt` — sha256 `9f5e50d3abaee7d6ce09480f325c706f485ae3240912527e651954d2d6b035bf`
//! * `ucd/ScriptExtensions.txt` — sha256 `ec2107e58825a1586acee8e0911ce18260394ac8b87e535ca325f1ccbeb06bc6`
//! * `ucd/PropertyValueAliases.txt` — sha256 `64e9a5f76f7a1e8b5a47d6a1f9a26522a251208f5276bdfa1559dac7cf2e827a`
//! * `ucd/emoji/emoji-data.txt` — sha256 `2cb2bb9455cda83e8481541ecf5b6dfda66a3bb89efa3fa7c5297eccf607b72b`
//!
//! Each table is the difference between the set computed from the files above
//! and the set ICU4X 2.4 returns for the same property value; the generator
//! verifies that every general category, binary property, script, and script
//! extension set reconstructs exactly from the ICU4X data plus its delta.
//!
//! `Bidi_Mirrored` comes from the corresponding field of `UnicodeData.txt`
//! (Unicode 17.0.0 moved the property value out of `PropList.txt`); the
//! `Changes_When_NFKC_Casefolded` value comes from
//! `DerivedNormalizationProps.txt`. Binary properties not listed in
//! `BINARY_DELTAS` and scripts not listed in `SCRIPT_DELTAS` /
//! `SCRIPT_EXTENSIONS_DELTAS` agree with Unicode 17.0.0 as shipped by ICU4X.

/// Code points that ICU4X 2.4 data assigns but Unicode 17.0.0 leaves
/// unassigned (`General_Category=Cn`, `Script=Zzzz`).
pub(crate) static UNASSIGNED: &[(u32, u32)] = &[
    (0x558, 0x558),
    (0x58B, 0x58C),
    (0x5C8, 0x5C9),
    (0xB53, 0xB54),
    (0x1ADE, 0x1ADF),
    (0x1AEC, 0x1AF0),
    (0x208F, 0x208F),
    (0x209D, 0x209F),
    (0x20C2, 0x20C4),
    (0x2E60, 0x2E63),
    (0xA7DD, 0xA7DD),
    (0xA7E2, 0xA7E2),
    (0xAB6C, 0xAB6D),
    (0x107BB, 0x107BF),
    (0x10EC9, 0x10ECF),
    (0x10ED9, 0x10EEE),
    (0x10EF0, 0x10EF9),
    (0x11B0A, 0x11B0A),
    (0x11DF0, 0x11DF1),
    (0x1246F, 0x1246F),
    (0x12475, 0x1247F),
    (0x12550, 0x12686),
    (0x18CD6, 0x18CDA),
    (0x18D1F, 0x18D20),
    (0x18E00, 0x19191),
    (0x191A0, 0x191D2),
    (0x1B123, 0x1B128),
    (0x1B168, 0x1B168),
    (0x1CED2, 0x1CED4),
    (0x1CEDD, 0x1CEDF),
    (0x1CEF1, 0x1CEFD),
    (0x1D127, 0x1D128),
    (0x1D1EB, 0x1D1FF),
    (0x1D250, 0x1D281),
    (0x1D6A6, 0x1D6A6),
    (0x1DB00, 0x1DB1C),
    (0x1DF1F, 0x1DF24),
    (0x1DF2B, 0x1DF81),
    (0x1DF90, 0x1DF96),
    (0x1DFCD, 0x1DFFF),
    (0x1F1AE, 0x1F1AE),
    (0x1F6D9, 0x1F6D9),
    (0x1F7DA, 0x1F7DB),
    (0x1F7F1, 0x1F7FF),
    (0x1FA8B, 0x1FA8D),
    (0x1FACC, 0x1FACC),
    (0x1FADD, 0x1FADD),
    (0x1FAEB, 0x1FAEB),
    (0x1FAF9, 0x1FAFA),
    (0x2B81E, 0x2B81E),
    (0x3D000, 0x3FC3F),
];

/// Membership difference between ICU4X 2.4 data and Unicode 17.0.0 for one
/// property value: `add` is in Unicode 17.0.0 only, `remove` is in ICU4X
/// data only.
pub(crate) struct RangeDelta {
    /// Sorted, disjoint inclusive ranges to add.
    pub(crate) add: &'static [(u32, u32)],
    /// Sorted, disjoint inclusive ranges to remove.
    pub(crate) remove: &'static [(u32, u32)],
}

/// Binary properties whose membership differs (Unicode 17.0.0 long names).
pub(crate) static BINARY_DELTAS: &[(&str, RangeDelta)] = &[
    (
        "Alphabetic",
        RangeDelta {
            add: &[],
            remove: &[
                (0x558, 0x558),
                (0x58B, 0x58C),
                (0x5C8, 0x5C9),
                (0x208F, 0x208F),
                (0x209D, 0x209F),
                (0xA7DD, 0xA7DD),
                (0xA7E2, 0xA7E2),
                (0xAB6C, 0xAB6D),
                (0x107BB, 0x107BF),
                (0x10ECB, 0x10ECD),
                (0x10ED9, 0x10EEE),
                (0x10EF3, 0x10EF3),
                (0x10EF5, 0x10EF5),
                (0x10EF7, 0x10EF8),
                (0x11B0A, 0x11B0A),
                (0x11DF0, 0x11DF1),
                (0x1246F, 0x1246F),
                (0x12475, 0x1247F),
                (0x12550, 0x12686),
                (0x18CD6, 0x18CDA),
                (0x18D1F, 0x18D20),
                (0x18E00, 0x19191),
                (0x191A0, 0x191D2),
                (0x1B123, 0x1B128),
                (0x1B168, 0x1B168),
                (0x1D6A6, 0x1D6A6),
                (0x1DF1F, 0x1DF24),
                (0x1DF2B, 0x1DF81),
                (0x1DF90, 0x1DF96),
                (0x1DFCD, 0x1DFFF),
                (0x2B81E, 0x2B81E),
                (0x3D000, 0x3FC3F),
            ],
        },
    ),
    (
        "Bidi_Mirrored",
        RangeDelta {
            add: &[],
            remove: &[
                (0x2E62, 0x2E63),
                (0x1CEDD, 0x1CEDF),
                (0x1DB03, 0x1DB09),
                (0x1DB10, 0x1DB10),
                (0x1DB17, 0x1DB18),
                (0x1DB1B, 0x1DB1B),
            ],
        },
    ),
    (
        "Case_Ignorable",
        RangeDelta {
            add: &[],
            remove: &[
                (0x558, 0x558),
                (0x58B, 0x58C),
                (0x5C8, 0x5C9),
                (0xB53, 0xB54),
                (0x1ADE, 0x1ADF),
                (0x1AEC, 0x1AF0),
                (0x208F, 0x208F),
                (0x209D, 0x209F),
                (0x107BB, 0x107BF),
                (0x10EC9, 0x10ECF),
                (0x10EF0, 0x10EF9),
                (0x11DF0, 0x11DF0),
                (0x1D127, 0x1D128),
                (0x1D25B, 0x1D25C),
                (0x1DFCD, 0x1DFFF),
            ],
        },
    ),
    (
        "Cased",
        RangeDelta {
            add: &[],
            remove: &[
                (0x558, 0x558),
                (0x58B, 0x58C),
                (0x209D, 0x209F),
                (0xA7DD, 0xA7DD),
                (0xA7E2, 0xA7E2),
                (0xAB6C, 0xAB6D),
                (0x107BB, 0x107BF),
                (0x1D6A6, 0x1D6A6),
                (0x1DF1F, 0x1DF24),
                (0x1DF2B, 0x1DF7F),
                (0x1DF90, 0x1DF96),
                (0x1DFCD, 0x1DFFF),
            ],
        },
    ),
    (
        "Changes_When_Casefolded",
        RangeDelta {
            add: &[],
            remove: &[
                (0xA7DD, 0xA7DD),
                (0xA7E2, 0xA7E2),
                (0xAB6C, 0xAB6D),
                (0x1DF40, 0x1DF40),
                (0x1DF48, 0x1DF48),
                (0x1DF4A, 0x1DF4A),
                (0x1DF4D, 0x1DF4D),
                (0x1DF51, 0x1DF51),
                (0x1DF68, 0x1DF68),
                (0x1DF6A, 0x1DF6A),
                (0x1DF6C, 0x1DF6C),
                (0x1DF6E, 0x1DF6E),
                (0x1DF72, 0x1DF72),
                (0x1DF74, 0x1DF74),
                (0x1DF76, 0x1DF76),
                (0x1DF78, 0x1DF78),
                (0x1DF7A, 0x1DF7A),
                (0x1DF7C, 0x1DF7C),
                (0x1DF7E, 0x1DF7E),
                (0x1DF95, 0x1DF95),
            ],
        },
    ),
    (
        "Changes_When_Casemapped",
        RangeDelta {
            add: &[],
            remove: &[
                (0x277, 0x277),
                (0x27C, 0x27C),
                (0xA7DD, 0xA7DD),
                (0xA7E2, 0xA7E2),
                (0xAB4B, 0xAB4C),
                (0xAB6C, 0xAB6D),
                (0x1DF40, 0x1DF41),
                (0x1DF48, 0x1DF4B),
                (0x1DF4D, 0x1DF4E),
                (0x1DF51, 0x1DF52),
                (0x1DF68, 0x1DF6F),
                (0x1DF72, 0x1DF7F),
                (0x1DF95, 0x1DF95),
            ],
        },
    ),
    (
        "Changes_When_Lowercased",
        RangeDelta {
            add: &[],
            remove: &[
                (0xA7DD, 0xA7DD),
                (0xA7E2, 0xA7E2),
                (0xAB6C, 0xAB6D),
                (0x1DF40, 0x1DF40),
                (0x1DF48, 0x1DF48),
                (0x1DF4A, 0x1DF4A),
                (0x1DF4D, 0x1DF4D),
                (0x1DF51, 0x1DF51),
                (0x1DF68, 0x1DF68),
                (0x1DF6A, 0x1DF6A),
                (0x1DF6C, 0x1DF6C),
                (0x1DF6E, 0x1DF6E),
                (0x1DF72, 0x1DF72),
                (0x1DF74, 0x1DF74),
                (0x1DF76, 0x1DF76),
                (0x1DF78, 0x1DF78),
                (0x1DF7A, 0x1DF7A),
                (0x1DF7C, 0x1DF7C),
                (0x1DF7E, 0x1DF7E),
            ],
        },
    ),
    (
        "Changes_When_NFKC_Casefolded",
        RangeDelta {
            add: &[],
            remove: &[
                (0x558, 0x558),
                (0x58B, 0x58C),
                (0x209D, 0x209F),
                (0xA7DD, 0xA7DD),
                (0xA7E2, 0xA7E2),
                (0xAB6C, 0xAB6D),
                (0x107BB, 0x107BF),
                (0x1B123, 0x1B126),
                (0x1D6A6, 0x1D6A6),
                (0x1DF40, 0x1DF40),
                (0x1DF48, 0x1DF48),
                (0x1DF4A, 0x1DF4A),
                (0x1DF4D, 0x1DF4D),
                (0x1DF51, 0x1DF51),
                (0x1DF68, 0x1DF68),
                (0x1DF6A, 0x1DF6A),
                (0x1DF6C, 0x1DF6C),
                (0x1DF6E, 0x1DF6E),
                (0x1DF72, 0x1DF72),
                (0x1DF74, 0x1DF74),
                (0x1DF76, 0x1DF76),
                (0x1DF78, 0x1DF78),
                (0x1DF7A, 0x1DF7A),
                (0x1DF7C, 0x1DF7C),
                (0x1DF7E, 0x1DF7E),
                (0x1DF95, 0x1DF95),
                (0x1DFCD, 0x1DFFF),
            ],
        },
    ),
    (
        "Changes_When_Titlecased",
        RangeDelta {
            add: &[],
            remove: &[
                (0x277, 0x277),
                (0x27C, 0x27C),
                (0xAB4B, 0xAB4C),
                (0x1DF41, 0x1DF41),
                (0x1DF49, 0x1DF49),
                (0x1DF4B, 0x1DF4B),
                (0x1DF4E, 0x1DF4E),
                (0x1DF52, 0x1DF52),
                (0x1DF69, 0x1DF69),
                (0x1DF6B, 0x1DF6B),
                (0x1DF6D, 0x1DF6D),
                (0x1DF6F, 0x1DF6F),
                (0x1DF73, 0x1DF73),
                (0x1DF75, 0x1DF75),
                (0x1DF77, 0x1DF77),
                (0x1DF79, 0x1DF79),
                (0x1DF7B, 0x1DF7B),
                (0x1DF7D, 0x1DF7D),
                (0x1DF7F, 0x1DF7F),
                (0x1DF95, 0x1DF95),
            ],
        },
    ),
    (
        "Changes_When_Uppercased",
        RangeDelta {
            add: &[],
            remove: &[
                (0x277, 0x277),
                (0x27C, 0x27C),
                (0xAB4B, 0xAB4C),
                (0x1DF41, 0x1DF41),
                (0x1DF49, 0x1DF49),
                (0x1DF4B, 0x1DF4B),
                (0x1DF4E, 0x1DF4E),
                (0x1DF52, 0x1DF52),
                (0x1DF69, 0x1DF69),
                (0x1DF6B, 0x1DF6B),
                (0x1DF6D, 0x1DF6D),
                (0x1DF6F, 0x1DF6F),
                (0x1DF73, 0x1DF73),
                (0x1DF75, 0x1DF75),
                (0x1DF77, 0x1DF77),
                (0x1DF79, 0x1DF79),
                (0x1DF7B, 0x1DF7B),
                (0x1DF7D, 0x1DF7D),
                (0x1DF7F, 0x1DF7F),
                (0x1DF95, 0x1DF95),
            ],
        },
    ),
    (
        "Diacritic",
        RangeDelta {
            add: &[],
            remove: &[
                (0x558, 0x558),
                (0x58B, 0x58C),
                (0x5C8, 0x5C9),
                (0x656, 0x656),
                (0x6E2, 0x6E2),
                (0x8D3, 0x8D3),
                (0xB53, 0xB54),
                (0x1ADE, 0x1ADF),
                (0x1AEC, 0x1AF0),
                (0x208F, 0x208F),
                (0x10ECB, 0x10ECF),
                (0x10EF0, 0x10EF7),
                (0x10EF9, 0x10EF9),
                (0x1D250, 0x1D252),
                (0x1D25B, 0x1D25C),
                (0x1DFCD, 0x1DFCF),
                (0x1DFD1, 0x1DFFF),
            ],
        },
    ),
    (
        "Emoji",
        RangeDelta {
            add: &[],
            remove: &[
                (0x1F6D9, 0x1F6D9),
                (0x1FA8B, 0x1FA8D),
                (0x1FACC, 0x1FACC),
                (0x1FADD, 0x1FADD),
                (0x1FAEB, 0x1FAEB),
                (0x1FAF9, 0x1FAFA),
            ],
        },
    ),
    (
        "Emoji_Modifier_Base",
        RangeDelta {
            add: &[],
            remove: &[(0x1FAF9, 0x1FAFA)],
        },
    ),
    (
        "Emoji_Presentation",
        RangeDelta {
            add: &[],
            remove: &[
                (0x1F6D9, 0x1F6D9),
                (0x1FA8B, 0x1FA8D),
                (0x1FACC, 0x1FACC),
                (0x1FADD, 0x1FADD),
                (0x1FAEB, 0x1FAEB),
                (0x1FAF9, 0x1FAFA),
            ],
        },
    ),
    (
        "Extended_Pictographic",
        RangeDelta {
            add: &[(0x1F1AE, 0x1F1AE), (0x1F7DA, 0x1F7DB), (0x1F7F1, 0x1F7FF)],
            remove: &[],
        },
    ),
    (
        "Extender",
        RangeDelta {
            add: &[],
            remove: &[(0xB54, 0xB54)],
        },
    ),
    (
        "Grapheme_Base",
        RangeDelta {
            add: &[],
            remove: &[
                (0x558, 0x558),
                (0x58B, 0x58C),
                (0x208F, 0x208F),
                (0x209D, 0x209F),
                (0x20C2, 0x20C4),
                (0x2E60, 0x2E63),
                (0xA7DD, 0xA7DD),
                (0xA7E2, 0xA7E2),
                (0xAB6C, 0xAB6D),
                (0x107BB, 0x107BF),
                (0x10EC9, 0x10ECA),
                (0x10ED9, 0x10EEE),
                (0x11B0A, 0x11B0A),
                (0x11DF1, 0x11DF1),
                (0x1246F, 0x1246F),
                (0x12475, 0x1247F),
                (0x12550, 0x12686),
                (0x18CD6, 0x18CDA),
                (0x18D1F, 0x18D20),
                (0x18E00, 0x19191),
                (0x191A0, 0x191D2),
                (0x1B123, 0x1B128),
                (0x1B168, 0x1B168),
                (0x1CED2, 0x1CED4),
                (0x1CEDD, 0x1CEDF),
                (0x1CEF1, 0x1CEFD),
                (0x1D1EB, 0x1D1FF),
                (0x1D253, 0x1D25A),
                (0x1D25D, 0x1D25E),
                (0x1D260, 0x1D27F),
                (0x1D6A6, 0x1D6A6),
                (0x1DB00, 0x1DB1C),
                (0x1DF1F, 0x1DF24),
                (0x1DF2B, 0x1DF81),
                (0x1DF90, 0x1DF96),
                (0x1DFCD, 0x1DFFF),
                (0x1F1AE, 0x1F1AE),
                (0x1F6D9, 0x1F6D9),
                (0x1F7DA, 0x1F7DB),
                (0x1F7F1, 0x1F7FF),
                (0x1FA8B, 0x1FA8D),
                (0x1FACC, 0x1FACC),
                (0x1FADD, 0x1FADD),
                (0x1FAEB, 0x1FAEB),
                (0x1FAF9, 0x1FAFA),
                (0x2B81E, 0x2B81E),
                (0x3D000, 0x3FC3F),
            ],
        },
    ),
    (
        "Grapheme_Extend",
        RangeDelta {
            add: &[],
            remove: &[
                (0x5C8, 0x5C9),
                (0xB53, 0xB54),
                (0x1ADE, 0x1ADF),
                (0x1AEC, 0x1AF0),
                (0x10ECB, 0x10ECF),
                (0x10EF0, 0x10EF9),
                (0x11DF0, 0x11DF0),
                (0x1D127, 0x1D128),
                (0x1D250, 0x1D252),
                (0x1D25B, 0x1D25C),
                (0x1D25F, 0x1D25F),
                (0x1D280, 0x1D281),
            ],
        },
    ),
    (
        "ID_Continue",
        RangeDelta {
            add: &[],
            remove: &[
                (0x558, 0x558),
                (0x58B, 0x58C),
                (0x5C8, 0x5C9),
                (0xB53, 0xB54),
                (0x1ADE, 0x1ADF),
                (0x1AEC, 0x1AF0),
                (0x208F, 0x208F),
                (0x209D, 0x209F),
                (0xA7DD, 0xA7DD),
                (0xA7E2, 0xA7E2),
                (0xAB6C, 0xAB6D),
                (0x107BB, 0x107BF),
                (0x10ECB, 0x10ECF),
                (0x10ED9, 0x10EEE),
                (0x10EF0, 0x10EF9),
                (0x11B0A, 0x11B0A),
                (0x11DF0, 0x11DF1),
                (0x1246F, 0x1246F),
                (0x12475, 0x1247F),
                (0x12550, 0x12686),
                (0x18CD6, 0x18CDA),
                (0x18D1F, 0x18D20),
                (0x18E00, 0x19191),
                (0x191A0, 0x191D2),
                (0x1B123, 0x1B128),
                (0x1B168, 0x1B168),
                (0x1D127, 0x1D128),
                (0x1D250, 0x1D252),
                (0x1D25B, 0x1D25C),
                (0x1D25F, 0x1D25F),
                (0x1D280, 0x1D281),
                (0x1D6A6, 0x1D6A6),
                (0x1DF1F, 0x1DF24),
                (0x1DF2B, 0x1DF81),
                (0x1DF90, 0x1DF96),
                (0x1DFCD, 0x1DFFF),
                (0x2B81E, 0x2B81E),
                (0x3D000, 0x3FC3F),
            ],
        },
    ),
    (
        "ID_Start",
        RangeDelta {
            add: &[],
            remove: &[
                (0x558, 0x558),
                (0x58B, 0x58C),
                (0x208F, 0x208F),
                (0x209D, 0x209F),
                (0xA7DD, 0xA7DD),
                (0xA7E2, 0xA7E2),
                (0xAB6C, 0xAB6D),
                (0x107BB, 0x107BF),
                (0x10ED9, 0x10EEE),
                (0x11B0A, 0x11B0A),
                (0x11DF1, 0x11DF1),
                (0x1246F, 0x1246F),
                (0x12475, 0x1247F),
                (0x12550, 0x12686),
                (0x18CD6, 0x18CDA),
                (0x18D1F, 0x18D20),
                (0x18E00, 0x19191),
                (0x191A0, 0x191D2),
                (0x1B123, 0x1B128),
                (0x1B168, 0x1B168),
                (0x1D6A6, 0x1D6A6),
                (0x1DF1F, 0x1DF24),
                (0x1DF2B, 0x1DF81),
                (0x1DF90, 0x1DF96),
                (0x1DFCD, 0x1DFFF),
                (0x2B81E, 0x2B81E),
                (0x3D000, 0x3FC3F),
            ],
        },
    ),
    (
        "Ideographic",
        RangeDelta {
            add: &[],
            remove: &[
                (0x18CD6, 0x18CDA),
                (0x18D1F, 0x18D20),
                (0x18E00, 0x19191),
                (0x191A0, 0x191D2),
                (0x2B81E, 0x2B81E),
                (0x3D000, 0x3FC3F),
            ],
        },
    ),
    (
        "Lowercase",
        RangeDelta {
            add: &[],
            remove: &[
                (0x558, 0x558),
                (0x58B, 0x58C),
                (0x209D, 0x209F),
                (0x107BB, 0x107BF),
                (0x1D6A6, 0x1D6A6),
                (0x1DF1F, 0x1DF24),
                (0x1DF2B, 0x1DF3F),
                (0x1DF41, 0x1DF47),
                (0x1DF49, 0x1DF49),
                (0x1DF4B, 0x1DF4C),
                (0x1DF4E, 0x1DF50),
                (0x1DF52, 0x1DF67),
                (0x1DF69, 0x1DF69),
                (0x1DF6B, 0x1DF6B),
                (0x1DF6D, 0x1DF6D),
                (0x1DF6F, 0x1DF71),
                (0x1DF73, 0x1DF73),
                (0x1DF75, 0x1DF75),
                (0x1DF77, 0x1DF77),
                (0x1DF79, 0x1DF79),
                (0x1DF7B, 0x1DF7B),
                (0x1DF7D, 0x1DF7D),
                (0x1DF7F, 0x1DF7F),
                (0x1DF90, 0x1DF96),
                (0x1DFCD, 0x1DFFF),
            ],
        },
    ),
    (
        "Math",
        RangeDelta {
            add: &[],
            remove: &[
                (0x1CEDD, 0x1CEDF),
                (0x1CEF1, 0x1CEFD),
                (0x1D6A6, 0x1D6A6),
                (0x1DB00, 0x1DB1C),
                (0x1F7DB, 0x1F7DB),
                (0x1F7F1, 0x1F7FF),
            ],
        },
    ),
    (
        "Sentence_Terminal",
        RangeDelta {
            add: &[],
            remove: &[(0x2E60, 0x2E61)],
        },
    ),
    (
        "Soft_Dotted",
        RangeDelta {
            add: &[],
            remove: &[(0x1DF6F, 0x1DF71), (0x1DFD9, 0x1DFD9)],
        },
    ),
    (
        "Terminal_Punctuation",
        RangeDelta {
            add: &[],
            remove: &[(0x2E60, 0x2E61)],
        },
    ),
    (
        "Unified_Ideograph",
        RangeDelta {
            add: &[],
            remove: &[(0x2B81E, 0x2B81E)],
        },
    ),
    (
        "Uppercase",
        RangeDelta {
            add: &[],
            remove: &[
                (0xA7DD, 0xA7DD),
                (0xA7E2, 0xA7E2),
                (0xAB6C, 0xAB6D),
                (0x1DF40, 0x1DF40),
                (0x1DF48, 0x1DF48),
                (0x1DF4A, 0x1DF4A),
                (0x1DF4D, 0x1DF4D),
                (0x1DF51, 0x1DF51),
                (0x1DF68, 0x1DF68),
                (0x1DF6A, 0x1DF6A),
                (0x1DF6C, 0x1DF6C),
                (0x1DF6E, 0x1DF6E),
                (0x1DF72, 0x1DF72),
                (0x1DF74, 0x1DF74),
                (0x1DF76, 0x1DF76),
                (0x1DF78, 0x1DF78),
                (0x1DF7A, 0x1DF7A),
                (0x1DF7C, 0x1DF7C),
                (0x1DF7E, 0x1DF7E),
            ],
        },
    ),
    (
        "XID_Continue",
        RangeDelta {
            add: &[],
            remove: &[
                (0x558, 0x558),
                (0x58B, 0x58C),
                (0x5C8, 0x5C9),
                (0xB53, 0xB54),
                (0x1ADE, 0x1ADF),
                (0x1AEC, 0x1AF0),
                (0x208F, 0x208F),
                (0x209D, 0x209F),
                (0xA7DD, 0xA7DD),
                (0xA7E2, 0xA7E2),
                (0xAB6C, 0xAB6D),
                (0x107BB, 0x107BF),
                (0x10ECB, 0x10ECF),
                (0x10ED9, 0x10EEE),
                (0x10EF0, 0x10EF9),
                (0x11B0A, 0x11B0A),
                (0x11DF0, 0x11DF1),
                (0x1246F, 0x1246F),
                (0x12475, 0x1247F),
                (0x12550, 0x12686),
                (0x18CD6, 0x18CDA),
                (0x18D1F, 0x18D20),
                (0x18E00, 0x19191),
                (0x191A0, 0x191D2),
                (0x1B123, 0x1B128),
                (0x1B168, 0x1B168),
                (0x1D127, 0x1D128),
                (0x1D250, 0x1D252),
                (0x1D25B, 0x1D25C),
                (0x1D25F, 0x1D25F),
                (0x1D280, 0x1D281),
                (0x1D6A6, 0x1D6A6),
                (0x1DF1F, 0x1DF24),
                (0x1DF2B, 0x1DF81),
                (0x1DF90, 0x1DF96),
                (0x1DFCD, 0x1DFFF),
                (0x2B81E, 0x2B81E),
                (0x3D000, 0x3FC3F),
            ],
        },
    ),
    (
        "XID_Start",
        RangeDelta {
            add: &[],
            remove: &[
                (0x558, 0x558),
                (0x58B, 0x58C),
                (0x208F, 0x208F),
                (0x209D, 0x209F),
                (0xA7DD, 0xA7DD),
                (0xA7E2, 0xA7E2),
                (0xAB6C, 0xAB6D),
                (0x107BB, 0x107BF),
                (0x10ED9, 0x10EEE),
                (0x11B0A, 0x11B0A),
                (0x11DF1, 0x11DF1),
                (0x1246F, 0x1246F),
                (0x12475, 0x1247F),
                (0x12550, 0x12686),
                (0x18CD6, 0x18CDA),
                (0x18D1F, 0x18D20),
                (0x18E00, 0x19191),
                (0x191A0, 0x191D2),
                (0x1B123, 0x1B128),
                (0x1B168, 0x1B168),
                (0x1D6A6, 0x1D6A6),
                (0x1DF1F, 0x1DF24),
                (0x1DF2B, 0x1DF81),
                (0x1DF90, 0x1DF96),
                (0x1DFCD, 0x1DFFF),
                (0x2B81E, 0x2B81E),
                (0x3D000, 0x3FC3F),
            ],
        },
    ),
];

/// `Script` values whose membership differs, keyed by ISO 15924 code.
pub(crate) static SCRIPT_DELTAS: &[(&str, RangeDelta)] = &[
    (
        "Arab",
        RangeDelta {
            add: &[],
            remove: &[(0x10EC9, 0x10ECF), (0x10ED9, 0x10EEE), (0x10EF0, 0x10EF9)],
        },
    ),
    (
        "Armn",
        RangeDelta {
            add: &[],
            remove: &[(0x558, 0x558), (0x58B, 0x58C)],
        },
    ),
    (
        "Beng",
        RangeDelta {
            add: &[],
            remove: &[(0x11DF0, 0x11DF1)],
        },
    ),
    (
        "Deva",
        RangeDelta {
            add: &[],
            remove: &[(0x11B0A, 0x11B0A)],
        },
    ),
    (
        "Grek",
        RangeDelta {
            add: &[],
            remove: &[(0x1DFF3, 0x1DFF4)],
        },
    ),
    (
        "Hani",
        RangeDelta {
            add: &[],
            remove: &[(0x2B81E, 0x2B81E)],
        },
    ),
    (
        "Hebr",
        RangeDelta {
            add: &[],
            remove: &[(0x5C8, 0x5C9)],
        },
    ),
    (
        "Hira",
        RangeDelta {
            add: &[],
            remove: &[(0x1B123, 0x1B123)],
        },
    ),
    (
        "Jurc",
        RangeDelta {
            add: &[],
            remove: &[(0x18E00, 0x19191), (0x191A0, 0x191D2)],
        },
    ),
    (
        "Kana",
        RangeDelta {
            add: &[],
            remove: &[(0x1B124, 0x1B128), (0x1B168, 0x1B168)],
        },
    ),
    (
        "Kits",
        RangeDelta {
            add: &[],
            remove: &[(0x18CD6, 0x18CDA)],
        },
    ),
    (
        "Latn",
        RangeDelta {
            add: &[],
            remove: &[
                (0x209D, 0x209F),
                (0xA7DD, 0xA7DD),
                (0xA7E2, 0xA7E2),
                (0xAB6C, 0xAB6D),
                (0x107BB, 0x107BF),
                (0x1DF1F, 0x1DF24),
                (0x1DF2B, 0x1DF81),
                (0x1DF90, 0x1DF96),
                (0x1DFCD, 0x1DFF2),
                (0x1DFF5, 0x1DFFF),
            ],
        },
    ),
    (
        "Orya",
        RangeDelta {
            add: &[],
            remove: &[(0xB53, 0xB54)],
        },
    ),
    (
        "Pcun",
        RangeDelta {
            add: &[],
            remove: &[(0x125A8, 0x1264B)],
        },
    ),
    (
        "Seal",
        RangeDelta {
            add: &[],
            remove: &[(0x3D000, 0x3FC3F)],
        },
    ),
    (
        "Tang",
        RangeDelta {
            add: &[],
            remove: &[(0x18D1F, 0x18D20)],
        },
    ),
    (
        "Xsux",
        RangeDelta {
            add: &[],
            remove: &[
                (0x1246F, 0x1246F),
                (0x12475, 0x1247F),
                (0x12550, 0x125A7),
                (0x1264C, 0x12686),
            ],
        },
    ),
    (
        "Zinh",
        RangeDelta {
            add: &[],
            remove: &[
                (0x1ADE, 0x1ADF),
                (0x1AEC, 0x1AF0),
                (0x1D127, 0x1D128),
                (0x1D25B, 0x1D25C),
            ],
        },
    ),
    (
        "Zyyy",
        RangeDelta {
            add: &[],
            remove: &[
                (0x208F, 0x208F),
                (0x20C2, 0x20C4),
                (0x2E60, 0x2E63),
                (0x1CED2, 0x1CED4),
                (0x1CEDD, 0x1CEDF),
                (0x1CEF1, 0x1CEFD),
                (0x1D1EB, 0x1D1FF),
                (0x1D250, 0x1D25A),
                (0x1D25D, 0x1D281),
                (0x1D6A6, 0x1D6A6),
                (0x1DB00, 0x1DB1C),
                (0x1F1AE, 0x1F1AE),
                (0x1F6D9, 0x1F6D9),
                (0x1F7DA, 0x1F7DB),
                (0x1F7F1, 0x1F7FF),
                (0x1FA8B, 0x1FA8D),
                (0x1FACC, 0x1FACC),
                (0x1FADD, 0x1FADD),
                (0x1FAEB, 0x1FAEB),
                (0x1FAF9, 0x1FAFA),
            ],
        },
    ),
    (
        "Zzzz",
        RangeDelta {
            add: &[
                (0x558, 0x558),
                (0x58B, 0x58C),
                (0x5C8, 0x5C9),
                (0xB53, 0xB54),
                (0x1ADE, 0x1ADF),
                (0x1AEC, 0x1AF0),
                (0x208F, 0x208F),
                (0x209D, 0x209F),
                (0x20C2, 0x20C4),
                (0x2E60, 0x2E63),
                (0xA7DD, 0xA7DD),
                (0xA7E2, 0xA7E2),
                (0xAB6C, 0xAB6D),
                (0x107BB, 0x107BF),
                (0x10EC9, 0x10ECF),
                (0x10ED9, 0x10EEE),
                (0x10EF0, 0x10EF9),
                (0x11B0A, 0x11B0A),
                (0x11DF0, 0x11DF1),
                (0x1246F, 0x1246F),
                (0x12475, 0x1247F),
                (0x12550, 0x12686),
                (0x18CD6, 0x18CDA),
                (0x18D1F, 0x18D20),
                (0x18E00, 0x19191),
                (0x191A0, 0x191D2),
                (0x1B123, 0x1B128),
                (0x1B168, 0x1B168),
                (0x1CED2, 0x1CED4),
                (0x1CEDD, 0x1CEDF),
                (0x1CEF1, 0x1CEFD),
                (0x1D127, 0x1D128),
                (0x1D1EB, 0x1D1FF),
                (0x1D250, 0x1D281),
                (0x1D6A6, 0x1D6A6),
                (0x1DB00, 0x1DB1C),
                (0x1DF1F, 0x1DF24),
                (0x1DF2B, 0x1DF81),
                (0x1DF90, 0x1DF96),
                (0x1DFCD, 0x1DFFF),
                (0x1F1AE, 0x1F1AE),
                (0x1F6D9, 0x1F6D9),
                (0x1F7DA, 0x1F7DB),
                (0x1F7F1, 0x1F7FF),
                (0x1FA8B, 0x1FA8D),
                (0x1FACC, 0x1FACC),
                (0x1FADD, 0x1FADD),
                (0x1FAEB, 0x1FAEB),
                (0x1FAF9, 0x1FAFA),
                (0x2B81E, 0x2B81E),
                (0x3D000, 0x3FC3F),
            ],
            remove: &[],
        },
    ),
];

/// `Script_Extensions` values whose membership differs, keyed by ISO 15924 code.
pub(crate) static SCRIPT_EXTENSIONS_DELTAS: &[(&str, RangeDelta)] = &[
    (
        "Arab",
        RangeDelta {
            add: &[],
            remove: &[(0x10EC9, 0x10ECF), (0x10ED9, 0x10EEE), (0x10EF0, 0x10EF9)],
        },
    ),
    (
        "Armn",
        RangeDelta {
            add: &[],
            remove: &[(0x558, 0x558), (0x58B, 0x58C)],
        },
    ),
    (
        "Beng",
        RangeDelta {
            add: &[],
            remove: &[(0x11DF0, 0x11DF1)],
        },
    ),
    (
        "Deva",
        RangeDelta {
            add: &[(0x1CF5, 0x1CF6)],
            remove: &[(0x11B0A, 0x11B0A)],
        },
    ),
    (
        "Grek",
        RangeDelta {
            add: &[],
            remove: &[(0x1DFF3, 0x1DFF4)],
        },
    ),
    (
        "Hani",
        RangeDelta {
            add: &[],
            remove: &[(0x2B81E, 0x2B81E)],
        },
    ),
    (
        "Hebr",
        RangeDelta {
            add: &[],
            remove: &[(0x5C8, 0x5C9)],
        },
    ),
    (
        "Hira",
        RangeDelta {
            add: &[],
            remove: &[(0x1B123, 0x1B123)],
        },
    ),
    (
        "Jurc",
        RangeDelta {
            add: &[],
            remove: &[(0x18E00, 0x19191), (0x191A0, 0x191D2)],
        },
    ),
    (
        "Kana",
        RangeDelta {
            add: &[],
            remove: &[(0x1B124, 0x1B128), (0x1B168, 0x1B168)],
        },
    ),
    (
        "Kits",
        RangeDelta {
            add: &[],
            remove: &[(0x18CD6, 0x18CDA)],
        },
    ),
    (
        "Knda",
        RangeDelta {
            add: &[],
            remove: &[(0xB83, 0xB83)],
        },
    ),
    (
        "Latn",
        RangeDelta {
            add: &[],
            remove: &[
                (0x209D, 0x209F),
                (0xA7DD, 0xA7DD),
                (0xA7E2, 0xA7E2),
                (0xAB6C, 0xAB6D),
                (0x107BB, 0x107BF),
                (0x1DF1F, 0x1DF24),
                (0x1DF2B, 0x1DF81),
                (0x1DF90, 0x1DF96),
                (0x1DFCD, 0x1DFF2),
                (0x1DFF5, 0x1DFFF),
            ],
        },
    ),
    (
        "Mlym",
        RangeDelta {
            add: &[],
            remove: &[(0xB83, 0xB83)],
        },
    ),
    (
        "Orya",
        RangeDelta {
            add: &[],
            remove: &[(0xB53, 0xB54)],
        },
    ),
    (
        "Pcun",
        RangeDelta {
            add: &[],
            remove: &[(0x12550, 0x12586), (0x1258C, 0x1258D), (0x1259A, 0x1264B)],
        },
    ),
    (
        "Seal",
        RangeDelta {
            add: &[],
            remove: &[(0x3D000, 0x3FC3F)],
        },
    ),
    (
        "Tang",
        RangeDelta {
            add: &[],
            remove: &[(0x18D1F, 0x18D20)],
        },
    ),
    (
        "Telu",
        RangeDelta {
            add: &[],
            remove: &[(0xB83, 0xB83)],
        },
    ),
    (
        "Xsux",
        RangeDelta {
            add: &[],
            remove: &[
                (0x1246F, 0x1246F),
                (0x12475, 0x1247F),
                (0x12550, 0x125A7),
                (0x1264C, 0x12686),
            ],
        },
    ),
    (
        "Zinh",
        RangeDelta {
            add: &[],
            remove: &[
                (0x1ADE, 0x1ADF),
                (0x1AEC, 0x1AF0),
                (0x1D127, 0x1D128),
                (0x1D25B, 0x1D25C),
            ],
        },
    ),
    (
        "Zyyy",
        RangeDelta {
            add: &[],
            remove: &[
                (0x208F, 0x208F),
                (0x20C2, 0x20C4),
                (0x2E60, 0x2E63),
                (0x1CED2, 0x1CED4),
                (0x1CEDD, 0x1CEDF),
                (0x1CEF1, 0x1CEFD),
                (0x1D1EB, 0x1D1FF),
                (0x1D250, 0x1D25A),
                (0x1D25D, 0x1D281),
                (0x1D6A6, 0x1D6A6),
                (0x1DB00, 0x1DB1C),
                (0x1F1AE, 0x1F1AE),
                (0x1F6D9, 0x1F6D9),
                (0x1F7DA, 0x1F7DB),
                (0x1F7F1, 0x1F7FF),
                (0x1FA8B, 0x1FA8D),
                (0x1FACC, 0x1FACC),
                (0x1FADD, 0x1FADD),
                (0x1FAEB, 0x1FAEB),
                (0x1FAF9, 0x1FAFA),
            ],
        },
    ),
    (
        "Zzzz",
        RangeDelta {
            add: &[
                (0x558, 0x558),
                (0x58B, 0x58C),
                (0x5C8, 0x5C9),
                (0xB53, 0xB54),
                (0x1ADE, 0x1ADF),
                (0x1AEC, 0x1AF0),
                (0x208F, 0x208F),
                (0x209D, 0x209F),
                (0x20C2, 0x20C4),
                (0x2E60, 0x2E63),
                (0xA7DD, 0xA7DD),
                (0xA7E2, 0xA7E2),
                (0xAB6C, 0xAB6D),
                (0x107BB, 0x107BF),
                (0x10EC9, 0x10ECF),
                (0x10ED9, 0x10EEE),
                (0x10EF0, 0x10EF9),
                (0x11B0A, 0x11B0A),
                (0x11DF0, 0x11DF1),
                (0x1246F, 0x1246F),
                (0x12475, 0x1247F),
                (0x12550, 0x12686),
                (0x18CD6, 0x18CDA),
                (0x18D1F, 0x18D20),
                (0x18E00, 0x19191),
                (0x191A0, 0x191D2),
                (0x1B123, 0x1B128),
                (0x1B168, 0x1B168),
                (0x1CED2, 0x1CED4),
                (0x1CEDD, 0x1CEDF),
                (0x1CEF1, 0x1CEFD),
                (0x1D127, 0x1D128),
                (0x1D1EB, 0x1D1FF),
                (0x1D250, 0x1D281),
                (0x1D6A6, 0x1D6A6),
                (0x1DB00, 0x1DB1C),
                (0x1DF1F, 0x1DF24),
                (0x1DF2B, 0x1DF81),
                (0x1DF90, 0x1DF96),
                (0x1DFCD, 0x1DFFF),
                (0x1F1AE, 0x1F1AE),
                (0x1F6D9, 0x1F6D9),
                (0x1F7DA, 0x1F7DB),
                (0x1F7F1, 0x1F7FF),
                (0x1FA8B, 0x1FA8D),
                (0x1FACC, 0x1FACC),
                (0x1FADD, 0x1FADD),
                (0x1FAEB, 0x1FAEB),
                (0x1FAF9, 0x1FAFA),
                (0x2B81E, 0x2B81E),
                (0x3D000, 0x3FC3F),
            ],
            remove: &[],
        },
    ),
];

/// `Basic_Emoji` code points that Unicode 17.0.0 removes from
/// `Emoji_Presentation` and therefore from `Basic_Emoji` (UTS #51 ED-27).
pub(crate) static BASIC_EMOJI_REMOVED: &[(u32, u32)] = &[
    (0x1F6D9, 0x1F6D9),
    (0x1FA8B, 0x1FA8D),
    (0x1FACC, 0x1FACC),
    (0x1FADD, 0x1FADD),
    (0x1FAEB, 0x1FAEB),
    (0x1FAF9, 0x1FAFA),
];

/// Looks up the delta for a binary property, keyed by its Unicode 17.0.0
/// long name.
pub(crate) fn binary_delta(name: &str) -> Option<&'static RangeDelta> {
    table_delta(BINARY_DELTAS, name)
}

/// Looks up the delta for a `Script` value, keyed by ISO 15924 code.
pub(crate) fn script_delta(code: &str) -> Option<&'static RangeDelta> {
    table_delta(SCRIPT_DELTAS, code)
}

/// Looks up the delta for a `Script_Extensions` value, keyed by ISO 15924
/// code.
pub(crate) fn script_extensions_delta(code: &str) -> Option<&'static RangeDelta> {
    table_delta(SCRIPT_EXTENSIONS_DELTAS, code)
}

fn table_delta(
    table: &'static [(&'static str, RangeDelta)],
    key: &str,
) -> Option<&'static RangeDelta> {
    table
        .iter()
        .find(|(name, _)| *name == key)
        .map(|(_, delta)| delta)
}

/// True when Unicode 17.0.0 leaves `cp` unassigned even though ICU4X 2.4
/// data assigns it a general category, script, or derived property.
pub(crate) fn is_unassigned(cp: u32) -> bool {
    UNASSIGNED
        .binary_search_by(|&(start, end)| {
            if end < cp {
                std::cmp::Ordering::Less
            } else if start > cp {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

/// Applies a [`RangeDelta`] to a sorted, disjoint range list.
pub(crate) fn apply(ranges: &mut Vec<(u32, u32)>, delta: &RangeDelta) {
    if !delta.remove.is_empty() {
        *ranges = crate::classset::subtract_ranges(ranges, delta.remove);
    }
    if !delta.add.is_empty() {
        crate::classset::union_ranges(ranges, delta.add);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::props;

    fn covered(ranges: &[(u32, u32)], cp: u32) -> bool {
        ranges
            .binary_search_by(|&(start, end)| {
                if end < cp {
                    std::cmp::Ordering::Less
                } else if start > cp {
                    std::cmp::Ordering::Greater
                } else {
                    std::cmp::Ordering::Equal
                }
            })
            .is_ok()
    }

    fn binary(name: &str) -> Result<Vec<(u32, u32)>, String> {
        props::lone_property(name, false).map(|set| set.ranges)
    }

    fn from_assignment(name: &str, value: &str) -> Result<Vec<(u32, u32)>, String> {
        props::name_value_property(name, value).map(|set| set.ranges)
    }

    // Unicode 17.0.0 leaves code points unassigned that ICU4X 2.4 data assigns
    // (U+0558 ARMENIAN, U+208F LATIN LETTER, U+2E62, U+A7DD, ...). Every
    // property that follows assignment loses them.
    #[test]
    fn unassigned_code_points_leave_derived_properties() -> Result<(), String> {
        for name in [
            "Alphabetic",
            "Case_Ignorable",
            "Cased",
            "Changes_When_NFKC_Casefolded",
            "Diacritic",
            "ID_Continue",
            "ID_Start",
            "Lowercase",
            "XID_Continue",
            "XID_Start",
        ] {
            let ranges = binary(name)?;
            assert!(!covered(&ranges, 0x0558), "U+0558 in {name}");
            assert!(!covered(&ranges, 0x208F), "U+208F in {name}");
        }
        assert!(!covered(&binary("Bidi_Mirrored")?, 0x2E62));
        assert!(!covered(&binary("Assigned")?, 0x208F));
        let ascii = binary("ASCII")?;
        assert!(covered(&ascii, 0x41) && !covered(&ascii, 0x80));
        Ok(())
    }

    #[test]
    fn unassigned_code_points_move_to_unassigned_and_unknown() -> Result<(), String> {
        for (name, value) in [
            ("General_Category", "Unassigned"),
            ("gc", "Cn"),
            ("Script", "Unknown"),
            ("Script_Extensions", "Unknown"),
        ] {
            assert!(
                covered(&from_assignment(name, value)?, 0x208F),
                "{name}={value} covers U+208F"
            );
        }
        // Grouped values: `C` includes unassigned, `L` does not.
        assert!(covered(
            &from_assignment("General_Category", "Other")?,
            0x208F
        ));
        assert!(!covered(
            &from_assignment("General_Category", "Letter")?,
            0x0558
        ));
        assert!(!covered(&from_assignment("Script", "Armenian")?, 0x0558));
        assert!(!covered(
            &from_assignment("Script_Extensions", "Armenian")?,
            0x0558
        ));
        Ok(())
    }

    // Unicode 17.0.0 dropped the case mappings of U+0277, U+027C, U+AB4B and
    // U+AB4C, and the Diacritic property of three Arabic marks.
    #[test]
    fn case_and_diacritic_changes() -> Result<(), String> {
        for name in [
            "Changes_When_Casemapped",
            "Changes_When_Titlecased",
            "Changes_When_Uppercased",
        ] {
            let ranges = binary(name)?;
            assert!(!covered(&ranges, 0x0277), "U+0277 in {name}");
            assert!(!covered(&ranges, 0xAB4B), "U+AB4B in {name}");
        }
        let diacritic = binary("Diacritic")?;
        for cp in [0x0656, 0x06E2, 0x08D3] {
            assert!(!covered(&diacritic, cp), "U+{cp:04X} in Diacritic");
        }
        Ok(())
    }

    // Unicode 17.0.0 added the extended pictographs U+1F1AE and U+1F7DA..,
    // while U+1F6D9 and friends are not emoji.
    #[test]
    fn emoji_changes() -> Result<(), String> {
        let pictographic = binary("Extended_Pictographic")?;
        for cp in [0x1F1AE, 0x1F7DA, 0x1F7FF] {
            assert!(
                covered(&pictographic, cp),
                "U+{cp:04X} in Extended_Pictographic"
            );
        }
        let emoji = binary("Emoji")?;
        let presentation = binary("Emoji_Presentation")?;
        let basic = props::lone_property("Basic_Emoji", true)?;
        for cp in [0x1F6D9, 0x1FA8B, 0x1FAFA] {
            assert!(!covered(&emoji, cp), "U+{cp:04X} in Emoji");
            assert!(
                !covered(&presentation, cp),
                "U+{cp:04X} in Emoji_Presentation"
            );
            assert!(!covered(&basic.ranges, cp), "U+{cp:04X} in Basic_Emoji");
        }
        Ok(())
    }

    // Script_Extensions fixes unrelated to assignment: the Vedic signs U+1CF5
    // and U+1CF6 extend Devanagari, and U+0B83 no longer extends Kannada,
    // Malayalam or Telugu.
    #[test]
    fn script_extension_changes() -> Result<(), String> {
        let devanagari = from_assignment("Script_Extensions", "Devanagari")?;
        assert!(covered(&devanagari, 0x1CF5) && covered(&devanagari, 0x1CF6));
        assert!(!covered(&from_assignment("Script", "Devanagari")?, 0x1CF5));
        for script in ["Kannada", "Malayalam", "Telugu"] {
            assert!(
                !covered(&from_assignment("Script_Extensions", script)?, 0x0B83),
                "U+0B83 in {script} extensions"
            );
        }
        Ok(())
    }

    // The script tables are keyed by ISO 15924 code because that is how ICU4X
    // spells script values; a key that does not round-trip would silently
    // disable an override.
    #[test]
    fn script_keys_round_trip_through_icu() -> Result<(), String> {
        use icu_properties::PropertyParser;
        use icu_properties::props::Script;

        let lookup = PropertyParser::<Script>::new();
        for (table, name) in [
            (SCRIPT_DELTAS, "SCRIPT_DELTAS"),
            (SCRIPT_EXTENSIONS_DELTAS, "SCRIPT_EXTENSIONS_DELTAS"),
        ] {
            for &(code, _) in table {
                let Some(script) = lookup.get_strict(code) else {
                    return Err(format!("{name} key {code} is not an ICU4X script"));
                };
                assert_eq!(
                    icu_properties::PropertyNamesShort::<Script>::new().get(script),
                    Some(code),
                    "{name} key {code} round-trips"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn tables_are_sorted_and_disjoint() -> Result<(), String> {
        for (name, ranges) in [
            ("UNASSIGNED", UNASSIGNED),
            ("BASIC_EMOJI_REMOVED", BASIC_EMOJI_REMOVED),
        ] {
            assert!(!ranges.is_empty(), "{name} is not empty");
            for pair in ranges.windows(2) {
                assert!(pair[0].1 < pair[1].0, "{name} is sorted and disjoint");
            }
        }
        let deltas = BINARY_DELTAS
            .iter()
            .map(|(name, delta)| (*name, delta))
            .chain(SCRIPT_DELTAS.iter().map(|(name, delta)| (*name, delta)))
            .chain(
                SCRIPT_EXTENSIONS_DELTAS
                    .iter()
                    .map(|(name, delta)| (*name, delta)),
            );
        for (name, delta) in deltas {
            assert!(
                !delta.add.is_empty() || !delta.remove.is_empty(),
                "{name} carries a change"
            );
            for ranges in [delta.add, delta.remove] {
                for pair in ranges.windows(2) {
                    assert!(
                        pair[0].1 < pair[1].0,
                        "{name} ranges are sorted and disjoint"
                    );
                }
            }
        }
        Ok(())
    }
}
