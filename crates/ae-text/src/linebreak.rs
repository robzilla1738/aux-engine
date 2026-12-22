#![forbid(unsafe_code)]

//! UAX #14 line breaking with CSS `line-break` and `word-break` tailoring.
//!
//! Spec: UAX #14 (LD3 opportunities, LD7 mandatory breaks, rules LB1–LB31),
//! UAX #29 (extended grapheme clusters, including emoji ZWJ sequences, flags,
//! modifiers, keycaps, tag sequences, and variation selectors), UTS #51
//! (emoji sequence structure), CSS Text 3 §5.1 (`line-break`) and §5.2
//! (`word-break`).
//!
//! `LineSegmenter` reports both mandatory breaks (LB3–LB5) and opportunities.
//! Index 0 is always present and is not a break. [`line_breaks`] classifies
//! every reported break as mandatory or as an opportunity; the offset-only
//! views keep the shape used by shaping.

use icu_properties::props::{EnumeratedProperty, GeneralCategory, LineBreak};
use icu_segmenter::options::{LineBreakOptions, LineBreakStrictness, LineBreakWordOption};
use icu_segmenter::{GraphemeClusterSegmenter, LineSegmenter};

/// CSS `text-autospace` flags (CSS Text 4 §4.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct AutospaceOptions {
    /// Add `1/8 em` between ideographs and non-ideographic letters (`ideograph-alpha`).
    pub ideograph_alpha: bool,
    /// Add `1/8 em` between ideographs and digits (`ideograph-numeric`).
    pub ideograph_numeric: bool,
    /// Add spacing between ideographs and adjacent punctuation (`punctuation`).
    pub punctuation: bool,
    /// Replace existing space where applicable rather than inserting (`replace`).
    pub replace: bool,
}

impl Default for AutospaceOptions {
    /// Spec: CSS Text 4 §4.2 — initial `normal` enables `ideograph-alpha` and `ideograph-numeric`.
    fn default() -> Self {
        Self {
            ideograph_alpha: true,
            ideograph_numeric: true,
            punctuation: false,
            replace: false,
        }
    }
}

impl AutospaceOptions {
    /// `text-autospace: no-autospace`.
    pub const NONE: Self = Self {
        ideograph_alpha: false,
        ideograph_numeric: false,
        punctuation: false,
        replace: false,
    };

