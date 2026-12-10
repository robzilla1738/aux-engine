//! Offline HTML to PNG rendering.
//!
//! [`render_html`] runs the full render pipeline on a standalone HTML string:
//!
//! 1. Parse into [`ae_dom::Document`] (`set_document_html`).
//! 2. Collect author styles (`<style>`, inline `style=`, inert `<link>`), then resolve the
//!    cascade with [`ae_render_tree::RenderTree`] and a viewport [`MediaEnvironment`].
//! 3. Project the document onto a [`LayoutArena`] and lay it out under a viewport
//!    [`ConstraintSpace`].
//! 4. Build the paint style side table from each fragment's governing DOM slot
//!    ([`ae_layout::Fragment::node`]), never by zipping layout node order with DOM order.
//! 5. Record a [`DisplayListBuilder`] display list, lower it, rasterize it with the CPU
//!    reference rasterizer, and encode the result as PNG.
//!
//! # Canvas size
//!
//! The output surface is the layout root's border box, rounded up to whole device pixels
//! and clamped to at least `1x1`. It is not a hardcoded viewport default: a document
//! whose root box is `320x60` renders to a `320x60` PNG.
//!
//! # Stated gaps
//!
//! These are reported as typed errors or counted in [`RenderDiagnostics`]; none is
//! approximated silently.
//!
//! - `ae-layout` records no computed style on a text fragment (`Fragment::node` is
//!   `None`), so text runs are keyed with the nearest ancestor element's style. That is the
//!   style that shaped the run only while no inline element intervenes; a styled nested
//!   inline is not recoverable from the fragment tree at this revision.
//! - Text rasterizes through `ae-raster`'s Tier A glyph atlas: `ae-text` draws each glyph
//!   outline at the run's device size and the atlas caches the coverage mask by
//!   `(face, size, glyph id)`. The atlas key has no variation coordinates, so a variable
//!   face reports [`RenderError::Paint`] instead of drawing the wrong instance.
//! - Decoration lines lower to solid rectangles. `double`, `dotted`, `dashed`, and `wavy`
//!   need pattern or multi-stroke rasterization and report a typed paint error.
//! - `ae-codec` at this revision decodes PNG only. The encoder below writes a valid
//!   non-interlaced 8-bit RGBA PNG using stored (uncompressed) DEFLATE blocks, so output
//!   files are correct but larger than a compressed encoder would produce.
//! - `<link rel=stylesheet>` stays inert: this entry point has no network loader. The
//!   collection stage reports every inert styling element, and the count is exposed in
//!   [`RenderDiagnostics::inert_stylesheets`].
//!
//! Spec: WHATWG HTML §13.2 (parsing), CSS Cascade 5 §6 (cascade), CSS 2.2 §9–§10 (box
//! generation and layout), Aux Engine SPEC §13 (`PaintNG` display lists and raster).

use std::fmt;
use std::sync::Arc;

use ae_base::NodeSlot;
use ae_css::media::MediaEnvironment;
use ae_dom::{Document, DomError};
use ae_layout::{ConstraintSpace, Fragment, FragmentKind, FragmentTree, PhysicalRect};
use ae_paint::{
    BuildDiagnostics, DecorationGeometry, DecorationMetrics, DisplayListBuilder, FontFaceId,
    PaintError, TextProvider,
};
use ae_raster::{
    CpuRasterizer, FaceId, GlyphAtlas, GlyphKey, GlyphMask, LinearColor, OutlineSource, Path,
    RasterError,
};
use ae_render_tree::RenderTree;
use ae_runtime::dom::layout_tree::{LayoutArena, LayoutTreeError};
use ae_runtime::dom::stylesheets::{NoLoader, collect_stylesheets};
use ae_text::TextError;
use ae_text::{FontQuery, FontSet, OutlineCommand, builtin_face};

/// Default layout viewport width in CSS pixels for [`RenderOptions`].
pub const DEFAULT_VIEWPORT_WIDTH: f64 = 1024.0;

/// Default viewport height in CSS pixels used for media-query features.
pub const DEFAULT_VIEWPORT_HEIGHT: f64 = 768.0;

/// PNG signature (PNG Specification (Second Edition) §5.2).
const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

/// PNG color type 6: truecolor with alpha (PNG Specification §11.2.2).
const PNG_COLOR_TYPE_RGBA: u8 = 6;

/// PNG bit depth 8 (PNG Specification §11.2.2).
const PNG_BIT_DEPTH_8: u8 = 8;

/// Inputs for one offline render.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RenderOptions {
    /// Layout viewport width in CSS pixels (the containing block and `@media` width).
    pub viewport_width: f64,
    /// Viewport height in CSS pixels. Layout height stays indefinite; this only feeds
    /// media-query features.
    pub viewport_height: f64,
    /// Opaque or transparent canvas background. The document's own backgrounds paint over
    /// it.
    pub background: LinearColor,
}

