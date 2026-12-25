//! Glyph-run display items for laid-out text fragments.
//!
//! `emit_text` turns one [`FragmentKind::Text`](ae_layout::FragmentKind::Text)
//! fragment into one [`DisplayItemKind::GlyphRun`] item. Layout has already
//! shaped and positioned every glyph; paint never re-shapes, re-orders, or
//! substitutes anything. The run is a straight transcription of
//! [`PositionedGlyph`] coordinates plus the computed style values a rasterizer
//! needs to bind the glyph ids to a face and draw the text.
//!
//! # Run identity
//!
//! `ae-layout` emits exactly one text fragment per shaped run
//! (`inline::Painter::paint_text`), so a fragment is by construction contiguous
//! in style and face, and paint emits exactly one run per fragment. The item's
//! [`NodeSlot`] is the text fragment's pre-order index, so a run stays attached
//! to the fragment that produced it even when adjacent fragments share a style.
//! Runs are not merged: merging would break fragment identity, and concatenating
//! glyph lists silently across fragment boundaries is exactly the approximation
//! this phase forbids.
//!
//! # Style contract
//!
//! A text fragment carries no style of its own, so the caller must key
//! [`StyleMap`](super::StyleMap) at the text fragment's pre-order index with the
//! computed style that produced its run (the inline element the text belongs
//! to). That is the only way paint can know the face, size, color, and
//! decorations without guessing from an ancestor, which would be wrong for any
//! nested inline. A text fragment with no entry is counted as
//! [`TextDiagnostics::unstyled_text_fragments`] and paints nothing.
//!
//! # Geometry
//!
//! Glyph `x`/`y` are copied from the fragment in the fragment tree's coordinate
//! space, narrowed to the `f32` render space (the same precision every raster
//! primitive uses). The reported baseline is the `y` of the run's first glyph;
//! glyphs deliberately keep their own `y` because mark positioning can move a
//! glyph off that baseline. Runs whose geometry is not representable in `f32`
//! are counted in [`TextDiagnostics::invalid_geometry`], never clamped.
//!
//! Missing glyphs are kept exactly as shaped: `glyph_id` stays `u32::MAX` where
//! the font had no `cmap` entry, and the `missing` flag is preserved and counted
//! in [`TextDiagnostics::missing_glyphs`]. Paint never falls back to a
//! substitute glyph.
//!
//! # Decorations
//!
//! `text-decoration-line` resolves to zero or more of underline, overline, and
//! line-through. Each line carries the computed `text-decoration-color`,
//! `text-decoration-style`, `text-decoration-thickness`, and (for underlines)
//! `text-underline-offset`. Thickness and offset are either an exact CSS pixel
//! value ([`DecorationMetric::Px`]) or the computed keyword `auto`
//! ([`DecorationMetric::Auto`]), which means "use the face's suggested metric":
//! paint has no font tables, so it must not invent a number. Offsets are
//! measured from the run baseline toward the bottom of the page, matching the
//! `ae_text::DecorationMetrics` positive-down convention.
//!
//! Painting order inside the item follows CSS Text Decoration 4 §5.1: underlines
//! and overlines paint below the glyphs, line-throughs above them.
//!
//! A run also carries the lines of every decorating box above it
//! ([`super::decorators::TextDecorators`]), outermost first, with that box's
//! color, style, thickness, face metrics, and baseline. Runs under the same
//! boxes share one list ([`PropagatedDecorations`]). Each fragment draws the
//! segment across its own box.
//!
//! # Remaining gaps
//!
//! Text inside a `MathML` box is skipped and counted
//! ([`TextDiagnostics::math_scaled_text`]): layout scales those glyphs by
//! `scriptlevel`/large-operator factors that the fragment does not record, so the
//! computed `font-size` is not the size the glyphs were shaped at. Blink is
//! ignored, as conforming user agents may do (CSS Text Decoration 4 §2.1).
//! A run whose fragment slot is marked selected paints the `Highlight` system
//! color across the fragment box and draws its glyphs in `HighlightText`.
//! Both colors come from [`ae_css::color::lookup_system_color`], the same
//! function the CSS keywords use. Partial code-unit ranges inside one text
//! node are not split here: the caller marks a whole run or none of it.
//! Text-range and glyph-ink hit testing are not part of this phase.
//!
//! Spec: CSS 2.2 §16.3.1 (text decoration), CSS Text Decoration 4 §2.1–§2.5,
//! §2.8, and §5.1 (line, style, color, thickness, offset, and painting order),
//! CSS Fonts 4 §2.2–§2.4 and §5.2 (weight, stretch, style, absolute sizes),
//! CSS Color 4 §3.1 and §4.4 (initial color, `currentcolor`), CSS 2.2 §11.2
//! (`visibility`), and Aux Engine SPEC §13.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use ae_base::NodeSlot;
use ae_css::color::Rgba;
use ae_css::parser::ComponentValue;
use ae_css::tokenizer::Token;
use ae_css::{LengthPercentage, ValueContext};
use ae_layout::{Fragment, PositionedGlyph};
use ae_raster::{Color, LinearColor, Rect};
use ae_style::ComputedStyle;
use ae_style::computed::PropertyValue;

use super::decorators::{BoxId, Decorating};
use crate::display::{DisplayItem, DisplayItemKind};
use crate::properties::{EffectNodeId, ScrollNodeId, TransformNodeId};

/// Identity of the CSS font face a run was shaped with.
///
/// Paint carries the requested face identity rather than an opaque font handle:
/// the shaped glyph ids in [`GlyphRun::glyphs`] are only meaningful together
/// with the face they came from, and resolving that face needs the embedder's
/// font set, which paint does not own. The fields mirror the resolved
/// `ae-layout`/`ae-text` font query fields that select a face: family list,
/// weight, italic, stretch, and size.
/// CSS `font-palette` computed value carried from style to color-glyph
/// lowering, where the embedder resolves it against the matched face's
/// `CPAL` palettes and the document's `@font-palette-values` rules.
///
/// Spec: CSS Fonts 4 §9.1 and §9.2.
#[derive(Debug, Clone, PartialEq, Eq, Default, Hash)]
pub enum FontPaletteMode {
    /// `normal` (palette index 0).
    #[default]
    Normal,
    /// `light` (first palette usable with light backgrounds).
    Light,
    /// `dark` (first palette usable with dark backgrounds).
    Dark,
    /// `<dashed-ident>` naming an `@font-palette-values` rule, case-sensitive
    /// and including the leading `--`.
    Named(String),
    /// `palette-mix(in srgb, A, B)` (CSS Fonts 4 §9.1, CSS Color 5 §3
    /// percentage normalization). Only the `srgb` interpolation space is
    /// representable; other spaces compute to [`Self::Normal`].
    Mix {
        /// First palette operand.
        first: Box<FontPaletteMode>,
        /// Second palette operand.
        second: Box<FontPaletteMode>,
        /// Weight of the second operand in per-mille (`0..=1000`).
        second_permille: u16,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct FontFaceId {
    /// `font-family` list in cascade order. Empty means the UA default face.
    pub families: Vec<String>,
    /// Computed `font-weight`, `1..=1000`. `400` is `normal`.
    pub weight: u16,
    /// Computed `font-style` is `italic` or `oblique`.
    pub italic: bool,
    /// Computed `font-style: oblique <angle>` in CSS degrees; `None` for
    /// `normal` and plain `italic` (CSS Fonts 4 §2.4).
    pub oblique_deg: Option<f32>,
    /// Computed `font-stretch` percentage. `100` is `normal`.
    pub stretch: f32,
    /// Computed `font-size` in CSS pixels. Decorations and shadows follow it.
    pub size_px: f32,
    /// Size the run's glyphs were shaped at over [`Self::size_px`]
    /// ([`ae_layout::PositionedGlyph::size_scale`]).
    pub glyph_scale: f32,
    /// Exact [`ae_text::FontSet`] face index resolved during shaping, if any.
    pub face_index: Option<usize>,
    /// Explicit CSS `font-variation-settings` axes (CSS Fonts 4 §8.2).
    pub variations: Vec<(String, f32)>,
    /// CSS `font-optical-sizing`: `true` for `auto` (CSS Fonts 4 §8.1).
    pub optical_sizing: bool,
    /// Computed CSS `font-palette` selection (CSS Fonts 4 §9.1).
    pub palette: FontPaletteMode,
    /// Synthesis and matching switches from the `font-synthesis-*` longhands.
    pub synthesis: FontSynthesisFlags,
}

impl FontFaceId {
    /// Pixels per em the run's glyphs are drawn at, before device scaling.
    #[must_use]
    pub fn glyph_size_px(&self) -> f32 {
        self.size_px * self.glyph_scale
    }
}

/// The `font-synthesis-*` switches a run carries into face matching and
/// synthetic styling (CSS Fonts 4 §5.2, §7.3).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FontSynthesisFlags {
    /// Whether synthetic bolding is allowed (`font-synthesis-weight: auto`).
    pub weight: bool,
    /// Whether synthetic oblique is allowed for this run's `font-style`
    /// request: `font-synthesis-style: auto`, or `oblique-only` with an
    /// oblique (not italic) request.
    pub style: bool,
    /// Whether an italic request may fall back to oblique faces: `false`
    /// exactly for `font-synthesis-style: oblique-only`.
    pub italic_oblique_fallback: bool,
}

impl Default for FontSynthesisFlags {
    fn default() -> Self {
        Self {
            weight: true,
            style: true,
            italic_oblique_fallback: true,
        }
    }
}

/// One shaped glyph in the fragment tree's paint space.
#[derive(Debug, Clone, PartialEq)]
pub struct ShapedGlyph {
    /// Font glyph id, `u32::MAX` when the face had no `cmap` entry.
    pub glyph_id: u32,
    /// UTF-8 byte index in the shaped string.
    pub cluster: u32,
    /// Ink origin on the baseline.
    pub x: f32,
    /// Baseline, `y` down.
    pub y: f32,
    /// Horizontal advance in CSS pixels.
    pub advance: f32,
    /// The cluster was kept even though the face does not cover it.
    pub missing: bool,
}

/// Which line decoration a run paints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextDecorationLine {
    /// A line below the text (`text-decoration-line: underline`).
    Underline,
    /// A line above the text (`text-decoration-line: overline`).
    Overline,
    /// A line through the text (`text-decoration-line: line-through`).
    LineThrough,
}

/// Stroke style of a line decoration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextDecorationStyle {
    /// A single solid stroke (`solid`, the initial value).
    Solid,
    /// Two parallel solid strokes (`double`).
    Double,
    /// A dotted stroke (`dotted`).
    Dotted,
    /// A dashed stroke (`dashed`).
    Dashed,
    /// A wavy stroke (`wavy`).
    Wavy,
}

/// A resolved decoration measurement.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DecorationMetric {
    /// An exact CSS pixel value from the computed style.
    Px(f32),
    /// The computed keyword `auto`: the face's suggested metric applies.
    Auto,
}

/// One line decoration across a glyph run.
///
/// `offset` is measured from the run baseline toward the bottom of the page.
/// Underlines use the computed `text-underline-offset`; overlines and
/// line-throughs have no offset property, so their position comes from the
/// face metrics and is always [`DecorationMetric::Auto`].
///
/// A [`DecorationMetric::Px`] thickness is an exact computed length; the raster
/// layer floors it at one device pixel as CSS Text Decoration 4 §2.4 requires,
/// because the device scale is not known here.
#[derive(Debug, Clone, PartialEq)]
pub struct TextDecoration {
    /// Which line this is.
    pub line: TextDecorationLine,
    /// Computed stroke style.
    pub style: TextDecorationStyle,
    /// Straight-alpha linear-light decoration color.
    pub color: LinearColor,
    /// Stroke thickness.
    pub thickness: DecorationMetric,
    /// Offset from the baseline, positive downward.
    pub offset: DecorationMetric,
    /// The decorating box's face, whose metrics `auto` values use, when it is
    /// an ancestor of the run. `None` is the run's own face.
    pub face: Option<Arc<FontFaceId>>,
    /// The box asks for `text-underline-position: right`, which in vertical
    /// typographic mode puts its underline on the right and its overline on the
    /// left.
    pub underline_right: bool,
}

/// Which way a run's decoration lines lie.
///
/// Spec: CSS Writing Modes 4 §4.1 and §6; CSS Text Decoration 4 §2.7.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum LineOrientation {
    /// Across the page, under the text's baseline.
    #[default]
    Horizontal,
    /// Down a column set in vertical typographic mode. The under side is on the
    /// left unless the decorating box asks for the right.
    Column,
    /// Down a column of text turned clockwise, under side on the left, as
    /// `sideways-rl` and `text-orientation: sideways` set it.
    SidewaysUnderLeft,
    /// Down a column of text turned counterclockwise, under side on the right,
    /// as `sideways-lr` sets it.
    SidewaysUnderRight,
}

