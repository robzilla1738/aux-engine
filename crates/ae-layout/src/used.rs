#![forbid(unsafe_code)]

//! Used values for block and inline formatting.
//!
//! Spec: CSS 2.2 §8.3, §9.4, §9.7, §10.2–§10.5; CSS Backgrounds 3 §3.4
//! (`border-style: none` forces a used border width of 0); CSS Fonts 4 §2;
//! CSS Text 3 §3–§5; CSS Display 3 §2.7. Absent longhands use
//! [`ae_style::computed::initial_value`] when that table has one. `max-width`
//! and `max-height` are stored there as `auto`; CSS initial is `none`, so
//! `auto` is treated as no cap.

use std::collections::BTreeMap;
use std::sync::Arc;

use ae_css::shape::{ShapeBox, ShapeOutside, parse_shape_outside};
use ae_css::{ComponentValue, LengthPercentage, LengthUnit, Token, ValueContext};
use ae_style::computed::{ComputedStyle, PropertyValue, initial_value};
use ae_style::is_inherited_property;
use ae_text::{BaseDirection, CaseTransform, FontQuery, UnicodeBidi};

use crate::cache::LayoutCache;
use crate::error::LayoutError;
use crate::exclusion::{Clear, FloatSide};

/// Parent font and containing-block direction facts needed by children.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Inherited {
    pub font_size: f64,
    pub font_weight: u16,
    pub root_font_size: f64,
    pub is_root: bool,
    pub direction: BaseDirection,
}

impl Inherited {
    pub(crate) fn root() -> Self {
        Self {
            font_size: 16.0,
            font_weight: 400,
            root_font_size: 16.0,
            is_root: true,
            direction: BaseDirection::Ltr,
        }
    }

    pub(crate) fn detached() -> Self {
        Self {
            font_size: 16.0,
            font_weight: 400,
            root_font_size: 16.0,
            is_root: false,
            direction: BaseDirection::Ltr,
        }
    }

    pub(crate) fn child(self, style: &UsedStyle) -> Self {
        Self {
            font_size: style.font.size_px,
            font_weight: style.font.weight,
            root_font_size: if self.is_root {
                style.root_font_size
            } else {
                self.root_font_size
            },
            is_root: false,
            direction: style.direction,
        }
    }
}

/// Box role for blockification (CSS Display 3 §2.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Role {
    Root,
    InFlow,
    Float,
    Anonymous,
    FlexItem,
    GridItem,
    TableCell,
    /// A table caption laid out as a block box outside the table grid border.
    Caption,
    /// An atomic inline: `inline-block`, `inline-flex`, `inline-grid`, or `inline-table`.
    Atomic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Display {
    None,
    Block,
    Inline,
    InlineBlock,
    FlowRoot,
    Flex,
    InlineFlex,
    Grid,
    InlineGrid,
    Table,
    InlineTable,
    TableRow,
    TableRowGroup,
    TableHeaderGroup,
    TableFooterGroup,
    TableCell,
    TableCaption,
    TableColumn,
    TableColumnGroup,
    /// A ruby container. Its bases and annotations are laid out as one box.
    Ruby,
    RubyBase,
    RubyText,
    RubyBaseContainer,
    RubyTextContainer,
    /// An inline-level `MathML` container (`display: math`). Atomic on a line.
    Math,
    /// A block-level `MathML` container (`display: block math` / `inline math` blockified).
    BlockMath,
}

/// `container-type` values that establish a size query container.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ContainerKind {
    Size,
    InlineSize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BoxSizing {
    ContentBox,
    BorderBox,
}

/// CSS `text-wrap-style` values (CSS Text 4 §5.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum TextWrapStyle {
    #[default]
    Auto,
    Balance,
    Pretty,
    Stable,
}

/// CSS `hyphens` values (CSS Text 3 §5.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Hyphens {
    None,
    #[default]
    Manual,
    Auto,
}

/// CSS `hyphenate-limit-chars` values (CSS Text 4 §5.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HyphenateLimitChars {
    pub word: usize,
    pub before: usize,
    pub after: usize,
}

impl Default for HyphenateLimitChars {
    fn default() -> Self {
        Self {
            word: 5,
            before: 2,
            after: 2,
        }
    }
}

/// CSS `initial-letter` specification (CSS Inline 3 §2).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct InitialLetter {
    pub size: f64,
    pub sink: usize,
}

