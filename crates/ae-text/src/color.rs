#![forbid(unsafe_code)]

//! Color glyphs (`COLR` v0/v1 + `CPAL` palettes), embedded bitmap glyphs
//! (`sbix` / `CBDT` / `EBDT`), OpenType `SVG ` documents, synthetic styles, and
//! `@font-face` `font-display` state transitions.
//!
//! Spec: OpenType `COLR`, `CPAL`, `sbix`, `CBDT`/`CBLC`, `SVG `; CSS Fonts 4
//! §4.9 (`font-display`), §6.2 (font synthesis), §9 (`font-palette`).

use skrifa::raw::model::Error as SkrifaError;
use skrifa::raw::model::Source;
use skrifa::raw::model::glyph::bitmap::{Origin as BitmapOrigin, Pixels as BitmapPixels};
use skrifa::raw::model::glyph::color::{
    Brush, ColorStop as SkrifaStop, CompositeMode, Extend, PaintCached, PaintSink, PaletteType,
};
use skrifa::{GlyphId, Tag};

use crate::error::TextError;
use crate::face::{Face, GlyphOutline, Variation};

/// OpenType sentinel palette index denoting the element's text foreground color.
const FOREGROUND_COLOR_INDEX: u16 = 0xFFFF;

/// Default CSS oblique slant angle in degrees (CSS Fonts 4 §2.4).
pub(crate) const DEFAULT_OBLIQUE_DEG: f64 = 14.0;

/// Synthetic bold horizontal stroke offset as a fraction of font size.
const SYNTHETIC_BOLD_EM_RATIO: f64 = 0.04;

/// Maximum uncompressed `SVG ` table document size accepted from a font (8 MiB).
const MAX_SVG_DOC_BYTES: usize = 8 * 1024 * 1024;

/// Maximum SFNT table record count scanned during `SVG ` lookup.
const MAX_SFNT_TABLES: u16 = 256;

/// CSS `@font-face` `font-display` strategy (CSS Fonts 4 §4.9).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FontDisplay {
    /// Browser-defined; treated identically to `Block` for predictable rendering.
    #[default]
    Auto,
    /// Short block period (3,000 ms), infinite swap period.
    Block,
    /// Zero block period, infinite swap period.
    Swap,
    /// Extremely short block period (100 ms), short swap period (3,000 ms).
    Fallback,
    /// Extremely short block period (100 ms), zero swap period.
    Optional,
}

/// Effective rendering state for a webfont under [`FontDisplay`] at a given instant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FontDisplayState {
    /// The authored face is loaded and should be painted.
    Loaded,
    /// Draw invisible glyphs while waiting inside the block period.
    Invisible,
    /// Draw fallback glyphs while waiting inside the swap period or after expiry.
    Fallback,
    /// Loading failed permanently; always draw fallback glyphs.
    Failed,
}

impl FontDisplay {
    /// Parses a CSS `font-display` keyword (ASCII case-insensitive).
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "block" => Some(Self::Block),
            "swap" => Some(Self::Swap),
            "fallback" => Some(Self::Fallback),
            "optional" => Some(Self::Optional),
            _ => None,
        }
    }

    /// Block period duration in milliseconds (CSS Fonts 4 §4.9).
    #[must_use]
    pub const fn block_period_ms(self) -> u64 {
        match self {
            Self::Auto | Self::Block => 3_000,
            Self::Swap => 0,
            Self::Fallback | Self::Optional => 100,
        }
    }

    /// Swap period duration in milliseconds; `None` denotes an infinite swap period.
    #[must_use]
    pub const fn swap_period_ms(self) -> Option<u64> {
        match self {
            Self::Auto | Self::Block | Self::Swap => None,
            Self::Fallback => Some(3_000),
            Self::Optional => Some(0),
        }
    }

    /// Evaluates the rendering state at `elapsed_ms` since download start.
    ///
    /// Spec: CSS Fonts 4 §4.9. Once the swap period elapses for `fallback` or
    /// `optional`, the UA keeps fallback text even if the font arrives later.
    #[must_use]
    pub fn state_at(self, elapsed_ms: u64, loaded: bool, failed: bool) -> FontDisplayState {
        if failed {
            return FontDisplayState::Failed;
        }
        let block = self.block_period_ms();
        let swap = self.swap_period_ms();
        if loaded {
            if let Some(swap_ms) = swap
                && elapsed_ms > block.saturating_add(swap_ms)
            {
                return FontDisplayState::Fallback;
            }
            return FontDisplayState::Loaded;
        }
        if elapsed_ms < block {
            FontDisplayState::Invisible
        } else {
            FontDisplayState::Fallback
        }
    }
}