    /// `true` when any autospace insertion rule is active.
    #[must_use]
    pub const fn any(self) -> bool {
        self.ideograph_alpha || self.ideograph_numeric || self.punctuation
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AutospaceClass {
    Ideograph,
    Alpha,
    Numeric,
    Punctuation,
    Other,
}

fn is_cjk_ideograph_or_kana(ch: char) -> bool {
    matches!(
        ch,
        '\u{2E80}'..='\u{2FFF}'
            | '\u{3040}'..='\u{309F}'
            | '\u{30A0}'..='\u{30FF}'
            | '\u{3100}'..='\u{312F}'
            | '\u{3190}'..='\u{31FF}'
            | '\u{3400}'..='\u{4DBF}'
            | '\u{4E00}'..='\u{9FFF}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{20000}'..='\u{323AF}'
    )
}

fn autospace_class(ch: char) -> AutospaceClass {
    if is_cjk_ideograph_or_kana(ch) {
        return AutospaceClass::Ideograph;
    }
    let cat = GeneralCategory::for_char(ch);
    match cat {
        GeneralCategory::DecimalNumber => AutospaceClass::Numeric,
        GeneralCategory::UppercaseLetter
        | GeneralCategory::LowercaseLetter
        | GeneralCategory::TitlecaseLetter
        | GeneralCategory::ModifierLetter
        | GeneralCategory::OtherLetter => AutospaceClass::Alpha,
        GeneralCategory::OpenPunctuation
        | GeneralCategory::ClosePunctuation
        | GeneralCategory::OtherPunctuation
        | GeneralCategory::ConnectorPunctuation
        | GeneralCategory::DashPunctuation
        | GeneralCategory::InitialPunctuation
        | GeneralCategory::FinalPunctuation => AutospaceClass::Punctuation,
        _ => AutospaceClass::Other,
    }
}

/// Extra spacing in `em` units inserted between `prev` and `next` under `options`.
///
/// Spec: CSS Text 4 §4.2 — inserts `1/8 em` (`0.125`) between ideographs and
/// non-ideographic letters/numbers when enabled.
#[must_use]
pub fn autospace_between_em(prev: char, next: char, options: AutospaceOptions) -> f64 {
    if !options.any() {
        return 0.0;
    }
    let a = autospace_class(prev);
    let b = autospace_class(next);
    if options.ideograph_alpha
        && matches!(
            (a, b),
            (AutospaceClass::Ideograph, AutospaceClass::Alpha)
                | (AutospaceClass::Alpha, AutospaceClass::Ideograph)
        )
    {
        return 0.125;
    }
    if options.ideograph_numeric
        && matches!(
            (a, b),
            (AutospaceClass::Ideograph, AutospaceClass::Numeric)
                | (AutospaceClass::Numeric, AutospaceClass::Ideograph)
        )
    {
        return 0.125;
    }
    if options.punctuation
        && matches!(
            (a, b),
            (AutospaceClass::Ideograph, AutospaceClass::Punctuation)
                | (AutospaceClass::Punctuation, AutospaceClass::Ideograph)
        )
    {
        return 0.125;
    }
    0.0
}

/// `true` for the Unicode soft hyphen (`U+00AD`).
#[must_use]
pub const fn is_soft_hyphen(ch: char) -> bool {
    ch == '\u{00AD}'
}

/// CSS `text-emphasis-skip` flags (CSS Text Decoration 4 §3.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct EmphasisSkip {
    /// Skip spaces (`spaces`).
    pub spaces: bool,
    /// Skip punctuation (`punctuation`).
    pub punctuation: bool,
    /// Skip symbols (`symbols`).
    pub symbols: bool,
    /// Skip narrow/ASCII characters (`narrow`).
    pub narrow: bool,
}

impl Default for EmphasisSkip {
    fn default() -> Self {
        Self {
            spaces: true,
            punctuation: true,
            symbols: false,
            narrow: false,
        }
    }
}

/// `true` when `cluster` should receive no emphasis mark per `text-emphasis-skip`.
///
/// Spec: CSS Text Decoration 4 §3.4.
#[must_use]
pub fn should_skip_emphasis(cluster: &str, skip: EmphasisSkip) -> bool {
    let mut saw_char = false;
    for ch in cluster.chars() {
        saw_char = true;
        let cat = GeneralCategory::for_char(ch);
        if matches!(cat, GeneralCategory::Control | GeneralCategory::Format) {
            continue;
        }
        if skip.spaces
            && matches!(
                cat,
                GeneralCategory::SpaceSeparator
                    | GeneralCategory::LineSeparator
                    | GeneralCategory::ParagraphSeparator
            )
        {
            continue;
        }
        if skip.punctuation
            && matches!(
                cat,
                GeneralCategory::ConnectorPunctuation
                    | GeneralCategory::DashPunctuation
                    | GeneralCategory::OpenPunctuation
                    | GeneralCategory::ClosePunctuation
                    | GeneralCategory::InitialPunctuation
                    | GeneralCategory::FinalPunctuation
                    | GeneralCategory::OtherPunctuation
            )
        {
            continue;
        }
        if skip.symbols
            && matches!(
                cat,
                GeneralCategory::MathSymbol
                    | GeneralCategory::CurrencySymbol
                    | GeneralCategory::ModifierSymbol
                    | GeneralCategory::OtherSymbol
            )
        {
            continue;
        }
        if skip.narrow && ch.is_ascii() {
            continue;
        }
        return false;
    }
    saw_char
}

/// Clean-room automatic hyphenation candidate byte offsets inside one word.
///
/// Spec: CSS Text 3 §5.4 and CSS Text 4 §5.5 (`hyphenate-limit-chars`).
/// Returns ascending UTF-8 byte offsets where a hyphen may be inserted.
/// Respects `min_word`, `min_before`, and `min_after` in Unicode scalar counts.
#[must_use]
pub fn auto_hyphenate_points(
    word: &str,
    min_word: usize,
    min_before: usize,
    min_after: usize,
) -> Vec<usize> {
    let chars: Vec<(usize, char)> = word.char_indices().collect();
    let len = chars.len();
    if len < min_word
        || min_before + min_after > len
        || !chars.iter().all(|(_, c)| c.is_ascii_alphabetic())
    {
        return Vec::new();
    }
    let lower: Vec<u8> = chars
        .iter()
        .map(|(_, c)| c.to_ascii_lowercase() as u8)
        .collect();
    let is_vowel = |b: u8| matches!(b, b'a' | b'e' | b'i' | b'o' | b'u' | b'y');
    let mut points = Vec::new();
    let mut push_if_valid = |char_idx: usize| {
        if char_idx >= min_before
            && len.saturating_sub(char_idx) >= min_after
            && char_idx > 0
            && char_idx < len
            && !points.contains(&chars[char_idx].0)
        {
            points.push(chars[char_idx].0);
        }
    };
    let word_lower: String = lower.iter().map(|b| char::from(*b)).collect();
    for prefix in [
        "inter", "trans", "under", "super", "multi", "micro", "macro", "hyper", "pre", "pro",
        "non", "sub", "mis", "dis", "un", "re", "de",
    ] {
        if word_lower.starts_with(prefix) && len > prefix.len() + 2 {
            push_if_valid(prefix.len());
            break;
        }
    }
    for suffix in [
        "ation", "ition", "ement", "ment", "ness", "able", "ible", "tion", "sion", "ence", "ance",
        "less", "ship", "ing", "ity", "ous", "ful", "ize", "ise", "ers", "est", "ly",
    ] {
        if word_lower.ends_with(suffix) && len > suffix.len() + 2 {
            push_if_valid(len - suffix.len());
            break;
        }
    }
    // Split between doubled consonants (e.g. "hap-py") or VC-CV boundaries.
    for i in 1..len.saturating_sub(1) {
        let prev = lower[i - 1];
        let cur = lower[i];
        let next = lower[i + 1];
        let double_cons = cur == next && !is_vowel(cur);
        let vccv = i + 2 < len
            && is_vowel(prev)
            && !is_vowel(cur)
            && !is_vowel(next)
            && is_vowel(lower[i + 2]);
        if double_cons || vccv {
            push_if_valid(i + 1);
        }
    }
    points.sort_unstable();
    points
}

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

/// Multi-scalar emoji sequence kind of one extended grapheme cluster.
///
/// Spec: UAX #29 GB9, GB11, GB12/GB13 (a variation selector, ZWJ, modifier,
/// keycap, tag, or regional-indicator pair stays in one cluster); UTS #51
/// §1.4.4/§2.4 (emoji ZWJ, flag, modifier, keycap, tag, and variation
/// sequences). Segmentation itself is `ICU4X`; this classification names the
/// sequence the segmentation produced so shaping can keep it atomic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum EmojiClusterKind {
    /// No multi-scalar emoji sequence: ordinary text or a lone symbol.
    #[default]
    Text,
    /// An emoji ZWJ sequence (UTS #51 ED-15), such as a family emoji.
    ZwjSequence,
    /// A pair of regional indicators, i.e. a flag (UTS #51 ED-14).
    FlagSequence,
    /// An emoji modifier sequence with a skin tone (UTS #51 ED-13).
    ModifierSequence,
    /// A keycap sequence (UTS #51 ED-9).
    KeycapSequence,
    /// A tag sequence, i.e. a subdivision flag (UTS #51 ED-14a).
    TagSequence,
    /// A variation sequence with VS15/VS16 or a supplementary selector
    /// (UTS #51 §2.4 presentation sequences).
    PresentationSequence,
}