/// CSS `block-ellipsis` values (CSS Overflow 4 §4).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) enum BlockEllipsis {
    #[default]
    None,
    Ellipsis,
    String(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WhiteSpace {
    Normal,
    Nowrap,
    Pre,
    PreWrap,
    PreLine,
    BreakSpaces,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WordBreak {
    Normal,
    BreakAll,
    KeepAll,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OverflowWrap {
    Normal,
    Anywhere,
    BreakWord,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TextAlign {
    Start,
    End,
    Left,
    Right,
    Center,
    /// Spec: CSS Text 3 §7.3 — expand the line's word separators to fill the
    /// line box, except on the last line of a block or before a forced break.
    Justify,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BreakMode {
    Auto,
    Avoid,
    Forced,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OverflowAxes {
    Visible,
    NotVisible,
}

/// `column-fill` for a multicol container.
///
/// Spec: CSS Multicol 1 §4. Initial value is `balance`. `balance-all` is rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ColumnFill {
    Balance,
    Auto,
}

/// Specified `column-count` and `column-width`.
///
/// `None` means `auto`. A container is a multicol when either is set.
/// Spec: CSS Multicol 1 §3.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ColumnSpec {
    pub count: Option<u32>,
    pub width: Option<f64>,
    pub fill: ColumnFill,
}

impl ColumnSpec {
    /// Either longhand is not `auto`, so the box is a multicol container.
    pub(crate) fn is_container(self) -> bool {
        self.count.is_some() || self.width.is_some()
    }
}

/// A length that still needs a percentage basis, or a keyword.
#[derive(Debug, Clone)]
pub(crate) enum Specified {
    Auto,
    None,
    MinContent,
    MaxContent,
    FitContent,
    Length(LengthPercentage),
}

#[derive(Debug, Clone)]
pub(crate) struct Edges<T> {
    pub top: T,
    pub right: T,
    pub bottom: T,
    pub left: T,
}

impl Edges<f64> {
    pub(crate) fn horizontal(&self) -> f64 {
        self.left + self.right
    }

    pub(crate) fn vertical(&self) -> f64 {
        self.top + self.bottom
    }
}

/// A margin edge with `auto` kept distinct from a definite zero.
///
/// Formatting contexts resolve the `auto` part themselves: block, flex, and
/// grid assign different meanings to it. `fixed` is the used definite length,
/// or zero when the edge is `auto`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct UsedMargin {
    pub fixed: f64,
    pub auto: bool,
}

impl UsedMargin {
    pub(crate) fn with_auto_share(self, share: f64) -> f64 {
        self.fixed + if self.auto { share } else { 0.0 }
    }
}

/// CSS `position` values this formatter lays out.
///
/// Spec: CSS 2.2 §9.3.1, §9.6, §9.7 and CSS Position 3 sticky offsets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Position {
    Static,
    Relative,
    Absolute,
    Fixed,
    /// In-flow, then shifted against the nearest scrollport and clamped to the containing block.
    Sticky,
}

impl Position {
    /// Out-of-flow boxes: `absolute` and its subset `fixed`.
    ///
    /// Spec: CSS 2.2 §9.6 and §9.6.1.
    pub(crate) fn is_out_of_flow(self) -> bool {
        matches!(self, Self::Absolute | Self::Fixed)
    }
}

/// Resolved style the formatters actually read. Not a second computed-style type.
#[derive(Debug, Clone)]
pub(crate) struct UsedStyle {
    pub display: Display,
    pub position: Position,
    pub float_side: Option<FloatSide>,
    pub clear: Clear,
    pub direction: BaseDirection,
    pub box_sizing: BoxSizing,
    pub width: Specified,
    pub height: Specified,
    pub aspect_ratio: Option<f64>,
    pub min_width: Specified,
    pub max_width: Specified,
    pub min_height: Specified,
    pub max_height: Specified,
    pub margin: Edges<Specified>,
    pub padding: Edges<LengthPercentage>,
    pub border: Edges<f64>,
    pub font: FontQuery,
    pub features: BTreeMap<[u8; 4], u32>,
    pub font_size: f64,
    pub root_font_size: f64,
    pub line_height: Option<f64>,
    pub white_space: WhiteSpace,
    pub word_break: WordBreak,
    pub overflow_wrap: OverflowWrap,
    pub text_align: TextAlign,
    pub text_transform: Option<CaseTransform>,
    pub letter_spacing: f64,
    pub word_spacing: f64,
    pub text_indent: LengthPercentage,
    pub inset: Edges<Specified>,
    pub overflow: OverflowAxes,
    pub break_before: BreakMode,
    pub break_after: BreakMode,
    pub break_inside: BreakMode,
    /// Minimum line boxes left before a fragmentation break.
    ///
    /// Spec: CSS Fragmentation 3 §3.3 (`orphans`, `widows`): inherited positive
    /// integers, initial 2.
    pub orphans: usize,
    /// Minimum line boxes left after a fragmentation break.
    pub widows: usize,
    pub tab_size: f64,
    pub container: Option<ContainerKind>,
    pub container_names: Vec<String>,
    pub columns: ColumnSpec,
    /// Parsed `shape-outside` value (CSS Shapes Level 1 §6.1).
    pub shape_outside: ShapeOutside,
    /// Unresolved `shape-margin`; percentages refer to the containing block's
    /// inline size (CSS Shapes Level 1 §6.3).
    pub shape_margin: LengthPercentage,
    /// Alpha threshold for `shape-outside` images (CSS Shapes Level 1 §6.2).
    pub shape_image_threshold: f64,
    pub text_wrap_style: TextWrapStyle,
    pub hyphens: Hyphens,
    pub hyphenate_character: String,
    pub hyphenate_limit_chars: HyphenateLimitChars,
    pub hyphenate_limit_lines: Option<usize>,
    pub text_autospace: ae_text::AutospaceOptions,
    pub initial_letter: Option<InitialLetter>,
    pub line_clamp: Option<usize>,
    pub block_ellipsis: BlockEllipsis,
    /// What `text-emphasis-skip` leaves unmarked, when the text has marks at
    /// all.
    pub emphasis_skip: Option<(bool, bool, bool, bool)>,
    pub is_vertical: bool,
}

pub(crate) fn resolve_cached(
    style: &ComputedStyle,
    inherited: &Inherited,
    cache: Option<&LayoutCache>,
) -> Result<Arc<UsedStyle>, LayoutError> {
    match cache {
        Some(cache) => cache.resolve_used(style, inherited),
        None => Ok(Arc::new(resolve(style, inherited)?)),
    }
}

pub(crate) fn resolve(
    style: &ComputedStyle,
    inherited: &Inherited,
) -> Result<UsedStyle, LayoutError> {
    resolve_with_fonts(style, inherited, None)
}

fn resolve_margin_edges(style: &ComputedStyle) -> Result<Edges<Specified>, LayoutError> {
    use crate::error::or_fallback_with;
    let zero_len = || Specified::Length(LengthPercentage::Length(0.0, LengthUnit::Px));
    Ok(Edges {
        top: or_fallback_with(read_size(style, "margin-top", false), zero_len)?,
        right: or_fallback_with(read_size(style, "margin-right", false), zero_len)?,
        bottom: or_fallback_with(read_size(style, "margin-bottom", false), zero_len)?,
        left: or_fallback_with(read_size(style, "margin-left", false), zero_len)?,
    })
}

fn resolve_padding_edges(style: &ComputedStyle) -> Result<Edges<LengthPercentage>, LayoutError> {
    use crate::error::or_fallback_with;
    let zero_len = || LengthPercentage::Length(0.0, LengthUnit::Px);
    Ok(Edges {
        top: or_fallback_with(read_padding(style, "padding-top"), zero_len)?,
        right: or_fallback_with(read_padding(style, "padding-right"), zero_len)?,
        bottom: or_fallback_with(read_padding(style, "padding-bottom"), zero_len)?,
        left: or_fallback_with(read_padding(style, "padding-left"), zero_len)?,
    })
}

fn resolve_border_edges(
    style: &ComputedStyle,
    font_size: f64,
    root_font_size: f64,
) -> Result<Edges<f64>, LayoutError> {
    use crate::error::or_fallback_with;
    Ok(Edges {
        top: or_fallback_with(
            border_width(style, "top", font_size, root_font_size),
            || 0.0,
        )?,
        right: or_fallback_with(
            border_width(style, "right", font_size, root_font_size),
            || 0.0,
        )?,
        bottom: or_fallback_with(
            border_width(style, "bottom", font_size, root_font_size),
            || 0.0,
        )?,
        left: or_fallback_with(
            border_width(style, "left", font_size, root_font_size),
            || 0.0,
        )?,
    })
}

fn resolve_inset_edges(style: &ComputedStyle) -> Result<Edges<Specified>, LayoutError> {
    use crate::error::or_fallback_with;
    Ok(Edges {
        top: or_fallback_with(read_size(style, "top", false), || Specified::Auto)?,
        right: or_fallback_with(read_size(style, "right", false), || Specified::Auto)?,
        bottom: or_fallback_with(read_size(style, "bottom", false), || Specified::Auto)?,
        left: or_fallback_with(read_size(style, "left", false), || Specified::Auto)?,
    })
}

fn resolve_font_query(
    style: &ComputedStyle,
    inherited: &Inherited,
    font_size: f64,
) -> Result<FontQuery, LayoutError> {
    use crate::error::or_fallback_with;

    let weight = or_fallback_with(resolve_weight(style, inherited.font_weight), || {
        inherited.font_weight
    })?;
    let (italic, oblique_deg) = or_fallback_with(font_style_slant_or_err(style), || (false, None))?;
    Ok(FontQuery {
        families: font_families(style),
        weight,
        italic,
        oblique_deg,
        optical_sizing: optical_sizing(style),
        italic_oblique_fallback: !synthesis_style_oblique_only(style),
        stretch: or_fallback_with(font_stretch(style), || 100.0)?,
        size_px: font_size,
        direction: or_fallback_with(direction(style), || inherited.direction)?,
        unicode_bidi: or_fallback_with(unicode_bidi(style), || UnicodeBidi::Normal)?,
        lang: None,
        variations: font_variations(style),
    })
}

pub(crate) fn resolve_with_fonts(
    style: &ComputedStyle,
    inherited: &Inherited,
    fonts: Option<&ae_text::FontSet>,
) -> Result<UsedStyle, LayoutError> {
    use crate::error::or_fallback_with;

    reject_unimplemented(style)?;
    let font_size = or_fallback_with(resolve_font_size(style, inherited), || inherited.font_size)?;
    let root_font_size = if inherited.is_root {
        font_size
    } else {
        style.root_font_size_px.unwrap_or(inherited.root_font_size)
    };
    let font = resolve_font_query(style, inherited, font_size)?;
    let zero_len = || LengthPercentage::Length(0.0, LengthUnit::Px);
    let mut used = UsedStyle {
        display: or_fallback_with(display_of(style), || Display::Block)?,
        position: or_fallback_with(position_of(style), || Position::Static)?,
        float_side: or_fallback_with(float_of(style), || None)?,
        clear: or_fallback_with(clear_of(style), || Clear::None)?,
        direction: font.direction,
        box_sizing: or_fallback_with(box_sizing_of(style), || BoxSizing::ContentBox)?,
        width: or_fallback_with(read_size(style, "width", false), || Specified::Auto)?,
        height: or_fallback_with(read_size(style, "height", false), || Specified::Auto)?,
        aspect_ratio: aspect_ratio_of(style),
        min_width: or_fallback_with(read_size(style, "min-width", false), || Specified::Auto)?,
        max_width: or_fallback_with(max_size(style, "max-width"), || Specified::None)?,
        min_height: or_fallback_with(read_size(style, "min-height", false), || Specified::Auto)?,
        max_height: or_fallback_with(max_size(style, "max-height"), || Specified::None)?,
        margin: resolve_margin_edges(style)?,
        padding: resolve_padding_edges(style)?,
        border: resolve_border_edges(style, font_size, root_font_size)?,
        line_height: or_fallback_with(line_height_of(style, font_size, root_font_size), || None)?,
        white_space: or_fallback_with(white_space_of(style), || WhiteSpace::Normal)?,
        word_break: or_fallback_with(word_break_of(style), || WordBreak::Normal)?,
        overflow_wrap: or_fallback_with(overflow_wrap_of(style), || OverflowWrap::Normal)?,
        text_align: or_fallback_with(text_align_of(style), || TextAlign::Start)?,
        text_transform: or_fallback_with(text_transform_of(style), || None)?,
        letter_spacing: or_fallback_with(
            spacing(style, "letter-spacing", font_size, root_font_size),
            || 0.0,
        )?,
        word_spacing: or_fallback_with(
            spacing(style, "word-spacing", font_size, root_font_size),
            || 0.0,
        )?,
        text_indent: or_fallback_with(read_padding(style, "text-indent"), zero_len)?,
        inset: resolve_inset_edges(style)?,
        overflow: or_fallback_with(overflow_of(style), || OverflowAxes::Visible)?,
        break_before: or_fallback_with(
            break_mode(style, "break-before", "page-break-before"),
            || BreakMode::Auto,
        )?,
        break_after: or_fallback_with(
            break_mode(style, "break-after", "page-break-after"),
            || BreakMode::Auto,
        )?,
        break_inside: or_fallback_with(
            break_mode(style, "break-inside", "page-break-inside"),
            || BreakMode::Auto,
        )?,
        orphans: or_fallback_with(line_count(style, "orphans"), || 2)?,
        widows: or_fallback_with(line_count(style, "widows"), || 2)?,
        tab_size: or_fallback_with(tab_size_of(style, font_size, root_font_size), || 8.0)?,
        container: or_fallback_with(container_kind_of(style), || None)?,
        container_names: or_fallback_with(container_names_of(style), Vec::new)?,
        columns: or_fallback_with(columns_of(style, font_size, root_font_size), || {
            ColumnSpec {
                count: None,
                width: None,
                fill: ColumnFill::Balance,
            }
        })?,
        shape_outside: or_fallback_with(shape_outside_of(style), || ShapeOutside::None)?,
        shape_margin: or_fallback_with(shape_margin_of(style), zero_len)?,
        shape_image_threshold: shape_image_threshold_of(style),
        text_wrap_style: text_wrap_style_of(style),
        hyphens: hyphens_of(style),
        hyphenate_character: hyphenate_character_of(style),
        hyphenate_limit_chars: hyphenate_limit_chars_of(style),
        hyphenate_limit_lines: hyphenate_limit_lines_of(style),
        text_autospace: text_autospace_of(style),
        initial_letter: initial_letter_of(style),
        line_clamp: line_clamp_of(style),
        block_ellipsis: block_ellipsis_of(style),
        emphasis_skip: (style.get("text-emphasis-style").is_some()
            || style.get("text-emphasis").is_some())
        .then(|| emphasis_skip_of(style)),
        is_vertical: is_vertical_writing_mode(style),
        font,
        features: or_fallback_with(font_features(style), BTreeMap::new)?,
        font_size,
        root_font_size,
    };
    if let Some(fonts) = fonts {
        absolutize_used_ch(&mut used, fonts);
    }
    Ok(used)
}

fn specified_contains_ch(spec: &Specified) -> bool {
    matches!(spec, Specified::Length(length) if length.contains_ch())
}

fn absolutize_spec_ch(spec: &mut Specified, ch_px: f64) {
    if let Specified::Length(length) = spec
        && length.contains_ch()
    {
        *length = length.absolutize_ch(ch_px);
    }
}

/// Resolves `ch` units in `used` against the element's matched font `'0'` glyph
/// advance (CSS Values 4 §6.1.1). Only queries `fonts` when at least one length
/// actually contains `ch`.
fn absolutize_used_ch(used: &mut UsedStyle, fonts: &ae_text::FontSet) {
    let any_ch = specified_contains_ch(&used.width)
        || specified_contains_ch(&used.height)
        || specified_contains_ch(&used.min_width)
        || specified_contains_ch(&used.max_width)
        || specified_contains_ch(&used.min_height)
        || specified_contains_ch(&used.max_height)
        || specified_contains_ch(&used.margin.top)
        || specified_contains_ch(&used.margin.right)
        || specified_contains_ch(&used.margin.bottom)
        || specified_contains_ch(&used.margin.left)
        || specified_contains_ch(&used.inset.top)
        || specified_contains_ch(&used.inset.right)
        || specified_contains_ch(&used.inset.bottom)
        || specified_contains_ch(&used.inset.left)
        || used.padding.top.contains_ch()
        || used.padding.right.contains_ch()
        || used.padding.bottom.contains_ch()
        || used.padding.left.contains_ch()
        || used.text_indent.contains_ch();
    if !any_ch {
        return;
    }
    let Some(ch_px) = fonts.ch_advance_px(&used.font, used.font_size) else {
        return;
    };
    absolutize_spec_ch(&mut used.width, ch_px);
    absolutize_spec_ch(&mut used.height, ch_px);
    absolutize_spec_ch(&mut used.min_width, ch_px);
    absolutize_spec_ch(&mut used.max_width, ch_px);
    absolutize_spec_ch(&mut used.min_height, ch_px);
    absolutize_spec_ch(&mut used.max_height, ch_px);
    absolutize_spec_ch(&mut used.margin.top, ch_px);
    absolutize_spec_ch(&mut used.margin.right, ch_px);
    absolutize_spec_ch(&mut used.margin.bottom, ch_px);
    absolutize_spec_ch(&mut used.margin.left, ch_px);
    absolutize_spec_ch(&mut used.inset.top, ch_px);
    absolutize_spec_ch(&mut used.inset.right, ch_px);
    absolutize_spec_ch(&mut used.inset.bottom, ch_px);
    absolutize_spec_ch(&mut used.inset.left, ch_px);
    if used.padding.top.contains_ch() {
        used.padding.top = used.padding.top.absolutize_ch(ch_px);
    }
    if used.padding.right.contains_ch() {
        used.padding.right = used.padding.right.absolutize_ch(ch_px);
    }
    if used.padding.bottom.contains_ch() {
        used.padding.bottom = used.padding.bottom.absolutize_ch(ch_px);
    }
    if used.padding.left.contains_ch() {
        used.padding.left = used.padding.left.absolutize_ch(ch_px);
    }
    if used.text_indent.contains_ch() {
        used.text_indent = used.text_indent.absolutize_ch(ch_px);
    }
}

pub(crate) fn blockify(display: Display, role: Role) -> Display {
    let forced = matches!(
        role,
        Role::Root
            | Role::Float
            | Role::FlexItem
            | Role::GridItem
            | Role::TableCell
            | Role::Caption
            | Role::Atomic
    );
    if !forced {
        return display;
    }
    match display {
        Display::InlineFlex => Display::Flex,
        Display::InlineGrid => Display::Grid,
        Display::InlineTable => Display::Table,
        // Spec: MathML Core §2.2 — an inline-level math container blockifies to
        // `block math` in every block-level role.
        Display::Math => Display::BlockMath,
        Display::Inline
        | Display::InlineBlock
        | Display::TableRow
        | Display::TableRowGroup
        | Display::TableHeaderGroup
        | Display::TableFooterGroup
        | Display::TableCell
        | Display::TableCaption
        | Display::TableColumn
        | Display::TableColumnGroup
        | Display::Ruby
        | Display::RubyBase
        | Display::RubyText
        | Display::RubyBaseContainer
        | Display::RubyTextContainer => Display::Block,
        other => other,
    }
}

pub(crate) fn is_block_level(display: Display) -> bool {
    matches!(
        display,
        Display::Block
            | Display::FlowRoot
            | Display::Flex
            | Display::Grid
            | Display::Table
            | Display::TableRow
            | Display::TableRowGroup
            | Display::TableHeaderGroup
            | Display::TableFooterGroup
            | Display::TableCell
            | Display::TableCaption
            | Display::TableColumn
            | Display::TableColumnGroup
            | Display::BlockMath
    )
}

pub(crate) fn is_atomic_inline(display: Display) -> bool {
    matches!(
        display,
        Display::InlineBlock
            | Display::InlineFlex
            | Display::InlineGrid
            | Display::InlineTable
            | Display::Math
    )
}

pub(crate) fn is_table_internal(display: Display) -> bool {
    matches!(
        display,
        Display::TableRow
            | Display::TableRowGroup
            | Display::TableHeaderGroup
            | Display::TableFooterGroup
            | Display::TableCell
            | Display::TableCaption
            | Display::TableColumn
            | Display::TableColumnGroup
    )
}

pub(crate) fn establishes_bfc(style: &UsedStyle, role: Role) -> bool {
    matches!(
        role,
        Role::Root
            | Role::Float
            | Role::FlexItem
            | Role::GridItem
            | Role::TableCell
            | Role::Caption
            | Role::Atomic
    ) || matches!(
        style.display,
        Display::FlowRoot | Display::InlineBlock | Display::Flex | Display::Grid | Display::Table
    ) || style.float_side.is_some()
        || style.position.is_out_of_flow()
        || style.overflow == OverflowAxes::NotVisible
        || style.columns.is_container()
}

/// Anonymous block (CSS 2.2 §9.2.1.1): inherited longhands, initial box edges.
pub(crate) fn anonymous_style(parent: &ComputedStyle) -> ComputedStyle {
    anonymous_box(parent, "block")
}

/// Anonymous table (CSS 2.2 §17.2.1).
///
/// Anonymous tables inherit `border-spacing` without matching HTML table rules.
pub(crate) fn anonymous_table_style(parent: &ComputedStyle) -> ComputedStyle {
    anonymous_box(parent, "table")
}

fn anonymous_box(parent: &ComputedStyle, display: &str) -> ComputedStyle {
    let mut properties = ae_style::PropertyMap::default();
    for (name, value) in &parent.properties {
        if is_inherited_property(name) {
            properties.insert(name, value.clone());
        }
    }
    let keyword = |map: &mut ae_style::PropertyMap, name: &str, value: &str| {
        map.insert(name, PropertyValue::Keyword(value.to_owned()));
    };
    keyword(&mut properties, "display", display);
    keyword(&mut properties, "float", "none");
    keyword(&mut properties, "clear", "none");
    keyword(&mut properties, "position", "static");
    keyword(&mut properties, "width", "auto");
    keyword(&mut properties, "height", "auto");
    let zero = PropertyValue::LengthPercentage(zero_len());
    for side in ["top", "right", "bottom", "left"] {
        properties.insert(format!("margin-{side}"), zero.clone());
        properties.insert(format!("padding-{side}"), zero.clone());
        properties.insert(format!("border-{side}-width"), zero.clone());
        keyword(&mut properties, &format!("border-{side}-style"), "none");
    }
    ComputedStyle {
        properties,
        had_invalid_var: false,
        viewport_width: parent.viewport_width,
        viewport_height: parent.viewport_height,
        ..ComputedStyle::default()
    }
}

pub(crate) fn value_context(
    font_size: f64,
    root_font_size: f64,
    basis: Option<f64>,
) -> ValueContext {
    ValueContext {
        font_size,
        root_font_size,
        line_height: font_size * 1.2,
        root_line_height: root_font_size * 1.2,
        percentage_basis: basis,
        ..ValueContext::default()
    }
}

pub(crate) fn value_context_for(
    style: &ComputedStyle,
    font_size: f64,
    root_font_size: f64,
    basis: Option<f64>,
) -> ValueContext {
    let mut ctx = match (style.viewport_width, style.viewport_height) {
        (Some(w), Some(h)) if w > 0.0 && h > 0.0 => ValueContext::with_viewport(w, h),
        _ => ValueContext::default(),
    };
    ctx.font_size = font_size;
    ctx.root_font_size = root_font_size;
    ctx.line_height = font_size * 1.2;
    ctx.root_line_height = root_font_size * 1.2;
    ctx.percentage_basis = basis;
    ctx
}

pub(crate) fn resolve_length_for(
    style: &ComputedStyle,
    length: &LengthPercentage,
    font_size: f64,
    root_font_size: f64,
    basis: Option<f64>,
) -> Option<f64> {
    length.resolve(&value_context_for(style, font_size, root_font_size, basis))
}

pub(crate) fn absolutize_specified(style: &ComputedStyle, spec: Specified) -> Specified {
    let (Some(w), Some(h)) = (style.viewport_width, style.viewport_height) else {
        return spec;
    };
    if !(w > 0.0 && h > 0.0) {
        return spec;
    }
    match spec {
        Specified::Length(length) => {
            Specified::Length(length.absolutize_viewport(&ValueContext::with_viewport(w, h)))
        }
        other => other,
    }
}

pub(crate) fn resolve_length(
    length: &LengthPercentage,
    font_size: f64,
    root_font_size: f64,
    basis: Option<f64>,
) -> Option<f64> {
    length.resolve(&value_context(font_size, root_font_size, basis))
}

pub(crate) fn resolve_specified(
    spec: &Specified,
    font_size: f64,
    root_font_size: f64,
    basis: Option<f64>,
) -> SpecifiedPx {
    match spec {
        Specified::Auto | Specified::MinContent | Specified::MaxContent | Specified::FitContent => {
            SpecifiedPx::Auto
        }
        Specified::None => SpecifiedPx::None,
        Specified::Length(length) => match resolve_length(length, font_size, root_font_size, basis)
        {
            Some(px) => SpecifiedPx::Px(px),
            None => SpecifiedPx::Auto,
        },
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum SpecifiedPx {
    Auto,
    None,
    Px(f64),
}

impl SpecifiedPx {
    pub(crate) fn px(self) -> Option<f64> {
        match self {
            Self::Px(value) => Some(value),
            Self::Auto | Self::None => None,
        }
    }
}

pub(crate) fn padding_px(length: &LengthPercentage, font_size: f64, root: f64, basis: f64) -> f64 {
    resolve_length(length, font_size, root, Some(basis))
        .unwrap_or(0.0)
        .max(0.0)
}

pub(crate) fn margin_px(spec: &Specified, font_size: f64, root: f64, basis: f64) -> Option<f64> {
    match resolve_specified(spec, font_size, root, Some(basis)) {
        SpecifiedPx::Px(value) => Some(value),
        SpecifiedPx::Auto | SpecifiedPx::None => None,
    }
}

pub(crate) fn margin_edge(spec: &Specified, font_size: f64, root: f64, basis: f64) -> UsedMargin {
    let auto = matches!(spec, Specified::Auto);
    UsedMargin {
        fixed: if auto {
            0.0
        } else {
            margin_px(spec, font_size, root, basis).unwrap_or(0.0)
        },
        auto,
    }
}

pub(crate) fn gap_px(
    style: &ComputedStyle,
    name: &str,
    font_size: f64,
    root: f64,
    basis: Option<f64>,
) -> Result<f64, LayoutError> {
    match style.get(name) {
        None => Ok(0.0),
        Some(PropertyValue::Keyword(keyword)) if keyword == "normal" => Ok(0.0),
        Some(PropertyValue::LengthPercentage(length)) => {
            Ok(resolve_length_for(style, length, font_size, root, basis)
                .unwrap_or(0.0)
                .max(0.0))
        }
        Some(PropertyValue::Percentage(percent)) => {
            Ok(basis.map_or(0.0, |width| (width * percent / 100.0).max(0.0)))
        }
        Some(other) => Err(LayoutError::unsupported(name, &other.serialize())),
    }
}

pub(crate) fn keyword_of(
    style: &ComputedStyle,
    name: &str,
    fallback: &str,
) -> Result<String, LayoutError> {
    keyword_or(style, name, fallback)
}

pub(crate) fn number_of(
    style: &ComputedStyle,
    name: &str,
    default: f64,
) -> Result<f64, LayoutError> {
    match style.get(name) {
        None => Ok(default),
        Some(PropertyValue::Number(value)) if value.is_finite() && *value >= 0.0 => Ok(*value),
        Some(other) => Err(LayoutError::unsupported(name, &other.serialize())),
    }
}

pub(crate) fn integer_of(
    style: &ComputedStyle,
    name: &str,
    default: i32,
) -> Result<i32, LayoutError> {
    match style.get(name) {
        None => Ok(default),
        Some(PropertyValue::Number(value)) => {
            finite_integer(*value).ok_or_else(|| LayoutError::unsupported(name, &value.to_string()))
        }
        Some(other) => Err(LayoutError::unsupported(name, &other.serialize())),
    }
}

fn finite_integer(value: f64) -> Option<i32> {
    if !value.is_finite() {
        return None;
    }
    let rounded = value.round();
    if (rounded - value).abs() > 0.01
        || !(f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&rounded)
    {
        return None;
    }
    format!("{rounded:.0}").parse().ok()
}

fn zero_len() -> LengthPercentage {
    LengthPercentage::Length(0.0, LengthUnit::Px)
}

/// Parses CSS `aspect-ratio` (`auto | <ratio> | auto && <ratio>`) as `width / height`.
///
/// Spec: CSS Box Sizing 4 §5.1 — non-positive or non-finite ratios behave as `auto`.
fn aspect_ratio_of(style: &ComputedStyle) -> Option<f64> {
    let value = style.get("aspect-ratio")?;
    match value {
        PropertyValue::Number(n) => (n.is_finite() && *n > 0.0).then_some(*n),
        PropertyValue::Tokens(tokens) => {
            let comps: Vec<&ae_css::ComponentValue> = tokens
                .iter()
                .filter(|t| {
                    !matches!(
                        t,
                        ae_css::ComponentValue::PreservedToken(
                            ae_css::tokenizer::Token::Whitespace
                        )
                    )
                })
                .collect();
            let mut slice = comps.as_slice();
            if let Some(first) = slice.first()
                && matches!(
                    first,
                    ae_css::ComponentValue::PreservedToken(ae_css::tokenizer::Token::Ident(kw))
                    if kw.eq_ignore_ascii_case("auto")
                )
            {
                slice = &slice[1..];
            } else if let Some(last) = slice.last()
                && matches!(
                    last,
                    ae_css::ComponentValue::PreservedToken(ae_css::tokenizer::Token::Ident(kw))
                    if kw.eq_ignore_ascii_case("auto")
                )
            {
                slice = &slice[..slice.len() - 1];
            }
            let ratio_number = |cv: &ae_css::ComponentValue| -> Option<f64> {
                match cv {
                    ae_css::ComponentValue::PreservedToken(ae_css::tokenizer::Token::Number {
                        value,
                        ..
                    }) => (value.is_finite() && *value > 0.0).then_some(*value),
                    ae_css::ComponentValue::Function { .. } => {
                        let (v, is_pct) = ae_css::values::resolve_math_number_or_percentage(
                            std::slice::from_ref(cv),
                        )?;
                        (!is_pct && v.is_finite() && v > 0.0).then_some(v)
                    }
                    _ => None,
                }
            };
            match slice {
                [num] => ratio_number(num),
                [
                    w,
                    ae_css::ComponentValue::PreservedToken(ae_css::tokenizer::Token::Delim('/')),
                    h,
                ] => {
                    let w = ratio_number(w)?;
                    let h = ratio_number(h)?;
                    let ratio = w / h;
                    (ratio.is_finite() && ratio > 0.0).then_some(ratio)
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn read_size(
    style: &ComputedStyle,
    name: &str,
    allow_none: bool,
) -> Result<Specified, LayoutError> {
    match style.get(name) {
        None => match initial_value(name) {
            Some(PropertyValue::Keyword(keyword)) => keyword_size(&keyword, allow_none, name),
            _ => Ok(Specified::Length(zero_len())),
        },
        Some(value) => Ok(absolutize_specified(
            style,
            specified_from(value, allow_none, name)?,
        )),
    }
}

fn max_size(style: &ComputedStyle, name: &str) -> Result<Specified, LayoutError> {
    Ok(match read_size(style, name, true)? {
        Specified::Auto => Specified::None,
        other => other,
    })
}

pub(crate) fn specified_from(
    value: &PropertyValue,
    allow_none: bool,
    name: &str,
) -> Result<Specified, LayoutError> {
    match value {
        PropertyValue::Keyword(keyword) => keyword_size(keyword, allow_none, name),
        PropertyValue::LengthPercentage(length) => Ok(Specified::Length(length.clone())),
        PropertyValue::Percentage(percent) => {
            Ok(Specified::Length(LengthPercentage::Percentage(*percent)))
        }
        PropertyValue::Number(number) if number.abs() <= f64::EPSILON => {
            Ok(Specified::Length(zero_len()))
        }
        other => Err(LayoutError::unsupported(name, &other.serialize())),
    }
}

fn keyword_size(keyword: &str, allow_none: bool, name: &str) -> Result<Specified, LayoutError> {
    let intrinsic_allowed = matches!(
        name,
        "width" | "min-width" | "max-width" | "height" | "min-height" | "max-height" | "flex-basis"
    );
    match keyword {
        "auto" => Ok(Specified::Auto),
        "none" if allow_none => Ok(Specified::None),
        // Spec: CSS Sizing 3 §4.1 — intrinsic sizing keywords.
        "min-content" if intrinsic_allowed => Ok(Specified::MinContent),
        "max-content" if intrinsic_allowed => Ok(Specified::MaxContent),
        "fit-content" if intrinsic_allowed => Ok(Specified::FitContent),
        _ => Err(LayoutError::unsupported(name, keyword)),
    }
}

fn read_padding(style: &ComputedStyle, name: &str) -> Result<LengthPercentage, LayoutError> {
    match read_size(style, name, false)? {
        Specified::Length(length) => Ok(length),
        Specified::Auto => Err(LayoutError::unsupported(name, "auto")),
        Specified::None => Err(LayoutError::unsupported(name, "none")),
        Specified::MinContent => Err(LayoutError::unsupported(name, "min-content")),
        Specified::MaxContent => Err(LayoutError::unsupported(name, "max-content")),
        Specified::FitContent => Err(LayoutError::unsupported(name, "fit-content")),
    }
}

fn border_width(
    style: &ComputedStyle,
    side: &str,
    font_size: f64,
    root: f64,
) -> Result<f64, LayoutError> {
    let style_name = format!("border-{side}-style");
    let keyword = keyword_or(style, &style_name, "none")?;
    if keyword == "none" || keyword == "hidden" {
        return Ok(0.0);
    }
    if !matches!(
        keyword.as_str(),
        "solid" | "dotted" | "dashed" | "double" | "groove" | "ridge" | "inset" | "outset"
    ) {
        return Err(LayoutError::unsupported(&style_name, &keyword));
    }
    let width_name = format!("border-{side}-width");
    match style.get(&width_name) {
        None => Ok(3.0),
        Some(PropertyValue::Keyword(keyword)) if keyword == "thin" => Ok(1.0),
        Some(PropertyValue::Keyword(keyword)) if keyword == "medium" => Ok(3.0),
        Some(PropertyValue::Keyword(keyword)) if keyword == "thick" => Ok(5.0),
        Some(PropertyValue::LengthPercentage(length)) => {
            Ok(resolve_length_for(style, length, font_size, root, None)
                .unwrap_or(3.0)
                .max(0.0))
        }
        // Spec: CSS Values 4 §5.1 — a unitless zero border width is `0px`.
        // The style layer computes it as a length; this arm keeps a direct
        // caller that stored a bare number from aborting the page.
        Some(PropertyValue::Number(number)) if number.abs() <= f64::EPSILON => Ok(0.0),
        Some(other) => Err(LayoutError::unsupported(&width_name, &other.serialize())),
    }
}

fn keyword_or(style: &ComputedStyle, name: &str, fallback: &str) -> Result<String, LayoutError> {
    match style.get(name) {
        None => Ok(match initial_value(name) {
            Some(PropertyValue::Keyword(keyword)) => keyword,
            _ => fallback.to_owned(),
        }),
        Some(PropertyValue::Keyword(keyword)) => Ok(keyword.clone()),
        Some(other) => Err(LayoutError::unsupported(name, &other.serialize())),
    }
}

fn one_keyword(
    style: &ComputedStyle,
    name: &str,
    fallback: &str,
    allowed: &[&str],
) -> Result<String, LayoutError> {
    let value = keyword_or(style, name, fallback)?;
    if allowed.contains(&value.as_str()) {
        Ok(value)
    } else {
        Err(LayoutError::unsupported(name, &value))
    }
}

fn display_of(style: &ComputedStyle) -> Result<Display, LayoutError> {
    let value = one_keyword(
        style,
        "display",
        "inline",
        &[
            "inline",
            "block",
            "list-item",
            "flow-root list-item",
            "inline-block",
            "flow-root",
            "none",
            "flex",
            "inline-flex",
            "grid",
            "inline-grid",
            "table",
            "inline-table",
            "table-row",
            "table-row-group",
            "table-header-group",
            "table-footer-group",
            "table-cell",
            "table-caption",
            "table-column",
            "table-column-group",
            "ruby",
            "ruby-base",
            "ruby-text",
            "ruby-base-container",
            "ruby-text-container",
            "math",
            "block math",
            "inline math",
        ],
    )?;
    Ok(match value.as_str() {
        "none" => Display::None,
        // Spec: CSS Lists 3 §2.1 — the principal box of a list item is a block
        // box. Outside markers are painted alongside the first line and
        // do not consume space inside the principal block.
        "block" | "list-item" => Display::Block,
        "inline-block" => Display::InlineBlock,
        "flow-root" | "flow-root list-item" => Display::FlowRoot,
        "flex" => Display::Flex,
        "inline-flex" => Display::InlineFlex,
        "grid" => Display::Grid,
        "inline-grid" => Display::InlineGrid,
        "table" => Display::Table,
        "inline-table" => Display::InlineTable,
        "table-row" => Display::TableRow,
        "table-row-group" => Display::TableRowGroup,
        "table-header-group" => Display::TableHeaderGroup,
        "table-footer-group" => Display::TableFooterGroup,
        "table-cell" => Display::TableCell,
        "table-caption" => Display::TableCaption,
        "table-column" => Display::TableColumn,
        "table-column-group" => Display::TableColumnGroup,
        "ruby" => Display::Ruby,
        "ruby-base" => Display::RubyBase,
        "ruby-text" => Display::RubyText,
        "ruby-base-container" => Display::RubyBaseContainer,
        "ruby-text-container" => Display::RubyTextContainer,
        "math" | "inline math" => Display::Math,
        "block math" => Display::BlockMath,
        _ => Display::Inline,
    })
}

fn container_kind_of(style: &ComputedStyle) -> Result<Option<ContainerKind>, LayoutError> {
    match keyword_or(style, "container-type", "normal")?.as_str() {
        "normal" | "scroll-state" => Ok(None),
        "size" => Ok(Some(ContainerKind::Size)),
        "inline-size" => Ok(Some(ContainerKind::InlineSize)),
        other => Err(LayoutError::unsupported("container-type", other)),
    }
}

fn container_names_of(style: &ComputedStyle) -> Result<Vec<String>, LayoutError> {
    let Some(value) = style.get("container-name") else {
        return Ok(Vec::new());
    };
    match value {
        PropertyValue::Keyword(keyword) if keyword == "none" => Ok(Vec::new()),
        PropertyValue::Keyword(keyword) => Ok(vec![keyword.clone()]),
        PropertyValue::Tokens(values) => {
            let mut names = Vec::new();
            for value in values {
                match value {
                    ComponentValue::PreservedToken(Token::Whitespace) => {}
                    ComponentValue::PreservedToken(Token::Ident(ident)) if ident != "none" => {
                        names.push(ident.clone());
                    }
                    other => {
                        return Err(LayoutError::unsupported(
                            "container-name",
                            &ae_css::parser::serialize_component_values(std::slice::from_ref(
                                other,
                            )),
                        ));
                    }
                }
            }
            Ok(names)
        }
        other => Err(LayoutError::unsupported(
            "container-name",
            &other.serialize(),
        )),
    }
}

fn position_of(style: &ComputedStyle) -> Result<Position, LayoutError> {
    // Spec: CSS 2.2 §9.3.1, §9.6, §9.7. `sticky` stays in flow.
    let value = one_keyword(
        style,
        "position",
        "static",
        &["static", "relative", "absolute", "fixed", "sticky"],
    )?;
    match value.as_str() {
        "relative" => Ok(Position::Relative),
        "absolute" => Ok(Position::Absolute),
        "fixed" => Ok(Position::Fixed),
        "sticky" => Ok(Position::Sticky),
        _ => Ok(Position::Static),
    }
}

fn shape_outside_of(style: &ComputedStyle) -> Result<ShapeOutside, LayoutError> {
    match style.get("shape-outside") {
        None => Ok(ShapeOutside::None),
        Some(PropertyValue::Keyword(keyword)) if keyword == "none" => Ok(ShapeOutside::None),
        Some(PropertyValue::Keyword(keyword)) => ShapeBox::from_ident(keyword)
            .map(ShapeOutside::Box)
            .ok_or_else(|| LayoutError::unsupported("shape-outside", keyword)),
        Some(PropertyValue::Tokens(tokens)) => parse_shape_outside(tokens)
            .ok_or_else(|| LayoutError::unsupported("shape-outside", "invalid tokens")),
        Some(other) => Err(LayoutError::unsupported(
            "shape-outside",
            &other.serialize(),
        )),
    }
}

fn shape_image_threshold_of(style: &ComputedStyle) -> f64 {
    match style.get("shape-image-threshold") {
        Some(PropertyValue::Number(value)) => value.clamp(0.0, 1.0),
        Some(PropertyValue::Percentage(value)) => (value / 100.0).clamp(0.0, 1.0),
        _ => 0.0,
    }
}

fn shape_margin_of(style: &ComputedStyle) -> Result<LengthPercentage, LayoutError> {
    match style.get("shape-margin") {
        None => Ok(LengthPercentage::Length(0.0, LengthUnit::Px)),
        Some(PropertyValue::LengthPercentage(length)) => Ok(length.clone()),
        Some(PropertyValue::Percentage(percent)) => Ok(LengthPercentage::Percentage(*percent)),
        Some(PropertyValue::Number(number)) if number.abs() <= f64::EPSILON => {
            Ok(LengthPercentage::Length(0.0, LengthUnit::Px))
        }
        Some(PropertyValue::Tokens(tokens)) => ae_css::shape::parse_shape_margin(tokens)
            .ok_or_else(|| LayoutError::unsupported("shape-margin", "invalid tokens")),
        Some(other) => Err(LayoutError::unsupported("shape-margin", &other.serialize())),
    }
}

fn float_of(style: &ComputedStyle) -> Result<Option<FloatSide>, LayoutError> {
    let value = one_keyword(
        style,
        "float",
        "none",
        &["none", "left", "right", "inline-start", "inline-end"],
    )?;
    let ltr = inline_direction_is_ltr(style);
    Ok(match value.as_str() {
        "left" => Some(FloatSide::Left),
        "right" => Some(FloatSide::Right),
        // Spec: CSS Logical Properties 1 §3.2 and CSS Writing Modes 4 §6.2 —
        // the inline-start and inline-end sides follow the inline base
        // direction. This float formatter is horizontal: an element in a
        // vertical writing mode still resolves the logical side to the
        // direction-selected physical side rather than refusing the page.
        "inline-start" => Some(if ltr {
            FloatSide::Left
        } else {
            FloatSide::Right
        }),
        "inline-end" => Some(if ltr {
            FloatSide::Right
        } else {
            FloatSide::Left
        }),
        _ => None,
    })
}

fn clear_of(style: &ComputedStyle) -> Result<Clear, LayoutError> {
    let value = one_keyword(
        style,
        "clear",
        "none",
        &[
            "none",
            "left",
            "right",
            "both",
            "inline-start",
            "inline-end",
        ],
    )?;
    let ltr = inline_direction_is_ltr(style);
    Ok(match value.as_str() {
        "left" => Clear::Left,
        "right" => Clear::Right,
        "both" => Clear::Both,
        // Spec: CSS Logical Properties 1 §3.2 — `clear`'s logical values map
        // to the same physical sides as `float`'s.
        "inline-start" => {
            if ltr {
                Clear::Left
            } else {
                Clear::Right
            }
        }
        "inline-end" => {
            if ltr {
                Clear::Right
            } else {
                Clear::Left
            }
        }
        _ => Clear::None,
    })
}

/// Whether the element's computed `direction` is `ltr` (the initial value).
///
/// Spec: CSS Writing Modes 4 §5.1. Logical inline sides resolve against this
/// direction; a non-keyword value falls back to `ltr` for the projection
/// rather than aborting the layout.
fn inline_direction_is_ltr(style: &ComputedStyle) -> bool {
    !matches!(
        style.get("direction"),
        Some(PropertyValue::Keyword(keyword)) if keyword == "rtl"
    )
}

fn direction(style: &ComputedStyle) -> Result<BaseDirection, LayoutError> {
    let value = one_keyword(style, "direction", "ltr", &["ltr", "rtl"])?;
    Ok(if value == "rtl" {
        BaseDirection::Rtl
    } else {
        BaseDirection::Ltr
    })
}

fn unicode_bidi(style: &ComputedStyle) -> Result<UnicodeBidi, LayoutError> {
    let value = one_keyword(
        style,
        "unicode-bidi",
        "normal",
        &[
            "normal",
            "embed",
            "isolate",
            "bidi-override",
            "isolate-override",
            "plaintext",
        ],
    )?;
    Ok(match value.as_str() {
        "embed" => UnicodeBidi::Embed,
        "isolate" => UnicodeBidi::Isolate,
        "bidi-override" => UnicodeBidi::Override,
        "isolate-override" => UnicodeBidi::IsolateOverride,
        "plaintext" => UnicodeBidi::Plaintext,
        _ => UnicodeBidi::Normal,
    })
}

fn box_sizing_of(style: &ComputedStyle) -> Result<BoxSizing, LayoutError> {
    let value = one_keyword(
        style,
        "box-sizing",
        "content-box",
        &["content-box", "border-box"],
    )?;
    Ok(if value == "border-box" {
        BoxSizing::BorderBox
    } else {
        BoxSizing::ContentBox
    })
}

fn white_space_of(style: &ComputedStyle) -> Result<WhiteSpace, LayoutError> {
    let mut mode = if style.get("white-space").is_some() {
        let value = one_keyword(
            style,
            "white-space",
            "normal",
            &[
                "normal",
                "nowrap",
                "pre",
                "pre-wrap",
                "pre-line",
                "break-spaces",
            ],
        )?;
        match value.as_str() {
            "nowrap" => WhiteSpace::Nowrap,
            "pre" => WhiteSpace::Pre,
            "pre-wrap" => WhiteSpace::PreWrap,
            "pre-line" => WhiteSpace::PreLine,
            "break-spaces" => WhiteSpace::BreakSpaces,
            _ => WhiteSpace::Normal,
        }
    } else {
        WhiteSpace::Normal
    };
    if let Some(value) = style.get("text-wrap") {
        let PropertyValue::Keyword(keyword) = value else {
            return Err(LayoutError::unsupported("text-wrap", &value.serialize()));
        };
        mode = match keyword.as_str() {
            // Spec: CSS Text 4 §5.2 — `balance`, `pretty`, and `stable` are
            // wrapping preferences. Without a balancing pass the text still
            // wraps normally; that is a permitted result, not an error.
            "wrap" | "auto" | "balance" | "pretty" | "stable" => mode,
            "nowrap" => match mode {
                WhiteSpace::Pre | WhiteSpace::PreWrap | WhiteSpace::BreakSpaces => WhiteSpace::Pre,
                WhiteSpace::PreLine | WhiteSpace::Normal | WhiteSpace::Nowrap => WhiteSpace::Nowrap,
            },
            _ => return Err(LayoutError::unsupported("text-wrap", keyword)),
        };
    }
    Ok(mode)
}

fn word_break_of(style: &ComputedStyle) -> Result<WordBreak, LayoutError> {
    // Spec: CSS Text 3 §5.2 — `break-word` is the legacy spelling of
    // `word-break: normal` plus `overflow-wrap: anywhere`; it is not a
    // separate word-breaking mode. `overflow_wrap_of` applies the
    // `anywhere` half.
    let value = one_keyword(
        style,
        "word-break",
        "normal",
        &["normal", "break-all", "keep-all", "break-word"],
    )?;
    Ok(match value.as_str() {
        "break-all" => WordBreak::BreakAll,
        "keep-all" => WordBreak::KeepAll,
        _ => WordBreak::Normal,
    })
}

fn overflow_wrap_of(style: &ComputedStyle) -> Result<OverflowWrap, LayoutError> {
    // Spec: CSS Text 3 §5.2 — `word-break: break-word` behaves as
    // `overflow-wrap: anywhere` regardless of the declared `overflow-wrap`.
    if matches!(
        style.get("word-break"),
        Some(PropertyValue::Keyword(keyword)) if keyword == "break-word"
    ) {
        return Ok(OverflowWrap::Anywhere);
    }
    let name = if style.get("overflow-wrap").is_some() {
        "overflow-wrap"
    } else {
        "word-wrap"
    };
    if name == "word-wrap" && style.get(name).is_none() {
        return Ok(OverflowWrap::Normal);
    }
    let value = one_keyword(style, name, "normal", &["normal", "anywhere", "break-word"])?;
    Ok(match value.as_str() {
        "anywhere" => OverflowWrap::Anywhere,
        "break-word" => OverflowWrap::BreakWord,
        _ => OverflowWrap::Normal,
    })
}

fn text_align_of(style: &ComputedStyle) -> Result<TextAlign, LayoutError> {
    let value = one_keyword(
        style,
        "text-align",
        "start",
        &["start", "end", "left", "right", "center", "justify"],
    )?;
    Ok(match value.as_str() {
        "end" => TextAlign::End,
        "left" => TextAlign::Left,
        "right" => TextAlign::Right,
        "center" => TextAlign::Center,
        "justify" => TextAlign::Justify,
        _ => TextAlign::Start,
    })
}

fn overflow_of(style: &ComputedStyle) -> Result<OverflowAxes, LayoutError> {
    let allowed = &["visible", "hidden", "scroll", "auto", "clip"][..];
    let x = one_keyword(style, "overflow-x", "visible", allowed)?;
    let y = one_keyword(style, "overflow-y", "visible", allowed)?;
    Ok(if x == "visible" && y == "visible" {
        OverflowAxes::Visible
    } else {
        OverflowAxes::NotVisible
    })
}

fn break_mode(style: &ComputedStyle, name: &str, alias: &str) -> Result<BreakMode, LayoutError> {
    let value = if style.get(name).is_some() {
        keyword_or(style, name, "auto")?
    } else if style.get(alias).is_some() {
        keyword_or(style, alias, "auto")?
    } else {
        "auto".to_owned()
    };
    Ok(match value.as_str() {
        "auto" => BreakMode::Auto,
        "avoid" | "avoid-page" | "avoid-column" | "avoid-region" => BreakMode::Avoid,
        "always" | "page" | "left" | "right" | "column" | "region" | "recto" | "verso" => {
            BreakMode::Forced
        }
        _ => return Err(LayoutError::unsupported(name, &value)),
    })
}

fn columns_of(style: &ComputedStyle, font: f64, root: f64) -> Result<ColumnSpec, LayoutError> {
    reject_column_extras(style)?;
    Ok(ColumnSpec {
        count: column_count_of(style)?,
        width: column_width_of(style, font, root)?,
        fill: column_fill_of(style)?,
    })
}

fn reject_column_extras(style: &ComputedStyle) -> Result<(), LayoutError> {
    // `column-span` stays readable: `multicol` treats `all` as a spanning box.
    // `none` and `hidden` paint no rule. `solid` is drawn in the column gap.
    // Other border styles are not painted yet.
    reject_keyword(style, "column-rule-style", &["none", "hidden", "solid"])?;
    match style.get("column-rule") {
        None => Ok(()),
        Some(PropertyValue::Keyword(keyword)) if keyword == "none" => Ok(()),
        Some(other) => Err(LayoutError::unsupported("column-rule", &other.serialize())),
    }
}

fn reject_keyword(style: &ComputedStyle, name: &str, allowed: &[&str]) -> Result<(), LayoutError> {
    match style.get(name) {
        None => Ok(()),
        Some(PropertyValue::Keyword(keyword)) if allowed.contains(&keyword.as_str()) => Ok(()),
        Some(other) => Err(LayoutError::unsupported(name, &other.serialize())),
    }
}

fn column_fill_of(style: &ComputedStyle) -> Result<ColumnFill, LayoutError> {
    match style.get("column-fill") {
        None => Ok(ColumnFill::Balance),
        Some(PropertyValue::Keyword(keyword)) if keyword == "balance" => Ok(ColumnFill::Balance),
        Some(PropertyValue::Keyword(keyword)) if keyword == "auto" => Ok(ColumnFill::Auto),
        Some(other) => Err(LayoutError::unsupported("column-fill", &other.serialize())),
    }
}

fn column_count_of(style: &ComputedStyle) -> Result<Option<u32>, LayoutError> {
    match style.get("column-count") {
        None => Ok(None),
        Some(PropertyValue::Keyword(keyword)) if keyword == "auto" => Ok(None),
        Some(PropertyValue::Number(value)) => column_count_number(*value),
        Some(other) => Err(LayoutError::unsupported("column-count", &other.serialize())),
    }
}

fn column_count_number(value: f64) -> Result<Option<u32>, LayoutError> {
    let parsed = finite_integer(value)
        .ok_or_else(|| LayoutError::unsupported("column-count", &value.to_string()))?;
    if !(1..=10_000).contains(&parsed) {
        return Err(LayoutError::unsupported("column-count", &value.to_string()));
    }
    u32::try_from(parsed)
        .map(Some)
        .map_err(|_| LayoutError::unsupported("column-count", &value.to_string()))
}

fn column_width_of(
    style: &ComputedStyle,
    font: f64,
    root: f64,
) -> Result<Option<f64>, LayoutError> {
    match style.get("column-width") {
        None => Ok(None),
        Some(PropertyValue::Keyword(keyword)) if keyword == "auto" => Ok(None),
        Some(PropertyValue::Percentage(value)) => Err(LayoutError::unsupported(
            "column-width",
            &format!("{value}%"),
        )),
        Some(PropertyValue::LengthPercentage(length)) => {
            definite_column_width(style, length, font, root)
        }
        Some(PropertyValue::Tokens(tokens)) => {
            let length = LengthPercentage::parse(tokens).map_err(|_| {
                LayoutError::unsupported(
                    "column-width",
                    &PropertyValue::Tokens(tokens.clone()).serialize(),
                )
            })?;
            definite_column_width(style, &length, font, root)
        }
        Some(other) => Err(LayoutError::unsupported("column-width", &other.serialize())),
    }
}

fn definite_column_width(
    style: &ComputedStyle,
    length: &LengthPercentage,
    font: f64,
    root: f64,
) -> Result<Option<f64>, LayoutError> {
    if let LengthPercentage::Percentage(value) = length {
        return Err(LayoutError::unsupported(
            "column-width",
            &format!("{value}%"),
        ));
    }
    match resolve_length_for(style, length, font, root, None) {
        Some(px) if px >= 0.0 => Ok(Some(px)),
        _ => Err(LayoutError::unsupported("column-width", "length")),
    }
}

/// CSS Fonts 4 §6.3, §6.12 and §7.2. Apply kerning first, then let
/// explicit feature settings override it before measuring or drawing text.
fn font_features(style: &ComputedStyle) -> Result<BTreeMap<[u8; 4], u32>, LayoutError> {
    let mut features = BTreeMap::new();
    // Spec: CSS Fonts 4 §6.6. The high-level caps variant enables these
    // OpenType features before low-level `font-feature-settings` is applied,
    // matching the precedence order in §7.2. Small-cap synthesis for a face
    // that does not define the feature is a separate font-pipeline feature.
    for tag in font_variant_caps_features(style)? {
        features.insert(*tag, 1);
    }
    apply_font_variant_numeric(style, &mut features);
    apply_font_variant_ligatures(style, &mut features);
    match style.get("font-feature-settings") {
        None => {}
        Some(PropertyValue::Keyword(keyword)) if keyword == "normal" => {}
        Some(PropertyValue::Tokens(tokens)) => {
            for (tag, value) in ae_style::properties::font_feature_settings(tokens)
                .ok_or_else(|| LayoutError::unsupported("font-feature-settings", "invalid list"))?
            {
                features.insert(tag, value);
            }
        }
        Some(value) => {
            return Err(LayoutError::unsupported(
                "font-feature-settings",
                &value.serialize(),
            ));
        }
    }
    let kerning = one_keyword(style, "font-kerning", "auto", &["auto", "normal", "none"])?;
    if kerning != "auto" {
        features
            .entry(*b"kern")
            .or_insert(u32::from(kerning == "normal"));
    }
    Ok(features)
}

fn apply_font_variant_numeric(style: &ComputedStyle, features: &mut BTreeMap<[u8; 4], u32>) {
    let apply_kw =
        |kw: &str, features: &mut BTreeMap<[u8; 4], u32>| match kw.to_ascii_lowercase().as_str() {
            "lining-nums" => {
                features.insert(*b"lnum", 1);
            }
            "oldstyle-nums" => {
                features.insert(*b"onum", 1);
            }
            "proportional-nums" => {
                features.insert(*b"pnum", 1);
            }
            "tabular-nums" => {
                features.insert(*b"tnum", 1);
            }
            "diagonal-fractions" => {
                features.insert(*b"frac", 1);
            }
            "stacked-fractions" => {
                features.insert(*b"afrc", 1);
            }
            "ordinal" => {
                features.insert(*b"ordn", 1);
            }
            "slashed-zero" => {
                features.insert(*b"zero", 1);
            }
            _ => {}
        };
    match style.get("font-variant-numeric") {
        Some(PropertyValue::Keyword(kw)) => apply_kw(kw, features),
        Some(PropertyValue::Tokens(tokens)) => {
            for tok in tokens {
                if let ae_css::ComponentValue::PreservedToken(ae_css::Token::Ident(kw)) = tok {
                    apply_kw(kw, features);
                }
            }
        }
        _ => {}
    }
}

fn apply_font_variant_ligatures(style: &ComputedStyle, features: &mut BTreeMap<[u8; 4], u32>) {
    let apply_kw =
        |kw: &str, features: &mut BTreeMap<[u8; 4], u32>| match kw.to_ascii_lowercase().as_str() {
            "none" => {
                for tag in [*b"liga", *b"clig", *b"dlig", *b"hlig", *b"calt"] {
                    features.insert(tag, 0);
                }
            }
            "common-ligatures" => {
                features.insert(*b"liga", 1);
                features.insert(*b"clig", 1);
            }
            "no-common-ligatures" => {
                features.insert(*b"liga", 0);
                features.insert(*b"clig", 0);
            }
            "discretionary-ligatures" => {
                features.insert(*b"dlig", 1);
            }
            "no-discretionary-ligatures" => {
                features.insert(*b"dlig", 0);
            }
            "historical-ligatures" => {
                features.insert(*b"hlig", 1);
            }
            "no-historical-ligatures" => {
                features.insert(*b"hlig", 0);
            }
            "contextual" => {
                features.insert(*b"calt", 1);
            }
            "no-contextual" => {
                features.insert(*b"calt", 0);
            }
            _ => {}
        };
    match style.get("font-variant-ligatures") {
        Some(PropertyValue::Keyword(kw)) => apply_kw(kw, features),
        Some(PropertyValue::Tokens(tokens)) => {
            for tok in tokens {
                if let ae_css::ComponentValue::PreservedToken(ae_css::Token::Ident(kw)) = tok {
                    apply_kw(kw, features);
                }
            }
        }
        _ => {}
    }
}

fn font_variant_caps_features(style: &ComputedStyle) -> Result<&'static [[u8; 4]], LayoutError> {
    const SMALL_CAPS: [[u8; 4]; 1] = [*b"smcp"];
    const ALL_SMALL_CAPS: [[u8; 4]; 2] = [*b"c2sc", *b"smcp"];
    const PETITE_CAPS: [[u8; 4]; 1] = [*b"pcap"];
    const ALL_PETITE_CAPS: [[u8; 4]; 2] = [*b"c2pc", *b"pcap"];
    const UNICASE: [[u8; 4]; 1] = [*b"unic"];
    const TITLING_CAPS: [[u8; 4]; 1] = [*b"titl"];

    let value = if style.get("font-variant-caps").is_some() {
        keyword_or(style, "font-variant-caps", "normal")?
    } else {
        keyword_or(style, "font-variant", "normal")?
    };
    match value.as_str() {
        "normal" | "none" => Ok(&[]),
        "small-caps" => Ok(&SMALL_CAPS),
        "all-small-caps" => Ok(&ALL_SMALL_CAPS),
        "petite-caps" => Ok(&PETITE_CAPS),
        "all-petite-caps" => Ok(&ALL_PETITE_CAPS),
        "unicase" => Ok(&UNICASE),
        "titling-caps" => Ok(&TITLING_CAPS),
        other => Err(LayoutError::unsupported("font-variant-caps", other)),
    }
}

fn reject_unimplemented(style: &ComputedStyle) -> Result<(), LayoutError> {
    let keywords: &[(&str, &[&str])] = &[
        (
            "writing-mode",
            &[
                "horizontal-tb",
                "vertical-rl",
                "vertical-lr",
                "sideways-rl",
                "sideways-lr",
            ],
        ),
        ("text-orientation", &["mixed", "upright", "sideways"]),
        ("text-combine-upright", &["none"]),
        ("box-decoration-break", &["slice", "clone"]),
        ("font-variation-settings", &["normal"]),
        (
            "text-transform",
            &["none", "capitalize", "uppercase", "lowercase"],
        ),
        ("hanging-punctuation", &["none"]),
        (
            "font-variant",
            &[
                "normal",
                "none",
                "small-caps",
                "all-small-caps",
                "petite-caps",
                "all-petite-caps",
                "unicase",
                "titling-caps",
            ],
        ),
        (
            "font-variant-caps",
            &[
                "normal",
                "small-caps",
                "all-small-caps",
                "petite-caps",
                "all-petite-caps",
                "unicase",
                "titling-caps",
            ],
        ),
        // Spec: CSS Text 3 §5.4 — `none`, `manual`, and `auto` hyphenation are handled by layout.
        ("hyphens", &["auto", "manual", "none"]),
        (
            "text-justify",
            &[
                "auto",
                "none",
                "inter-word",
                "inter-character",
                "distribute",
            ],
        ),
        (
            "line-break",
            &["auto", "loose", "normal", "strict", "anywhere"],
        ),
    ];
    for (name, allowed) in keywords {
        if let Some(value) = style.get(name) {
            match value {
                PropertyValue::Keyword(keyword) if allowed.contains(&keyword.as_str()) => {}
                other => {
                    if crate::error::fallback_enabled() {
                        crate::error::record_fallback();
                    } else {
                        return Err(LayoutError::unsupported(name, &other.serialize()));
                    }
                }
            }
        }
    }
    Ok(())
}

/// `orphans` and `widows` line-box minimums.
///
/// Spec: CSS Fragmentation 3 §3.3. The computed value is a positive integer and
/// both properties are inherited, so the element's own computed style already
/// carries the value. Zero and negative values are invalid declarations, which
/// the cascade drops before this point.
fn line_count(style: &ComputedStyle, name: &str) -> Result<usize, LayoutError> {
    match style.get(name) {
        None => Ok(2),
        Some(PropertyValue::Number(value)) => {
            let count = finite_integer(*value).filter(|count| *count >= 1);
            match count.and_then(|count| usize::try_from(count).ok()) {
                Some(count) => Ok(count),
                None => Err(LayoutError::unsupported(name, &value.to_string())),
            }
        }
        Some(other) => Err(LayoutError::unsupported(name, &other.serialize())),
    }
}

fn resolve_font_size(style: &ComputedStyle, inherited: &Inherited) -> Result<f64, LayoutError> {
    // Spec: CSS Fonts 4 §5 — `font-size` is inherited; an unspecified value
    // keeps the parent's computed size (the cascade absolutizes relatives, so
    // this is already px in the render pipeline and only matters to direct
    // layout callers that bypass the cascade).
    let Some(value) = style.get("font-size") else {
        return Ok(inherited.font_size);
    };
    match value {
        PropertyValue::Keyword(keyword) => absolute_font_size(keyword, inherited.font_size),
        PropertyValue::LengthPercentage(length) => Ok(resolve_length_for(
            style,
            length,
            inherited.font_size,
            inherited.root_font_size,
            Some(inherited.font_size),
        )
        .unwrap_or(inherited.font_size)
        .max(0.0)),
        PropertyValue::Percentage(percent) => Ok((inherited.font_size * percent / 100.0).max(0.0)),
        PropertyValue::Number(number) if number.abs() <= f64::EPSILON => Ok(0.0),
        other => Err(LayoutError::unsupported("font-size", &other.serialize())),
    }
}

fn absolute_font_size(keyword: &str, parent: f64) -> Result<f64, LayoutError> {
    Ok(match keyword {
        "xx-small" => 9.6,
        "x-small" => 12.0,
        "small" => 16.0 * 8.0 / 9.0,
        "medium" => 16.0,
        "large" => 19.2,
        "x-large" => 24.0,
        "xx-large" => 32.0,
        "xxx-large" => 48.0,
        "smaller" => parent / 1.2,
        "larger" => parent * 1.2,
        _ => return Err(LayoutError::unsupported("font-size", keyword)),
    })
}

fn resolve_weight(style: &ComputedStyle, parent: u16) -> Result<u16, LayoutError> {
    let Some(value) = style.get("font-weight") else {
        return Ok(400);
    };
    match value {
        PropertyValue::Keyword(keyword) => match keyword.as_str() {
            "normal" => Ok(400),
            "bold" => Ok(700),
            "bolder" => Ok(bolder(parent)),
            "lighter" => Ok(lighter(parent)),
            _ => Err(LayoutError::unsupported("font-weight", keyword)),
        },
        PropertyValue::Number(number) => finite_u16(*number, 1, 1000)
            .ok_or_else(|| LayoutError::unsupported("font-weight", &number.to_string())),
        other => Err(LayoutError::unsupported("font-weight", &other.serialize())),
    }
}

fn bolder(parent: u16) -> u16 {
    match parent {
        0..=349 => 400,
        350..=549 => 700,
        _ => 900,
    }
}

fn lighter(parent: u16) -> u16 {
    match parent {
        0..=549 => 100,
        550..=749 => 400,
        _ => 700,
    }
}

/// Parses CSS `font-variation-settings` from `style` (CSS Fonts 4 §8.2).
#[must_use]
pub fn font_variations(style: &ComputedStyle) -> Vec<(String, f32)> {
    style
        .get("font-variation-settings")
        .and_then(|value| ae_text::parse_variation_settings(&value.serialize()))
        .unwrap_or_default()
}

/// Computed `font-style` as `(italic, oblique_deg)` the way
/// [`ae_text::FontQuery`] carries it (CSS Fonts 4 §2.4). `None` when the
/// computed value is not a `font-style` value.
#[must_use]
pub fn font_style_slant(style: &ComputedStyle) -> Option<(bool, Option<f64>)> {
    match style.get("font-style") {
        None => Some((false, None)),
        Some(value) => ae_text::parse_font_style(&value.serialize()),
    }
}

/// Whether `font-synthesis-style` computes to `oblique-only`
/// (CSS Fonts 4 §7.3).
#[must_use]
pub fn synthesis_style_oblique_only(style: &ComputedStyle) -> bool {
    matches!(
        style.get("font-synthesis-style"),
        Some(PropertyValue::Keyword(keyword)) if keyword.eq_ignore_ascii_case("oblique-only")
    )
}

/// Computed `font-optical-sizing`: `true` for the initial `auto`
/// (CSS Fonts 4 §8.1).
#[must_use]
pub fn optical_sizing(style: &ComputedStyle) -> bool {
    !matches!(
        style.get("font-optical-sizing"),
        Some(PropertyValue::Keyword(keyword)) if keyword.eq_ignore_ascii_case("none")
    )
}

/// [`font_style_slant`] as the fallible form the used-style resolver needs.
fn font_style_slant_or_err(style: &ComputedStyle) -> Result<(bool, Option<f64>), LayoutError> {
    font_style_slant(style).ok_or_else(|| {
        let serialized = style
            .get("font-style")
            .map_or_else(String::new, PropertyValue::serialize);
        LayoutError::unsupported("font-style", &serialized)
    })
}

fn font_stretch(style: &ComputedStyle) -> Result<f64, LayoutError> {
    match style.get("font-stretch") {
        None => Ok(100.0),
        Some(PropertyValue::Keyword(keyword)) => stretch_keyword(keyword),
        Some(
            PropertyValue::Percentage(percent)
            | PropertyValue::LengthPercentage(LengthPercentage::Percentage(percent)),
        ) => Ok(*percent),
        Some(other) => Err(LayoutError::unsupported("font-stretch", &other.serialize())),
    }
}

fn stretch_keyword(keyword: &str) -> Result<f64, LayoutError> {
    Ok(match keyword {
        "ultra-condensed" => 50.0,
        "extra-condensed" => 62.5,
        "condensed" => 75.0,
        "semi-condensed" => 87.5,
        "normal" => 100.0,
        "semi-expanded" => 112.5,
        "expanded" => 125.0,
        "extra-expanded" => 150.0,
        "ultra-expanded" => 200.0,
        _ => return Err(LayoutError::unsupported("font-stretch", keyword)),
    })
}

/// Reads the used family list for both shaping and glyph painting.
/// Quoted generic keywords name a literal family, even when its spelling
/// matches a built-in generic such as `monospace`.
///
/// Spec: CSS Fonts 4 §2.1.1 and §2.1.5.
#[must_use]
pub fn font_families(style: &ComputedStyle) -> Vec<String> {
    match style.get("font-family") {
        Some(PropertyValue::Keyword(name)) => vec![name.clone()],
        Some(PropertyValue::Tokens(tokens)) => family_list(tokens),
        _ => Vec::new(),
    }
}

fn family_list(tokens: &[ComponentValue]) -> Vec<String> {
    let mut families = Vec::new();
    let mut current = String::new();
    for token in tokens {
        match token {
            ComponentValue::PreservedToken(Token::Comma) => {
                push_family(&mut families, &mut current);
            }
            ComponentValue::PreservedToken(Token::String(name))
                if ae_text::GenericFamily::parse(name).is_some() =>
            {
                current.push('"');
                current.push_str(name);
                current.push('"');
            }
            ComponentValue::PreservedToken(Token::Ident(ident) | Token::String(ident)) => {
                if !current.is_empty() {
                    current.push(' ');
                }
                current.push_str(ident);
            }
            _ => {}
        }
    }
    push_family(&mut families, &mut current);
    families
}

fn push_family(families: &mut Vec<String>, current: &mut String) {
    let name = current.trim().to_owned();
    if !name.is_empty() {
        families.push(name);
    }
    current.clear();
}

fn line_height_of(
    style: &ComputedStyle,
    font_size: f64,
    root: f64,
) -> Result<Option<f64>, LayoutError> {
    let Some(value) = style.get("line-height") else {
        return Ok(None);
    };
    Ok(Some(match value {
        PropertyValue::Keyword(keyword) if keyword == "normal" => return Ok(None),
        PropertyValue::Number(number) => font_size * number,
        PropertyValue::Percentage(percent) => font_size * percent / 100.0,
        PropertyValue::LengthPercentage(length) => {
            resolve_length_for(style, length, font_size, root, Some(font_size))
                .unwrap_or(font_size * 1.2)
        }
        other => return Err(LayoutError::unsupported("line-height", &other.serialize())),
    }))
}

/// Parses the case-changing `text-transform` keywords.
///
/// Spec: CSS Text 3 §2.1. `full-width` and `full-size-kana` are additional
/// transformations, not case mappings, and remain unsupported here rather than
/// being silently dropped.
fn text_transform_of(style: &ComputedStyle) -> Result<Option<CaseTransform>, LayoutError> {
    let value = keyword_or(style, "text-transform", "none")?;
    match value.as_str() {
        "none" => Ok(None),
        "capitalize" => Ok(Some(CaseTransform::Capitalize)),
        "uppercase" => Ok(Some(CaseTransform::Uppercase)),
        "lowercase" => Ok(Some(CaseTransform::Lowercase)),
        other => Err(LayoutError::unsupported("text-transform", other)),
    }
}

fn spacing(
    style: &ComputedStyle,
    name: &str,
    font_size: f64,
    root: f64,
) -> Result<f64, LayoutError> {
    let Some(value) = style.get(name) else {
        return Ok(0.0);
    };
    match value {
        PropertyValue::Keyword(keyword) if keyword == "normal" => Ok(0.0),
        PropertyValue::LengthPercentage(length) => {
            Ok(resolve_length_for(style, length, font_size, root, Some(font_size)).unwrap_or(0.0))
        }
        PropertyValue::Number(number) if number.abs() <= f64::EPSILON => Ok(0.0),
        other => Err(LayoutError::unsupported(name, &other.serialize())),
    }
}

fn tab_size_of(style: &ComputedStyle, font_size: f64, root: f64) -> Result<f64, LayoutError> {
    match style.get("tab-size") {
        None => Ok(8.0),
        Some(PropertyValue::Number(number)) if *number >= 0.0 => Ok(*number),
        Some(PropertyValue::LengthPercentage(length)) => {
            Ok(resolve_length_for(style, length, font_size, root, None)
                .unwrap_or(0.0)
                .max(0.0))
        }
        Some(other) => Err(LayoutError::unsupported("tab-size", &other.serialize())),
    }
}

fn finite_u16(value: f64, min: u16, max: u16) -> Option<u16> {
    if !value.is_finite() {
        return None;
    }
    let rounded = value.round();
    if rounded < f64::from(min) || rounded > f64::from(max) {
        return None;
    }
    format!("{rounded:.0}").parse().ok()
}

fn is_vertical_writing_mode(style: &ComputedStyle) -> bool {
    matches!(
        style.get("writing-mode"),
        Some(PropertyValue::Keyword(kw)) if !kw.eq_ignore_ascii_case("horizontal-tb")
    )
}

fn text_wrap_style_of(style: &ComputedStyle) -> TextWrapStyle {
    if let Some(value) = style.get("text-wrap-style")
        && let PropertyValue::Keyword(kw) = value
    {
        return match kw.to_ascii_lowercase().as_str() {
            "balance" => TextWrapStyle::Balance,
            "pretty" => TextWrapStyle::Pretty,
            "stable" => TextWrapStyle::Stable,
            _ => TextWrapStyle::Auto,
        };
    }
    if let Some(value) = style.get("text-wrap") {
        let kw = match value {
            PropertyValue::Keyword(k) => Some(k.as_str()),
            PropertyValue::Tokens(tokens) => tokens.iter().find_map(|cv| match cv {
                ComponentValue::PreservedToken(Token::Ident(id))
                    if matches!(
                        id.to_ascii_lowercase().as_str(),
                        "balance" | "pretty" | "stable" | "auto"
                    ) =>
                {
                    Some(id.as_str())
                }
                _ => None,
            }),
            _ => None,
        };
        if let Some(k) = kw {
            return match k.to_ascii_lowercase().as_str() {
                "balance" => TextWrapStyle::Balance,
                "pretty" => TextWrapStyle::Pretty,
                "stable" => TextWrapStyle::Stable,
                _ => TextWrapStyle::Auto,
            };
        }
    }
    TextWrapStyle::Auto
}

fn hyphens_of(style: &ComputedStyle) -> Hyphens {
    match style.get("hyphens") {
        Some(PropertyValue::Keyword(kw)) => match kw.to_ascii_lowercase().as_str() {
            "none" => Hyphens::None,
            "auto" => Hyphens::Auto,
            _ => Hyphens::Manual,
        },
        _ => Hyphens::Manual,
    }
}

fn hyphenate_character_of(style: &ComputedStyle) -> String {
    match style.get("hyphenate-character") {
        Some(PropertyValue::Tokens(tokens)) => tokens
            .iter()
            .find_map(|cv| match cv {
                ComponentValue::PreservedToken(Token::String(s)) => Some(s.clone()),
                _ => None,
            })
            .unwrap_or_else(|| "-".to_owned()),
        _ => "-".to_owned(),
    }
}

fn hyphenate_limit_chars_of(style: &ComputedStyle) -> HyphenateLimitChars {
    let default = HyphenateLimitChars::default();
    let Some(PropertyValue::Tokens(tokens)) = style.get("hyphenate-limit-chars") else {
        return default;
    };
    let nums: Vec<Option<usize>> = tokens
        .iter()
        .filter_map(|cv| match cv {
            ComponentValue::PreservedToken(Token::Ident(id)) if id.eq_ignore_ascii_case("auto") => {
                Some(None)
            }
            ComponentValue::PreservedToken(Token::Number {
                int_value: Some(n), ..
            }) if *n >= 0 => Some(usize::try_from(*n).ok()),
            _ => None,
        })
        .collect();
    if nums.is_empty() {
        return default;
    }
    HyphenateLimitChars {
        word: nums.first().copied().flatten().unwrap_or(default.word),
        before: nums.get(1).copied().flatten().unwrap_or(default.before),
        after: nums.get(2).copied().flatten().unwrap_or(default.after),
    }
}

fn hyphenate_limit_lines_of(style: &ComputedStyle) -> Option<usize> {
    match style.get("hyphenate-limit-lines") {
        Some(PropertyValue::Number(n)) if *n >= 0.0 && n.is_finite() =>
        {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            Some(*n as usize)
        }
        Some(PropertyValue::Tokens(tokens)) => tokens.iter().find_map(|cv| match cv {
            ComponentValue::PreservedToken(Token::Number {
                int_value: Some(n), ..
            }) if *n >= 0 => usize::try_from(*n).ok(),
            _ => None,
        }),
        _ => None,
    }
}

fn text_autospace_of(style: &ComputedStyle) -> ae_text::AutospaceOptions {
    let Some(value) = style.get("text-autospace") else {
        return ae_text::AutospaceOptions::default();
    };
    let mut opts = ae_text::AutospaceOptions::NONE;
    let apply =
        |kw: &str, opts: &mut ae_text::AutospaceOptions| match kw.to_ascii_lowercase().as_str() {
            "normal" | "auto" => *opts = ae_text::AutospaceOptions::default(),
            "no-autospace" => *opts = ae_text::AutospaceOptions::NONE,
            "ideograph-alpha" => opts.ideograph_alpha = true,
            "ideograph-numeric" => opts.ideograph_numeric = true,
            "punctuation" => opts.punctuation = true,
            "replace" => opts.replace = true,
            _ => {}
        };
    match value {
        PropertyValue::Keyword(kw) => apply(kw, &mut opts),
        PropertyValue::Tokens(tokens) => {
            for cv in tokens {
                if let ComponentValue::PreservedToken(Token::Ident(id)) = cv {
                    apply(id, &mut opts);
                }
            }
        }
        _ => return ae_text::AutospaceOptions::default(),
    }
    opts
}

fn initial_letter_of(style: &ComputedStyle) -> Option<InitialLetter> {
    let value = style.get("initial-letter")?;
    if let PropertyValue::Number(n) = value
        && *n >= 1.0
        && n.is_finite()
    {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        return Some(InitialLetter {
            size: *n,
            sink: (*n as usize).max(1),
        });
    }
    let PropertyValue::Tokens(tokens) = value else {
        return None;
    };
    let mut size: Option<f64> = None;
    let mut sink: Option<usize> = None;
    let mut raise = false;
    for cv in tokens {
        match cv {
            ComponentValue::PreservedToken(Token::Number {
                value, int_value, ..
            }) if *value >= 1.0 && value.is_finite() => {
                if size.is_none() {
                    size = Some(*value);
                } else if let Some(n) = int_value
                    && *n >= 1
                {
                    sink = usize::try_from(*n).ok();
                }
            }
            ComponentValue::PreservedToken(Token::Ident(id))
                if id.eq_ignore_ascii_case("raise") =>
            {
                raise = true;
            }
            ComponentValue::PreservedToken(Token::Ident(id)) if id.eq_ignore_ascii_case("drop") => {
                raise = false;
            }
            _ => {}
        }
    }
    let size = size?;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let resolved_sink = if raise {
        1
    } else {
        sink.unwrap_or((size.floor() as usize).max(1))
    };
    Some(InitialLetter {
        size,
        sink: resolved_sink,
    })
}

fn line_clamp_of(style: &ComputedStyle) -> Option<usize> {
    for prop in ["line-clamp", "-webkit-line-clamp", "max-lines"] {
        let Some(value) = style.get(prop) else {
            continue;
        };
        match value {
            PropertyValue::Keyword(kw) if kw.eq_ignore_ascii_case("none") => return None,
            PropertyValue::Number(n) if *n >= 1.0 && n.is_finite() => {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                return Some(*n as usize);
            }
            PropertyValue::Tokens(tokens) => {
                if let Some(n) = tokens.iter().find_map(|cv| match cv {
                    ComponentValue::PreservedToken(Token::Number {
                        int_value: Some(n), ..
                    }) if *n >= 1 => usize::try_from(*n).ok(),
                    _ => None,
                }) {
                    return Some(n);
                }
            }
            _ => {}
        }
    }
    None
}

fn block_ellipsis_of(style: &ComputedStyle) -> BlockEllipsis {
    if let Some(value) = style.get("block-ellipsis") {
        match value {
            PropertyValue::Keyword(kw) if kw.eq_ignore_ascii_case("ellipsis") => {
                return BlockEllipsis::Ellipsis;
            }
            PropertyValue::Keyword(kw)
                if kw.eq_ignore_ascii_case("no-ellipsis") || kw.eq_ignore_ascii_case("none") =>
            {
                return BlockEllipsis::None;
            }
            PropertyValue::Tokens(tokens) => {
                if let Some(s) = tokens.iter().find_map(|cv| match cv {
                    ComponentValue::PreservedToken(Token::String(s)) => Some(s.clone()),
                    _ => None,
                }) {
                    return BlockEllipsis::String(s);
                }
            }
            _ => {}
        }
    }
    if line_clamp_of(style).is_some() {
        return BlockEllipsis::Ellipsis;
    }
    BlockEllipsis::None
}

fn emphasis_skip_of(style: &ComputedStyle) -> (bool, bool, bool, bool) {
    let Some(value) = style.get("text-emphasis-skip") else {
        return (true, true, false, false);
    };
    let mut skip = (false, false, false, false);
    let apply = |kw: &str, s: &mut (bool, bool, bool, bool)| match kw.to_ascii_lowercase().as_str()
    {
        "spaces" => s.0 = true,
        "punctuation" => s.1 = true,
        "symbols" => s.2 = true,
        "narrow" => s.3 = true,
        _ => {}
    };
    match value {
        PropertyValue::Keyword(kw) => apply(kw, &mut skip),
        PropertyValue::Tokens(tokens) => {
            for cv in tokens {
                if let ComponentValue::PreservedToken(Token::Ident(id)) = cv {
                    apply(id, &mut skip);
                }
            }
        }
        _ => return (true, true, false, false),
    }
    skip
}

#[cfg(test)]
mod features {
    use super::*;
    use ae_css::parser::parse_component_values_str;
    use ae_style::computed::compute_value;

    #[test]
    fn container_names_preserve_custom_identifier_case() -> Result<(), LayoutError> {
        let mut style = ComputedStyle::default();
        for input in ["SideBar", "Theme SideBar"] {
            style.properties.insert(
                "container-name",
                compute_value("container-name", &parse_component_values_str(input)),
            );
            assert_eq!(
                container_names_of(&style)?,
                input.split_whitespace().collect::<Vec<_>>()
            );
        }
        Ok(())
    }

    #[test]
    fn explicit_tags_override_high_level_kerning() -> Result<(), LayoutError> {
        let mut style = ComputedStyle::default();
        style
            .properties
            .insert("font-kerning", PropertyValue::Keyword("none".into()));
        assert_eq!(font_features(&style)?[b"kern"], 0);
        style.properties.insert(
            "font-feature-settings",
            compute_value(
                "font-feature-settings",
                &parse_component_values_str("'kern' on, 'ss02' 2"),
            ),
        );
        let features = font_features(&style)?;
        assert_eq!(features[b"kern"], 1);
        assert_eq!(features[b"ss02"], 2);
        Ok(())
    }
    #[test]
    fn caps_variants_feed_feature_resolution_in_order() -> Result<(), LayoutError> {
        let mut style = ComputedStyle::default();
        style
            .properties
            .insert("font-variant", PropertyValue::Keyword("small-caps".into()));
        assert_eq!(font_features(&style)?[b"smcp"], 1);
        style.properties.insert(
            "font-feature-settings",
            compute_value(
                "font-feature-settings",
                &parse_component_values_str("'smcp' off"),
            ),
        );
        assert_eq!(font_features(&style)?[b"smcp"], 0);
        style.properties.insert(
            "font-variant-caps",
            PropertyValue::Keyword("all-small-caps".into()),
        );
        style
            .properties
            .insert("font-variant", PropertyValue::Keyword("normal".into()));
        style.properties.remove("font-feature-settings");
        let features = font_features(&style)?;
        assert_eq!(features[b"c2sc"], 1);
        assert_eq!(features[b"smcp"], 1);
        Ok(())
    }
}
