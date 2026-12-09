#![forbid(unsafe_code)]

//! UAX #14 line breaking with CSS `line-break` and `word-break` tailoring.
//!
//! Spec: UAX #14 (LD3 opportunities, LD7 mandatory breaks, rules LB1–LB31),
//! CSS Text 3 §5.1 (`line-break`) and §5.2 (`word-break`).
//!
//! `LineSegmenter` reports both mandatory breaks (LB3–LB5) and opportunities.
//! Index 0 is always present and is not a break. [`line_breaks`] classifies
//! every reported break as mandatory or as an opportunity; the offset-only
//! views keep the shape used by shaping.

use icu_properties::props::{EnumeratedProperty, LineBreak};
use icu_segmenter::options::{LineBreakOptions, LineBreakStrictness, LineBreakWordOption};
use icu_segmenter::{GraphemeClusterSegmenter, LineSegmenter};

/// CSS `line-break` values that change the break rule set (CSS Text 3 §5.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LineBreakRule {
    /// `auto`: the UA policy.
    ///
    /// This engine's policy is the conservative UAX #14 default, which resolves
    /// class CJ to NS (rule LB1). That keeps Japanese small kana, iteration
    /// marks, and prolonged sound marks from starting a line.
    #[default]
    Auto,
    /// `normal`: the most common set of line-breaking rules.
    Normal,
    /// `loose`: the least restrictive set, e.g. small kana may start a line.
    Loose,
    /// `strict`: the most stringent set of line-breaking rules.
    Strict,
    /// `anywhere`: an opportunity around every typographic character unit
    /// (grapheme cluster), ignoring other prohibitions.
    Anywhere,
}

impl LineBreakRule {
    /// ICU4X strictness for this CSS value.
    const fn strictness(self) -> LineBreakStrictness {
        match self {
            // `auto` is UA-defined; see the variant documentation for the choice.
            Self::Auto | Self::Strict => LineBreakStrictness::Strict,
            Self::Normal => LineBreakStrictness::Normal,
            Self::Loose => LineBreakStrictness::Loose,
            Self::Anywhere => LineBreakStrictness::Anywhere,
        }
    }
}

/// CSS `word-break` values (CSS Text 3 §5.2).
///
/// `overflow-wrap: break-word` is not a break opportunity; it only lets layout
/// exceed the available width as a last resort, so it is not modeled here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WordBreak {
    /// `normal`: break per the customary rules.
    #[default]
    Normal,
    /// `break-all`: breaking is allowed between any two typographic character
    /// units, except where UAX #14 forbids it.
    BreakAll,
    /// `keep-all`: no breaks within "words", including between CJK ideographs.
    KeepAll,
}

impl WordBreak {
    /// ICU4X word option for this CSS value.
    const fn word_option(self) -> LineBreakWordOption {
        match self {
            Self::Normal => LineBreakWordOption::Normal,
            Self::BreakAll => LineBreakWordOption::BreakAll,
            Self::KeepAll => LineBreakWordOption::KeepAll,
        }
    }
}

/// Inputs to [`line_breaks`].
///
/// Defaults are CSS initial values: `line-break: auto`, `word-break: normal`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WrapOptions {
    /// `line-break`.
    pub line_break: LineBreakRule,
    /// `word-break`.
    pub word_break: WordBreak,
}

impl WrapOptions {
    /// Options for one element's computed `line-break` and `word-break`.
    #[must_use]
    pub const fn new(line_break: LineBreakRule, word_break: WordBreak) -> Self {
        Self {
            line_break,
            word_break,
        }
    }

    /// ICU4X options after mapping the CSS values.
    fn icu(self) -> LineBreakOptions<'static> {
        let mut options = LineBreakOptions::default();
        options.strictness = Some(self.line_break.strictness());
        options.word_option = Some(self.word_break.word_option());
        options
    }
}

/// One UAX #14 break.
///
/// `offset` is a byte offset into the paragraph and is always a grapheme
/// boundary. The end of the text is always a mandatory break (LB3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BreakPoint {
    /// Byte offset where a line may end.
    pub offset: usize,
    /// LD7 mandatory break from LB4/LB5, or the end of text (LB3).
    pub mandatory: bool,
}

/// All UAX #14 breaks in `text`, in ascending offset order.
///
/// Mandatory breaks follow `\n`, `\r`, `\r\n`, U+0085, U+2028, and U+2029
/// (LB4/LB5) and the end of the text (LB3); every other entry is an
/// opportunity (LD3).
///
/// ```
/// use ae_text::{WrapOptions, line_breaks};
///
/// let breaks = line_breaks("Hello World", WrapOptions::default());
/// assert_eq!(breaks.len(), 2);
/// assert_eq!((breaks[1].offset, breaks[1].mandatory), (11, true));
/// ```
#[must_use]
pub fn line_breaks(text: &str, options: WrapOptions) -> Vec<BreakPoint> {
    let segmenter = LineSegmenter::new_auto(options.icu());
    segmenter
        .segment_str(text)
        .filter(|offset| *offset != 0)
        .map(|offset| BreakPoint {
            offset,
            mandatory: mandatory_at(text, offset),
        })
        .collect()
}