impl RenderOptions {
    /// Options with a given viewport width and the default height and canvas background.
    #[must_use]
    pub const fn new(viewport_width: f64) -> Self {
        Self {
            viewport_width,
            viewport_height: DEFAULT_VIEWPORT_HEIGHT,
            background: LinearColor::WHITE,
        }
    }
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self::new(DEFAULT_VIEWPORT_WIDTH)
    }
}

/// One rendered page: encoded PNG bytes, device size, layout root, and coverage counters.
#[derive(Debug, Clone)]
pub struct RenderedPage {
    /// Complete PNG file bytes.
    pub png: Vec<u8>,
    /// Canvas width in device pixels.
    pub width: u32,
    /// Canvas height in device pixels.
    pub height: u32,
    /// The laid-out root border box the canvas size was derived from.
    pub layout_root: PhysicalRect,
    /// Pipeline coverage and gap counters.
    pub diagnostics: RenderDiagnostics,
}

/// Counters from one pipeline run.
///
/// Every field is a measured count from this render; nothing is an estimate.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RenderDiagnostics {
    /// Author sheets that reached the cascade.
    pub stylesheets: usize,
    /// Styling elements reported inert (for example an unloaded `<link>`).
    pub inert_stylesheets: usize,
    /// Elements with a `style` attribute that the collector saw.
    pub inline_styles: usize,
    /// Elements with a resolved computed style.
    pub resolved_elements: usize,
    /// Tree-link reads that failed during the style walk.
    pub style_traversal_errors: usize,
    /// Open shadow roots the style walk did not enter.
    pub shadow_roots_skipped: usize,
    /// Fragments visited by the paint style keying pass.
    pub fragments: usize,
    /// Element fragments keyed with their own DOM slot.
    pub element_fragments: usize,
    /// Text fragments keyed with the nearest ancestor element's style.
    pub text_fragments: usize,
    /// Text fragments with no ancestor style to key.
    pub text_fragments_without_style: usize,
    /// Element fragments whose DOM slot had no computed style.
    pub missing_element_styles: usize,
    /// Display-list items recorded.
    pub display_items: usize,
    /// Glyph runs recorded and lowered.
    pub glyph_runs: usize,
    /// Glyph masks in the atlas after rendering (one per distinct face, size, glyph).
    pub glyph_masks: usize,
    /// Glyph atlas cache hits, i.e. repeated glyphs that reused a mask.
    pub glyph_atlas_hits: usize,
    /// Glyph atlas cache misses, i.e. masks rasterized from an outline.
    pub glyph_atlas_misses: usize,
    /// Raster commands after lowering.
    pub scene_commands: usize,
    /// Paint builder coverage counters.
    pub paint: BuildDiagnostics,
}

/// Why a document could not be rendered.
#[derive(Debug)]
pub enum RenderError {
    /// HTML parsing or document construction failed.
    Html(DomError),
    /// Stylesheet collection failed.
    Styles(DomError),
    /// Box projection or layout failed, including a typed unsupported layout input.
    Layout(LayoutTreeError),
    /// Display-list construction or lowering failed, including the glyph-atlas gap.
    Paint(PaintError),
    /// Rasterization failed.
    Raster(RasterError),
    /// The built-in face set could not be created.
    Font(TextError),
    /// Canvas geometry or PNG encoding failed.
    Encode(String),
}

impl fmt::Display for RenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Html(error) => write!(f, "html parse failed: {error}"),
            Self::Styles(error) => write!(f, "stylesheet collection failed: {error}"),
            Self::Layout(error) => write!(f, "layout failed: {error}"),
            Self::Paint(error) => write!(f, "paint failed: {error}"),
            Self::Raster(error) => write!(f, "rasterization failed: {error}"),
            Self::Font(error) => write!(f, "font setup failed: {error}"),
            Self::Encode(message) => write!(f, "png encoding failed: {message}"),
        }
    }
}

impl std::error::Error for RenderError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Html(error) | Self::Styles(error) => Some(error),
            Self::Layout(error) => Some(error),
            Self::Paint(error) => Some(error),
            Self::Raster(error) => Some(error),
            Self::Font(error) => Some(error),
            Self::Encode(_) => None,
        }
    }
}