/// One extended grapheme cluster with its byte range and emoji sequence kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct GraphemeCluster {
    /// Start byte in the paragraph.
    pub start: usize,
    /// End byte in the paragraph.
    pub end: usize,
    /// Emoji sequence kind of the cluster.
    pub emoji: EmojiClusterKind,
}

impl GraphemeCluster {
    /// The cluster is a multi-scalar emoji sequence rather than plain text.
    #[must_use]
    pub(crate) fn is_emoji_sequence(self) -> bool {
        self.emoji != EmojiClusterKind::Text
    }
}

/// Extended grapheme clusters of `text`, in logical order.
///
/// Every cluster is a single typographic character unit: an emoji ZWJ
/// sequence, a regional-indicator flag, an emoji modifier, a keycap, a tag
/// sequence, or a base plus its combining marks and variation selectors.
#[must_use]
pub(crate) fn grapheme_clusters(text: &str) -> Vec<GraphemeCluster> {
    let segmenter = GraphemeClusterSegmenter::new();
    let mut clusters = Vec::new();
    let mut start = 0;
    for end in segmenter.segment_str(text).filter(|offset| *offset != 0) {
        clusters.push(GraphemeCluster {
            start,
            end,
            emoji: emoji_cluster_kind(&text[start..end]),
        });
        start = end;
    }
    clusters
}