/// Synthetic styling applied when a matched face lacks requested weight or slant.
///
/// Spec: CSS Fonts 4 §5.2 and §6.2 (`font-synthesis-weight` / `font-synthesis-style`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SyntheticStyle {
    /// Horizontal dilation offset in CSS pixels for synthetic bold (`0.0` = none).
    pub bold_offset_px: f64,
    /// Tangent of the horizontal skew angle for synthetic oblique (`0.0` = none).
    pub oblique_tan: f64,
}

impl SyntheticStyle {
    /// Computes synthetic bold/oblique parameters for `face` given requested CSS styling.
    #[must_use]
    pub fn compute(
        face: &Face,
        want_weight: u16,
        want_italic: bool,
        size_px: f64,
        allow_weight: bool,
        allow_style: bool,
    ) -> Self {
        Self::compute_oblique(
            face,
            want_weight,
            want_italic,
            None,
            size_px,
            allow_weight,
            allow_style,
        )
    }

    /// Like [`Self::compute`], with the CSS `font-style: oblique <angle>`
    /// request carried explicitly (degrees; `None` for `normal`/`italic`).
    ///
    /// Spec: CSS Fonts 4 §7.3. A face with a variable `wght` axis renders a
    /// clamped weight itself, so it never gets synthetic bold on top; a face
    /// that can slant (italic default, `ital`/`slnt` axis, or a slanted
    /// `@font-face` `font-style` descriptor) never gets synthetic oblique.
    #[must_use]
    pub fn compute_oblique(
        face: &Face,
        want_weight: u16,
        want_italic: bool,
        oblique_deg: Option<f64>,
        size_px: f64,
        allow_weight: bool,
        allow_style: bool,
    ) -> Self {
        let (_, max_weight) = face.weight_range();
        let bold_offset_px = if allow_weight
            && want_weight >= 600
            && max_weight < 600
            && !face.has_free_weight_axis()
            && size_px.is_finite()
        {
            (size_px.max(0.0)) * SYNTHETIC_BOLD_EM_RATIO
        } else {
            0.0
        };
        let want_slant = want_italic || oblique_deg.is_some_and(|deg| deg != 0.0);
        let oblique_tan = if allow_style && want_slant && !face.supports_slant() {
            oblique_deg
                .unwrap_or(DEFAULT_OBLIQUE_DEG)
                .clamp(-90.0, 90.0)
                .to_radians()
                .tan()
        } else {
            0.0
        };
        Self {
            bold_offset_px,
            oblique_tan,
        }
    }

    /// Whether neither synthetic bold nor synthetic oblique is active.
    #[must_use]
    pub fn is_none(self) -> bool {
        self.bold_offset_px == 0.0 && self.oblique_tan == 0.0
    }
}

/// Metadata and sRGBA colors for one `CPAL` palette.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteInfo {
    /// Zero-based palette index in `CPAL`.
    pub index: u32,
    /// Marked `USABLE_WITH_LIGHT_BACKGROUND`.
    pub usable_light: bool,
    /// Marked `USABLE_WITH_DARK_BACKGROUND`.
    pub usable_dark: bool,
    /// Palette colors in sRGB `[r, g, b, a]` order.
    pub colors: Vec<[u8; 4]>,
}

/// Base palette selector used inside [`FontPaletteSelection::Custom`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BasePalette {
    /// First palette flagged `USABLE_WITH_LIGHT_BACKGROUND`, or index `0`.
    Light,
    /// First palette flagged `USABLE_WITH_DARK_BACKGROUND`, or index `0`.
    Dark,
    /// Explicit zero-based `CPAL` palette index.
    Index(u16),
}

/// CSS `font-palette` selection (CSS Fonts 4 §9.1).
#[derive(Debug, Clone, PartialEq, Eq, Default, Hash)]
pub enum FontPaletteSelection {
    /// Palette index `0` (`normal`).
    #[default]
    Normal,
    /// First light-background palette (`light`).
    Light,
    /// First dark-background palette (`dark`).
    Dark,
    /// Explicit palette index.
    Index(u16),
    /// `@font-palette-values` base palette with color overrides.
    Custom {
        /// Base palette choice.
        base: BasePalette,
        /// `(palette_entry_index, srgba)` overrides.
        overrides: Vec<(u16, [u8; 4])>,
    },
}