/// The lines a run's ancestors draw across it.
///
/// Spec: CSS Text Decoration 4 §2: a decorating box keeps the position of its
/// lines across descendants of other sizes and alignments.
#[derive(Debug, Clone, PartialEq)]
pub struct PropagatedDecorations {
    /// Outermost box first. Shared by every run under the same boxes.
    pub lines: Arc<[TextDecoration]>,
    /// The baseline the lines are measured from, `y` down.
    pub baseline: f32,
}

/// One resolved CSS `text-shadow` layer.
///
/// Spec: CSS Text Decoration 4 §4.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextShadow {
    /// Horizontal offset in CSS pixels.
    pub offset_x: f32,
    /// Vertical offset in CSS pixels.
    pub offset_y: f32,
    /// Blur radius in CSS pixels (`>= 0.0`, equal to `2 * sigma`).
    pub blur_radius: f32,
    /// Straight-alpha linear-light shadow color.
    pub color: LinearColor,
}

/// Fill style of a CSS `text-emphasis-style` shape (CSS Text Decoration 4 §3.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextEmphasisFill {
    /// Solid emphasis mark (`filled`).
    Filled,
    /// Hollow emphasis mark (`open`).
    Open,
}

/// Shape keyword of CSS `text-emphasis-style` (CSS Text Decoration 4 §3.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextEmphasisShape {
    /// Small dot (`dot`, U+2022 / U+25E6).
    Dot,
    /// Circle (`circle`, U+25CF / U+25CB).
    Circle,
    /// Double circle (`double-circle`, U+25C9 / U+25CE).
    DoubleCircle,
    /// Triangle (`triangle`, U+25B2 / U+25B3).
    Triangle,
    /// Sesame (`sesame`, U+FE45 / U+FE46).
    Sesame,
}

/// Mark payload of CSS `text-emphasis-style` (CSS Text Decoration 4 §3.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextEmphasisMark {
    /// Built-in emphasis shape rendered as vector geometry.
    Shape {
        /// Solid or hollow fill.
        fill: TextEmphasisFill,
        /// Shape geometry.
        shape: TextEmphasisShape,
    },
    /// Literal emphasis string (first grapheme cluster per spec).
    String(String),
}

/// Resolved CSS emphasis marks for one glyph run (CSS Text Decoration 4 §3).
#[derive(Debug, Clone, PartialEq)]
pub struct TextEmphasis {
    /// Mark shape or string.
    pub mark: TextEmphasisMark,
    /// Straight-alpha linear-light mark color.
    pub color: LinearColor,
    /// `true` for `over` (above horizontal text), `false` for `under`.
    pub over: bool,
    /// Center X coordinates (CSS pixels) for each mark in this run.
    pub centers_x: Vec<f32>,
    /// Font content-area top Y coordinate (CSS pixels) for `over` placement.
    pub content_top: f32,
    /// Font content-area bottom Y coordinate (CSS pixels) for `under` placement.
    pub content_bottom: f32,
}

/// One contiguous run of shaped glyphs, with its face and decorations.
#[derive(Debug, Clone, PartialEq)]
pub struct GlyphRun {
    /// The layout text fragment's box, used as the conservative cull bounds.
    pub bounds: Rect,
    /// Face the glyph ids were shaped with, at [`FontFaceId::size_px`].
    pub face: FontFaceId,
    /// Straight-alpha linear-light text color.
    pub color: LinearColor,
    /// Baseline of the run, `y` of its first glyph; `y` down.
    pub baseline: f32,
    /// Glyphs in visual order, exactly as laid out.
    pub glyphs: Vec<ShapedGlyph>,
    /// The run's own decoration lines, painted per CSS Text Decoration 4 §5.1.
    pub decorations: Vec<TextDecoration>,
    /// Lines of the decorating boxes above the run, which paint first.
    pub propagated: Option<PropagatedDecorations>,
    /// Text shadows in CSS declaration order (painted last-to-first behind glyphs).
    pub shadows: Vec<TextShadow>,
    /// Emphasis marks for this run, when `text-emphasis-style` is not `none`.
    pub emphasis: Option<TextEmphasis>,
    /// Which way the run's decoration lines lie.
    pub orientation: LineOrientation,
}

/// Coverage counters for text painting.
///
/// Counters are reset by every [`super::DisplayListBuilder::build`] and are
/// reported independently of [`super::BuildDiagnostics`] so background-only
/// callers keep their existing accounting.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TextDiagnostics {
    /// Text fragments visited.
    pub text_fragments: usize,
    /// Text fragments that emitted a glyph run.
    pub glyph_runs: usize,
    /// Text fragments with no [`super::StyleMap`] entry.
    pub unstyled_text_fragments: usize,
    /// Text fragments skipped because a font property was not resolvable.
    pub unresolved_faces: usize,
    /// Text fragments skipped because the text color was not resolvable.
    pub unresolved_colors: usize,
    /// Text fragments skipped because their geometry was not representable.
    pub invalid_geometry: usize,
    /// Text fragments skipped because `visibility` hides them.
    pub hidden_text_fragments: usize,
    /// Text fragments skipped because they carry `MathML` scaling.
    pub math_scaled_text: usize,
    /// Glyphs kept with `missing = true` (never substituted).
    pub missing_glyphs: usize,
    /// Decoration lines emitted.
    pub decoration_lines: usize,
    /// Runs whose decoration values were not resolvable; no lines were emitted.
    pub unresolved_decorations: usize,
}

/// A style value paint cannot resolve exactly in this phase.
#[derive(Clone, Copy)]
struct Unresolved;

/// Emits the glyph run for one text fragment, if it is fully resolvable.
///
/// `in_math` is true when a `MathML` box is an ancestor: layout scales those
/// glyphs in a way the fragment does not record, so paint counts the fragment
/// instead of rendering it at the wrong size.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub(super) fn emit_text(
    fragment: &Fragment,
    slot: NodeSlot,
    style: Option<&ComputedStyle>,
    in_math: bool,
    selected: bool,
    skip_inline_background: bool,
    ancestry: Ancestry<'_>,
    diagnostics: &mut TextDiagnostics,
    items: &mut Vec<DisplayItem>,
) {
    diagnostics.text_fragments += 1;
    let Some(style) = style else {
        diagnostics.unstyled_text_fragments += 1;
        return;
    };
    if in_math {
        diagnostics.math_scaled_text += 1;
        return;
    }
    if !super::paints_visible(style) {
        diagnostics.hidden_text_fragments += 1;
        return;
    }
    let Ok(mut face) = face_id(style) else {
        diagnostics.unresolved_faces += 1;
        return;
    };
    if let Some(scaled) = fragment.initial_letter_font_size
        && let Some(px) = narrow(scaled).filter(|size| *size > 0.0)
    {
        face.size_px = px;
    }
    let Ok(color) = text_color(style) else {
        diagnostics.unresolved_colors += 1;
        return;
    };
    let Ok(mut fill_color) = text_fill_color(style, color) else {
        diagnostics.unresolved_colors += 1;
        return;
    };
    // CSS Pseudo-Elements 4 §3.2 and §4. The highlight overlays the selected
    // run. Colors are the system colors the `Highlight` and `HighlightText`
    // keywords resolve to, not a second palette.
    let highlight = if selected { highlight_colors() } else { None };
    if let Some((_, foreground)) = highlight {
        fill_color = foreground;
    }
    let Some(bounds) = super::paint_rect(fragment.rect) else {
        diagnostics.invalid_geometry += 1;
        return;
    };
    let mut glyphs = Vec::with_capacity(fragment.glyphs.len());
    let mut instances = Vec::with_capacity(fragment.glyphs.len());
    for glyph in &fragment.glyphs {
        let Some(shaped) = shaped_glyph(glyph) else {
            diagnostics.invalid_geometry += 1;
            return;
        };
        glyphs.push(shaped);
        instances.push((
            glyph.face_index.map(ae_layout::FaceIndex::get),
            glyph.size_scale(),
        ));
    }
    if glyphs.is_empty() {
        // Layout never builds an empty text fragment; a caller-constructed one
        // has no baseline and no ink, so it paints nothing.
        diagnostics.invalid_geometry += 1;
        return;
    }
    let orientation = line_orientation(style);
    let vertical = orientation != LineOrientation::Horizontal;
    if vertical {
        let ascent = narrow(fragment.line_ascent()).unwrap_or(0.0);
        let column_left = bounds.x0;
        for glyph in &mut glyphs {
            glyph.x = column_left;
            glyph.y += ascent;
        }
    }
    // Snap each glyph's horizontal origin to the device pixel grid.
    // Fractional line offsets from shaped floats otherwise leave antialias
    // seams between adjacent solid glyphs; snapping each glyph position (not
    // the run origin) keeps split text runs aligned with unsplit ones.
    for glyph in &mut glyphs {
        glyph.x = glyph.x.round();
    }
    let baseline = glyphs.first().map_or(0.0, |first| first.y);
    diagnostics.missing_glyphs += glyphs.iter().filter(|glyph| glyph.missing).count();
    let propagated = propagated_decorations(ancestry, style, baseline);
    diagnostics.decoration_lines += propagated.as_ref().map_or(0, |above| above.lines.len());
    // CSS Display 3 §2.6: a `display: contents` element has no box to decorate.
    let boxless = matches!(
        style.get("display"),
        Some(PropertyValue::Keyword(keyword)) if keyword.eq_ignore_ascii_case("contents")
    );
    let own = if boxless {
        Ok(Vec::new())
    } else {
        self::decorations(style, fill_color, face.size_px, ancestry.underline_right)
    };
    let decorations = own.unwrap_or_else(|Unresolved| {
        diagnostics.unresolved_decorations += 1;
        Vec::new()
    });
    diagnostics.decoration_lines += decorations.len();
    let shadows = resolve_text_shadows(style, color, face.size_px);
    // CSS Backgrounds 3 §3.2, CSS 2.2 §9.4.2, and CSS 2.2 §10.6.1. A non-replaced
    // inline paints its background across its font content area on each line rather
    // than the enclosing `line-height` box. The selection overlay uses that same rect.
    let bg_bounds = fragment
        .inline_content_box
        .and_then(|(cy, ch)| {
            super::paint_rect(ae_layout::PhysicalRect {
                x: fragment.rect.x,
                y: cy,
                width: fragment.rect.width,
                height: ch,
            })
        })
        .unwrap_or(bounds);
    let emphasis = resolve_text_emphasis(
        style,
        color,
        vertical,
        bg_bounds,
        &glyphs,
        &fragment.emphasis_marks,
    );
    if !skip_inline_background {
        push_solid(slot, bg_bounds, inline_background(style), items);
    }
    if let Some((background, _)) = highlight {
        push_solid(slot, bg_bounds, Some(background), items);
    }
    push_face_runs(
        slot,
        bounds,
        &face,
        fill_color,
        baseline,
        &glyphs,
        &instances,
        orientation,
        &decorations,
        propagated.as_ref(),
        &shadows,
        emphasis.as_ref(),
        diagnostics,
        items,
    );
}

/// The orientation of the lines of text set in `style`'s writing mode.
fn line_orientation(style: &ComputedStyle) -> LineOrientation {
    let is = |property, value: &str| {
        matches!(
            style.get(property),
            Some(PropertyValue::Keyword(keyword)) if keyword.eq_ignore_ascii_case(value)
        )
    };
    match style.get("writing-mode") {
        Some(PropertyValue::Keyword(keyword)) if !keyword.eq_ignore_ascii_case("horizontal-tb") => {
            if keyword.eq_ignore_ascii_case("sideways-lr") {
                LineOrientation::SidewaysUnderRight
            } else if keyword.eq_ignore_ascii_case("sideways-rl")
                || is("text-orientation", "sideways")
            {
                LineOrientation::SidewaysUnderLeft
            } else {
                LineOrientation::Column
            }
        }
        _ => LineOrientation::Horizontal,
    }
}

/// The side `text-underline-position` puts a vertical underline on: the one it
/// names, else the one the language calls for.
///
/// Spec: CSS Text Decoration 4 §2.7.
fn underline_right(style: &ComputedStyle, right_by_language: bool) -> bool {
    let names = |side: &str| match style.get("text-underline-position") {
        Some(PropertyValue::Keyword(keyword)) => keyword.eq_ignore_ascii_case(side),
        Some(PropertyValue::Tokens(tokens)) => tokens.iter().any(|token| {
            matches!(
                token,
                ComponentValue::PreservedToken(Token::Ident(ident))
                    if ident.eq_ignore_ascii_case(side)
            )
        }),
        _ => false,
    };
    names("right") || (right_by_language && !names("left"))
}

