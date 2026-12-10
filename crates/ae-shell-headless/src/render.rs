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
//! - `ae-paint::lower_display_list` rejects glyph runs because `ae-raster` has no Tier A
//!   glyph atlas. A document that paints text therefore fails with
//!   [`PaintError::Unsupported`] instead of rendering the boxes and dropping the text.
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
use ae_paint::{BuildDiagnostics, DisplayListBuilder, PaintError};
use ae_raster::{CpuRasterizer, LinearColor, RasterError};
use ae_render_tree::RenderTree;
use ae_runtime::dom::layout_tree::{LayoutArena, LayoutTreeError};
use ae_runtime::dom::stylesheets::{NoLoader, collect_stylesheets};
use ae_text::TextError;
use ae_text::{FontSet, builtin_face};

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
    /// Glyph runs recorded (lowering rejects these until a glyph atlas exists).
    pub glyph_runs: usize,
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
    let arena = LayoutArena::build(&document, &styles, fonts).map_err(RenderError::Layout)?;
    let laid = arena
        .layout(&ConstraintSpace::horizontal(base.viewport_width))
        .map_err(RenderError::Layout)?;

    let layout_root = laid.fragment_tree.root.rect;
    let width = canvas_edge(layout_root.width)?;
    let height = canvas_edge(layout_root.height)?;

    let (paint_styles, keying) = paint_styles(&laid.fragment_tree, &styles);
    let mut builder = DisplayListBuilder::new(&laid.fragment_tree, &paint_styles);
    let display_list = builder.build();
    let scene = ae_paint::lower_display_list(
        width,
        height,
        base.background,
        &display_list,
        builder.properties(),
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

    use ae_paint::PaintError;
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
    fn wrapped_inline_text_reports_the_glyph_atlas_gap() -> TestResult {
        // Text is laid out (wrapped across three lines) but cannot be rasterized: paint
        // lowering rejects glyph runs until the Tier A glyph atlas exists. The pipeline
        // must return that typed gap instead of rendering the boxes and dropping the text.
        let html = "<!doctype html><html><head><style>\
                    html, body { margin: 0 }\
                    p { width: 60px; margin: 0; font-size: 16px; line-height: 20px }\
                    </style></head><body>\
                    <p>the quick brown fox wraps</p>\
                    </body></html>";
        match render_html(html, options(240.0)) {
            Err(RenderError::Paint(PaintError::Unsupported(message))) => {
                assert!(
                    message.contains("glyph run"),
                    "expected the glyph-run gap, got {message}"
                );
            }
            Err(other) => {
                return Err(format!("expected a typed glyph-atlas error, got {other}").into());
            }
            Ok(page) => {
                return Err(format!(
                    "text rendered without a glyph atlas ({} bytes)",
                    page.png.len()
                )
                .into());
            }
        }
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