impl FontPaletteSelection {
    /// Parses `normal`, `light`, or `dark` (ASCII case-insensitive).
    #[must_use]
    pub fn parse_keyword(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "normal" => Some(Self::Normal),
            "light" => Some(Self::Light),
            "dark" => Some(Self::Dark),
            _ => None,
        }
    }
}

/// Resolves a `CPAL` color table into concrete sRGBA entries for `selection`.
#[must_use]
pub fn resolve_palette_colors(
    palettes: &[PaletteInfo],
    selection: &FontPaletteSelection,
) -> Vec<[u8; 4]> {
    if palettes.is_empty() {
        return Vec::new();
    }
    let pick_flag = |dark: bool| -> usize {
        palettes
            .iter()
            .position(|p| if dark { p.usable_dark } else { p.usable_light })
            .unwrap_or(0)
    };
    let (idx, overrides): (usize, &[(u16, [u8; 4])]) = match selection {
        FontPaletteSelection::Normal => (0, &[]),
        FontPaletteSelection::Light => (pick_flag(false), &[]),
        FontPaletteSelection::Dark => (pick_flag(true), &[]),
        FontPaletteSelection::Index(i) => {
            let candidate = usize::from(*i);
            (
                if candidate < palettes.len() {
                    candidate
                } else {
                    0
                },
                &[],
            )
        }
        FontPaletteSelection::Custom { base, overrides } => {
            let base_idx = match base {
                BasePalette::Light => pick_flag(false),
                BasePalette::Dark => pick_flag(true),
                BasePalette::Index(i) => {
                    let candidate = usize::from(*i);
                    if candidate < palettes.len() {
                        candidate
                    } else {
                        0
                    }
                }
            };
            (base_idx, overrides.as_slice())
        }
    };
    let mut colors = palettes[idx].colors.clone();
    for &(entry, rgba) in overrides {
        if let Some(slot) = colors.get_mut(usize::from(entry)) {
            *slot = rgba;
        }
    }
    colors
}

/// Gradient extend mode matching OpenType `COLR` v1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorExtend {
    /// Clamp edge stop colors outside `[0, 1]`.
    Pad,
    /// Tile stops periodically outside `[0, 1]`.
    Repeat,
    /// Mirror stops back and forth outside `[0, 1]`.
    Reflect,
}

/// Porter-Duff / blend composite mode for `COLR` v1 layers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorCompositeMode {
    /// `clear`.
    Clear,
    /// `src`.
    Src,
    /// `dest`.
    Dest,
    /// `src-over`.
    SrcOver,
    /// `dest-over`.
    DestOver,
    /// `src-in`.
    SrcIn,
    /// `dest-in`.
    DestIn,
    /// `src-out`.
    SrcOut,
    /// `dest-out`.
    DestOut,
    /// `src-atop`.
    SrcAtop,
    /// `dest-atop`.
    DestAtop,
    /// `xor`.
    Xor,
    /// `plus` (lighter).
    Plus,
    /// `screen`.
    Screen,
    /// `overlay`.
    Overlay,
    /// `darken`.
    Darken,
    /// `lighten`.
    Lighten,
    /// `color-dodge`.
    ColorDodge,
    /// `color-burn`.
    ColorBurn,
    /// `hard-light`.
    HardLight,
    /// `soft-light`.
    SoftLight,
    /// `difference`.
    Difference,
    /// `exclusion`.
    Exclusion,
    /// `multiply`.
    Multiply,
    /// `hsl-hue`.
    Hue,
    /// `hsl-saturation`.
    Saturation,
    /// `hsl-color`.
    Color,
    /// `hsl-luminosity`.
    Luminosity,
    /// A mode this version of `COLR` does not define, drawn as `src-over`.
    Other,
}

/// Resolved color stop in linear-independent sRGBA `[r, g, b, a]` space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedColorStop {
    /// Normalized offset in `[0.0, 1.0]`.
    pub offset: f32,
    /// Resolved sRGBA color (with stop alpha already multiplied into `a`).
    pub rgba: [u8; 4],
}