/// What lies above a text run: the lines of its decorating boxes and the
/// baseline of its line box.
#[derive(Clone, Copy)]
pub(super) struct Ancestry<'a> {
    /// The run's language puts an `auto` vertical underline on the right.
    pub(super) underline_right: bool,
    pub(super) lines: Option<&'a Arc<[TextDecoration]>>,
    pub(super) line_baseline: Option<f32>,
}

/// Places the ancestors' lines for one run. A run shifted off its line's
/// baseline by its own `vertical-align` leaves them on the line's baseline.
///
/// Spec: CSS Text Decoration 4 §2.
fn propagated_decorations(
    ancestry: Ancestry<'_>,
    style: &ComputedStyle,
    run_baseline: f32,
) -> Option<PropagatedDecorations> {
    let lines = ancestry.lines.filter(|lines| !lines.is_empty())?;
    let aligned = match style.get("vertical-align") {
        None => true,
        Some(PropertyValue::Keyword(keyword)) => keyword.eq_ignore_ascii_case("baseline"),
        Some(_) => false,
    };
    let baseline = match ancestry.line_baseline {
        Some(line) if !aligned => line,
        _ => run_baseline,
    };
    Some(PropagatedDecorations {
        lines: Arc::clone(lines),
        baseline,
    })
}

/// Resolves the lines of the decorating boxes `boxes`, outermost first. Each
/// takes its color and stroke from its box and its face from
/// [`Decorating::metrics`].
///
/// Spec: CSS Text Decoration 4 §2 and §5.1.
pub(super) fn ancestor_lines(
    boxes: &[Decorating],
    shared: &mut SharedLines,
    diagnostics: &mut TextDiagnostics,
) -> Arc<[TextDecoration]> {
    let mut lines = Vec::new();
    for decorating in boxes {
        let known = decorating.id.and_then(|id| shared.boxes.get(&id).cloned());
        let resolved = known.unwrap_or_else(|| {
            let resolved = box_lines(decorating, shared);
            if let Some(id) = decorating.id {
                shared.boxes.insert(id, resolved.clone());
            }
            resolved
        });
        match resolved {
            Ok(own) => lines.extend_from_slice(&own),
            Err(Unresolved) => diagnostics.unresolved_decorations += 1,
        }
    }
    shared.list(lines)
}

/// The lines one decorating box draws, with its face.
fn box_lines(
    decorating: &Decorating,
    shared: &mut SharedLines,
) -> Result<Arc<[TextDecoration]>, Unresolved> {
    let style = &decorating.style;
    let face = face_id(&decorating.metrics)?;
    let color = text_fill_color(style, text_color(style)?)?;
    let size = face_id(style)?.size_px;
    let mut lines = decorations(style, color, size, decorating.underline_right)?;
    if !lines.is_empty() {
        let face = shared.face(face);
        for line in &mut lines {
            line.face = Some(Arc::clone(&face));
        }
    }
    Ok(lines.into())
}

/// Faces and lists of lines already built, so boxes that draw alike share them
/// however many chains of boxes there are.
#[derive(Default)]
pub(super) struct SharedLines {
    /// What each box resolved to.
    boxes: HashMap<BoxId, Result<Arc<[TextDecoration]>, Unresolved>>,
    faces: HashMap<FaceBits, Arc<FontFaceId>>,
    /// Lists by the hash of their lines.
    lists: HashMap<u64, Vec<Arc<[TextDecoration]>>>,
}

/// Every field of a [`FontFaceId`], with its numbers as bits.
type FaceBits = (Vec<String>, u16, bool, u32, u32, Option<usize>);

impl SharedLines {
    fn face(&mut self, face: FontFaceId) -> Arc<FontFaceId> {
        let key = (
            face.families.clone(),
            face.weight,
            face.italic,
            face.stretch.to_bits(),
            face.size_px.to_bits(),
            face.face_index,
        );
        Arc::clone(self.faces.entry(key).or_insert_with(|| Arc::new(face)))
    }

    fn list(&mut self, lines: Vec<TextDecoration>) -> Arc<[TextDecoration]> {
        let mut hasher = DefaultHasher::new();
        for line in &lines {
            std::mem::discriminant(&line.line).hash(&mut hasher);
            std::mem::discriminant(&line.style).hash(&mut hasher);
            [line.color.r, line.color.g, line.color.b, line.color.a]
                .map(f32::to_bits)
                .hash(&mut hasher);
            for metric in [line.thickness, line.offset] {
                match metric {
                    DecorationMetric::Auto => None,
                    DecorationMetric::Px(px) => Some(px.to_bits()),
                }
                .hash(&mut hasher);
            }
            line.face.as_ref().map(Arc::as_ptr).hash(&mut hasher);
            line.underline_right.hash(&mut hasher);
        }
        let known = self.lists.entry(hasher.finish()).or_default();
        if let Some(list) = known.iter().find(|list| list[..] == lines[..]) {
            return Arc::clone(list);
        }
        let list: Arc<[TextDecoration]> = lines.into();
        known.push(Arc::clone(&list));
        list
    }
}

#[allow(clippy::too_many_arguments)]
fn push_face_runs(
    slot: NodeSlot,
    bounds: Rect,
    face: &FontFaceId,
    color: LinearColor,
    baseline: f32,
    glyphs: &[ShapedGlyph],
    instances: &[(Option<usize>, f32)],
    orientation: LineOrientation,
    decorations: &[TextDecoration],
    propagated: Option<&PropagatedDecorations>,
    shadows: &[TextShadow],
    emphasis: Option<&TextEmphasis>,
    diagnostics: &mut TextDiagnostics,
    items: &mut Vec<DisplayItem>,
) {
    let mut start = 0_usize;
    while start < glyphs.len() {
        let current = instances[start];
        let mut end = start + 1;
        while end < glyphs.len() && instances[end] == current {
            end += 1;
        }
        let mut run_face = face.clone();
        (run_face.face_index, run_face.glyph_scale) = current;
        let run_decorations = if start == 0 {
            decorations.to_vec()
        } else {
            Vec::new()
        };
        let run_propagated = if start == 0 {
            propagated.cloned()
        } else {
            None
        };
        let run_emphasis = if start == 0 { emphasis.cloned() } else { None };
        items.push(DisplayItem {
            node: slot,
            kind: DisplayItemKind::GlyphRun(GlyphRun {
                bounds,
                face: run_face,
                color,
                baseline,
                glyphs: glyphs[start..end].to_vec(),
                decorations: run_decorations,
                propagated: run_propagated,
                shadows: shadows.to_vec(),
                emphasis: run_emphasis,
                orientation,
            }),
            transform: TransformNodeId::ROOT,
            clip: None,
            effect: EffectNodeId::ROOT,
            scroll: ScrollNodeId::ROOT,
        });
        diagnostics.glyph_runs += 1;
        start = end;
    }
}

/// Resolves `text-shadow` (`none | <shadow>#`).
///
/// Spec: CSS Text Decoration 4 §4.
fn resolve_text_shadows(
    style: &ComputedStyle,
    current_linear: LinearColor,
    size_px: f32,
) -> Vec<TextShadow> {
    let Some(value) = style.get("text-shadow") else {
        return Vec::new();
    };
    let tokens = match value {
        PropertyValue::Keyword(kw) if kw.eq_ignore_ascii_case("none") => return Vec::new(),
        PropertyValue::Tokens(tokens) => tokens,
        _ => return Vec::new(),
    };
    let root_font_size = style.root_font_size_px.unwrap_or(16.0);
    let em_px = f64::from(size_px);
    let ctx = ae_css::ValueContext {
        font_size: em_px,
        root_font_size,
        line_height: em_px * 1.2,
        root_line_height: root_font_size * 1.2,
        percentage_basis: None,
        root_metrics: style.root_metrics().unwrap_or_default(),
        ..ae_css::ValueContext::default()
    };
    let current = style.current_color();
    let dark = style.dark_color_scheme;
    let items = ae_css::parser::split_top_level_commas(tokens);
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(shadow) = parse_text_shadow_item(item, &ctx, current, current_linear, dark) else {
            return Vec::new();
        };
        if shadow.color.a > 0.0 {
            out.push(shadow);
        }
    }
    out
}

fn space_groups(values: &[ComponentValue]) -> Vec<&[ComponentValue]> {
    let mut groups = Vec::new();
    let mut start = None;
    for (idx, value) in values.iter().enumerate() {
        if matches!(value, ComponentValue::PreservedToken(Token::Whitespace)) {
            if let Some(begin) = start.take() {
                groups.push(&values[begin..idx]);
            }
        } else if start.is_none() {
            start = Some(idx);
        }
    }
    if let Some(begin) = start {
        groups.push(&values[begin..]);
    }
    groups
}

fn parse_text_shadow_item(
    tokens: &[ComponentValue],
    ctx: &ae_css::ValueContext,
    current: ae_css::color::Rgba,
    current_linear: LinearColor,
    dark: bool,
) -> Option<TextShadow> {
    let groups = space_groups(tokens);
    if groups.is_empty() {
        return None;
    }
    let mut color: Option<LinearColor> = None;
    let mut lengths: Option<Vec<f64>> = None;
    let mut idx = 0;
    while idx < groups.len() {
        let group = groups[idx];
        if let Some(px) = text_shadow_length_px(group, ctx) {
            if lengths.is_some() {
                return None;
            }
            let mut run = vec![px];
            idx += 1;
            while idx < groups.len() && run.len() < 3 {
                if let Some(next_px) = text_shadow_length_px(groups[idx], ctx) {
                    run.push(next_px);
                    idx += 1;
                } else {
                    break;
                }
            }
            if run.len() < 2 {
                return None;
            }
            lengths = Some(run);
            continue;
        }
        if color.is_none()
            && let Ok(parsed) = ae_css::color::parse_color_from_values(group)
        {
            color = Some(linear(parsed.resolve(current, dark)).ok()?);
            idx += 1;
            continue;
        }
        return None;
    }
    let lengths = lengths?;
    let blur = lengths.get(2).copied().unwrap_or(0.0);
    if blur < 0.0 || !blur.is_finite() {
        return None;
    }
    Some(TextShadow {
        offset_x: narrow(lengths[0])?,
        offset_y: narrow(lengths[1])?,
        blur_radius: narrow(blur)?,
        color: color.unwrap_or(current_linear),
    })
}

fn text_shadow_length_px(group: &[ComponentValue], ctx: &ae_css::ValueContext) -> Option<f64> {
    let lp = LengthPercentage::parse(group).ok()?;
    if matches!(lp, LengthPercentage::Percentage(_)) {
        return None;
    }
    lp.resolve(ctx).filter(|px| px.is_finite())
}

/// Resolves `text-emphasis-style`, `text-emphasis-color`, and `text-emphasis-position`.
///
/// Spec: CSS Text Decoration 4 §3.1–§3.3.
fn resolve_text_emphasis(
    style: &ComputedStyle,
    current_linear: LinearColor,
    vertical: bool,
    bg_bounds: Rect,
    glyphs: &[ShapedGlyph],
    fragment_centers: &[f64],
) -> Option<TextEmphasis> {
    let (mark, shorthand_color) = parse_emphasis_style_and_color(style, vertical)?;
    let color = match style.get("text-emphasis-color") {
        Some(PropertyValue::Color(rgba)) => linear(*rgba).ok()?,
        Some(PropertyValue::DynamicColor(dynamic)) => {
            linear(dynamic.resolve(style.current_color(), style.dark_color_scheme)).ok()?
        }
        Some(PropertyValue::Keyword(kw)) if kw.eq_ignore_ascii_case("currentcolor") => {
            current_linear
        }
        _ => shorthand_color.unwrap_or(current_linear),
    };
    if color.a <= 0.0 {
        return None;
    }
    let over = !emphasis_is_under(style);
    let centers_x: Vec<f32> = if fragment_centers.is_empty() {
        glyphs
            .iter()
            .filter(|g| !g.missing && g.glyph_id != u32::MAX && g.advance > 0.0)
            .map(|g| g.x + g.advance * 0.5)
            .collect()
    } else {
        fragment_centers.iter().filter_map(|&x| narrow(x)).collect()
    };
    if centers_x.is_empty() {
        return None;
    }
    Some(TextEmphasis {
        mark,
        color,
        over,
        centers_x,
        content_top: bg_bounds.y0,
        content_bottom: bg_bounds.y1,
    })
}