/// Grapheme cluster boundaries as byte offsets, including 0 and `text.len()`.
#[cfg(test)]
#[must_use]
fn grapheme_boundaries(text: &str) -> Vec<usize> {
    let mut boundaries: Vec<usize> = grapheme_clusters(text)
        .into_iter()
        .map(|cluster| cluster.start)
        .collect();
    boundaries.push(text.len());
    boundaries
}

/// Names the multi-scalar emoji sequence the cluster contains, if any.
fn emoji_cluster_kind(slice: &str) -> EmojiClusterKind {
    let mut zwj = false;
    let mut tag = false;
    let mut keycap = false;
    let mut modifier = false;
    let mut variation = false;
    let mut regional = 0_usize;
    for ch in slice.chars() {
        match ch {
            '\u{200D}' => zwj = true,
            '\u{20E3}' => keycap = true,
            '\u{FE00}'..='\u{FE0F}' | '\u{E0100}'..='\u{E01EF}' => variation = true,
            '\u{E0020}'..='\u{E007F}' => tag = true,
            '\u{1F3FB}'..='\u{1F3FF}' => modifier = true,
            '\u{1F1E6}'..='\u{1F1FF}' => regional += 1,
            _ => {}
        }
    }
    if zwj {
        EmojiClusterKind::ZwjSequence
    } else if tag {
        EmojiClusterKind::TagSequence
    } else if keycap {
        EmojiClusterKind::KeycapSequence
    } else if regional >= 2 {
        EmojiClusterKind::FlagSequence
    } else if modifier {
        EmojiClusterKind::ModifierSequence
    } else if variation {
        EmojiClusterKind::PresentationSequence
    } else {
        EmojiClusterKind::Text
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BreakPoint, EmojiClusterKind, LineBreakRule, WordBreak, WrapOptions, grapheme_boundaries,
        grapheme_clusters, line_break_opportunities, line_breaks,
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
    fn grapheme_clusters_name_every_emoji_sequence() {
        let cases: [(&str, EmojiClusterKind); 7] = [
            // ZWJ family: four pictographs joined by U+200D (UTS #51 ED-15).
            (
                "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466}",
                EmojiClusterKind::ZwjSequence,
            ),
            // Thumbs up plus the medium skin tone modifier (ED-13).
            ("\u{1F44D}\u{1F3FD}", EmojiClusterKind::ModifierSequence),
            // Regional-indicator pair (ED-14).
            ("\u{1F1FA}\u{1F1F8}", EmojiClusterKind::FlagSequence),
            // Keycap sequence `1` + VS16 + U+20E3 (ED-9).
            ("1\u{FE0F}\u{20E3}", EmojiClusterKind::KeycapSequence),
            // Subdivision flag: black flag plus tag characters (ED-14a).
            (
                "\u{1F3F4}\u{E0067}\u{E0062}\u{E0073}\u{E0063}\u{E0074}\u{E007F}",
                EmojiClusterKind::TagSequence,
            ),
            // Text symbol plus VS16 selects an emoji presentation.
            ("\u{00A9}\u{FE0F}", EmojiClusterKind::PresentationSequence),
            // Base plus a combining mark is ordinary text, not an emoji unit.
            ("a\u{0301}", EmojiClusterKind::Text),
        ];
        for (text, kind) in cases {
            let clusters = grapheme_clusters(text);
            assert_eq!(clusters.len(), 1, "{text:?}");
            assert_eq!(
                (clusters[0].start, clusters[0].end),
                (0, text.len()),
                "{text:?}"
            );
            assert_eq!(clusters[0].emoji, kind, "{text:?}");
        }
        let lone = grapheme_clusters("\u{1F600}");
        assert_eq!(lone.len(), 1);
        assert_eq!(lone[0].emoji, EmojiClusterKind::Text);
        assert!(!lone[0].is_emoji_sequence());
    }

    #[test]
    fn regional_indicators_pair_from_the_start_of_the_run() {
        // GB12/GB13 bind RI in pairs, so the third indicator starts a new
        // cluster and is not a flag sequence on its own.
        let clusters = grapheme_clusters("\u{1F1FA}\u{1F1F8}\u{1F1E6}");
        assert_eq!(
            clusters
                .iter()
                .map(|cluster| (cluster.start, cluster.end, cluster.emoji))
                .collect::<Vec<_>>(),
            vec![
                (0, 8, EmojiClusterKind::FlagSequence),
                (8, 12, EmojiClusterKind::Text),
            ]
        );
    }

    #[test]
    fn emoji_clusters_cover_every_byte_in_order() {
        let text = "a\u{1F1FA}\u{1F1F8}\u{00A9}\u{FE0F}\u{1F44D}\u{1F3FD}b";
        let clusters = grapheme_clusters(text);
        assert_eq!(clusters.first().map(|cluster| cluster.start), Some(0));
        assert_eq!(clusters.last().map(|cluster| cluster.end), Some(text.len()));
        for pair in clusters.windows(2) {
            assert_eq!(pair[0].end, pair[1].start);
        }
        assert_eq!(grapheme_boundaries(text), {
            let mut offsets: Vec<usize> = clusters.iter().map(|cluster| cluster.start).collect();
            offsets.push(text.len());
            offsets
        });
    }

    #[test]
    fn line_break_never_splits_an_emoji_cluster() {
        let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466}";
        let text = format!("a{family}\u{1F1FA}\u{1F1F8}\u{1F44D}\u{1F3FD}1\u{FE0F}\u{20E3}b");
        let clusters = grapheme_clusters(&text);
        for line_break in [
            LineBreakRule::Auto,
            LineBreakRule::Normal,
            LineBreakRule::Loose,
            LineBreakRule::Strict,
            LineBreakRule::Anywhere,
        ] {
            for word_break in [WordBreak::Normal, WordBreak::BreakAll, WordBreak::KeepAll] {
                let options = WrapOptions::new(line_break, word_break);
                for point in line_breaks(&text, options) {
                    assert!(
                        !clusters
                            .iter()
                            .any(|cluster| point.offset > cluster.start
                                && point.offset < cluster.end),
                        "{line_break:?}/{word_break:?} split at {}",
                        point.offset
                    );
                }
            }
        }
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

    #[test]
    fn autospace_inserts_eighth_em_between_ideograph_and_alpha_or_digit() {
        use super::{AutospaceOptions, autospace_between_em};
        let normal = AutospaceOptions::default();
        assert!((autospace_between_em('国', 'A', normal) - 0.125).abs() < 1e-12);
        assert!((autospace_between_em('A', '国', normal) - 0.125).abs() < 1e-12);
        assert!((autospace_between_em('国', '1', normal) - 0.125).abs() < 1e-12);
        assert_eq!(autospace_between_em('A', 'B', normal), 0.0);
        assert_eq!(autospace_between_em('国', '語', normal), 0.0);
        assert_eq!(autospace_between_em('国', 'A', AutospaceOptions::NONE), 0.0);
        assert_eq!(autospace_between_em('国', '。', normal), 0.0);
        let punct = AutospaceOptions {
            punctuation: true,
            ..AutospaceOptions::NONE
        };
        assert!((autospace_between_em('国', '(', punct) - 0.125).abs() < 1e-12);
    }

    #[test]
    fn soft_hyphen_and_auto_hyphenate_respect_limits() {
        use super::{auto_hyphenate_points, is_soft_hyphen};
        assert!(is_soft_hyphen('\u{00AD}'));
        assert!(!is_soft_hyphen('-'));
        assert_eq!(auto_hyphenate_points("cat", 5, 2, 2), Vec::<usize>::new());
        let pts = auto_hyphenate_points("implementation", 5, 2, 2);
        assert_ne!(pts.len(), 0);
        assert!(
            pts.iter()
                .all(|&p| p >= 2 && p <= "implementation".len() - 2)
        );
        let strict = auto_hyphenate_points("happy", 5, 3, 3);
        assert_eq!(strict, Vec::<usize>::new());
        let relaxed = auto_hyphenate_points("happy", 5, 2, 2);
        assert!(relaxed.contains(&3));
    }

    #[test]
    fn emphasis_skip_filters_spaces_punctuation_and_narrow() {
        use super::{EmphasisSkip, should_skip_emphasis};
        let default = EmphasisSkip::default();
        assert!(should_skip_emphasis(" ", default));
        assert!(should_skip_emphasis("。", default));
        assert!(!should_skip_emphasis("試", default));
        assert!(!should_skip_emphasis("A", default));
        let narrow = EmphasisSkip {
            narrow: true,
            ..default
        };
        assert!(should_skip_emphasis("A", narrow));
        assert!(!should_skip_emphasis("試", narrow));
    }
}