/// Drawing command emitted by [`Face::paint_color_glyph`] in CSS pixels, `y` down.
#[derive(Debug, Clone, PartialEq)]
pub enum ColorGlyphCommand {
    /// Concatenate an affine transform `[a, b, c, d, e, f]` (`x' = ax + cy + e`, `y' = bx + dy + f`).
    PushTransform([f64; 6]),
    /// Pop the most recent transform.
    PopTransform,
    /// Push a clip path formed by a glyph outline in CSS pixels, `y` down.
    PushClipOutline(GlyphOutline),
    /// Push an axis-aligned clip rectangle `(x0, y0, x1, y1)` in CSS pixels, `y` down.
    PushClipRect {
        /// Minimum X.
        x0: f64,
        /// Minimum Y.
        y0: f64,
        /// Maximum X.
        x1: f64,
        /// Maximum Y.
        y1: f64,
    },
    /// Pop the most recent clip.
    PopClip,
    /// Fill the active clip with a solid sRGBA color.
    FillSolid([u8; 4]),
    /// Fill the active clip with a linear gradient.
    FillLinearGradient {
        /// Start point `(x, y)` in CSS pixels.
        p0: [f64; 2],
        /// End point `(x, y)` in CSS pixels.
        p1: [f64; 2],
        /// Normalized color stops.
        stops: Vec<ResolvedColorStop>,
        /// Extend behavior outside `[0, 1]`.
        extend: ColorExtend,
    },
    /// Fill the active clip with a radial gradient.
    FillRadialGradient {
        /// Start circle center `(x, y)` in CSS pixels.
        c0: [f64; 2],
        /// Start circle radius in CSS pixels.
        r0: f64,
        /// End circle center `(x, y)` in CSS pixels.
        c1: [f64; 2],
        /// End circle radius in CSS pixels.
        r1: f64,
        /// Normalized color stops.
        stops: Vec<ResolvedColorStop>,
        /// Extend behavior outside `[0, 1]`.
        extend: ColorExtend,
    },
    /// Fill the active clip with a sweep/conic gradient.
    FillSweepGradient {
        /// Center `(x, y)` in CSS pixels.
        center: [f64; 2],
        /// Start angle in degrees (clockwise in CSS `y`-down space).
        start_angle_deg: f64,
        /// End angle in degrees (clockwise in CSS `y`-down space).
        end_angle_deg: f64,
        /// Normalized color stops.
        stops: Vec<ResolvedColorStop>,
        /// Extend behavior outside `[0, 1]`.
        extend: ColorExtend,
    },
    /// Open a compositing layer.
    PushLayer(ColorCompositeMode),
    /// Close and composite the active layer.
    PopLayer(ColorCompositeMode),
}

/// Embedded bitmap glyph payload decoded from `sbix`, `CBDT`, or `EBDT`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BitmapGlyphData {
    /// Raw PNG stream (for `sbix` or PNG-encoded `CBDT`).
    Png(Vec<u8>),
    /// Premultiplied sRGB BGRA pixels (`width * height * 4` bytes).
    Bgra {
        /// Width in pixels.
        width: u32,
        /// Height in pixels.
        height: u32,
        /// Row-major top-to-bottom BGRA bytes.
        bytes: Vec<u8>,
    },
    /// Single-channel alpha coverage mask (`width * height` bytes).
    AlphaMask {
        /// Width in pixels.
        width: u32,
        /// Height in pixels.
        height: u32,
        /// Row-major top-to-bottom coverage bytes.
        coverage: Vec<u8>,
    },
}

/// Positioned embedded bitmap glyph scaled to CSS pixels (`y` down from baseline origin).
#[derive(Debug, Clone, PartialEq)]
pub struct BitmapGlyphImage {
    /// Left edge offset from glyph origin in CSS pixels.
    pub left_px: f64,
    /// Top edge offset from glyph origin in CSS pixels (`y` down).
    pub top_px: f64,
    /// Drawn width in CSS pixels.
    pub width_px: f64,
    /// Drawn height in CSS pixels.
    pub height_px: f64,
    /// Strike pixels per em.
    pub strike_ppem: u16,
    /// Decoded pixel or PNG payload.
    pub data: BitmapGlyphData,
}

/// One glyph's OpenType `SVG ` document entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SvgGlyphDocument {
    /// Target glyph id (`#glyph{glyph_id}` within the SVG document).
    pub glyph_id: u32,
    /// Raw document bytes (plain UTF-8 SVG or gzipped SVGZ).
    pub bytes: Vec<u8>,
    /// True when `bytes` carries the gzip magic header (`0x1F 0x8B`).
    pub is_gzipped: bool,
}

impl Face {
    /// Returns all `CPAL` color palettes embedded in this face.
    #[must_use]
    pub fn color_palettes(&self) -> Vec<PaletteInfo> {
        self.font_ref()
            .palettes()
            .iter()
            .map(|palette| PaletteInfo {
                index: palette.index(),
                usable_light: palette
                    .palette_type()
                    .is_some_and(|t| t.contains(PaletteType::USABLE_WITH_LIGHT_BACKGROUND)),
                usable_dark: palette
                    .palette_type()
                    .is_some_and(|t| t.contains(PaletteType::USABLE_WITH_DARK_BACKGROUND)),
                colors: palette
                    .colors()
                    .iter()
                    .map(|c| [c.red, c.green, c.blue, c.alpha])
                    .collect(),
            })
            .collect()
    }