/// Renders `html` to a PNG using `base` for the viewport and canvas background.
///
/// # Errors
/// Returns [`RenderError`] from the stage that rejected the document: HTML parse, stylesheet
/// collection, layout, paint lowering, rasterization, or encoding. A stage this revision
/// does not support returns its own typed error (for example
/// [`PaintError::Unsupported`] for text), never an approximate page.
pub fn render_html(html: &str, base: RenderOptions) -> Result<RenderedPage, RenderError> {
    if !base.viewport_width.is_finite() || base.viewport_width <= 0.0 {
        return Err(RenderError::Encode(format!(
            "viewport width must be finite and positive, got {}",
            base.viewport_width
        )));
    }

    let mut document = Document::new().map_err(RenderError::Html)?;
    document
        .set_document_html(html)
        .map_err(RenderError::Html)?;

    let collected = collect_stylesheets(&document, &mut NoLoader).map_err(RenderError::Styles)?;
    let media = media_environment(&base);
    let sheets = collected.sheets_matching(&media);
    let sheet_count = sheets.len();
    let styles = RenderTree::build_with_sheets_and_media(&document, &sheets, media);

    let face = builtin_face().map_err(RenderError::Font)?;
    let fonts = Arc::new(FontSet::new(vec![face]));
    let arena =
        LayoutArena::build(&document, &styles, Arc::clone(&fonts)).map_err(RenderError::Layout)?;
    let laid = arena
        .layout(&ConstraintSpace::horizontal(base.viewport_width))
        .map_err(RenderError::Layout)?;

    let layout_root = laid.fragment_tree.root.rect;
    let width = canvas_edge(layout_root.width)?;
    let height = canvas_edge(layout_root.height)?;

    let (paint_styles, keying) = paint_styles(&laid.fragment_tree, &styles);
    let mut builder = DisplayListBuilder::new(&laid.fragment_tree, &paint_styles);
    let display_list = builder.build();
    let mut text = GlyphText::new(Arc::clone(&fonts));
    let scene = ae_paint::lower_display_list_with_text(
        width,
        height,
        base.background,
        &display_list,
        builder.properties(),
        &mut text,
    )
    .map_err(RenderError::Paint)?;

    let image = CpuRasterizer::new()
        .rasterize(&scene)
        .map_err(RenderError::Raster)?;
    let png = encode_rgba_png(image.width, image.height, &image.pixels)?;

    let diagnostics = RenderDiagnostics {
        stylesheets: sheet_count,
        inert_stylesheets: collected.inert().len(),
        inline_styles: collected.inline().len(),
        resolved_elements: styles.len(),
        style_traversal_errors: styles.traversal_errors(),
        shadow_roots_skipped: styles.shadow_roots_skipped(),
        fragments: keying.fragments,
        element_fragments: keying.element_fragments,
        text_fragments: keying.text_fragments,
        text_fragments_without_style: keying.text_without_style,
        missing_element_styles: keying.missing_element_styles,
        display_items: display_list.items.len(),
        glyph_runs: builder.text_diagnostics().glyph_runs,
        glyph_masks: text.atlas.len(),
        glyph_atlas_hits: text.atlas.hits(),
        glyph_atlas_misses: text.atlas.misses(),
        scene_commands: scene.commands.len(),
        paint: *builder.diagnostics(),
    };

    Ok(RenderedPage {
        png,
        width,
        height,
        layout_root,
        diagnostics,
    })
}

/// Text resources for one render: the layout font set plus the glyph atlas.
///
/// The atlas lives for exactly one [`render_html`] call, so masks are shared across
/// every repeat of a glyph on that page and never leak into the next render.
struct GlyphText {
    fonts: Arc<FontSet>,
    atlas: GlyphAtlas,
}

impl GlyphText {
    fn new(fonts: Arc<FontSet>) -> Self {
        Self {
            fonts,
            atlas: GlyphAtlas::new(),
        }
    }
}

impl TextProvider for GlyphText {
    fn face_key(&mut self, face: &FontFaceId) -> Option<u32> {
        // The run carries the identity it was shaped with; matching it again
        // resolves the same face the layout engine used. Text fragments keep no
        // face index of their own (see the module gaps).
        let query = FontQuery {
            families: face.families.clone(),
            weight: face.weight,
            italic: face.italic,
            stretch: f64::from(face.stretch),
            size_px: f64::from(face.size_px),
            ..FontQuery::default()
        };
        let index = self.fonts.match_family(&query)?;
        u32::try_from(index).ok()
    }

    fn glyph_mask(
        &mut self,
        face_key: u32,
        glyph_id: u32,
        device_ppem: f32,
    ) -> Result<Option<Arc<GlyphMask>>, PaintError> {
        let Ok(key) = GlyphKey::new(FaceId(face_key), device_ppem, glyph_id) else {
            return Ok(None);
        };
        let Self { fonts, atlas } = self;
        let source = FaceOutlines { fonts };
        match atlas.mask(&source, key) {
            Ok(mask) => Ok(mask),
            Err(RasterError::Unsupported(reason)) => Err(PaintError::Unsupported(reason)),
            Err(error) => Err(PaintError::Raster(error.to_string())),
        }
    }

    fn decoration_metrics(&mut self, face_key: u32, size_px: f32) -> Option<DecorationMetrics> {
        let index = usize::try_from(face_key).ok()?;
        let face = self.fonts.get(index)?;
        let metrics = ae_text::DecorationMetrics::for_face(face, f64::from(size_px));
        Some(DecorationMetrics {
            underline: decoration_geometry(metrics.underline),
            overline: decoration_geometry(metrics.overline),
            line_through: decoration_geometry(metrics.line_through),
        })
    }
}

/// Narrows one face decoration metric into the paint value space.
fn decoration_geometry(line: ae_text::DecorationLine) -> DecorationGeometry {
    DecorationGeometry {
        offset_px: narrow_metric(line.offset_px),
        thickness_px: narrow_metric(line.thickness_px),
    }
}