/// Byte offsets where UAX #14 allows a break, excluding the leading 0.
///
/// The end of the string is included. "Hello World" includes offset 6.
/// This is the offset-only view of [`line_breaks`] with default [`WrapOptions`].
#[must_use]
pub fn line_break_opportunities(text: &str) -> Vec<usize> {
    line_breaks(text, WrapOptions::default())
        .into_iter()
        .map(|point| point.offset)
        .collect()
}

/// LD7 mandatory break: LB4/LB5 after a hard line break, or LB3 at the end.
#[must_use]
pub(crate) fn is_mandatory_break(text: &str, index: usize) -> bool {
    mandatory_at(text, index)
}

fn mandatory_at(text: &str, offset: usize) -> bool {
    if offset == 0 || offset > text.len() || !text.is_char_boundary(offset) {
        return false;
    }
    if offset == text.len() {
        return true;
    }
    let Some(previous) = text[..offset].chars().next_back() else {
        return false;
    };
    matches!(
        LineBreak::for_char(previous),
        LineBreak::MandatoryBreak
            | LineBreak::CarriageReturn
            | LineBreak::LineFeed
            | LineBreak::NextLine
    )
}

/// Grapheme cluster boundaries as byte offsets, including 0 and `text.len()`.
#[must_use]
pub(crate) fn grapheme_boundaries(text: &str) -> Vec<usize> {
    let segmenter = GraphemeClusterSegmenter::new();
    segmenter.segment_str(text).collect()
}

#[cfg(test)]
mod tests {
    use super::{
        BreakPoint, LineBreakRule, WordBreak, WrapOptions, grapheme_boundaries,
        line_break_opportunities, line_breaks,
    };

    fn offsets(text: &str, options: WrapOptions) -> Vec<usize> {
        line_breaks(text, options)
            .iter()
            .map(|point| point.offset)
            .collect()
    }

    fn mandatory(text: &str, options: WrapOptions) -> Vec<usize> {
        line_breaks(text, options)
            .iter()
            .filter(|point| point.mandatory)
            .map(|point| point.offset)
            .collect()
    }

    fn options(line_break: LineBreakRule, word_break: WordBreak) -> WrapOptions {
        WrapOptions::new(line_break, word_break)
    }

    #[test]
    fn latin_breaks_between_words() {
        assert_eq!(
            line_breaks("Hello World", WrapOptions::default()),
            vec![
                BreakPoint {
                    offset: 6,
                    mandatory: false
                },
                BreakPoint {
                    offset: 11,
                    mandatory: true
                },
            ]
        );
    }

    #[test]
    fn empty_text_has_no_breaks() {
        assert_eq!(
            line_breaks("", WrapOptions::default()),
            Vec::<BreakPoint>::new()
        );
    }

    #[test]
    fn cjk_ideographs_break_between_characters() {
        let text = "中文测试";
        assert_eq!(text.len(), 12);
        assert_eq!(
            line_breaks(text, WrapOptions::default()),
            vec![
                BreakPoint {
                    offset: 3,
                    mandatory: false
                },
                BreakPoint {
                    offset: 6,
                    mandatory: false
                },
                BreakPoint {
                    offset: 9,
                    mandatory: false
                },
                BreakPoint {
                    offset: 12,
                    mandatory: true
                },
            ]
        );
    }

    #[test]
    fn kinsoku_forbids_break_before_close_and_after_open() {
        // 中 文 。 「 测 试 — LB13 forbids a break before CL (。) and LB14
        // forbids one after OP (「). The breaks between 中|文, 。|「, and
        // 测|试 survive.
        let text = "中文。「测试";
        assert_eq!(text.len(), 18);
        assert_eq!(offsets(text, WrapOptions::default()), vec![3, 9, 15, 18]);
    }

    #[test]
    fn strict_prohibits_break_before_small_kana_mark() {
        // ラ ー メ ン: LB1 resolves CJ (ー, U+30FC) to NS, and LB21 forbids a
        // break before NS, so ラ|ー is not an opportunity. ー|メ still is.
        let text = "ラーメン";
        assert_eq!(text.len(), 12);
        assert_eq!(offsets(text, WrapOptions::default()), vec![6, 9, 12]);
        assert_eq!(
            offsets(text, options(LineBreakRule::Strict, WordBreak::Normal)),
            vec![6, 9, 12]
        );
    }