    /// Returns whether `glyph_id` has a `COLR` v0 or v1 entry in this face.
    #[must_use]
    pub fn has_color_glyph(&self, glyph_id: u32) -> bool {
        glyph_id != u32::MAX
            && self
                .font_ref()
                .color_glyphs()
                .get(GlyphId::new(glyph_id))
                .is_some()
    }

    /// Paints a `COLR` v0 or v1 color glyph into `commands` in CSS pixels (`y` down).
    ///
    /// Returns `false` when the face has no `COLR` entry for `glyph_id`, when
    /// `size_px` is invalid, or when the paint graph fails validation.
    pub fn paint_color_glyph(
        &self,
        glyph_id: u32,
        size_px: f64,
        variations: &[Variation],
        foreground_rgba: [u8; 4],
        palette: &FontPaletteSelection,
        commands: &mut Vec<ColorGlyphCommand>,
    ) -> bool {
        if glyph_id == u32::MAX || !size_px.is_finite() || size_px <= 0.0 || size_px > 16_384.0 {
            return false;
        }
        let font = self.instantiate(variations);
        let Some(color_glyph) = font.color_glyphs().get(GlyphId::new(glyph_id)) else {
            return false;
        };
        let palettes = self.color_palettes();
        let resolved_palette = resolve_palette_colors(&palettes, palette);
        let upem = f64::from(self.units_per_em().max(1));
        let scale = size_px / upem;
        let mut adapter = ColrSinkAdapter {
            face: self,
            variations,
            size_px,
            scale,
            palette: &resolved_palette,
            foreground: foreground_rgba,
            commands,
        };
        color_glyph.paint(&mut adapter).is_ok()
    }

    /// Selects and returns an embedded bitmap glyph (`sbix`, `CBDT`, or `EBDT`)
    /// scaled to CSS pixels (`y` down from baseline origin).
    #[must_use]
    pub fn bitmap_glyph(&self, glyph_id: u32, size_px: f64) -> Option<BitmapGlyphImage> {
        if glyph_id == u32::MAX || !size_px.is_finite() || size_px <= 0.0 || size_px > 16_384.0 {
            return None;
        }
        #[allow(clippy::cast_possible_truncation)]
        let ppem = size_px as f32;
        let bitmap = self
            .font_ref()
            .bitmap_strikes()
            .select_bitmap(GlyphId::new(glyph_id), Some(ppem))?;
        let strike_ppem_x = f64::from(bitmap.ppem_x().max(1));
        let strike_ppem_y = f64::from(bitmap.ppem_y().max(1));
        let scale_x = size_px / strike_ppem_x;
        let scale_y = size_px / strike_ppem_y;
        let upem = f64::from(self.units_per_em().max(1));
        let outer_left_px = f64::from(bitmap.x_bearing()) * size_px / upem;
        let outer_top_px = f64::from(bitmap.y_bearing()) * size_px / upem;
        let height_px = f64::from(bitmap.height()) * scale_y;
        let width_px = f64::from(bitmap.width()) * scale_x;
        let left_px = outer_left_px + f64::from(bitmap.inner_x_bearing()) * scale_x;
        let top_px = match bitmap.origin() {
            BitmapOrigin::TopLeft => -outer_top_px - f64::from(bitmap.inner_y_bearing()) * scale_y,
            BitmapOrigin::BottomLeft => {
                -outer_top_px - f64::from(bitmap.inner_y_bearing()) * scale_y - height_px
            }
        };
        let data = match bitmap.pixels() {
            BitmapPixels::Png(bytes) => BitmapGlyphData::Png(bytes.to_vec()),
            BitmapPixels::Bgra(bgra) => BitmapGlyphData::Bgra {
                width: bgra.width(),
                height: bgra.height(),
                bytes: bgra.data().to_vec(),
            },
            BitmapPixels::Mask(mask) => {
                let len = mask.decoded_len();
                if len > 16 * 1024 * 1024 {
                    return None;
                }
                let mut coverage = vec![0u8; len];
                if !mask.decode_into(&mut coverage) {
                    return None;
                }
                BitmapGlyphData::AlphaMask {
                    width: bitmap.width(),
                    height: bitmap.height(),
                    coverage,
                }
            }
        };
        Some(BitmapGlyphImage {
            left_px,
            top_px,
            width_px,
            height_px,
            strike_ppem: bitmap.ppem(),
            data,
        })
    }