/// Narrows a font-unit metric to binary32.
fn narrow_metric(value: f64) -> f32 {
    #[allow(clippy::cast_possible_truncation)] // face metrics are far inside f32 range
    let narrowed = value as f32;
    narrowed
}

/// [`OutlineSource`] over the render's [`FontSet`].
struct FaceOutlines<'a> {
    fonts: &'a FontSet,
}

impl OutlineSource for FaceOutlines<'_> {
    fn outline(&self, key: GlyphKey) -> Result<Option<Path>, RasterError> {
        let index = usize::try_from(key.face.0)
            .map_err(|_| RasterError::Validation("face key does not fit usize".into()))?;
        let Some(face) = self.fonts.get(index) else {
            return Ok(None);
        };
        if face.is_variable() {
            // The atlas key is (face, size, glyph) and has no instance
            // coordinates, so drawing a variable face here would silently use the
            // default instance instead of the shaped one.
            return Err(RasterError::Unsupported(format!(
                "variable-font outlines are not keyed by instance coordinates yet (face {index})"
            )));
        }
        let ppem = f64::from(key.ppem());
        let mut outline = ae_text::GlyphOutline::default();
        if !face.write_glyph_outline(key.glyph_id, ppem, &[], &mut outline) {
            return Ok(None);
        }
        let mut builder = Path::builder();
        for command in outline.commands() {
            match *command {
                OutlineCommand::MoveTo { x, y } => builder.move_to(px(x)?, px(y)?),
                OutlineCommand::LineTo { x, y } => builder.line_to(px(x)?, px(y)?),
                OutlineCommand::QuadTo { cx, cy, x, y } => {
                    builder.quad_to(px(cx)?, px(cy)?, px(x)?, px(y)?)
                }
                OutlineCommand::CubicTo {
                    c1x,
                    c1y,
                    c2x,
                    c2y,
                    x,
                    y,
                } => builder.cubic_to(px(c1x)?, px(c1y)?, px(c2x)?, px(c2y)?, px(x)?, px(y)?),
                OutlineCommand::Close => {
                    builder.close();
                    Ok(())
                }
            }
            .map_err(|err| RasterError::Validation(err.to_string()))?;
        }
        Ok(Some(builder.finish()))
    }
}

/// Narrows one outline coordinate, rejecting non-finite results.
fn px(value: f64) -> Result<f32, RasterError> {
    #[allow(clippy::cast_possible_truncation)] // checked for finiteness below
    let narrowed = value as f32;
    if narrowed.is_finite() {
        Ok(narrowed)
    } else {
        Err(RasterError::Validation(format!(
            "glyph outline coordinate {value} is not representable"
        )))
    }
}

/// Media features for the viewport this render uses.
fn media_environment(options: &RenderOptions) -> MediaEnvironment {
    MediaEnvironment {
        width: options.viewport_width,
        height: options.viewport_height,
        device_width: options.viewport_width,
        device_height: options.viewport_height,
        ..MediaEnvironment::default()
    }
}

/// Canvas edge in device pixels: the layout root edge rounded up, at least one pixel.
fn canvas_edge(value: f64) -> Result<u32, RenderError> {
    if !value.is_finite() {
        return Err(RenderError::Encode(format!(
            "layout root edge is not finite: {value}"
        )));
    }
    if value > f64::from(u32::MAX) {
        return Err(RenderError::Encode(format!(
            "layout root edge {value} exceeds the device limit"
        )));
    }
    // `ceil` of a finite value in `1..=u32::MAX`; `max` keeps empty roots at one pixel and
    // rules out a negative zero. The cast cannot wrap because of the bound checked above.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let edge = value.max(1.0).ceil() as u32;
    Ok(edge)
}

/// Counters for the fragment-to-style keying pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct StyleKeying {
    fragments: usize,
    element_fragments: usize,
    text_fragments: usize,
    text_without_style: usize,
    missing_element_styles: usize,
}

/// Builds the paint style side table keyed by fragment pre-order slot.
///
/// A fragment's own DOM slot ([`Fragment::node`]) supplies its style. Text fragments carry
/// no slot, so they inherit the nearest ancestor element's style (see the module gaps).
fn paint_styles(
    tree: &FragmentTree,
    cascade: &ae_render_tree::StyleMap,
) -> (ae_paint::StyleMap, StyleKeying) {
    let mut styles = ae_paint::StyleMap::new();
    let mut keying = StyleKeying::default();
    let mut index = 0u32;
    key_fragment(
        &tree.root,
        None,
        cascade,
        &mut styles,
        &mut keying,
        &mut index,
    );
    (styles, keying)
}