    #[test]
    fn loose_allows_break_before_small_kana_mark() {
        let text = "ラーメン";
        assert_eq!(
            offsets(text, options(LineBreakRule::Loose, WordBreak::Normal)),
            vec![3, 6, 9, 12]
        );
    }

    #[test]
    fn emoji_zwj_sequence_has_no_internal_break() {
        // Family emoji: four emoji joined by ZWJ. LB9 attaches ZWJ to the
        // preceding base and LB8a forbids a break after ZWJ, so the sequence
        // has no internal opportunity.
        let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466}";
        assert_eq!(family.len(), 25);
        assert_eq!(
            line_breaks(family, WrapOptions::default()),
            vec![BreakPoint {
                offset: 25,
                mandatory: true
            }]
        );
        assert_eq!(
            offsets(&format!("a{family}b"), WrapOptions::default()),
            vec![1, 26, 27]
        );
    }

    #[test]
    fn regional_indicator_flag_has_no_internal_break() {
        // LB30a: RI × RI bound pairs, so the flag is one unbreakable unit.
        let flag = "\u{1F1FA}\u{1F1F8}";
        assert_eq!(flag.len(), 8);
        assert_eq!(
            offsets(&format!("a{flag}b"), WrapOptions::default()),
            vec![1, 9, 10]
        );
    }

    #[test]
    fn hyphen_allows_break_after_but_not_before() {
        // LB21: × HY forbids a break before the hyphen; the break after it
        // is an opportunity.
        assert_eq!(
            line_breaks("co-op", WrapOptions::default()),
            vec![
                BreakPoint {
                    offset: 3,
                    mandatory: false
                },
                BreakPoint {
                    offset: 5,
                    mandatory: true
                },
            ]
        );
    }

    #[test]
    fn non_breaking_hyphen_forbids_both_sides() {
        // U+2011 is class GL; LB12 (GL ×) and LB12a (× GL) keep it joined to
        // both neighbours.
        assert_eq!(offsets("co\u{2011}op", WrapOptions::default()), vec![7]);
    }

    #[test]
    fn mandatory_breaks_follow_line_terminators() {
        assert_eq!(
            line_breaks("a\nb", WrapOptions::default()),
            vec![
                BreakPoint {
                    offset: 2,
                    mandatory: true
                },
                BreakPoint {
                    offset: 3,
                    mandatory: true
                },
            ]
        );
        assert_eq!(mandatory("a\r\nb", WrapOptions::default()), vec![3, 4]);
        assert_eq!(mandatory("a\u{000B}b", WrapOptions::default()), vec![2, 3]);
        assert_eq!(mandatory("a\u{0085}b", WrapOptions::default()), vec![3, 4]);
        assert_eq!(mandatory("a\u{2028}b", WrapOptions::default()), vec![4, 5]);
        assert_eq!(mandatory("a\u{2029}b", WrapOptions::default()), vec![4, 5]);
    }

    #[test]
    fn word_break_break_all_breaks_between_letters() {
        assert_eq!(
            offsets("Hello", options(LineBreakRule::Auto, WordBreak::BreakAll)),
            vec![1, 2, 3, 4, 5]
        );
    }

    #[test]
    fn word_break_keep_all_keeps_cjk_together() {
        assert_eq!(
            offsets("中文测试", options(LineBreakRule::Auto, WordBreak::KeepAll)),
            vec![12]
        );
    }

    #[test]
    fn line_break_anywhere_breaks_at_every_grapheme_cluster() {
        let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466}";
        let text = format!("a{family}b");
        let anywhere = options(LineBreakRule::Anywhere, WordBreak::Normal);
        assert_eq!(
            offsets(&text, anywhere),
            grapheme_boundaries(&text)
                .into_iter()
                .skip(1)
                .collect::<Vec<_>>()
        );
        assert_eq!(offsets(&text, anywhere), vec![1, 26, 27]);
    }

    #[test]
    fn every_break_is_a_grapheme_boundary() {
        let text = "a\r\n中文。「ラーメン co-op \u{1F468}\u{200D}\u{1F466} \u{1F1FA}\u{1F1F8}";
        let boundaries = grapheme_boundaries(text);
        for point in line_breaks(text, WrapOptions::default()) {
            assert!(
                text.is_char_boundary(point.offset),
                "offset {}",
                point.offset
            );
            assert!(
                boundaries.contains(&point.offset),
                "offset {}",
                point.offset
            );
        }
    }

    #[test]
    fn opportunity_offsets_match_the_typed_view() {
        let text = "Hello, 中文。World!";
        let typed = offsets(text, WrapOptions::default());
        assert_eq!(line_break_opportunities(text), typed);
    }
}