    /// Reads the raw OpenType `SVG ` table document covering `glyph_id`, if present.
    ///
    /// Spec: OpenType `SVG ` table specification (version 1 document list).
    #[must_use]
    pub fn svg_glyph(&self, glyph_id: u32) -> Option<SvgGlyphDocument> {
        if glyph_id == u32::MAX {
            return None;
        }
        let Source::Blob(blob) = self.font_ref().source() else {
            return None;
        };
        let table = find_sfnt_table(blob.as_ref(), self.font_index(), Tag::new(b"SVG "))?;
        let doc_bytes = lookup_svg_document(table, glyph_id)?;
        if doc_bytes.is_empty() || doc_bytes.len() > MAX_SVG_DOC_BYTES {
            return None;
        }
        let is_gzipped = doc_bytes.starts_with(&[0x1F, 0x8B]);
        Some(SvgGlyphDocument {
            glyph_id,
            bytes: doc_bytes.to_vec(),
            is_gzipped,
        })
    }

    /// Resolves and decompresses an `SVG ` glyph document using caller-supplied
    /// gzip inflation so `ae-text` stays free of compression dependencies.
    ///
    /// # Errors
    /// Returns [`TextError::InvalidFont`] when a gzipped document fails to inflate
    /// or is not valid UTF-8.
    pub fn resolve_svg_glyph_with(
        &self,
        glyph_id: u32,
        decompress_gzip: impl FnOnce(&[u8]) -> Result<Vec<u8>, TextError>,
    ) -> Result<Option<String>, TextError> {
        let Some(doc) = self.svg_glyph(glyph_id) else {
            return Ok(None);
        };
        let raw = if doc.is_gzipped {
            decompress_gzip(&doc.bytes)?
        } else {
            doc.bytes
        };
        if raw.len() > MAX_SVG_DOC_BYTES {
            return Err(TextError::InvalidFont);
        }
        let text = String::from_utf8(raw).map_err(|_| TextError::InvalidFont)?;
        Ok(Some(text))
    }

    /// Computes synthetic bold/oblique parameters for `self`.
    #[must_use]
    pub fn synthetic_style_for(
        &self,
        want_weight: u16,
        want_italic: bool,
        size_px: f64,
        allow_weight: bool,
        allow_style: bool,
    ) -> SyntheticStyle {
        SyntheticStyle::compute(
            self,
            want_weight,
            want_italic,
            size_px,
            allow_weight,
            allow_style,
        )
    }

    /// Like [`Self::synthetic_style_for`] with the CSS oblique angle carried
    /// explicitly (CSS Fonts 4 §7.3).
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn synthetic_style_for_oblique(
        &self,
        want_weight: u16,
        want_italic: bool,
        oblique_deg: Option<f64>,
        size_px: f64,
        allow_weight: bool,
        allow_style: bool,
    ) -> SyntheticStyle {
        SyntheticStyle::compute_oblique(
            self,
            want_weight,
            want_italic,
            oblique_deg,
            size_px,
            allow_weight,
            allow_style,
        )
    }
}

struct ColrSinkAdapter<'a> {
    face: &'a Face,
    variations: &'a [Variation],
    size_px: f64,
    scale: f64,
    palette: &'a [[u8; 4]],
    foreground: [u8; 4],
    commands: &'a mut Vec<ColorGlyphCommand>,
}

impl ColrSinkAdapter<'_> {
    fn color_for(&self, palette_index: u16, alpha: f32) -> [u8; 4] {
        let base = if palette_index == FOREGROUND_COLOR_INDEX {
            self.foreground
        } else {
            self.palette
                .get(usize::from(palette_index))
                .copied()
                .unwrap_or(self.foreground)
        };
        let clamped = if alpha.is_finite() {
            alpha.clamp(0.0, 1.0)
        } else {
            1.0
        };
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let a = (f32::from(base[3]) * clamped).round().clamp(0.0, 255.0) as u8;
        [base[0], base[1], base[2], a]
    }

    fn stops(&self, raw: &[SkrifaStop]) -> Vec<ResolvedColorStop> {
        raw.iter()
            .map(|stop| ResolvedColorStop {
                offset: if stop.offset.is_finite() {
                    stop.offset
                } else {
                    0.0
                },
                rgba: self.color_for(stop.palette_index, stop.alpha),
            })
            .collect()
    }

    fn pt(&self, x: f32, y: f32) -> [f64; 2] {
        [f64::from(x) * self.scale, -f64::from(y) * self.scale]
    }
}