fn parse_emphasis_style_and_color(
    style: &ComputedStyle,
    vertical: bool,
) -> Option<(TextEmphasisMark, Option<LinearColor>)> {
    if let Some(value) = style.get("text-emphasis-style") {
        let mark = parse_emphasis_style_value(value, vertical)?;
        return Some((mark, None));
    }
    let Some(PropertyValue::Tokens(tokens)) = style.get("text-emphasis") else {
        return None;
    };
    let groups = space_groups(tokens);
    let mut style_tokens = Vec::new();
    let mut color = None;
    let current = style.current_color();
    let dark = style.dark_color_scheme;
    for group in groups {
        if color.is_none()
            && let Ok(parsed) = ae_css::color::parse_color_from_values(group)
        {
            color = Some(linear(parsed.resolve(current, dark)).ok()?);
            continue;
        }
        style_tokens.extend_from_slice(group);
    }
    let mark = if style_tokens.is_empty() {
        return None;
    } else {
        parse_emphasis_style_value(&PropertyValue::Tokens(style_tokens), vertical)?
    };
    Some((mark, color))
}

fn parse_emphasis_style_value(value: &PropertyValue, vertical: bool) -> Option<TextEmphasisMark> {
    let default_shape = if vertical {
        TextEmphasisShape::Sesame
    } else {
        TextEmphasisShape::Circle
    };
    let mut fill: Option<TextEmphasisFill> = None;
    let mut shape: Option<TextEmphasisShape> = None;
    let apply_kw = |kw: &str,
                    fill: &mut Option<TextEmphasisFill>,
                    shape: &mut Option<TextEmphasisShape>|
     -> Option<bool> {
        let lower = kw.to_ascii_lowercase();
        match lower.as_str() {
            "none" => Some(false),
            "filled" if fill.is_none() => {
                *fill = Some(TextEmphasisFill::Filled);
                Some(true)
            }
            "open" if fill.is_none() => {
                *fill = Some(TextEmphasisFill::Open);
                Some(true)
            }
            "dot" if shape.is_none() => {
                *shape = Some(TextEmphasisShape::Dot);
                Some(true)
            }
            "circle" if shape.is_none() => {
                *shape = Some(TextEmphasisShape::Circle);
                Some(true)
            }
            "double-circle" if shape.is_none() => {
                *shape = Some(TextEmphasisShape::DoubleCircle);
                Some(true)
            }
            "triangle" if shape.is_none() => {
                *shape = Some(TextEmphasisShape::Triangle);
                Some(true)
            }
            "sesame" if shape.is_none() => {
                *shape = Some(TextEmphasisShape::Sesame);
                Some(true)
            }
            _ => None,
        }
    };
    match value {
        PropertyValue::Keyword(kw) => {
            if !apply_kw(kw, &mut fill, &mut shape)? {
                return None;
            }
        }
        PropertyValue::Tokens(tokens) => {
            let non_ws: Vec<&ComponentValue> = tokens
                .iter()
                .filter(|cv| !matches!(cv, ComponentValue::PreservedToken(Token::Whitespace)))
                .collect();
            if let [ComponentValue::PreservedToken(Token::String(text))] = non_ws.as_slice() {
                return (!text.is_empty()).then(|| TextEmphasisMark::String(text.clone()));
            }
            if non_ws.is_empty() {
                return None;
            }
            for cv in non_ws {
                let ComponentValue::PreservedToken(Token::Ident(kw)) = cv else {
                    return None;
                };
                if !apply_kw(kw, &mut fill, &mut shape)? {
                    return None;
                }
            }
        }
        _ => return None,
    }
    Some(TextEmphasisMark::Shape {
        fill: fill.unwrap_or(TextEmphasisFill::Filled),
        shape: shape.unwrap_or(default_shape),
    })
}

fn emphasis_is_under(style: &ComputedStyle) -> bool {
    match style.get("text-emphasis-position") {
        Some(PropertyValue::Keyword(kw)) => kw.eq_ignore_ascii_case("under"),
        Some(PropertyValue::Tokens(tokens)) => tokens.iter().any(|cv| {
            matches!(cv, ComponentValue::PreservedToken(Token::Ident(kw)) if kw.eq_ignore_ascii_case("under"))
        }),
        _ => false,
    }
}

/// Resolves the face identity a run's glyph ids belong to.
fn face_id(style: &ComputedStyle) -> Result<FontFaceId, Unresolved> {
    let size_px = style.font_size_px().ok_or(Unresolved)?;
    let weight = font_weight(style).ok_or(Unresolved)?;
    let (italic, oblique_deg) = font_style_slant(style).ok_or(Unresolved)?;
    let stretch = font_stretch(style).ok_or(Unresolved)?;
    let size_px = narrow(size_px)
        .filter(|size| *size >= 0.0)
        .ok_or(Unresolved)?;
    let stretch = narrow(stretch)
        .filter(|stretch| *stretch >= 0.0)
        .ok_or(Unresolved)?;
    Ok(FontFaceId {
        families: ae_layout::font_families(style),
        weight,
        italic,
        oblique_deg: oblique_deg.and_then(narrow),
        stretch,
        size_px,
        glyph_scale: 1.0,
        face_index: None,
        variations: ae_layout::font_variations(style),
        optical_sizing: ae_layout::optical_sizing(style),
        palette: font_palette(style),
        synthesis: FontSynthesisFlags {
            weight: synth_allowed(style, "font-synthesis-weight"),
            // Spec: CSS Fonts 4 §7.3 — `oblique-only` may synthesize oblique
            // requests but never an italic one.
            style: synth_allowed(style, "font-synthesis-style")
                && !(ae_layout::synthesis_style_oblique_only(style)
                    && italic
                    && oblique_deg.is_none()),
            italic_oblique_fallback: !ae_layout::synthesis_style_oblique_only(style),
        },
    })
}

fn font_palette(style: &ComputedStyle) -> FontPaletteMode {
    match style.get("font-palette") {
        Some(PropertyValue::Keyword(keyword)) => palette_keyword(keyword),
        Some(PropertyValue::Tokens(values)) => {
            let significant: Vec<&ComponentValue> = values
                .iter()
                .filter(|value| !matches!(value, ComponentValue::PreservedToken(Token::Whitespace)))
                .collect();
            palette_operand(&significant).unwrap_or_default()
        }
        _ => FontPaletteMode::Normal,
    }
}

/// One `font-palette` keyword or `<dashed-ident>` (CSS Fonts 4 §9.1).
fn palette_keyword(keyword: &str) -> FontPaletteMode {
    if keyword.starts_with("--") {
        return FontPaletteMode::Named(keyword.to_owned());
    }
    match keyword.to_ascii_lowercase().as_str() {
        "light" => FontPaletteMode::Light,
        "dark" => FontPaletteMode::Dark,
        _ => FontPaletteMode::Normal,
    }
}

/// One palette operand: a keyword, a `<dashed-ident>`, or a nested
/// `palette-mix()` (CSS Fonts 4 §9.1).
fn palette_operand(values: &[&ComponentValue]) -> Option<FontPaletteMode> {
    match values {
        [ComponentValue::PreservedToken(Token::Ident(ident))] => Some(palette_keyword(ident)),
        [ComponentValue::Function { name, value }] if name.eq_ignore_ascii_case("palette-mix") => {
            parse_palette_mix(value)
        }
        _ => None,
    }
}