/// Keys one fragment and recurses into its children in pre-order.
fn key_fragment(
    fragment: &Fragment,
    inherited: Option<NodeSlot>,
    cascade: &ae_render_tree::StyleMap,
    styles: &mut ae_paint::StyleMap,
    keying: &mut StyleKeying,
    index: &mut u32,
) {
    let slot = ae_paint::fragment_slot(*index);
    // The display-list recorder counts exactly one index per fragment and saturates the
    // same way, so the two walks cannot diverge on an adversarial tree.
    *index = index.saturating_add(1);
    keying.fragments = keying.fragments.saturating_add(1);

    let governing = if let Some(node) = fragment.node {
        match cascade.style(node) {
            Some(style) => {
                styles.insert(slot, Arc::clone(style));
                keying.element_fragments = keying.element_fragments.saturating_add(1);
            }
            None => {
                keying.missing_element_styles = keying.missing_element_styles.saturating_add(1);
            }
        }
        Some(node)
    } else {
        if matches!(fragment.kind, FragmentKind::Text) {
            match inherited.and_then(|node| cascade.style(node)) {
                Some(style) => {
                    styles.insert(slot, Arc::clone(style));
                    keying.text_fragments = keying.text_fragments.saturating_add(1);
                }
                None => {
                    keying.text_without_style = keying.text_without_style.saturating_add(1);
                }
            }
        }
        inherited
    };

    for child in &fragment.children {
        key_fragment(child, governing, cascade, styles, keying, index);
    }
}

/// Encodes straight RGBA8 pixels as a non-interlaced 8-bit PNG.
///
/// The zlib stream uses stored DEFLATE blocks: valid for every decoder, at the cost of
/// compression. `ae-codec` at this revision has no encoder (see the module gaps).
fn encode_rgba_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, RenderError> {
    let expected = rgba_len(width, height).ok_or_else(|| {
        RenderError::Encode(format!("image dimensions {width}x{height} overflow"))
    })?;
    if rgba.len() != expected {
        return Err(RenderError::Encode(format!(
            "pixel buffer has {} bytes, expected {expected} for {width}x{height}",
            rgba.len()
        )));
    }

    let row_bytes = usize::try_from(width)
        .ok()
        .and_then(|width| width.checked_mul(4))
        .ok_or_else(|| RenderError::Encode("row byte length overflows".to_owned()))?;
    let mut scanlines = Vec::with_capacity(
        row_bytes
            .checked_add(1)
            .and_then(|stride| stride.checked_mul(usize::try_from(height).ok()?))
            .ok_or_else(|| RenderError::Encode("scanline buffer overflows".to_owned()))?,
    );
    for row in rgba.chunks_exact(row_bytes) {
        // Filter type 0: no filter (PNG Specification §9.2).
        scanlines.push(0);
        scanlines.extend_from_slice(row);
    }

    let mut header = Vec::with_capacity(13);
    header.extend_from_slice(&width.to_be_bytes());
    header.extend_from_slice(&height.to_be_bytes());
    header.push(PNG_BIT_DEPTH_8);
    header.push(PNG_COLOR_TYPE_RGBA);
    header.push(0); // deflate compression method
    header.push(0); // adaptive filtering method
    header.push(0); // no interlace

    let mut png = Vec::with_capacity(scanlines.len() + 64);
    png.extend_from_slice(&PNG_SIGNATURE);
    write_png_chunk(&mut png, *b"IHDR", &header)?;
    write_png_chunk(&mut png, *b"IDAT", &zlib_stored(&scanlines)?)?;
    write_png_chunk(&mut png, *b"IEND", &[])?;
    Ok(png)
}

/// Exact RGBA byte count for `width x height`, or `None` on overflow.
fn rgba_len(width: u32, height: u32) -> Option<usize> {
    usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)?
        .checked_mul(4)
}

/// One PNG chunk: length, type, data, and CRC (PNG Specification §5.3).
fn write_png_chunk(out: &mut Vec<u8>, kind: [u8; 4], data: &[u8]) -> Result<(), RenderError> {
    let length = u32::try_from(data.len())
        .map_err(|_| RenderError::Encode("png chunk exceeds 4 GiB".to_owned()))?;
    out.extend_from_slice(&length.to_be_bytes());
    out.extend_from_slice(&kind);
    out.extend_from_slice(data);
    let crc = crc32(&[&kind, data]);
    out.extend_from_slice(&crc.to_be_bytes());
    Ok(())
}

/// CRC-32 as PNG specifies it (PNG Specification §5.5).
fn crc32(parts: &[&[u8]]) -> u32 {
    let table = crc32_table();
    let mut crc = 0xFFFF_FFFFu32;
    for part in parts {
        for &byte in *part {
            #[allow(clippy::cast_possible_truncation)]
            let index = ((crc ^ u32::from(byte)) & 0xFF) as usize;
            crc = table[index] ^ (crc >> 8);
        }
    }
    !crc
}

/// Reflection table for the PNG CRC-32 polynomial `0xEDB88320`.
fn crc32_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    for (index, entry) in table.iter_mut().enumerate() {
        #[allow(clippy::cast_possible_truncation)]
        let mut value = index as u32;
        for _ in 0..8 {
            value = if value & 1 == 1 {
                0xEDB8_8320 ^ (value >> 1)
            } else {
                value >> 1
            };
        }
        *entry = value;
    }
    table
}