impl PaintSink for ColrSinkAdapter<'_> {
    fn push_transform(&mut self, t: skrifa::raw::types::Matrix<f32>) {
        // Conjugate font-space y-up affine by diag(1, -1) and scale translation to CSS px.
        let m = [
            f64::from(t.xx),
            -f64::from(t.yx),
            -f64::from(t.xy),
            f64::from(t.yy),
            f64::from(t.dx) * self.scale,
            -f64::from(t.dy) * self.scale,
        ];
        self.commands.push(ColorGlyphCommand::PushTransform(m));
    }

    fn pop_transform(&mut self) {
        self.commands.push(ColorGlyphCommand::PopTransform);
    }

    fn push_clip_glyph(&mut self, glyph: GlyphId) {
        let mut outline = GlyphOutline::default();
        let _ = self.face.write_glyph_outline(
            glyph.to_u32(),
            self.size_px,
            self.variations,
            &mut outline,
        );
        self.commands
            .push(ColorGlyphCommand::PushClipOutline(outline));
    }

    fn push_clip_box(&mut self, clip_box: skrifa::raw::types::BoundingBox<f32>) {
        let x0 = f64::from(clip_box.x_min) * self.scale;
        let x1 = f64::from(clip_box.x_max) * self.scale;
        let y0 = -f64::from(clip_box.y_max) * self.scale;
        let y1 = -f64::from(clip_box.y_min) * self.scale;
        self.commands.push(ColorGlyphCommand::PushClipRect {
            x0: x0.min(x1),
            y0: y0.min(y1),
            x1: x0.max(x1),
            y1: y0.max(y1),
        });
    }

    fn pop_clip(&mut self) {
        self.commands.push(ColorGlyphCommand::PopClip);
    }

    fn fill(&mut self, brush: Brush<'_>) {
        match brush {
            Brush::Solid {
                palette_index,
                alpha,
            } => {
                let rgba = self.color_for(palette_index, alpha);
                self.commands.push(ColorGlyphCommand::FillSolid(rgba));
            }
            Brush::LinearGradient {
                p0,
                p1,
                color_stops,
                extend,
            } => {
                self.commands.push(ColorGlyphCommand::FillLinearGradient {
                    p0: self.pt(p0.x, p0.y),
                    p1: self.pt(p1.x, p1.y),
                    stops: self.stops(color_stops),
                    extend: map_extend(extend),
                });
            }
            Brush::RadialGradient {
                c0,
                r0,
                c1,
                r1,
                color_stops,
                extend,
            } => {
                self.commands.push(ColorGlyphCommand::FillRadialGradient {
                    c0: self.pt(c0.x, c0.y),
                    r0: f64::from(r0) * self.scale,
                    c1: self.pt(c1.x, c1.y),
                    r1: f64::from(r1) * self.scale,
                    stops: self.stops(color_stops),
                    extend: map_extend(extend),
                });
            }
            Brush::SweepGradient {
                c0,
                start_angle,
                end_angle,
                color_stops,
                extend,
            } => {
                self.commands.push(ColorGlyphCommand::FillSweepGradient {
                    center: self.pt(c0.x, c0.y),
                    start_angle_deg: f64::from(start_angle),
                    end_angle_deg: f64::from(end_angle),
                    stops: self.stops(color_stops),
                    extend: map_extend(extend),
                });
            }
        }
    }

    fn paint_cached(&mut self, _glyph: GlyphId) -> Result<PaintCached, SkrifaError> {
        Ok(PaintCached::Unimplemented)
    }

    fn push_layer(&mut self, composite_mode: CompositeMode) {
        self.commands
            .push(ColorGlyphCommand::PushLayer(map_composite(composite_mode)));
    }

    fn pop_layer_with_mode(&mut self, composite_mode: CompositeMode) {
        self.commands
            .push(ColorGlyphCommand::PopLayer(map_composite(composite_mode)));
    }
}

fn map_extend(extend: Extend) -> ColorExtend {
    match extend {
        Extend::Repeat => ColorExtend::Repeat,
        Extend::Reflect => ColorExtend::Reflect,
        _ => ColorExtend::Pad,
    }
}