/// Parses `palette-mix(in <space>, A <pct>?, B <pct>?)`.
///
/// Spec: CSS Fonts 4 §9.1 with the CSS Color 5 §3.1 percentage
/// normalization: a missing percentage is the complement of the given one,
/// and both missing means an even mix.
fn parse_palette_mix(args: &[ComponentValue]) -> Option<FontPaletteMode> {
    let significant: Vec<&ComponentValue> = args
        .iter()
        .filter(|value| !matches!(value, ComponentValue::PreservedToken(Token::Whitespace)))
        .collect();
    let mut groups: Vec<Vec<&ComponentValue>> = vec![Vec::new()];
    for value in significant {
        if matches!(value, ComponentValue::PreservedToken(Token::Comma)) {
            groups.push(Vec::new());
        } else if let Some(last) = groups.last_mut() {
            last.push(value);
        }
    }
    let [space, first_group, second_group] = groups.as_slice() else {
        return None;
    };
    let [
        ComponentValue::PreservedToken(Token::Ident(in_kw)),
        ComponentValue::PreservedToken(Token::Ident(space_kw)),
    ] = space.as_slice()
    else {
        return None;
    };
    if !in_kw.eq_ignore_ascii_case("in") {
        return None;
    }
    // Only sRGB interpolation is representable here; other spaces fall back
    // to `normal` at the resolver rather than mis-mixing.
    if !space_kw.eq_ignore_ascii_case("srgb") {
        return None;
    }
    let (first, first_pct) = split_palette_percent(first_group)?;
    let (second, second_pct) = split_palette_percent(second_group)?;
    // Spec: CSS Color 5 §3.1 — percentage normalization.
    let second_weight = match (first_pct, second_pct) {
        (None, None) => 50.0,
        (Some(p1), None) => 100.0 - p1,
        (None, Some(p2)) => p2,
        (Some(p1), Some(p2)) => {
            let sum = p1 + p2;
            if sum <= 0.0 {
                return None;
            }
            p2 / sum * 100.0
        }
    };
    if !(0.0..=100.0).contains(&second_weight) {
        return None;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let second_permille = (second_weight * 10.0).round() as u16;
    Some(FontPaletteMode::Mix {
        first: Box::new(first),
        second: Box::new(second),
        second_permille,
    })
}

/// Splits one mix operand group into its palette and optional percentage.
fn split_palette_percent(group: &[&ComponentValue]) -> Option<(FontPaletteMode, Option<f64>)> {
    match group {
        [
            rest @ ..,
            ComponentValue::PreservedToken(Token::Percentage { value, .. }),
        ] => {
            if !(0.0..=100.0).contains(value) {
                return None;
            }
            Some((palette_operand(rest)?, Some(*value)))
        }
        _ => Some((palette_operand(group)?, None)),
    }
}

/// Checks the expanded `font-synthesis-*` longhand (`ae-style` expands the
/// `font-synthesis` shorthand in cascade order per CSS Fonts 4 §7.3).
fn synth_allowed(style: &ComputedStyle, longhand: &str) -> bool {
    !matches!(
        style.get(longhand),
        Some(PropertyValue::Keyword(kw)) if kw.eq_ignore_ascii_case("none")
    )
}

/// Resolves the computed `color`, falling back to the initial `CanvasText`.
fn text_color(style: &ComputedStyle) -> Result<LinearColor, Unresolved> {
    let rgba = match style.get("color") {
        // CSS Color 4 §3.1: the initial `color` is `CanvasText`, which this
        // engine's cascade resolves to opaque black.
        None => Rgba::from_u8(0, 0, 0, 255),
        Some(PropertyValue::Color(rgba)) => *rgba,
        // The cascade freezes `color` itself; a live dynamic only arrives
        // from hand-built styles and resolves against the inherited color
        // (black here, matching `current_color()`).
        Some(PropertyValue::DynamicColor(dynamic)) => dynamic.resolve(style.current_color(), false),
        // CSS Color 4 §4.4: `currentcolor` on `color` itself is treated as
        // `inherit`, which the resolver already applied; keep the engine's
        // documented resolution for hand-built styles.
        Some(PropertyValue::Keyword(keyword)) if keyword.eq_ignore_ascii_case("currentcolor") => {
            style.current_color()
        }
        Some(_) => return Err(Unresolved),
    };
    linear(rgba)
}

/// Resolves `-webkit-text-fill-color`, falling back to `color` when unset or `currentcolor`.
///
/// Spec: W3C Compatibility Standard §4.2 (`-webkit-text-fill-color`).
fn text_fill_color(
    style: &ComputedStyle,
    fallback_color: LinearColor,
) -> Result<LinearColor, Unresolved> {
    let Some(value) = style.get("-webkit-text-fill-color") else {
        return Ok(fallback_color);
    };
    let rgba = match value {
        PropertyValue::Color(rgba) => *rgba,
        PropertyValue::DynamicColor(dynamic) => dynamic.resolve(style.current_color(), false),
        PropertyValue::Keyword(keyword) if keyword.eq_ignore_ascii_case("currentcolor") => {
            return Ok(fallback_color);
        }
        _ => return Err(Unresolved),
    };
    linear(rgba)
}

/// Resolves the decoration lines of one run.
///
/// Returns no lines when the computed `text-decoration-line` is absent or
/// `none`. Any single decoration value that cannot be resolved exactly discards
/// all lines for the run so a partially correct decoration set is never painted.
fn decorations(
    style: &ComputedStyle,
    text_color: LinearColor,
    size_px: f32,
    right_by_language: bool,
) -> Result<Vec<TextDecoration>, Unresolved> {
    let lines = decoration_lines(style)?;
    if lines.is_empty() {
        return Ok(Vec::new());
    }
    let style_value = decoration_style(style)?;
    let color = decoration_color(style, text_color)?;
    let em_px = f64::from(size_px);
    let thickness = decoration_metric(style.get("text-decoration-thickness"), style, em_px, false)?;
    // Only underlines read `text-underline-offset`; an unresolvable value must
    // not discard overlines or line-throughs that do not depend on it.
    let underline_offset = if lines.contains(&TextDecorationLine::Underline) {
        decoration_metric(style.get("text-underline-offset"), style, em_px, true)?
    } else {
        DecorationMetric::Auto
    };
    Ok(lines
        .into_iter()
        .map(|line| TextDecoration {
            line,
            style: style_value,
            color,
            thickness,
            offset: match line {
                TextDecorationLine::Underline => underline_offset,
                // CSS Text Decoration 4 §2.5 and §2.8: only underlines have a
                // computed offset; the other lines are placed from face metrics.
                TextDecorationLine::Overline | TextDecorationLine::LineThrough => {
                    DecorationMetric::Auto
                }
            },
            face: None,
            underline_right: underline_right(style, right_by_language),
        })
        .collect())
}

/// Parses `text-decoration-line` into the lines it requests.
fn decoration_lines(style: &ComputedStyle) -> Result<Vec<TextDecorationLine>, Unresolved> {
    let mut lines = Vec::new();
    let Some(value) = style.get("text-decoration-line") else {
        return Ok(lines);
    };
    match value {
        PropertyValue::Keyword(keyword) => push_line(&mut lines, keyword)?,
        PropertyValue::Tokens(tokens) => {
            for token in tokens {
                match token {
                    ComponentValue::PreservedToken(Token::Whitespace) => {}
                    ComponentValue::PreservedToken(Token::Ident(ident)) => {
                        push_line(&mut lines, ident)?;
                    }
                    _ => return Err(Unresolved),
                }
            }
        }
        _ => return Err(Unresolved),
    }
    Ok(lines)
}

/// Adds one `text-decoration-line` keyword, rejecting unknown values.
fn push_line(lines: &mut Vec<TextDecorationLine>, keyword: &str) -> Result<(), Unresolved> {
    let line = match keyword.to_ascii_lowercase().as_str() {
        // CSS Text Decoration 4 §2.1: `none` adds no line, and conforming user
        // agents may simply not blink.
        "none" | "blink" => return Ok(()),
        "underline" => TextDecorationLine::Underline,
        "overline" => TextDecorationLine::Overline,
        "line-through" => TextDecorationLine::LineThrough,
        _ => return Err(Unresolved),
    };
    if !lines.contains(&line) {
        lines.push(line);
    }
    Ok(())
}

/// Resolves `text-decoration-style`.
fn decoration_style(style: &ComputedStyle) -> Result<TextDecorationStyle, Unresolved> {
    let keyword = match style.get("text-decoration-style") {
        // CSS Text Decoration 4 §2.2: the initial value is `solid`.
        None => return Ok(TextDecorationStyle::Solid),
        Some(PropertyValue::Keyword(keyword)) => keyword.to_ascii_lowercase(),
        Some(_) => return Err(Unresolved),
    };
    match keyword.as_str() {
        "solid" => Ok(TextDecorationStyle::Solid),
        "double" => Ok(TextDecorationStyle::Double),
        "dotted" => Ok(TextDecorationStyle::Dotted),
        "dashed" => Ok(TextDecorationStyle::Dashed),
        "wavy" => Ok(TextDecorationStyle::Wavy),
        _ => Err(Unresolved),
    }
}

/// Resolves `text-decoration-color` against the run's text color.
fn decoration_color(
    style: &ComputedStyle,
    text_color: LinearColor,
) -> Result<LinearColor, Unresolved> {
    match style.get("text-decoration-color") {
        // CSS Text Decoration 4 §2.3: the initial value is `currentcolor`.
        None => Ok(text_color),
        Some(PropertyValue::Color(rgba)) => linear(*rgba),
        // The cascade keeps `currentcolor` dynamic until it can resolve
        // against the element's own computed `color` (CSS Color 4 §4.4).
        Some(PropertyValue::DynamicColor(dynamic)) => {
            linear(dynamic.resolve(style.current_color(), false))
        }
        Some(PropertyValue::Keyword(keyword)) if keyword.eq_ignore_ascii_case("currentcolor") => {
            Ok(text_color)
        }
        Some(_) => Err(Unresolved),
    }
}

/// Resolves one decoration length against the run's em size and style context.
///
/// `allow_negative` is false for thickness, which CSS requires to be
/// non-negative (CSS Text Decoration 4 §2.4).
fn decoration_metric(
    value: Option<&PropertyValue>,
    style: &ComputedStyle,
    em_px: f64,
    allow_negative: bool,
) -> Result<DecorationMetric, Unresolved> {
    let px = match value {
        // CSS Text Decoration 4 §2.4/§2.8: the initial value is `auto`.
        None => return Ok(DecorationMetric::Auto),
        Some(PropertyValue::Keyword(keyword)) if keyword.eq_ignore_ascii_case("auto") => {
            return Ok(DecorationMetric::Auto);
        }
        Some(value) => length_px(value, style, em_px).ok_or(Unresolved)?,
    };
    if !px.is_finite() || (!allow_negative && px < 0.0) {
        return Err(Unresolved);
    }
    Ok(DecorationMetric::Px(narrow(px).ok_or(Unresolved)?))
}

/// Resolves a computed length-percentage or token value to CSS pixels.
///
/// Spec: CSS Text Decoration 4 §2.4 (`text-decoration-thickness`) and §2.8
/// (`text-underline-offset`) — percentages resolve against `1em` (`em_px`),
/// while relative lengths and CSS math functions resolve against the element's
/// `ValueContext` (CSS Values 4 §6, §10).
fn length_px(value: &PropertyValue, style: &ComputedStyle, em_px: f64) -> Option<f64> {
    let mut ctx = super::box_decoration::gradient::gradient_value_context(style);
    ctx.font_size = em_px;
    ctx.percentage_basis = Some(em_px);
    match value {
        // CSS Values 4 §6: a zero length needs no unit.
        PropertyValue::Number(number) => (*number == 0.0).then_some(0.0),
        PropertyValue::LengthPercentage(length) => length_percentage_px(length, &ctx),
        PropertyValue::Percentage(percent) => {
            let px = percent / 100.0 * em_px;
            px.is_finite().then_some(px)
        }
        // `text-decoration-thickness` and `text-underline-offset` are not in the
        // typed length grammar, so the cascade stores their dimensions as tokens.
        PropertyValue::Tokens(tokens) => {
            let length = LengthPercentage::parse(tokens).ok()?;
            length_percentage_px(&length, &ctx)
        }
        _ => None,
    }
}

fn length_percentage_px(length: &LengthPercentage, ctx: &ValueContext) -> Option<f64> {
    length.resolve(ctx).filter(|px| px.is_finite())
}

/// Resolves `font-weight` to the numeric face weight.
///
/// Spec: CSS Fonts 4 §2.2. `bolder`/`lighter` depend on the parent's weight,
/// which the fragment does not carry.
fn font_weight(style: &ComputedStyle) -> Option<u16> {
    match style.get("font-weight") {
        None => Some(400),
        Some(PropertyValue::Keyword(keyword)) => match keyword.to_ascii_lowercase().as_str() {
            "normal" => Some(400),
            "bold" => Some(700),
            _ => None,
        },
        Some(PropertyValue::Number(number)) => finite_weight(*number),
        Some(_) => None,
    }
}

fn finite_weight(value: f64) -> Option<u16> {
    if !value.is_finite() {
        return None;
    }
    let rounded = value.round();
    if !(1.0..=1000.0).contains(&rounded) {
        return None;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let weight = rounded as u16;
    Some(weight)
}

/// Resolves `font-style` to the italic flag used for face selection.
/// Computed `font-style` as `(italic, oblique_deg)` (CSS Fonts 4 §2.4).
fn font_style_slant(style: &ComputedStyle) -> Option<(bool, Option<f64>)> {
    ae_layout::font_style_slant(style)
}

/// Resolves `font-stretch` to a percentage.
///
/// Spec: CSS Fonts 4 §2.3.
fn font_stretch(style: &ComputedStyle) -> Option<f64> {
    match style.get("font-stretch") {
        None => Some(100.0),
        Some(PropertyValue::Keyword(keyword)) => stretch_keyword(keyword),
        Some(
            PropertyValue::Percentage(percent)
            | PropertyValue::LengthPercentage(LengthPercentage::Percentage(percent)),
        ) => Some(*percent),
        Some(_) => None,
    }
}

fn stretch_keyword(keyword: &str) -> Option<f64> {
    Some(match keyword.to_ascii_lowercase().as_str() {
        "ultra-condensed" => 50.0,
        "extra-condensed" => 62.5,
        "condensed" => 75.0,
        "semi-condensed" => 87.5,
        "normal" => 100.0,
        "semi-expanded" => 112.5,
        "expanded" => 125.0,
        "extra-expanded" => 150.0,
        "ultra-expanded" => 200.0,
        _ => return None,
    })
}

/// Narrows one laid-out glyph without changing its geometry.
fn shaped_glyph(glyph: &PositionedGlyph) -> Option<ShapedGlyph> {
    Some(ShapedGlyph {
        glyph_id: glyph.glyph_id,
        cluster: glyph.cluster,
        x: finite(narrow(glyph.x)?)?,
        y: finite(narrow(glyph.y)?)?,
        advance: finite(narrow(glyph.advance)?)?,
        missing: glyph.missing(),
    })
}

/// Paints one solid rect when `color` resolved.
fn push_solid(
    slot: NodeSlot,
    bounds: Rect,
    color: Option<LinearColor>,
    items: &mut Vec<DisplayItem>,
) {
    let Some(color) = color else {
        return;
    };
    items.push(DisplayItem {
        node: slot,
        kind: DisplayItemKind::SolidRect {
            rect: bounds,
            color,
        },
        transform: TransformNodeId::ROOT,
        clip: None,
        effect: EffectNodeId::ROOT,
        scroll: ScrollNodeId::ROOT,
    });
}

/// Background of a non-replaced inline, painted on the text run's line box.
///
/// A block's background is already the element's box. Painting it again on the
/// run would composite a translucent color twice. `display: inline` is the span
/// case that generates no box of its own.
pub(super) fn inline_background(style: &ComputedStyle) -> Option<LinearColor> {
    if !is_inline_display(style) {
        return None;
    }
    let rgba = match style.get("background-color") {
        Some(PropertyValue::Color(rgba)) if rgba.a > 0.0 => *rgba,
        Some(PropertyValue::DynamicColor(dynamic)) => {
            let resolved = dynamic.resolve(style.current_color(), false);
            if resolved.a <= 0.0 {
                return None;
            }
            resolved
        }
        Some(PropertyValue::Keyword(keyword)) if keyword.eq_ignore_ascii_case("currentcolor") => {
            let resolved = style.current_color();
            if resolved.a <= 0.0 {
                return None;
            }
            resolved
        }
        _ => return None,
    };
    linear(rgba).ok()
}

/// Whether this run's element is a non-replaced inline.
///
/// The initial value of `display` is `inline`. A computed style omits that
/// longhand when no rule set it, which is the normal span. A block box sets
/// `display` explicitly, so its text run does not paint a second background.
pub(super) fn is_inline_display(style: &ComputedStyle) -> bool {
    match style.get("display") {
        None => true,
        Some(PropertyValue::Keyword(keyword)) => {
            keyword.eq_ignore_ascii_case("inline") || keyword.eq_ignore_ascii_case("run-in")
        }
        Some(_) => false,
    }
}

/// `Highlight` background and `HighlightText` foreground, or `None` when either
/// name is absent from the system-color table.
fn highlight_colors() -> Option<(LinearColor, LinearColor)> {
    Some((system_linear("highlight")?, system_linear("highlighttext")?))
}

/// One system color in the paint color space.
fn system_linear(name: &str) -> Option<LinearColor> {
    linear(ae_css::color::lookup_system_color(name)?).ok()
}

/// Converts a computed sRGB color into the paint color space.
fn linear(rgba: Rgba) -> Result<LinearColor, Unresolved> {
    Color::srgb(rgba.r, rgba.g, rgba.b, rgba.a)
        .map(Color::to_linear_srgb)
        .map_err(|_| Unresolved)
}

/// Narrows an `f64` layout value into the `f32` render space.
#[allow(clippy::cast_possible_truncation)]
pub(super) fn narrow(value: f64) -> Option<f32> {
    let narrowed = value as f32;
    narrowed.is_finite().then_some(narrowed)
}

fn finite(value: f32) -> Option<f32> {
    value.is_finite().then_some(value)
}

#[cfg(test)]
mod tests {
    //! Text-painting tests over real `ae-layout` fragment trees.
    //!
    //! These are engine tests, not WPT or Chromium reftest runs. They pin the
    //! run-to-fragment identity, glyph coordinates, face identity, decoration
    //! geometry, missing-glyph handling, and paint order.

    // Glyph geometry is compared exactly: these tests pin the copied `f32`
    // coordinates, so strict float comparison is the assertion, not a mistake.
    #![allow(
        clippy::float_cmp,
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss
    )]

    use std::sync::Arc;

    use crate::{DecoratedRun, TextDecorators};

    use ae_base::NodeSlot;
    use ae_css::color::Rgba;
    use ae_css::parse_component_values_str;
    use ae_layout::{
        ConstraintSpace, ElementNode, Fragment, FragmentKind, FragmentTree, Node, layout,
    };
    use ae_raster::{Color, LinearColor, Rect};
    use ae_style::computed::{ComputedStyle, compute_value};
    use ae_text::{FontSet, builtin_face};

    use super::{
        DecorationMetric, GlyphRun, LineOrientation, SharedLines, TextDecoration,
        TextDecorationLine, TextDecorationStyle, TextDiagnostics,
    };
    use crate::builder::{DisplayListBuilder, StyleMap, build_display_list, fragment_slot};
    use crate::display::{DisplayItem, DisplayItemKind};

    type TestResult = Result<(), String>;

    fn styles(pairs: &[(&str, &str)]) -> ComputedStyle {
        let mut properties = ae_style::PropertyMap::default();
        for (name, value) in pairs {
            properties.insert(
                name,
                compute_value(name, &parse_component_values_str(value)),
            );
        }
        ComputedStyle {
            properties,
            had_invalid_var: false,
            ..ComputedStyle::default()
        }
    }

    fn fonts() -> Result<FontSet, String> {
        Ok(FontSet::new(vec![
            builtin_face().map_err(|err| err.to_string())?,
        ]))
    }

    fn element<'a>(style: &'a ComputedStyle, children: Vec<Node<'a>>) -> ElementNode<'a> {
        ElementNode {
            node: None,
            first_line: None,
            marker: None,
            name: "",
            style,
            children,
        }
    }

    fn layout_document<'a>(
        root_style: &'a ComputedStyle,
        children: Vec<Node<'a>>,
    ) -> Result<FragmentTree, String> {
        let root = ElementNode {
            node: None,
            first_line: None,
            marker: None,
            name: "html",
            style: root_style,
            children,
        };
        let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
            .map_err(|err| err.to_string())?;
        Ok(laid.fragment_tree)
    }

    fn preorder<'a>(fragment: &'a Fragment, out: &mut Vec<&'a Fragment>) {
        out.push(fragment);
        for child in &fragment.children {
            preorder(child, out);
        }
    }

    fn fragments(tree: &FragmentTree) -> Vec<&Fragment> {
        let mut out = Vec::new();
        preorder(&tree.root, &mut out);
        out
    }

    fn text_indices(all: &[&Fragment]) -> Vec<usize> {
        all.iter()
            .enumerate()
            .filter(|(_, fragment)| fragment.kind == FragmentKind::Text)
            .map(|(index, _)| index)
            .collect()
    }

    fn index_of(all: &[&Fragment], kind: &FragmentKind) -> Result<usize, String> {
        all.iter()
            .position(|fragment| fragment.kind == *kind)
            .ok_or_else(|| format!("no {kind:?} fragment"))
    }

    fn style_map(
        all: &[&Fragment],
        style_at: impl Fn(usize, &Fragment) -> Option<ComputedStyle>,
    ) -> Result<StyleMap, String> {
        let mut map = StyleMap::new();
        for (index, fragment) in all.iter().enumerate() {
            if let Some(style) = style_at(index, fragment) {
                let index = u32::try_from(index).map_err(|err| err.to_string())?;
                map.insert(fragment_slot(index), Arc::new(style));
            }
        }
        Ok(map)
    }

    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    fn expected_rect(fragment: &Fragment) -> Result<Rect, String> {
        Rect::from_xywh(
            fragment.rect.x as f32,
            fragment.rect.y as f32,
            fragment.rect.width as f32,
            fragment.rect.height as f32,
        )
        .map_err(|err| err.to_string())
    }

    fn linear(rgba: Rgba) -> Result<LinearColor, String> {
        Color::srgb(rgba.r, rgba.g, rgba.b, rgba.a)
            .map(Color::to_linear_srgb)
            .map_err(|err| err.to_string())
    }

    fn run_of(item: &DisplayItem) -> Result<&GlyphRun, String> {
        match &item.kind {
            DisplayItemKind::GlyphRun(run) => Ok(run),
            other => Err(format!("expected a glyph run, got {other:?}")),
        }
    }

    fn runs(items: &[DisplayItem]) -> Vec<&GlyphRun> {
        items
            .iter()
            .filter_map(|item| match &item.kind {
                DisplayItemKind::GlyphRun(run) => Some(run),
                _ => None,
            })
            .collect()
    }

    fn solid_count(items: &[DisplayItem]) -> usize {
        items
            .iter()
            .filter(|item| matches!(&item.kind, DisplayItemKind::SolidRect { .. }))
            .count()
    }

    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    fn assert_run_matches_fragment(run: &GlyphRun, fragment: &Fragment) -> TestResult {
        assert_eq!(
            run.glyphs.len(),
            fragment.glyphs.len(),
            "run must carry every laid-out glyph"
        );
        for (shaped, source) in run.glyphs.iter().zip(&fragment.glyphs) {
            assert_eq!(shaped.glyph_id, source.glyph_id, "glyph id is copied");
            assert_eq!(shaped.cluster, source.cluster, "cluster is copied");
            assert_eq!(shaped.x, source.x as f32, "x is copied, never re-shaped");
            assert_eq!(shaped.y, source.y as f32, "y is copied, never re-shaped");
            assert_eq!(shaped.advance, source.advance as f32, "advance is copied");
            assert_eq!(
                shaped.missing,
                source.missing(),
                "missing flag is preserved"
            );
        }
        assert_eq!(
            run.bounds,
            expected_rect(fragment)?,
            "bounds are the run box"
        );
        Ok(())
    }

    fn one_run(items: &[DisplayItem]) -> Result<&GlyphRun, String> {
        let [item] = items else {
            return Err(format!("expected exactly one item, got {}", items.len()));
        };
        run_of(item)
    }

    /// Boxes that decorate alike give one list, whichever chain they are in.
    #[test]
    fn chains_that_draw_alike_share_one_list() {
        let line = |px| TextDecoration {
            line: TextDecorationLine::Underline,
            style: TextDecorationStyle::Solid,
            color: LinearColor::BLACK,
            thickness: DecorationMetric::Px(px),
            offset: DecorationMetric::Auto,
            face: None,
            underline_right: false,
        };
        let mut shared = SharedLines::default();
        let first = shared.list(vec![line(1.0); 3]);
        assert!(Arc::ptr_eq(&first, &shared.list(vec![line(1.0); 3])));
        assert!(!Arc::ptr_eq(&first, &shared.list(vec![line(2.0); 3])));
    }

    /// Spec: CSS Text Decoration 4 §2. The lines of one chain of boxes are
    /// resolved once, however many runs it decorates.
    #[test]
    fn runs_under_the_same_boxes_share_one_list_of_lines() -> TestResult {
        let text = styles(&[]);
        let outer = Arc::new(styles(&[("text-decoration-line", "underline")]));
        let tree = layout_document(
            &text,
            vec![Node::Element(element(
                &text,
                vec![
                    Node::Text("ab"),
                    Node::Element(element(&text, vec![Node::Text("cd")])),
                ],
            ))],
        )?;
        let all = fragments(&tree);
        let map = style_map(&all, |_, fragment| {
            (fragment.kind == FragmentKind::Text).then(|| text.clone())
        })?;
        let mut decorators = TextDecorators::default();
        for index in text_indices(&all) {
            let fragment = fragment_slot(u32::try_from(index).map_err(|err| err.to_string())?);
            decorators.reach(
                DecoratedRun {
                    fragment,
                    element: NodeSlot::new(1, 0),
                    pseudo: None,
                    style: &text,
                },
                |node| (node.raw_index() == 1).then(|| NodeSlot::new(0, 0)),
                |node| (node.raw_index() == 0).then(|| Arc::clone(&outer)),
                |_| None,
            );
        }
        let mut builder = DisplayListBuilder::new(&tree, &map);
        builder.set_text_decorators(decorators);
        let list = builder.build();
        let [first, second] = runs(&list.items)[..] else {
            return Err("expected two runs".into());
        };
        let (Some(first), Some(second)) = (&first.propagated, &second.propagated) else {
            return Err("both runs are decorated".into());
        };
        assert_eq!(first.lines.len(), 1);
        assert!(Arc::ptr_eq(&first.lines, &second.lines));
        Ok(())
    }

    #[test]
    fn single_run_copies_fragment_glyphs_and_face() -> TestResult {
        let root = styles(&[("padding", "0px")]);
        let text = styles(&[("font-family", "monospace"), ("color", "rgb(10, 20, 30)")]);
        let tree = layout_document(
            &root,
            vec![Node::Element(element(&text, vec![Node::Text("abc")]))],
        )?;
        let all = fragments(&tree);
        let index = index_of(&all, &FragmentKind::Text)?;
        let map = style_map(&all, |candidate, _| {
            (candidate == index).then(|| text.clone())
        })?;

        let mut builder = DisplayListBuilder::new(&tree, &map);
        let list = builder.build();

        let run = one_run(&list.items)?;
        assert_eq!(
            list.items[0].node,
            fragment_slot(u32::try_from(index).map_err(|err| err.to_string())?)
        );
        assert_eq!(run.face.families, vec!["monospace".to_owned()]);
        assert_eq!(run.face.size_px, 16.0);
        assert_eq!(run.face.weight, 400);
        assert!(!run.face.italic);
        assert_eq!(run.face.stretch, 100.0);
        assert_eq!(run.color, linear(Rgba::from_u8(10, 20, 30, 255))?);
        assert_eq!(
            run.baseline, all[index].glyphs[0].y as f32,
            "the baseline is the first laid-out glyph's baseline"
        );
        assert_eq!(run.glyphs.len(), 3);
        assert_run_matches_fragment(run, all[index])?;
        assert_eq!(run.decorations.len(), 0, "no decorations requested");
        assert_eq!(
            *builder.text_diagnostics(),
            TextDiagnostics {
                text_fragments: 1,
                glyph_runs: 1,
                ..TextDiagnostics::default()
            }
        );
        assert_eq!(builder.diagnostics().background_items, 0);
        Ok(())
    }

    /// Text paints in the opacity group of its ancestor element box.
    ///
    /// Spec: CSS Color 3 §3.2. A text run is not an element, so it does not
    /// create the group; it belongs to the group the box already installed.
    #[test]
    fn text_paints_inside_the_ancestor_opacity_group() -> TestResult {
        let root = styles(&[("padding", "0px"), ("opacity", "0.5")]);
        let text = styles(&[("font-family", "monospace"), ("color", "black")]);
        let tree = layout_document(
            &root,
            vec![Node::Element(element(&text, vec![Node::Text("ab")]))],
        )?;
        let all = fragments(&tree);
        let text_index = index_of(&all, &FragmentKind::Text)?;
        let map = style_map(&all, |index, _| {
            if index == 0 {
                Some(root.clone())
            } else if index == text_index {
                Some(text.clone())
            } else {
                None
            }
        })?;

        let mut builder = DisplayListBuilder::new(&tree, &map);
        let list = builder.build();
        let item = list
            .items
            .iter()
            .find(|item| matches!(item.kind, DisplayItemKind::GlyphRun(_)))
            .ok_or("no glyph run")?;
        assert_ne!(item.effect, crate::EffectNodeId::ROOT);
        let opacity = builder
            .properties()
            .effects
            .opacity_to_root(item.effect)
            .map_err(|err| err.to_string())?;
        if (opacity - 0.5).abs() > 1.0e-6 {
            return Err(format!("opacity {opacity}"));
        }
        Ok(())
    }

    #[test]
    fn wrapped_lines_emit_one_run_per_line() -> TestResult {
        let root = styles(&[("padding", "0px")]);
        let text = styles(&[("font-family", "monospace"), ("color", "black")]);
        let tree = layout_document(
            &root,
            vec![Node::Element(element(
                &text,
                vec![Node::Text("hello world hello world hello world")],
            ))],
        )?;
        let all = fragments(&tree);
        let indices = text_indices(&all);
        assert_eq!(indices.len(), 3, "the text must wrap onto three lines");
        let map = style_map(&all, |candidate, _| {
            indices.contains(&candidate).then(|| text.clone())
        })?;

        let list = build_display_list(&tree, &map);
        let runs = runs(&list.items);
        assert_eq!(runs.len(), 3);
        for (run, index) in runs.iter().zip(&indices) {
            assert_run_matches_fragment(run, all[*index])?;
        }
        let baselines: Vec<f32> = runs.iter().map(|run| run.baseline).collect();
        assert!(baselines[0] < baselines[1] && baselines[1] < baselines[2]);
        // Line boxes stack directly under each other at the used line height.
        let step_up = baselines[1] - baselines[0];
        let step_down = baselines[2] - baselines[1];
        assert!(
            (step_up - 16.0).abs() <= 1.0e-3,
            "line height step {step_up}"
        );
        assert!(
            (step_down - 16.0).abs() <= 1.0e-3,
            "line height step {step_down}"
        );
        // Every line starts at the same inline start edge.
        assert!(runs.iter().all(|run| run.bounds.x0 == runs[0].bounds.x0));
        Ok(())
    }

    #[test]
    fn mixed_styles_split_into_one_run_per_fragment_in_preorder() -> TestResult {
        let root = styles(&[("padding", "0px")]);
        let normal = styles(&[("font-family", "monospace"), ("color", "black")]);
        let emphasis = styles(&[
            ("font-family", "monospace"),
            ("color", "black"),
            ("font-style", "italic"),
            ("font-size", "10px"),
        ]);
        let tree = layout_document(
            &root,
            vec![Node::Element(element(
                &normal,
                vec![
                    Node::Text("ab"),
                    Node::Element(element(&emphasis, vec![Node::Text("cd")])),
                    Node::Text("ef"),
                ],
            ))],
        )?;
        let all = fragments(&tree);
        let indices = text_indices(&all);
        assert_eq!(indices.len(), 3, "one fragment per shaped run");
        let styles_by_run = [normal.clone(), emphasis.clone(), normal.clone()];
        let map = style_map(&all, |candidate, _| {
            indices
                .iter()
                .position(|index| *index == candidate)
                .map(|run| styles_by_run[run].clone())
        })?;

        let list = build_display_list(&tree, &map);

        assert_eq!(list.items.len(), 3);
        let expected_nodes: Vec<NodeSlot> = indices
            .iter()
            .map(|index| {
                u32::try_from(*index)
                    .map(fragment_slot)
                    .map_err(|err| err.to_string())
            })
            .collect::<Result<_, String>>()?;
        assert_eq!(
            list.items.iter().map(|item| item.node).collect::<Vec<_>>(),
            expected_nodes
        );
        let runs = runs(&list.items);
        assert_eq!(runs.len(), 3);
        for (run, index) in runs.iter().zip(&indices) {
            assert_run_matches_fragment(run, all[*index])?;
        }
        let sizes: Vec<f32> = runs.iter().map(|run| run.face.size_px).collect();
        assert_eq!(sizes, vec![16.0, 10.0, 16.0]);
        let italics: Vec<bool> = runs.iter().map(|run| run.face.italic).collect();
        assert_eq!(italics, vec![false, true, false]);
        // Runs are laid out back to back with no gaps.
        assert_eq!(runs[0].bounds.x1, runs[1].bounds.x0);
        assert_eq!(runs[1].bounds.x1, runs[2].bounds.x0);
        Ok(())
    }

    #[test]
    fn decorations_carry_computed_thickness_offset_and_color() -> TestResult {
        let root = styles(&[("padding", "0px")]);
        let text = styles(&[
            ("font-family", "monospace"),
            ("color", "black"),
            ("text-decoration-line", "underline overline line-through"),
            ("text-decoration-thickness", "2px"),
            ("text-decoration-color", "rgb(0, 128, 0)"),
            ("text-underline-offset", "3px"),
        ]);
        let tree = layout_document(
            &root,
            vec![Node::Element(element(&text, vec![Node::Text("x")]))],
        )?;
        let all = fragments(&tree);
        let index = index_of(&all, &FragmentKind::Text)?;
        let map = style_map(&all, |candidate, _| {
            (candidate == index).then(|| text.clone())
        })?;

        let list = build_display_list(&tree, &map);
        let run = one_run(&list.items)?;

        let lines: Vec<TextDecorationLine> = run.decorations.iter().map(|line| line.line).collect();
        assert_eq!(
            lines,
            vec![
                TextDecorationLine::Underline,
                TextDecorationLine::Overline,
                TextDecorationLine::LineThrough
            ]
        );
        let green = linear(Rgba::from_u8(0, 128, 0, 255))?;
        for line in &run.decorations {
            assert_eq!(line.style, TextDecorationStyle::Solid);
            assert_eq!(line.color, green);
            assert_eq!(line.thickness, DecorationMetric::Px(2.0));
        }
        assert_eq!(
            run.decorations[0].offset,
            DecorationMetric::Px(3.0),
            "underline offset is the computed text-underline-offset"
        );
        assert_eq!(
            run.decorations[1].offset,
            DecorationMetric::Auto,
            "overline position comes from face metrics"
        );
        assert_eq!(
            run.decorations[2].offset,
            DecorationMetric::Auto,
            "line-through position comes from face metrics"
        );
        Ok(())
    }

    #[test]
    fn automatic_decoration_metrics_stay_symbolic() -> TestResult {
        let root = styles(&[("padding", "0px")]);
        let text = styles(&[
            ("font-family", "monospace"),
            ("text-decoration-line", "underline"),
        ]);
        let tree = layout_document(
            &root,
            vec![Node::Element(element(&text, vec![Node::Text("x")]))],
        )?;
        let all = fragments(&tree);
        let index = index_of(&all, &FragmentKind::Text)?;
        let map = style_map(&all, |candidate, _| {
            (candidate == index).then(|| text.clone())
        })?;

        let mut builder = DisplayListBuilder::new(&tree, &map);
        let list = builder.build();
        let run = one_run(&list.items)?;

        assert_eq!(run.decorations.len(), 1);
        assert_eq!(run.decorations[0].thickness, DecorationMetric::Auto);
        assert_eq!(run.decorations[0].offset, DecorationMetric::Auto);
        assert_eq!(builder.text_diagnostics().decoration_lines, 1);
        assert_eq!(builder.text_diagnostics().unresolved_decorations, 0);
        Ok(())
    }

    #[test]
    fn missing_glyphs_are_kept_and_counted_without_substitution() -> TestResult {
        let root = styles(&[("padding", "0px")]);
        // The builtin face covers ASCII only, so `é` has no `cmap` entry.
        let text = styles(&[("font-family", "monospace")]);
        let tree = layout_document(
            &root,
            vec![Node::Element(element(&text, vec![Node::Text("aé")]))],
        )?;
        let all = fragments(&tree);
        let index = index_of(&all, &FragmentKind::Text)?;
        let map = style_map(&all, |candidate, _| {
            (candidate == index).then(|| text.clone())
        })?;

        let mut builder = DisplayListBuilder::new(&tree, &map);
        let list = builder.build();
        let run = one_run(&list.items)?;

        assert_run_matches_fragment(run, all[index])?;
        assert_eq!(run.glyphs.len(), 2, "the missing glyph is not dropped");
        assert!(run.glyphs[1].missing);
        assert_eq!(run.glyphs[1].glyph_id, u32::MAX);
        assert_eq!(builder.text_diagnostics().missing_glyphs, 1);
        assert_eq!(builder.text_diagnostics().glyph_runs, 1);
        Ok(())
    }

    #[test]
    fn rtl_run_keeps_visual_order_and_positions() -> TestResult {
        let root = styles(&[("padding", "0px")]);
        let text = styles(&[
            ("font-family", "monospace"),
            ("direction", "rtl"),
            ("unicode-bidi", "bidi-override"),
        ]);
        let tree = layout_document(
            &root,
            vec![Node::Element(element(&text, vec![Node::Text("abc")]))],
        )?;
        let all = fragments(&tree);
        let index = index_of(&all, &FragmentKind::Text)?;
        let map = style_map(&all, |candidate, _| {
            (candidate == index).then(|| text.clone())
        })?;

        let list = build_display_list(&tree, &map);
        let run = one_run(&list.items)?;

        assert_run_matches_fragment(run, all[index])?;
        let clusters: Vec<u32> = run.glyphs.iter().map(|glyph| glyph.cluster).collect();
        assert_eq!(clusters, vec![2, 1, 0], "visual order is preserved");
        let positions: Vec<f32> = run.glyphs.iter().map(|glyph| glyph.x).collect();
        assert_eq!(positions, vec![0.0, 16.0, 32.0]);
        assert!(run.glyphs.iter().all(|glyph| glyph.y == run.baseline));
        Ok(())
    }

    #[test]
    fn empty_text_emits_no_run() -> TestResult {
        let root = styles(&[("padding", "0px")]);
        let text = styles(&[("font-family", "monospace")]);
        let tree = layout_document(
            &root,
            vec![Node::Element(element(&text, vec![Node::Text("")]))],
        )?;
        let all = fragments(&tree);
        assert_eq!(text_indices(&all).len(), 0);
        let map = style_map(&all, |candidate, _| (candidate == 0).then(|| root.clone()))?;

        let mut builder = DisplayListBuilder::new(&tree, &map);
        let list = builder.build();

        assert_eq!(list.items.len(), 0);
        assert_eq!(*builder.text_diagnostics(), TextDiagnostics::default());
        assert_eq!(solid_count(&list.items), 0);
        Ok(())
    }

    #[test]
    fn backgrounds_paint_before_glyphs_in_fragment_preorder() -> TestResult {
        let root = styles(&[("padding", "0px"), ("background-color", "rgb(255, 0, 0)")]);
        let block = styles(&[("display", "block"), ("background-color", "rgb(0, 255, 0)")]);
        let text = styles(&[("font-family", "monospace")]);
        let tree = layout_document(
            &root,
            vec![
                Node::Element(element(&block, vec![Node::Text("a")])),
                Node::Element(element(&block, vec![Node::Text("b")])),
            ],
        )?;
        let all = fragments(&tree);
        let indices = text_indices(&all);
        assert_eq!(indices.len(), 2);
        let map = style_map(&all, |candidate, fragment| {
            if indices.contains(&candidate) {
                Some(text.clone())
            } else if candidate == 0 {
                Some(styles(&[
                    ("background-color", "rgb(255, 0, 0)"),
                    ("padding", "0px"),
                ]))
            } else if fragment.kind == FragmentKind::Block {
                Some(styles(&[("background-color", "rgb(0, 255, 0)")]))
            } else {
                None
            }
        })?;

        let list = build_display_list(&tree, &map);

        // Spec: CSS 2.2 Appendix E — step 4 paints all in-flow block-level
        // backgrounds/borders before step 6 paints inline-level glyphs. Root
        // and both sibling blocks paint first in tree order, then the two
        // glyph runs in tree order.
        let kinds: Vec<&str> = list
            .items
            .iter()
            .map(|item| match &item.kind {
                DisplayItemKind::SolidRect { .. } => "rect",
                DisplayItemKind::GlyphRun(_) => "run",
                _ => "other",
            })
            .collect();
        assert_eq!(kinds, vec!["rect", "rect", "rect", "run", "run"]);
        let block_indices: Vec<usize> = all
            .iter()
            .enumerate()
            .filter(|(_, fragment)| fragment.kind == FragmentKind::Block)
            .map(|(index, _)| index)
            .collect();
        assert_eq!(block_indices.len(), 3, "root plus two blocks");
        let nodes: Vec<usize> = list.items.iter().map(|item| item.node.index()).collect();
        assert_eq!(
            nodes,
            vec![
                block_indices[0],
                block_indices[1],
                block_indices[2],
                indices[0],
                indices[1]
            ]
        );
        Ok(())
    }

    #[test]
    fn hidden_text_paints_nothing() -> TestResult {
        let root = styles(&[("padding", "0px")]);
        let text = styles(&[("font-family", "monospace"), ("visibility", "hidden")]);
        let tree = layout_document(
            &root,
            vec![Node::Element(element(&text, vec![Node::Text("x")]))],
        )?;
        let all = fragments(&tree);
        let index = index_of(&all, &FragmentKind::Text)?;
        let map = style_map(&all, |candidate, _| {
            (candidate == index).then(|| text.clone())
        })?;

        let mut builder = DisplayListBuilder::new(&tree, &map);
        let list = builder.build();

        assert_eq!(list.items.len(), 0);
        assert_eq!(builder.text_diagnostics().text_fragments, 1);
        assert_eq!(builder.text_diagnostics().hidden_text_fragments, 1);
        assert_eq!(builder.text_diagnostics().glyph_runs, 0);
        Ok(())
    }

    #[test]
    fn relative_font_size_is_reported_not_guessed() -> TestResult {
        let root = styles(&[("padding", "0px")]);
        let text = styles(&[("font-family", "monospace"), ("font-size", "120%")]);
        let tree = layout_document(
            &root,
            vec![Node::Element(element(&text, vec![Node::Text("x")]))],
        )?;
        let all = fragments(&tree);
        let index = index_of(&all, &FragmentKind::Text)?;
        let map = style_map(&all, |candidate, _| {
            (candidate == index).then(|| text.clone())
        })?;

        let mut builder = DisplayListBuilder::new(&tree, &map);
        let list = builder.build();

        assert_eq!(list.items.len(), 0);
        assert_eq!(builder.text_diagnostics().unresolved_faces, 1);
        assert_eq!(
            builder.text_diagnostics().glyph_runs,
            0,
            "relative font-size needs the parent size paint cannot see"
        );
        Ok(())
    }

    #[test]
    fn unresolved_text_color_is_reported_not_guessed() -> TestResult {
        let root = styles(&[("padding", "0px")]);
        let text = styles(&[("font-family", "monospace"), ("color", "notacolor")]);
        let tree = layout_document(
            &root,
            vec![Node::Element(element(&text, vec![Node::Text("x")]))],
        )?;
        let all = fragments(&tree);
        let index = index_of(&all, &FragmentKind::Text)?;
        let map = style_map(&all, |candidate, _| {
            (candidate == index).then(|| text.clone())
        })?;

        let mut builder = DisplayListBuilder::new(&tree, &map);
        let list = builder.build();

        assert_eq!(list.items.len(), 0);
        assert_eq!(builder.text_diagnostics().unresolved_colors, 1);
        Ok(())
    }

    #[test]
    fn unstyled_text_fragment_paints_nothing() -> TestResult {
        let root = styles(&[("padding", "0px")]);
        let text = styles(&[("font-family", "monospace")]);
        let tree = layout_document(
            &root,
            vec![Node::Element(element(&text, vec![Node::Text("x")]))],
        )?;
        let all = fragments(&tree);
        assert_eq!(text_indices(&all).len(), 1);
        let map = StyleMap::new();

        let mut builder = DisplayListBuilder::new(&tree, &map);
        let list = builder.build();

        assert_eq!(list.items.len(), 0);
        assert_eq!(builder.text_diagnostics().unstyled_text_fragments, 1);
        assert_eq!(builder.text_diagnostics().text_fragments, 1);
        Ok(())
    }

    #[test]
    fn rem_and_math_decoration_lengths_resolve() -> TestResult {
        let root = styles(&[("padding", "0px")]);
        let mut text = styles(&[
            ("font-family", "monospace"),
            ("text-decoration-line", "underline"),
            ("text-decoration-thickness", "0.125rem"),
            ("text-underline-offset", "calc(0.0625rem + 2px)"),
        ]);
        text.root_font_size_px = Some(16.0);
        let tree = layout_document(
            &root,
            vec![Node::Element(element(&text, vec![Node::Text("x")]))],
        )?;
        let all = fragments(&tree);
        let index = index_of(&all, &FragmentKind::Text)?;
        let map = style_map(&all, |candidate, _| {
            (candidate == index).then(|| text.clone())
        })?;

        let mut builder = DisplayListBuilder::new(&tree, &map);
        let list = builder.build();
        let run = one_run(&list.items)?;

        assert_eq!(run.decorations.len(), 1);
        assert_eq!(run.decorations[0].thickness, DecorationMetric::Px(2.0));
        assert_eq!(run.decorations[0].offset, DecorationMetric::Px(3.0));
        assert_eq!(builder.text_diagnostics().unresolved_decorations, 0);
        assert_eq!(builder.text_diagnostics().decoration_lines, 1);
        assert_eq!(builder.text_diagnostics().glyph_runs, 1);
        Ok(())
    }

    #[test]
    fn invalid_decoration_length_is_reported() -> TestResult {
        let root = styles(&[("padding", "0px")]);
        let text = styles(&[
            ("font-family", "monospace"),
            ("text-decoration-line", "underline"),
            ("text-decoration-thickness", "-2px"),
        ]);
        let tree = layout_document(
            &root,
            vec![Node::Element(element(&text, vec![Node::Text("x")]))],
        )?;
        let all = fragments(&tree);
        let index = index_of(&all, &FragmentKind::Text)?;
        let map = style_map(&all, |candidate, _| {
            (candidate == index).then(|| text.clone())
        })?;

        let mut builder = DisplayListBuilder::new(&tree, &map);
        let list = builder.build();
        let run = one_run(&list.items)?;

        assert!(
            run.decorations.is_empty(),
            "no partially correct decoration"
        );
        assert_eq!(builder.text_diagnostics().unresolved_decorations, 1);
        assert_eq!(builder.text_diagnostics().decoration_lines, 0);
        assert_eq!(builder.text_diagnostics().glyph_runs, 1);
        Ok(())
    }

    #[test]
    fn hidden_and_unstyled_counters_reset_on_rebuild() -> TestResult {
        let root = styles(&[("padding", "0px")]);
        let text = styles(&[("font-family", "monospace")]);
        let tree = layout_document(
            &root,
            vec![Node::Element(element(&text, vec![Node::Text("x")]))],
        )?;
        let all = fragments(&tree);
        let index = index_of(&all, &FragmentKind::Text)?;
        let map = style_map(&all, |candidate, _| {
            (candidate == index).then(|| text.clone())
        })?;

        let mut builder = DisplayListBuilder::new(&tree, &map);
        let first = builder.build();
        let first_diagnostics = *builder.text_diagnostics();
        let second = builder.build();

        assert_eq!(first, second);
        assert_eq!(*builder.text_diagnostics(), first_diagnostics);
        assert_eq!(first_diagnostics.glyph_runs, 1);
        Ok(())
    }

    #[test]
    fn mixed_face_indices_split_into_separate_glyph_runs() -> TestResult {
        use super::{FontFaceId, ShapedGlyph, TextDiagnostics, push_face_runs};
        let mut alloc = ae_base::SlotAllocator::new();
        let slot = alloc.allocate().map_err(|err| err.to_string())?;
        let bounds = Rect::new(0.0, 0.0, 32.0, 16.0).map_err(|err| err.to_string())?;
        let face = FontFaceId {
            families: vec!["Aux Sans".to_owned()],
            weight: 400,
            italic: false,
            oblique_deg: None,
            stretch: 100.0,
            size_px: 16.0,
            glyph_scale: 1.0,
            face_index: None,
            variations: Vec::new(),
            optical_sizing: true,
            palette: super::FontPaletteMode::Normal,
            synthesis: super::FontSynthesisFlags::default(),
        };
        let glyphs = vec![
            ShapedGlyph {
                glyph_id: 10,
                cluster: 0,
                x: 0.0,
                y: 12.0,
                advance: 10.0,
                missing: false,
            },
            ShapedGlyph {
                glyph_id: 20,
                cluster: 1,
                x: 10.0,
                y: 12.0,
                advance: 12.0,
                missing: false,
            },
        ];
        let mut diagnostics = TextDiagnostics::default();
        let mut items = Vec::new();
        push_face_runs(
            slot,
            bounds,
            &face,
            LinearColor::BLACK,
            12.0,
            &glyphs,
            &[(Some(0), 1.0), (Some(7), 1.0)],
            LineOrientation::Horizontal,
            &[],
            None,
            &[],
            None,
            &mut diagnostics,
            &mut items,
        );
        assert_eq!(diagnostics.glyph_runs, 2);
        assert_eq!(items.len(), 2);
        let DisplayItemKind::GlyphRun(first) = &items[0].kind else {
            return Err("expected first GlyphRun".into());
        };
        let DisplayItemKind::GlyphRun(second) = &items[1].kind else {
            return Err("expected second GlyphRun".into());
        };
        assert_eq!(first.face.face_index, Some(0));
        assert_eq!(second.face.face_index, Some(7));
        Ok(())
    }

    #[test]
    fn webkit_text_fill_color_overrides_glyph_color() -> TestResult {
        use ae_style::computed::PropertyValue;
        // Spec: W3C Compatibility Standard §4.2 — `-webkit-text-fill-color` overrides
        // glyph fill color (e.g. `transparent` for gradient `background-clip: text`).
        let mut style = ComputedStyle::default();
        style.properties.insert(
            "color",
            PropertyValue::Color(Rgba::from_u8(20, 40, 60, 255)),
        );
        let fallback = super::text_color(&style).map_err(|_| "expected color".to_owned())?;
        assert_eq!(
            super::text_fill_color(&style, fallback).map_err(|_| "fallback failed".to_owned())?,
            fallback
        );

        style.properties.insert(
            "-webkit-text-fill-color",
            PropertyValue::Color(Rgba::from_u8(0, 0, 0, 0)),
        );
        let transparent = super::text_fill_color(&style, fallback)
            .map_err(|_| "transparent failed".to_owned())?;
        assert!((transparent.a - 0.0).abs() < f32::EPSILON);

        style.properties.insert(
            "-webkit-text-fill-color",
            PropertyValue::Keyword("currentcolor".to_owned()),
        );
        assert_eq!(
            super::text_fill_color(&style, fallback)
                .map_err(|_| "currentcolor failed".to_owned())?,
            fallback
        );
        Ok(())
    }

    #[test]
    fn inline_ancestor_background_paints_behind_nested_inline_and_after_pseudo() -> TestResult {
        // Spec: CSS Backgrounds 3 §3.2 & CSS Pseudo-Elements 4 §2.2 — a
        // non-replaced inline's `background-color` paints underneath nested
        // inline elements and `::after` generated text fragments.
        let root_style = styles(&[("display", "block"), ("font-family", "Aux Mono")]);
        let span_slot = NodeSlot::new(10, 0);
        let span_style = styles(&[
            ("font-family", "Aux Mono"),
            ("background-color", "rgb(38, 38, 38)"),
            ("color", "rgb(255, 255, 255)"),
        ]);
        let mut after_style =
            styles(&[("font-family", "Aux Mono"), ("color", "rgb(255, 255, 255)")]);
        after_style.box_pseudo = Some(ae_style::computed::BoxPseudo::After);

        let after_el = ElementNode {
            node: Some(span_slot),
            first_line: None,
            marker: None,
            name: "span",
            style: &after_style,
            children: vec![Node::Text("adjective")],
        };
        let span_el = ElementNode {
            node: Some(span_slot),
            first_line: None,
            marker: None,
            name: "span",
            style: &span_style,
            children: vec![Node::Element(after_el)],
        };
        let tree = layout_document(&root_style, vec![Node::Element(span_el)])?;
        let all = fragments(&tree);
        let map = style_map(&all, |_, fragment| match fragment.kind {
            FragmentKind::Block => Some(root_style.clone()),
            FragmentKind::Effect => Some(span_style.clone()),
            FragmentKind::Text => Some(after_style.clone()),
            _ => None,
        })?;
        let list = DisplayListBuilder::new(&tree, &map).build();
        let solid_pos = list
            .items
            .iter()
            .position(|item| matches!(item.kind, DisplayItemKind::SolidRect { .. }))
            .ok_or_else(|| "expected inline ancestor SolidRect background".to_owned())?;
        let glyph_pos = list
            .items
            .iter()
            .position(|item| matches!(item.kind, DisplayItemKind::GlyphRun(_)))
            .ok_or_else(|| "expected ::after GlyphRun".to_owned())?;
        assert!(
            solid_pos < glyph_pos,
            "ancestor inline background must paint before ::after glyphs"
        );
        Ok(())
    }
}