/// zlib stream with stored DEFLATE blocks (RFC 1950 §2.2, RFC 1951 §3.2.4).
fn zlib_stored(data: &[u8]) -> Result<Vec<u8>, RenderError> {
    // CMF: deflate, 32 KiB window. FLG: no dictionary, fastest compression level.
    let mut out = Vec::with_capacity(data.len() + data.len() / u16::MAX as usize * 5 + 16);
    out.extend_from_slice(&[0x78, 0x01]);
    let mut offset = 0usize;
    loop {
        let remaining = data.len().saturating_sub(offset);
        let chunk = remaining.min(usize::from(u16::MAX));
        let final_block = chunk == remaining;
        let len = u16::try_from(chunk)
            .map_err(|_| RenderError::Encode("deflate block length overflows".to_owned()))?;
        out.push(u8::from(final_block));
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(&data[offset..offset + chunk]);
        offset = offset.saturating_add(chunk);
        if final_block {
            break;
        }
    }
    out.extend_from_slice(&adler32(data).to_be_bytes());
    Ok(out)
}

/// Adler-32 checksum (RFC 1950 §2.2).
fn adler32(data: &[u8]) -> u32 {
    const MODULUS: u32 = 65_521;
    let mut low = 1u32;
    let mut high = 0u32;
    for &byte in data {
        low = (low + u32::from(byte)) % MODULUS;
        high = (high + low) % MODULUS;
    }
    (high << 16) | low
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    use ae_raster::LinearColor;

    use super::{PNG_SIGNATURE, RenderError, RenderOptions, render_html};

    type TestResult = Result<(), Box<dyn Error>>;

    fn options(width: f64) -> RenderOptions {
        RenderOptions {
            viewport_width: width,
            ..RenderOptions::default()
        }
    }

    fn temp_png(name: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "ae-render-a10-{}-{id}-{name}.png",
            std::process::id()
        ))
    }

    /// Reads the IHDR width and height of a PNG after checking its signature.
    fn png_dimensions(png: &[u8]) -> Option<(u32, u32)> {
        if png.get(..8)? != PNG_SIGNATURE {
            return None;
        }
        let width = u32::from_be_bytes(png.get(16..20)?.try_into().ok()?);
        let height = u32::from_be_bytes(png.get(20..24)?.try_into().ok()?);
        Some((width, height))
    }

    /// Writes `png` to a unique temp path, reads it back, and removes it.
    fn assert_file_round_trip(name: &str, png: &[u8]) -> TestResult {
        let path = temp_png(name);
        std::fs::write(&path, png)?;
        let written = std::fs::read(&path)?;
        assert_eq!(written, png, "written PNG differs from the returned bytes");
        assert!(
            path.exists(),
            "render did not leave {} on disk",
            path.display()
        );
        assert!(
            png_dimensions(&written).is_some(),
            "written file is not a PNG"
        );
        remove(&path);
        Ok(())
    }

    fn remove(path: &Path) {
        let _ = std::fs::remove_file(path);
    }

    /// Decoded RGBA pixels of one rendered page.
    struct DecodedImage {
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    }

    impl DecodedImage {
        fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
            let width = usize::try_from(self.width).unwrap_or(0);
            let row = usize::try_from(y).unwrap_or(0);
            let column = usize::try_from(x).unwrap_or(0);
            let index = (row.saturating_mul(width).saturating_add(column)) * 4;
            [
                self.rgba[index],
                self.rgba[index + 1],
                self.rgba[index + 2],
                self.rgba[index + 3],
            ]
        }

        /// Whether any pixel centre in `x0..x1` × `y0..y1` is darker than white.
        fn has_ink_in(&self, x0: u32, x1: u32, y0: u32, y1: u32) -> bool {
            for y in y0..y1.min(self.height) {
                for x in x0..x1.min(self.width) {
                    let [red, green, blue, _] = self.pixel(x, y);
                    if red < 250 || green < 250 || blue < 250 {
                        return true;
                    }
                }
            }
            false
        }

        /// Contiguous runs of rows with ink in the `x0..x1` column strip.
        fn ink_row_bands(&self, x0: u32, x1: u32) -> Vec<(u32, u32)> {
            let mut bands = Vec::new();
            let mut current: Option<(u32, u32)> = None;
            for y in 0..self.height {
                if self.has_ink_in(x0, x1, y, y + 1) {
                    current = Some(match current {
                        Some((start, _)) => (start, y + 1),
                        None => (y, y + 1),
                    });
                } else if let Some(band) = current.take() {
                    bands.push(band);
                }
            }
            if let Some(band) = current {
                bands.push(band);
            }
            bands
        }
    }

    fn decode(page: &super::RenderedPage) -> Result<DecodedImage, Box<dyn Error>> {
        let image = ae_codec::decode_png(&page.png)?;
        Ok(DecodedImage {
            width: image.width(),
            height: image.height(),
            rgba: image.rgba().to_vec(),
        })
    }

    #[test]
    fn renders_block_page_with_canvas_from_the_layout_root() -> TestResult {
        let html = "<!doctype html><html><head><style>\
                    html, body { margin: 0 }\
                    div { width: 120px; height: 60px; background-color: #3366cc }\
                    </style></head><body><div></div></body></html>";
        let page = render_html(html, options(320.0))?;

        assert_eq!(
            f64::from(page.width),
            page.layout_root.width.ceil(),
            "canvas width must be the layout root width"
        );
        assert_eq!(
            f64::from(page.height),
            page.layout_root.height.ceil(),
            "canvas height must be the layout root height"
        );
        assert!(page.width >= 1 && page.height >= 1);
        assert!(
            page.diagnostics.paint.background_items >= 1,
            "the blue block must paint one background"
        );
        assert_ne!(page.png.len(), 0, "render produced no PNG bytes");

        let (width, height) = png_dimensions(&page.png).ok_or("output is not a PNG")?;
        assert_eq!((width, height), (page.width, page.height));

        // Round-trip through the independent PNG decoder: the encoder must produce a file
        // other tools can read, and the block's color must survive linear-light rasterization.
        let decoded = ae_codec::decode_png(&page.png)?;
        assert_eq!(
            (decoded.width(), decoded.height()),
            (page.width, page.height)
        );
        let offset = (10 * usize::try_from(page.width)? + 10) * 4;
        let pixel = decoded
            .rgba()
            .get(offset..offset + 4)
            .ok_or("sampled pixel is outside the decoded image")?;
        assert!(
            (i32::from(pixel[0]) - 0x33).abs() <= 2
                && (i32::from(pixel[1]) - 0x66).abs() <= 2
                && (i32::from(pixel[2]) - 0xCC).abs() <= 2,
            "sampled pixel {pixel:?} is not close to #3366cc"
        );
        assert_file_round_trip("block", &page.png)
    }

    #[test]
    fn renders_block_with_border_and_background() -> TestResult {
        let html = "<!doctype html><html><head><style>\
                    html, body { margin: 0 }\
                    .card { width: 200px; height: 100px;\
                            background-color: #ffffff;\
                            border: 4px solid #101010 }\
                    </style></head><body><div class=\"card\"></div></body></html>";
        let page = render_html(html, options(480.0))?;

        assert!(page.diagnostics.paint.background_items >= 1);
        assert!(
            page.diagnostics.paint.border_items >= 1,
            "the uniform border ring must paint, got {}",
            page.diagnostics.paint.border_items
        );
        assert_ne!(page.png.len(), 0);
        // The card sets a 100px block size; the root height covers the card's box.
        assert!(
            page.height >= 100,
            "card height must be included, got {}",
            page.height
        );
        assert_file_round_trip("card", &page.png)
    }

    #[test]
    fn renders_flex_and_grid_fixture() -> TestResult {
        let html = "<!doctype html><html><head><style>\
                    html, body { margin: 0 }\
                    .flex { display: flex; width: 300px; height: 40px }\
                    .flex > div { width: 100px; height: 40px; background-color: #cc0000 }\
                    .grid { display: grid; grid-template-columns: 60px 60px;\
                            width: 120px; height: 30px }\
                    .grid > div { width: 60px; height: 30px; background-color: #00aa00 }\
                    </style></head><body>\
                    <div class=\"flex\"><div></div><div></div><div></div></div>\
                    <div class=\"grid\"><div></div><div></div></div>\
                    </body></html>";
        let page = render_html(html, options(360.0))?;

        assert!(
            page.diagnostics.paint.background_items >= 5,
            "three flex children and two grid children must paint, got {}",
            page.diagnostics.paint.background_items
        );
        assert!(page.width >= 300 && page.height >= 70);
        let (width, height) = png_dimensions(&page.png).ok_or("output is not a PNG")?;
        assert_eq!((width, height), (page.width, page.height));
        assert_file_round_trip("flex-grid", &page.png)
    }

    #[test]
    fn wrapped_text_renders_ink_with_a_clean_margin() -> TestResult {
        let html = "<!doctype html><html><head><style>\
                    html, body { margin: 0 }\
                    p { width: 80px; margin: 0; font-size: 16px; line-height: 20px }\
                    </style></head><body>\
                    <p>the quick brown fox jumps</p>\
                    </body></html>";
        let page = render_html(html, options(240.0))?;
        assert!(page.diagnostics.glyph_runs >= 3, "the paragraph wraps");
        assert!(
            page.diagnostics.glyph_masks > 0,
            "at least one glyph mask must be rasterized"
        );
        assert!(
            page.diagnostics.glyph_atlas_hits > 0,
            "repeated letters must reuse a cached mask"
        );

        let image = decode(&page)?;
        assert!(
            image.has_ink_in(0, 80, 0, image.height),
            "the text column must contain visible ink"
        );
        assert!(
            !image.has_ink_in(80, image.width, 0, image.height),
            "the area right of the 80 px paragraph must stay blank"
        );
        assert_file_round_trip("text", &page.png)
    }

    #[test]
    fn wrapped_lines_land_on_distinct_baselines() -> TestResult {
        let html = "<!doctype html><html><head><style>\
                    html, body { margin: 0 }\
                    p { width: 80px; margin: 0; font-size: 16px; line-height: 20px }\
                    </style></head><body>\
                    <p>the quick brown fox jumps</p>\
                    </body></html>";
        let page = render_html(html, options(240.0))?;
        let image = decode(&page)?;
        let bands = image.ink_row_bands(0, 80);
        assert!(
            bands.len() >= 3,
            "wrapped lines must occupy distinct ink bands, got {bands:?}"
        );
        // Each line's ink band is separated by a blank band, and the band tops
        // step by the used line height.
        for pair in bands.windows(2) {
            let step = pair[1].0.saturating_sub(pair[0].0);
            assert!(
                (19..=21).contains(&step),
                "line band step {step} should be the 20 px line height"
            );
        }
        Ok(())
    }

    #[test]
    fn decorations_paint_at_their_face_offsets() -> TestResult {
        // line-height 24 puts the baseline at 4 + 12.8 = 16.8 px. The builtin face
        // reports ascent 12.8, auto underline offset 1.6, overline at -ascent, and
        // line-through at half the ascent.
        let page_for = |declarations: &str| {
            let html = format!(
                "<!doctype html><html><head><style>\
                 html, body {{ margin: 0 }}\
                 p {{ width: 60px; margin: 0; font-size: 16px; line-height: 24px;\
                      {declarations} }}\
                 </style></head><body><p>M</p></body></html>"
            );
            render_html(&html, options(240.0))
        };
        let base = "text-decoration-line:";

        // Glyph ink spans x 2.4..13.6, so column 15 carries decoration ink only.
        let plain = decode(&page_for("text-decoration-line: none")?)?;
        assert!(
            !plain.has_ink_in(15, 16, 0, plain.height),
            "the undecorated page has no ink at the fragment edge"
        );

        // Computed 3 px underline offset and 2 px thickness for every line.
        let geometry = "text-decoration-thickness: 2px; text-underline-offset: 3px;";
        let underline = decode(&page_for(&format!("{base} underline; {geometry}"))?)?;
        assert!(
            underline.has_ink_in(15, 16, 19, 22),
            "2 px underline at baseline + 3 px is rows 19..=21"
        );
        assert!(!underline.has_ink_in(15, 16, 0, 19));
        assert!(!underline.has_ink_in(15, 16, 22, underline.height));

        let overline = decode(&page_for(&format!("{base} overline; {geometry}"))?)?;
        assert!(
            overline.has_ink_in(15, 16, 4, 6),
            "auto overline sits on the 12.8 px ascent, rows 4..=5"
        );
        assert!(!overline.has_ink_in(15, 16, 6, overline.height));

        let line_through = decode(&page_for(&format!("{base} line-through; {geometry}"))?)?;
        assert!(
            line_through.has_ink_in(15, 16, 10, 13),
            "auto line-through sits half an ascent above the baseline, rows 10..=12"
        );
        assert!(!line_through.has_ink_in(15, 16, 13, line_through.height));

        // Without explicit metrics the face's suggested thickness (0.8 px, floored
        // to one device pixel) and offset (1.6 px) apply.
        let automatic = decode(&page_for(&format!("{base} underline"))?)?;
        assert!(
            automatic.has_ink_in(15, 16, 18, 20),
            "auto underline is rows 18..=19 at baseline 16.8"
        );
        assert!(!automatic.has_ink_in(15, 16, 0, 18));
        Ok(())
    }

    #[test]
    fn missing_glyphs_draw_nothing_and_do_not_fail_the_render() -> TestResult {
        // The builtin face maps ASCII only, so a lone `é` is a kept missing
        // cluster. Paint must drop it rather than substitute a glyph.
        let html = "<!doctype html><html><head><style>\
                    html, body { margin: 0 }\
                    p { width: 60px; margin: 0; font-size: 16px; line-height: 20px }\
                    </style></head><body><p>é</p></body></html>";
        let page = render_html(html, options(240.0))?;
        assert_eq!(page.diagnostics.glyph_runs, 1, "the run is still recorded");
        assert_eq!(
            page.diagnostics.glyph_masks, 0,
            "no mask is rasterized for a missing glyph"
        );
        let image = decode(&page)?;
        assert!(
            !image.has_ink_in(0, image.width, 0, image.height),
            "a page of missing glyphs renders blank"
        );
        Ok(())
    }

    #[test]
    fn empty_page_still_writes_a_nonzero_png() -> TestResult {
        // No content: the layout root is empty, and the canvas clamps to 1x1 rather than
        // failing or writing a zero-byte file.
        let page = render_html(
            "<!doctype html><html><body></body></html>",
            RenderOptions {
                viewport_width: 200.0,
                background: LinearColor::WHITE,
                ..RenderOptions::default()
            },
        )?;
        assert!(page.width >= 1 && page.height >= 1);
        assert_ne!(page.png.len(), 0);
        assert_file_round_trip("empty", &page.png)
    }

    #[test]
    fn rejects_a_non_positive_viewport() {
        let result = render_html("<html></html>", options(0.0));
        assert!(
            matches!(result, Err(RenderError::Encode(ref message)) if message.contains("viewport")),
            "zero viewport must be rejected"
        );
    }
}