fn map_composite(mode: CompositeMode) -> ColorCompositeMode {
    match mode {
        CompositeMode::Clear => ColorCompositeMode::Clear,
        CompositeMode::Src => ColorCompositeMode::Src,
        CompositeMode::Dest => ColorCompositeMode::Dest,
        CompositeMode::SrcOver => ColorCompositeMode::SrcOver,
        CompositeMode::DestOver => ColorCompositeMode::DestOver,
        CompositeMode::SrcIn => ColorCompositeMode::SrcIn,
        CompositeMode::DestIn => ColorCompositeMode::DestIn,
        CompositeMode::SrcOut => ColorCompositeMode::SrcOut,
        CompositeMode::DestOut => ColorCompositeMode::DestOut,
        CompositeMode::SrcAtop => ColorCompositeMode::SrcAtop,
        CompositeMode::DestAtop => ColorCompositeMode::DestAtop,
        CompositeMode::Xor => ColorCompositeMode::Xor,
        CompositeMode::Plus => ColorCompositeMode::Plus,
        CompositeMode::Screen => ColorCompositeMode::Screen,
        CompositeMode::Overlay => ColorCompositeMode::Overlay,
        CompositeMode::Darken => ColorCompositeMode::Darken,
        CompositeMode::Lighten => ColorCompositeMode::Lighten,
        CompositeMode::ColorDodge => ColorCompositeMode::ColorDodge,
        CompositeMode::ColorBurn => ColorCompositeMode::ColorBurn,
        CompositeMode::HardLight => ColorCompositeMode::HardLight,
        CompositeMode::SoftLight => ColorCompositeMode::SoftLight,
        CompositeMode::Difference => ColorCompositeMode::Difference,
        CompositeMode::Exclusion => ColorCompositeMode::Exclusion,
        CompositeMode::Multiply => ColorCompositeMode::Multiply,
        CompositeMode::HslHue => ColorCompositeMode::Hue,
        CompositeMode::HslSaturation => ColorCompositeMode::Saturation,
        CompositeMode::HslColor => ColorCompositeMode::Color,
        CompositeMode::HslLuminosity => ColorCompositeMode::Luminosity,
        _ => ColorCompositeMode::Other,
    }
}

fn read_u16_be(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice = bytes.get(offset..offset.checked_add(2)?)?;
    Some(u16::from_be_bytes([slice[0], slice[1]]))
}

fn read_u32_be(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// Locates table `target` inside a single SFNT or TTC/OTC collection buffer.
fn find_sfnt_table(data: &[u8], face_index: u32, target: Tag) -> Option<&[u8]> {
    let sfnt_offset = if data.starts_with(b"ttcf") {
        let num_fonts = read_u32_be(data, 8)?;
        if face_index >= num_fonts {
            return None;
        }
        let table_pos = 12usize.checked_add(usize::try_from(face_index).ok()?.checked_mul(4)?)?;
        usize::try_from(read_u32_be(data, table_pos)?).ok()?
    } else if face_index == 0 {
        0
    } else {
        return None;
    };
    let num_tables = read_u16_be(data, sfnt_offset.checked_add(4)?)?;
    if num_tables > MAX_SFNT_TABLES {
        return None;
    }
    let records_start = sfnt_offset.checked_add(12)?;
    let target_bytes = target.to_be_bytes();
    for i in 0..usize::from(num_tables) {
        let rec = records_start.checked_add(i.checked_mul(16)?)?;
        let tag_slice = data.get(rec..rec.checked_add(4)?)?;
        if tag_slice == target_bytes {
            let offset = usize::try_from(read_u32_be(data, rec.checked_add(8)?)?).ok()?;
            let length = usize::try_from(read_u32_be(data, rec.checked_add(12)?)?).ok()?;
            return data.get(offset..offset.checked_add(length)?);
        }
    }
    None
}

/// Parses an OpenType `SVG ` table header and document list to locate `glyph_id`.
fn lookup_svg_document(table: &[u8], glyph_id: u32) -> Option<&[u8]> {
    let list_offset = usize::try_from(read_u32_be(table, 2)?).ok()?;
    let list = table.get(list_offset..)?;
    let num_entries = read_u16_be(list, 0)?;
    for i in 0..usize::from(num_entries) {
        let rec = 2usize.checked_add(i.checked_mul(12)?)?;
        let start = u32::from(read_u16_be(list, rec)?);
        let end = u32::from(read_u16_be(list, rec.checked_add(2)?)?);
        if glyph_id >= start && glyph_id <= end {
            let doc_offset = usize::try_from(read_u32_be(list, rec.checked_add(4)?)?).ok()?;
            let doc_len = usize::try_from(read_u32_be(list, rec.checked_add(8)?)?).ok()?;
            return list.get(doc_offset..doc_offset.checked_add(doc_len)?);
        }
    }
    None
}
