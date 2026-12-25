//! Font assembly, fragment style keying, display-list lowering, rasterization, and PNG encoding.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use ae_base::NodeSlot;

use ae_base::phase_trace::{self, Phase};
use ae_css::{FontFaceDisplay, FontFaceSource, Stylesheet, UnicodeRange};
use ae_dom::Document;
use ae_layout::PhysicalRect;
use ae_paint::{
    DecorationGeometry, DecorationMetrics, DisplayItemKind, DisplayList, DisplayListBuilder,
    FontFaceId, PaintError, TextProvider,
};
use ae_raster::{
    AffineTransform, DisplayCommand, FaceId, FastCpuRasterizer, GlyphAtlas, GlyphKey, GlyphMask,
    LinearColor, OutlineSource, Path, Point, RasterError, Rect, SyntheticStyle,
};
use ae_text::{Face, FontDisplay, FontQuery, FontSet, OutlineCommand};

use ae_runtime::dom::paint_scene;

use crate::frames::{LoadedFrame, rasterize_nested_frames};
use crate::layout::{Cascade, PageLayout, canvas_size, layout_with_clamped_scroll};
use crate::load::page_loader::PageLoader;
use crate::render::{PageRenderCaches, RenderDiagnostics, RenderError, RenderOptions};
use crate::script::HTML_NAMESPACE;

/// PNG signature (PNG Specification (Second Edition) §5.2).
pub(crate) const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

/// PNG color type 6: truecolor with alpha (PNG Specification §11.2.2).
const PNG_COLOR_TYPE_RGBA: u8 = 6;

/// PNG bit depth 8 (PNG Specification §11.2.2).
const PNG_BIT_DEPTH_8: u8 = 8;
/// Discover system font descriptors once per process (metadata only, zero
/// heavy CJK TTC file parsing).
fn discovered_system_fonts() -> &'static [ae_text::SystemFont] {
    static FONTS: std::sync::OnceLock<Vec<ae_text::SystemFont>> = std::sync::OnceLock::new();
    FONTS.get_or_init(|| ae_text::discover_system_fonts().unwrap_or_default())
}

/// Discover optional standard (non-CJK) system faces once per process. All pages
/// start with the same deterministic builtins, including pages without a host
/// font enumerator.
fn system_faces() -> &'static [Face] {
    static FACES: std::sync::OnceLock<Vec<Face>> = std::sync::OnceLock::new();
    FACES.get_or_init(|| ae_text::load_standard_system_faces(discovered_system_fonts()))
}

/// Lazily loads system CJK fallback faces once per process on the first page
/// whose rendered text actually contains CJK scalar values (CSS Fonts 4 §5.3).
fn cjk_system_faces() -> &'static [Face] {
    static FACES: std::sync::OnceLock<Vec<Face>> = std::sync::OnceLock::new();
    FACES.get_or_init(|| ae_text::load_cjk_fallback_faces(discovered_system_fonts()))
}
type FontSetKey = (
    bool,
    bool,
    Vec<(Option<String>, Vec<UnicodeRange>, Vec<FontFaceSource>)>,
);

pub(crate) type CachedFontSet = (FontSetKey, Arc<FontSet>, usize, usize);
fn mix_fnv64(mut hash: u64, word: u64) -> u64 {
    hash ^= word;
    hash.wrapping_mul(0x0100_0000_01b3)
}

fn hash_bytes_fnv64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn slot_hash_word(slot: NodeSlot) -> u64 {
    (u64::from(slot.generation()) << 32) | (slot.index() as u64)
}

pub(crate) fn compute_resource_signature(
    cascade: &Cascade,
    fonts: &FontSet,
    font_faces_installed: usize,
    font_faces_skipped: usize,
    paint: &ae_paint::ImagePaintStore,
) -> u64 {
    let mut sig: u64 = 0xcbf2_9ce4_8422_2325;
    sig = mix_fnv64(sig, cascade.sheet_count as u64);
    for sheet in &cascade.sheets {
        sig = mix_fnv64(sig, sheet.style_rules.len() as u64);
        sig = mix_fnv64(sig, sheet.font_faces.len() as u64);
        sig = mix_fnv64(sig, sheet.keyframes.len() as u64);
    }
    let mut shadow_xor: u64 = 0;
    for (host, list) in &cascade.shadow_sheets {
        let mut h = mix_fnv64(slot_hash_word(*host), list.len() as u64);
        for sheet in list {
            h = mix_fnv64(h, sheet.style_rules.len() as u64);
        }
        shadow_xor ^= h;
    }
    sig = mix_fnv64(sig, shadow_xor);
    sig = mix_fnv64(sig, fonts.len() as u64);
    sig = mix_fnv64(sig, font_faces_installed as u64);
    sig = mix_fnv64(sig, font_faces_skipped as u64);

    // Order-independent XOR mixes for HashMap collections.
    sig = mix_fnv64(sig, paint.by_url.len() as u64);
    let mut url_xor: u64 = 0;
    for (url, img) in &paint.by_url {
        let mut h = hash_bytes_fnv64(url.as_bytes());
        h = mix_fnv64(h, u64::from(img.width));
        h = mix_fnv64(h, u64::from(img.height));
        h = mix_fnv64(h, img.pixels.len() as u64);
        url_xor ^= h;
    }
    sig = mix_fnv64(sig, url_xor);
    // Which keys have stored-arrangement pixels follows from `by_url` and the
    // styles hashed above, so their count is enough.
    sig = mix_fnv64(sig, paint.stored.len() as u64);

    sig = mix_fnv64(sig, paint.by_slot.len() as u64);
    let mut slot_xor: u64 = 0;
    for (slot, key) in &paint.by_slot {
        let h = mix_fnv64(slot_hash_word(*slot), hash_bytes_fnv64(key.as_bytes()));
        slot_xor ^= h;
    }
    sig = mix_fnv64(sig, slot_xor);

    sig = mix_fnv64(sig, paint.svg.len() as u64);
    let mut svg_xor: u64 = 0;
    for (slot, draws) in &paint.svg {
        let h = mix_fnv64(slot_hash_word(*slot), draws.len() as u64);
        svg_xor ^= h;
    }
    sig = mix_fnv64(sig, svg_xor);

    sig = mix_fnv64(sig, paint.canvas.len() as u64);
    let mut canvas_xor: u64 = 0;
    for (slot, img) in &paint.canvas {
        let mut h = mix_fnv64(
            slot_hash_word(*slot),
            (u64::from(img.width) << 32) | u64::from(img.height),
        );
        h = mix_fnv64(h, hash_bytes_fnv64(&img.pixels));
        canvas_xor ^= h;
    }
    sig = mix_fnv64(sig, canvas_xor);

    sig = mix_fnv64(sig, paint.frames.len() as u64);
    let mut frame_xor: u64 = 0;
    for (slot, img) in &paint.frames {
        let h = mix_fnv64(
            slot_hash_word(*slot),
            (u64::from(img.width) << 32) | u64::from(img.height),
        );
        frame_xor ^= h;
    }
    mix_fnv64(sig, frame_xor)
}

/// Largest-contentful-paint candidate area from painted text and image items,
/// clipped to the viewport. The engine renders one snapshot frame, so the
/// candidate paints at first paint; the receipt records both the area and that
/// paint instant.
///
/// Spec: W3C Largest Contentful Paint §2 (content types: text and images).
fn largest_content_paint_area_px2(
    display_list: &DisplayList,
    width: u32,
    height: u32,
) -> Option<u64> {
    let viewport_width = f64::from(width);
    let viewport_height = f64::from(height);
    let mut best: Option<f64> = None;
    for item in &display_list.items {
        let bounds = match &item.kind {
            DisplayItemKind::GlyphRun(run) => Some(run.bounds),
            DisplayItemKind::ClippedTextBackground { mask, .. } => Some(mask.bounds),
            DisplayItemKind::Image(tile) => Some(tile.rect),
            DisplayItemKind::RepeatedImage { rect, .. } => Some(*rect),
            _ => None,
        };
        let Some(rect) = bounds else {
            continue;
        };
        let x0 = f64::from(rect.x0).clamp(0.0, viewport_width);
        let x1 = f64::from(rect.x1).clamp(0.0, viewport_width);
        let y0 = f64::from(rect.y0).clamp(0.0, viewport_height);
        let y1 = f64::from(rect.y1).clamp(0.0, viewport_height);
        let area = (x1 - x0).max(0.0) * (y1 - y0).max(0.0);
        if area.is_finite() && area > 0.0 && best.is_none_or(|current| area > current) {
            best = Some(area);
        }
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    best.map(|area| area.round() as u64)
}

pub(crate) fn rasterize_document_image(
    document: &Document,
    base: &RenderOptions,
    loader: Option<&mut dyn PageLoader>,
    frames: &HashMap<NodeSlot, LoadedFrame>,
    caches: &mut PageRenderCaches,
) -> Result<(ae_raster::Image, PhysicalRect, f64, RenderDiagnostics), RenderError> {
    let (image, layout_root, scrollable_height, diagnostics, _, _) =
        rasterize_document_image_with_glyph_cache(document, base, loader, frames, caches, None)?;
    Ok((image, layout_root, scrollable_height, diagnostics))
}

#[allow(clippy::too_many_lines, clippy::type_complexity)]
pub(crate) fn rasterize_document_image_with_glyph_cache(
    document: &Document,
    base: &RenderOptions,
    loader: Option<&mut dyn PageLoader>,
    frames: &HashMap<NodeSlot, LoadedFrame>,
    caches: &mut PageRenderCaches,
    glyph_cache: Option<&mut Option<GlyphText>>,
) -> Result<
    (
        ae_raster::Image,
        PhysicalRect,
        f64,
        RenderDiagnostics,
        u64,
        Vec<(NodeSlot, String, bool)>,
    ),
    RenderError,
> {
    let (layout, scroll) = layout_with_clamped_scroll(document, base, loader, frames, caches)?;
    let PageLayout {
        cascade,
        fonts,
        font_faces_installed,
        font_faces_skipped,
        mut image_store,
        mut laid,
        container_second_pass: _,
    } = layout;
    let scrollable_height = laid.fragment_tree.scrollable_overflow_height();
    // Paint in viewport coordinates: the whole tree moves by the negative
    // scroll offset. Sticky fragments were already resolved against the scroll
    // by layout, so this one shift puts them at their viewport position; fixed
    // fragments are re-anchored because they do not move with the document
    // (CSS Position 3 §3.5).
    if let Some(offset) = scroll {
        paint_scene::scroll_into_viewport(&mut laid.fragment_tree, &cascade.styles, offset);
    }
    let mut svg_unsupported_layout = 0usize;
    let svg = match ae_runtime::dom::svg::layout_viewports(
        document,
        &cascade.styles,
        &laid.fragment_tree,
        &fonts,
        &|href| image_store.paint.svg_image_sizes(href),
    ) {
        Ok(svg) => svg,
        Err(ae_runtime::dom::layout_tree::LayoutTreeError::Unsupported { .. }) => {
            svg_unsupported_layout = 1;
            ae_runtime::dom::svg::SvgContent::default()
        }
        Err(err) => return Err(RenderError::Layout(err)),
    };
    image_store.paint.svg = svg.fills;
    image_store.paint.svg_root_transforms = svg.root_transforms;
    image_store.paint.frames = rasterize_nested_frames(
        &laid.fragment_tree.root,
        &cascade.styles,
        base,
        frames,
        caches.brokered_fonts.as_ref(),
    )?;
    let image_loads = std::mem::take(&mut image_store.img_loads);
    let resource_sig = compute_resource_signature(
        &cascade,
        &fonts,
        font_faces_installed,
        font_faces_skipped,
        &image_store.paint,
    );
    let Cascade {
        styles,
        sheet_count,
        inert_stylesheets,
        inline_styles,
        ..
    } = cascade;
    let layout_root = laid.fragment_tree.root.rect;
    let (width, height) = canvas_size(layout_root, scrollable_height, base, scroll)?;

    let paint_span = phase_trace::span(Phase::Paint);
    let (mut paint_styles, keying, decorators) =
        paint_scene::paint_styles(&laid.fragment_tree, &styles, document);
    paint_scene::apply_svg_root_transforms(
        &mut paint_styles,
        &image_store.paint.svg_root_transforms,
        &laid.fragment_tree,
    );
    let mut builder =
        DisplayListBuilder::with_images(&laid.fragment_tree, &paint_styles, &image_store.paint);
    paint_scene::set_canvas_background(
        &mut builder,
        document,
        &styles,
        &laid.fragment_tree,
        width,
        height,
    )
    .and_then(|()| {
        paint_scene::configure_builder(&mut builder, document, &styles, &laid.fragment_tree)
    })
    .map_err(RenderError::Html)?;
    builder.set_text_decorators(decorators);
    let display_list = builder.build();
    let palette_rules = crate::color_glyph::collect_palette_rules(&cascade.sheets);
    let mut local_text;
    let text = if let Some(slot) = glyph_cache {
        let reuse = slot.as_ref().is_some_and(|existing| {
            Arc::ptr_eq(&existing.fonts, &fonts) && existing.palette_rules == palette_rules
        });
        if !reuse {
            *slot = Some(GlyphText::new(Arc::clone(&fonts), palette_rules));
        }
        slot.as_mut()
            .ok_or_else(|| RenderError::Encode("glyph text cache missing".to_owned()))?
    } else {
        local_text = GlyphText::new(Arc::clone(&fonts), palette_rules);
        &mut local_text
    };
    let scene = ae_paint::lower_display_list_with_text_scaled(
        width,
        height,
        base.device_scale,
        base.background,
        &display_list,
        builder.properties(),
        text,
    )
    .map_err(RenderError::Paint)?;
    if let Some(area) = largest_content_paint_area_px2(&display_list, width, height) {
        phase_trace::record_lcp_area(area);
    }
    drop(paint_span);

    let image = {
        let _raster_span = phase_trace::span(Phase::Raster);
        FastCpuRasterizer::new()
            .rasterize(&scene)
            .map_err(RenderError::Raster)?
    };
    phase_trace::mark("first_paint");

    let diagnostics = RenderDiagnostics {
        stylesheets: sheet_count,
        inert_stylesheets,
        inline_styles,
        resolved_elements: styles.len(),
        style_traversal_errors: styles.traversal_errors(),
        shadow_roots_skipped: styles.shadow_roots_skipped(),
        fragments: keying.fragments,
        element_fragments: keying.element_fragments,
        text_fragments: keying.text_fragments,
        text_fragments_without_style: keying.text_without_style,
        missing_element_styles: keying.missing_element_styles,
        dropped_out_of_flow: laid.dropped_out_of_flow,
        unsupported_layout_values: laid
            .unsupported_values
            .saturating_add(svg_unsupported_layout),
        unsupported_svg_elements: svg.unsupported + builder.diagnostics().unsupported_svg_surfaces,
        display_items: display_list.items.len(),
        glyph_runs: builder.text_diagnostics().glyph_runs,
        glyph_masks: text.atlas.len(),
        variable_font_glyphs: 0,
        active_animations: usize::from(styles.has_active_animations()),
        glyph_atlas_hits: text.atlas.hits(),
        glyph_atlas_misses: text.atlas.misses(),
        scene_commands: scene.commands.len(),
        font_faces_installed,
        font_faces_skipped,
        scripts_executed: 0,
        script_errors: 0,
        script_cutoffs: 0,
        post_load_budget_reached: false,
        reftest_wait: false,
        paint: *builder.diagnostics(),
        resource_failures: 0,
        resource_timeouts: 0,
    };
    Ok((
        image,
        layout_root,
        scrollable_height,
        diagnostics,
        resource_sig,
        image_loads,
    ))
}
/// Set of rendered Unicode scalar values present in a document and its CSS
/// `content` strings, used for CSS Fonts Level 4 §4.5 `unicode-range` subset
/// filtering so unused script subsets (e.g. Cyrillic/Vietnamese) are neither
/// downloaded nor decoded.
#[derive(Default)]
pub(crate) struct DocumentCharset {
    ascii: [u64; 2],
    non_ascii: HashSet<u32>,
}

impl DocumentCharset {
    fn insert_str(&mut self, text: &str) {
        for ch in text.chars() {
            let cp = ch as u32;
            if cp < 64 {
                self.ascii[0] |= 1u64 << cp;
            } else if cp < 128 {
                self.ascii[1] |= 1u64 << (cp - 64);
            } else {
                self.non_ascii.insert(cp);
            }
        }
    }

    pub(crate) fn collect(
        document: &Document,
        sheets: &[Arc<Stylesheet>],
        shadow_sheets: &HashMap<NodeSlot, Vec<Arc<Stylesheet>>>,
    ) -> Self {
        let mut charset = Self::default();
        let mut stack = vec![document.root()];
        while let Some(node) = stack.pop() {
            let Ok(kind) = document.node_type(node) else {
                continue;
            };
            match kind {
                3 => {
                    if let Ok(text) = document.text_content(node) {
                        charset.insert_str(&text);
                    }
                }
                1 => {
                    let is_html =
                        document.element_namespace_uri(node).ok().flatten() == Some(HTML_NAMESPACE);
                    let local = document.element_local_name(node).ok().unwrap_or_default();
                    if is_html && matches!(local, "script" | "style" | "template") {
                        continue;
                    }
                    if is_html && matches!(local, "input" | "textarea") {
                        if let Ok(Some(value)) = document.attribute(node, "value") {
                            charset.insert_str(value);
                        }
                        if let Ok(Some(placeholder)) = document.attribute(node, "placeholder") {
                            charset.insert_str(placeholder);
                        }
                    }
                    if let Ok(Some(shadow)) = document.shadow_root_for_rendering(node) {
                        stack.push(shadow);
                    }
                    let mut child = document.first_child(node).ok().flatten();
                    while let Some(c) = child {
                        stack.push(c);
                        child = document.next_sibling(c).ok().flatten();
                    }
                }
                _ => {
                    let mut child = document.first_child(node).ok().flatten();
                    while let Some(c) = child {
                        stack.push(c);
                        child = document.next_sibling(c).ok().flatten();
                    }
                }
            }
        }
        let mut scan_sheet = |sheet: &Stylesheet| {
            for rule in &sheet.style_rules {
                for decl in &rule.declarations {
                    if decl.name.eq_ignore_ascii_case("content") || decl.name.starts_with("--") {
                        for token in &decl.value {
                            if let ae_css::ComponentValue::PreservedToken(ae_css::Token::String(
                                s,
                            )) = token
                            {
                                charset.insert_str(s);
                            }
                        }
                    }
                }
            }
        };
        for sheet in sheets {
            scan_sheet(sheet);
        }
        for list in shadow_sheets.values() {
            for sheet in list {
                scan_sheet(sheet);
            }
        }
        charset
    }

    /// Spec: CSS Fonts Level 4 §5.3 — returns `true` when any rendered scalar
    /// value in the document requires system CJK fallback faces.
    pub(crate) fn needs_cjk_fallback(&self) -> bool {
        self.non_ascii
            .iter()
            .any(|&cp| char::from_u32(cp).is_some_and(ae_text::char_needs_cjk_fallback))
    }

    /// Spec: CSS Fonts Level 4 §4.5 (`unicode-range`).
    /// Returns `true` when `ranges` covers the whole codespace or overlaps at
    /// least one scalar value present in this document.
    pub(crate) fn intersects_ranges(&self, ranges: &[UnicodeRange]) -> bool {
        if covers_whole_codespace(ranges) {
            return true;
        }
        for range in ranges {
            if range.start < 64 {
                let lo = range.start;
                let hi = range.end.min(63);
                let width = hi - lo + 1;
                let mask = if width == 64 {
                    u64::MAX
                } else {
                    ((1u64 << width) - 1) << lo
                };
                if (self.ascii[0] & mask) != 0 {
                    return true;
                }
            }
            if range.start < 128 && range.end >= 64 {
                let lo = range.start.saturating_sub(64);
                let hi = (range.end.min(127)) - 64;
                let width = hi - lo + 1;
                let mask = if width == 64 {
                    u64::MAX
                } else {
                    ((1u64 << width) - 1) << lo
                };
                if (self.ascii[1] & mask) != 0 {
                    return true;
                }
            }
            if range.end >= 128
                && self
                    .non_ascii
                    .iter()
                    .any(|&cp| cp >= range.start && cp <= range.end)
            {
                return true;
            }
        }
        false
    }
}

/// User-agent faces first, then authored `@font-face` rules from `sheets`.
///
/// Spec: CSS Fonts Level 4 §4.1–§4.3, §4.5, and §5.2. The user-agent face stays
/// at index 0 so an unmatched family still falls back to it. An authored face
/// whose `unicode-range` overlaps the document is appended, and ties keep the
/// earlier face.
fn font_set_key(
    system_fonts: bool,
    needs_cjk: bool,
    has_brokered: bool,
    sheets: &[Arc<Stylesheet>],
    charset: &DocumentCharset,
) -> FontSetKey {
    let mut faces = Vec::new();
    for sheet in sheets {
        for rule in &sheet.font_faces {
            let descriptors = rule.parse_descriptors();
            if descriptors.is_valid() && charset.intersects_ranges(&descriptors.unicode_ranges) {
                faces.push((
                    descriptors.family,
                    descriptors.unicode_ranges,
                    descriptors.sources,
                ));
            }
        }
    }
    (system_fonts || has_brokered, needs_cjk, faces)
}

pub(crate) fn assemble_fonts(
    system_fonts: bool,
    brokered_fonts: Option<&Arc<FontSet>>,
    sheets: &[Arc<Stylesheet>],
    charset: &DocumentCharset,
    loader: Option<&dyn PageLoader>,
    cache: Option<&mut Option<CachedFontSet>>,
) -> Result<(Arc<FontSet>, usize, usize), RenderError> {
    let has_brokered = brokered_fonts.is_some();
    let needs_cjk = system_fonts && !has_brokered && charset.needs_cjk_fallback();
    let key = cache
        .as_ref()
        .map(|_| font_set_key(system_fonts, needs_cjk, has_brokered, sheets, charset));
    if let (Some(cache), Some(key)) = (cache.as_deref(), key.as_ref())
        && let Some((cached_key, fonts, installed, skipped)) = cache
        && cached_key == key
    {
        return Ok((Arc::clone(fonts), *installed, *skipped));
    }
    let builtin = FontSet::builtin().map_err(RenderError::Font)?;
    let mut fonts = if let Some(brokered) = brokered_fonts {
        let mut set = (**brokered).clone();
        for idx in 0..builtin.len() {
            if let Some(face) = builtin.get(idx) {
                set.push(face.clone());
            }
        }
        set
    } else if system_fonts && !system_faces().is_empty() {
        let mut set = FontSet::new(system_faces().to_vec());
        if needs_cjk {
            for face in cjk_system_faces() {
                set.push(face.clone());
            }
        }
        for idx in 0..builtin.len() {
            if let Some(face) = builtin.get(idx) {
                set.push(face.clone());
            }
        }
        set
    } else {
        builtin
    };
    let (installed, skipped) = loader.map_or((0, 0), |loader| {
        install_authored_faces(&mut fonts, sheets, charset, loader)
    });
    let fonts = Arc::new(fonts);
    if let (Some(cache), Some(key)) = (cache, key) {
        *cache = Some((key, Arc::clone(&fonts), installed, skipped));
    }
    Ok((fonts, installed, skipped))
}

/// Loads each valid `@font-face` whose `unicode-range` overlaps the document
/// and whose `src` this renderer can read.
///
/// Spec: CSS Fonts Level 4 §4.3 (`src` source-list order) and §4.5
/// (`unicode-range` per-face coverage). `local()`, unsupported `format()`
/// hints, and faces whose `unicode-range` does not intersect any character in
/// the document are skipped and counted. The first parseable `url()` wins.
fn install_authored_faces(
    fonts: &mut FontSet,
    sheets: &[Arc<Stylesheet>],
    charset: &DocumentCharset,
    loader: &dyn PageLoader,
) -> (usize, usize) {
    let mut installed = 0;
    let mut skipped = 0;
    let mut decoded_sfnt: HashMap<String, Option<Arc<[u8]>>> = HashMap::new();
    for sheet in sheets {
        for rule in &sheet.font_faces {
            let descriptors = rule.parse_descriptors();
            if !descriptors.is_valid() {
                continue;
            }
            if !charset.intersects_ranges(&descriptors.unicode_ranges) {
                skipped += 1;
                continue;
            }
            let Some(family) = descriptors.family.clone() else {
                continue;
            };
            if let Some(mut face) =
                load_authored_face(&descriptors.sources, loader, &family, &mut decoded_sfnt)
            {
                if !covers_whole_codespace(&descriptors.unicode_ranges) {
                    let ranges = descriptors
                        .unicode_ranges
                        .iter()
                        .map(|r| (r.start, r.end))
                        .collect();
                    face = face.with_unicode_ranges(ranges);
                }
                let display = match descriptors.display {
                    FontFaceDisplay::Auto => FontDisplay::Auto,
                    FontFaceDisplay::Block => FontDisplay::Block,
                    FontFaceDisplay::Swap => FontDisplay::Swap,
                    FontFaceDisplay::Fallback => FontDisplay::Fallback,
                    FontFaceDisplay::Optional => FontDisplay::Optional,
                };
                face = face.with_font_display(display);
                // Spec: CSS Fonts 4 §4.4 — the `font-style` descriptor decides
                // how the face matches slanted requests and clamps the `slnt`
                // axis; `left`/`right` declare slanted faces.
                face = face.with_style_descriptor(match descriptors.style {
                    ae_css::font_face::FontFaceStyle::Auto => ae_text::FaceStyleDescriptor::Auto,
                    ae_css::font_face::FontFaceStyle::Normal => {
                        ae_text::FaceStyleDescriptor::Normal
                    }
                    ae_css::font_face::FontFaceStyle::Italic
                    | ae_css::font_face::FontFaceStyle::Left
                    | ae_css::font_face::FontFaceStyle::Right => {
                        ae_text::FaceStyleDescriptor::Italic
                    }
                    ae_css::font_face::FontFaceStyle::Oblique(range) => {
                        ae_text::FaceStyleDescriptor::Oblique(
                            range.start_degrees,
                            range.end_degrees,
                        )
                    }
                });
                // Spec: CSS Fonts 4 §4.3 — descriptor-level axis defaults.
                if !descriptors.variation_settings.is_empty() {
                    face = face.with_variation_descriptor(descriptors.variation_settings.clone());
                }
                fonts.push(face);
                installed += 1;
            } else {
                skipped += 1;
            }
        }
    }
    (installed, skipped)
}

/// `unicode-range` initial value, or one interval covering every code point.
fn covers_whole_codespace(ranges: &[UnicodeRange]) -> bool {
    ranges.is_empty() || (ranges.len() == 1 && ranges[0] == UnicodeRange::FULL)
}

const MAX_WOFF1_SFNT_BYTES: usize = 32 * 1024 * 1024;
const MAX_WOFF2_SFNT_BYTES: usize = 64 * 1024 * 1024;

/// First `url()` source whose font bytes decode (SFNT, WOFF1, or WOFF2) in source-list order.
fn load_authored_face(
    sources: &[FontFaceSource],
    loader: &dyn PageLoader,
    family: &str,
    decoded_sfnt: &mut HashMap<String, Option<Arc<[u8]>>>,
) -> Option<Face> {
    for source in sources {
        let FontFaceSource::Url { url, formats, .. } = source else {
            continue;
        };
        if !formats.is_empty() && !formats.iter().any(|format| format_is_supported(format)) {
            continue;
        }
        let cache_key = loader.resolve_key(url).unwrap_or_else(|| url.clone());
        let sfnt = decoded_sfnt
            .entry(cache_key)
            .or_insert_with(|| {
                let bytes = loader.read_font(url)?;
                if bytes.starts_with(b"wOF2") {
                    ae_text::decode_woff2_with(&bytes, |compressed| {
                        ae_codec::decompress_brotli(compressed, MAX_WOFF2_SFNT_BYTES)
                    })
                    .ok()
                    .map(Arc::from)
                } else if bytes.starts_with(b"wOFF") {
                    ae_text::decode_woff1_with(&bytes, |compressed| {
                        ae_codec::inflate_zlib(compressed, MAX_WOFF1_SFNT_BYTES)
                    })
                    .ok()
                    .map(Arc::from)
                } else {
                    Some(Arc::from(bytes))
                }
            })
            .clone();
        let Some(sfnt) = sfnt else {
            continue;
        };
        if let Ok(face) = Face::from_bytes_named(&sfnt, 0, Some(family.to_owned())) {
            return Some(face);
        }
    }
    None
}

/// `format()` keywords this renderer supports (CSS Fonts 4 §4.3, W3C WOFF 1.0 / 2.0).
pub(crate) fn format_is_supported(format: &str) -> bool {
    matches!(
        format.to_ascii_lowercase().as_str(),
        "truetype" | "opentype" | "collection" | "woff" | "woff2"
    )
}

/// Text resources for one render: the layout font set plus the glyph atlas.
///
/// The atlas lives for exactly one [`render_html`] call, so masks are shared across
/// every repeat of a glyph on that page and never leak into the next render.
/// Variable faces receive distinct synthetic [`FaceId`] keys per resolved
/// `(face_index, all_variation_coords, palette, synth_bold, synth_oblique)`
/// tuple so painted outlines and advances match `shape_text` for every axis.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct InstanceKey {
    font_index: usize,
    coords: Vec<(String, u32)>,
    palette: ae_text::FontPaletteSelection,
    synth_bold_bits: u32,
    synth_oblique_bits: u32,
}

struct GlyphInstance {
    font_index: usize,
    coords: Vec<(String, f32)>,
    palette: ae_text::FontPaletteSelection,
    synth: SyntheticStyle,
}

pub(crate) struct GlyphText {
    fonts: Arc<FontSet>,
    /// Document `@font-palette-values` rules (CSS Fonts 4 §9.2).
    palette_rules: Vec<crate::color_glyph::PaletteValuesRule>,
    pub(crate) atlas: GlyphAtlas,
    instance_keys: HashMap<InstanceKey, u32>,
    instances: Vec<GlyphInstance>,
}

impl GlyphText {
    fn new(fonts: Arc<FontSet>, palette_rules: Vec<crate::color_glyph::PaletteValuesRule>) -> Self {
        Self {
            fonts,
            palette_rules,
            atlas: GlyphAtlas::new(),
            instance_keys: HashMap::new(),
            instances: Vec::new(),
        }
    }

    fn intern_instance(&mut self, font_index: usize, face_id: &FontFaceId) -> Option<u32> {
        let font = self.fonts.get(font_index)?;
        let synth_text = font.synthetic_style_for_oblique(
            face_id.weight,
            face_id.italic,
            face_id.oblique_deg.map(f64::from),
            f64::from(face_id.size_px),
            face_id.synthesis.weight,
            face_id.synthesis.style,
        );
        let synth = SyntheticStyle {
            bold_offset_px: narrow_metric(synth_text.bold_offset_px),
            oblique_tan: narrow_metric(synth_text.oblique_tan),
        };
        let coords = if font.is_variable() {
            let query = FontQuery {
                families: face_id.families.clone(),
                weight: face_id.weight,
                italic: face_id.italic,
                oblique_deg: face_id.oblique_deg.map(f64::from),
                optical_sizing: face_id.optical_sizing,
                stretch: f64::from(face_id.stretch),
                size_px: f64::from(face_id.size_px),
                variations: face_id.variations.clone(),
                ..FontQuery::default()
            };
            font.resolve_variations(&query)
        } else {
            Vec::new()
        };
        // Spec: CSS Fonts 4 §9.1–§9.2 — resolve the computed `font-palette`
        // against the matched face and the document's `@font-palette-values`
        // rules once per instance.
        let palette =
            crate::color_glyph::resolve_palette_mode(&face_id.palette, font, &self.palette_rules);
        let key = InstanceKey {
            font_index,
            coords: coords
                .iter()
                .map(|(t, v)| (t.clone(), v.to_bits()))
                .collect(),
            palette,
            synth_bold_bits: synth.bold_offset_px.to_bits(),
            synth_oblique_bits: synth.oblique_tan.to_bits(),
        };
        if let Some(&id) = self.instance_keys.get(&key) {
            return Some(id);
        }
        let id = u32::try_from(self.instances.len()).ok()?;
        self.instances.push(GlyphInstance {
            font_index,
            coords,
            palette: key.palette.clone(),
            synth,
        });
        self.instance_keys.insert(key, id);
        Some(id)
    }
}

impl TextProvider for GlyphText {
    fn face_key(&mut self, face: &FontFaceId) -> Option<u32> {
        let font_index = if let Some(index) = face.face_index
            && index < self.fonts.len()
        {
            index
        } else {
            let query = FontQuery {
                families: face.families.clone(),
                weight: face.weight,
                italic: face.italic,
                oblique_deg: face.oblique_deg.map(f64::from),
                italic_oblique_fallback: face.synthesis.italic_oblique_fallback,
                stretch: f64::from(face.stretch),
                size_px: f64::from(face.size_px),
                variations: face.variations.clone(),
                ..FontQuery::default()
            };
            self.fonts.match_family(&query)?
        };
        self.intern_instance(font_index, face)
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
        let synth = usize::try_from(face_key)
            .ok()
            .and_then(|idx| self.instances.get(idx))
            .map_or(SyntheticStyle::NONE, |inst| inst.synth);
        let Self {
            fonts,
            atlas,
            instances,
            ..
        } = self;
        let source = FaceOutlines { fonts, instances };
        match atlas.mask_styled(&source, key, synth) {
            Ok(mask) => Ok(mask),
            Err(RasterError::Unsupported(reason)) => Err(PaintError::Unsupported(reason)),
            Err(error) => Err(PaintError::Raster(error.to_string())),
        }
    }

    fn glyph_outline(
        &mut self,
        face_key: u32,
        glyph_id: u32,
        size_px: f32,
    ) -> Result<Option<Path>, PaintError> {
        let Ok(key) = GlyphKey::new(FaceId(face_key), size_px, glyph_id) else {
            return Ok(None);
        };
        let Self {
            fonts, instances, ..
        } = self;
        let source = FaceOutlines { fonts, instances };
        source
            .outline(key)
            .map_err(|error| PaintError::Validation(error.to_string()))
    }

    fn decoration_metrics(&mut self, face_key: u32, size_px: f32) -> Option<DecorationMetrics> {
        let idx = usize::try_from(face_key).ok()?;
        let font_index = self.instances.get(idx).map_or(idx, |inst| inst.font_index);
        let face = self.fonts.get(font_index)?;
        let metrics = ae_text::DecorationMetrics::for_face(face, f64::from(size_px));
        Some(DecorationMetrics {
            underline: decoration_geometry(metrics.underline),
            overline: decoration_geometry(metrics.overline),
            line_through: decoration_geometry(metrics.line_through),
        })
    }

    fn lower_color_glyph(
        &mut self,
        face_key: u32,
        glyph_id: u32,
        size_px: f32,
        origin: Point,
        transform: AffineTransform,
        foreground: LinearColor,
        clip: Option<Rect>,
        commands: &mut Vec<DisplayCommand>,
    ) -> Result<bool, PaintError> {
        let Ok(idx) = usize::try_from(face_key) else {
            return Ok(false);
        };
        let Some(inst) = self.instances.get(idx) else {
            return Ok(false);
        };
        let Some(face) = self.fonts.get(inst.font_index) else {
            return Ok(false);
        };
        crate::color_glyph::lower_color_glyph(
            face,
            glyph_id,
            size_px,
            &inst.coords,
            &inst.palette,
            origin,
            transform,
            foreground,
            clip,
            commands,
        )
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
    instances: &'a [GlyphInstance],
}

impl OutlineSource for FaceOutlines<'_> {
    fn outline(&self, key: GlyphKey) -> Result<Option<Path>, RasterError> {
        let idx = usize::try_from(key.face.0)
            .map_err(|_| RasterError::Validation("face key does not fit usize".into()))?;
        let (font_index, coords): (usize, &[(String, f32)]) = self
            .instances
            .get(idx)
            .map_or((idx, &[]), |inst| (inst.font_index, inst.coords.as_slice()));
        let Some(face) = self.fonts.get(font_index) else {
            return Ok(None);
        };
        let ppem = f64::from(key.ppem());
        let mut outline = ae_text::GlyphOutline::default();
        // Spec: CSS Fonts Level 4 §5.2 & §8.2 — instantiate variable faces at
        // every resolved axis matching `shape_text`.
        if !face.write_glyph_outline(key.glyph_id, ppem, coords, &mut outline) {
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

/// Encodes straight RGBA8 pixels as a non-interlaced 8-bit PNG.
///
/// The zlib stream carries one fixed-Huffman DEFLATE block: valid for every
/// decoder and far smaller than stored blocks on flat images (PNG §9.2).
/// compression. `ae-codec` at this revision has no encoder (see the module gaps).
pub(crate) fn encode_rgba_png(
    width: u32,
    height: u32,
    rgba: &[u8],
) -> Result<Vec<u8>, RenderError> {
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
    write_png_chunk(&mut png, *b"IDAT", &zlib_fixed(&scanlines))?;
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

/// zlib stream with one fixed-Huffman DEFLATE block (RFC 1950 §2.2, RFC 1951 §3.2.6).
///
/// Deterministic: one final block, greedy LZ77 against the last-seen position
/// table, fixed code lengths. Decoders (including `ae-codec`) read it as any
/// other deflate stream; flat reftest images shrink by an order of magnitude
/// versus stored blocks while byte output stays a pure function of the pixels.
fn zlib_fixed(data: &[u8]) -> Vec<u8> {
    let mut out = BitWriter::new();
    // CMF: deflate, 32 KiB window. FLG: default compression, FCHECK adjusted
    // so the header is a multiple of 31.
    out.bytes.extend_from_slice(&[0x78, 0x9C]);
    // Final block, fixed Huffman codes.
    out.bits(1, 1);
    out.bits(0b01, 2);
    deflate_fixed(data, &mut out);
    // End-of-block symbol 256 is seven zero bits in the fixed code.
    out.code(0, 7);
    out.flush();
    out.bytes.extend_from_slice(&adler32(data).to_be_bytes());
    out.bytes
}

/// LSB-first bit writer for DEFLATE (RFC 1951 §3.1.1: codes pack low-bit first).
struct BitWriter {
    bytes: Vec<u8>,
    current: u32,
    filled: u32,
}

impl BitWriter {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            current: 0,
            filled: 0,
        }
    }

    fn bits(&mut self, value: u32, count: u32) {
        self.current |= value << self.filled;
        self.filled += count;
        while self.filled >= 8 {
            #[allow(clippy::cast_possible_truncation)]
            let byte = (self.current & 0xFF) as u8;
            self.bytes.push(byte);
            self.current >>= 8;
            self.filled -= 8;
        }
    }

    /// Emits a Huffman code most-significant-bit first (RFC 1951 §3.1.1:
    /// Huffman codes pack MSB-first; all other multi-bit values pack LSB-first).
    fn code(&mut self, value: u32, count: u32) {
        for index in (0..count).rev() {
            self.bits((value >> index) & 1, 1);
        }
    }

    fn flush(&mut self) {
        if self.filled > 0 {
            #[allow(clippy::cast_possible_truncation)]
            let byte = (self.current & 0xFF) as u8;
            self.bytes.push(byte);
            self.current = 0;
            self.filled = 0;
        }
    }
}

/// Greedy LZ77 with fixed Huffman codes over `data`.
fn deflate_fixed(data: &[u8], out: &mut BitWriter) {
    // Last-seen position for each 3-byte hash; 15 bits cover the 32 KiB window.
    // The position table lives on the heap (256 KiB): a stack array this size
    // trips the large-stack lint and risks overflow in test threads.
    const TABLE_BITS: u32 = 15;
    const TABLE_MASK: usize = (1 << TABLE_BITS) - 1;
    let mut table = vec![0usize; 1 << TABLE_BITS].into_boxed_slice();
    let mut seen = vec![false; 1 << TABLE_BITS];
    let mut pos = 0usize;
    while pos < data.len() {
        let mut length = 0usize;
        let mut distance = 0usize;
        if pos + 3 <= data.len() {
            let hash = (usize::from(data[pos]) << 10
                ^ usize::from(data[pos + 1]) << 5
                ^ usize::from(data[pos + 2]))
                & TABLE_MASK;
            if seen[hash] {
                let candidate = table[hash];
                if candidate < pos && pos - candidate <= 32_768 {
                    let max = (data.len() - pos).min(258);
                    let mut matched = 0usize;
                    while matched < max && data[candidate + matched] == data[pos + matched] {
                        matched += 1;
                    }
                    if matched >= 3 {
                        length = matched;
                        distance = pos - candidate;
                    }
                }
            }
            // Every position enters the table, including match interiors:
            // interior entries only ever seed longer matches at the same spot.
            table[hash] = pos;
            seen[hash] = true;
        }
        if length >= 3 {
            emit_length_distance(length, distance, out);
            // Index the interior starts so later matches can chain through them.
            let mut next = pos + 1;
            while next + 3 <= pos + length && next + 3 <= data.len() {
                let hash = (usize::from(data[next]) << 10
                    ^ usize::from(data[next + 1]) << 5
                    ^ usize::from(data[next + 2]))
                    & TABLE_MASK;
                table[hash] = next;
                seen[hash] = true;
                next += 1;
            }
            pos += length;
        } else {
            emit_literal(data[pos], out);
            pos += 1;
        }
    }
}

/// Emits one literal byte in the fixed Huffman code.
fn emit_literal(byte: u8, out: &mut BitWriter) {
    let value = u32::from(byte);
    if value < 144 {
        out.code(0x30 + value, 8);
    } else {
        out.code(0x190 + (value - 144), 9);
    }
}

/// Fixed-Huffman length code bases (RFC 1951 §3.2.5).
const LENGTH_BASE: [usize; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
/// Fixed-Huffman length extra bits (RFC 1951 §3.2.5).
const LENGTH_EXTRA: [u32; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
/// Fixed-Huffman distance code bases (RFC 1951 §3.2.5).
const DIST_BASE: [usize; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
/// Fixed-Huffman distance extra bits (RFC 1951 §3.2.5).
const DIST_EXTRA: [u32; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

/// Emits one length/distance pair in the fixed Huffman code (RFC 1951 §3.2.5).
/// Lengths cap at 258 and distances at the 32 KiB window, so every `u32`
/// cast below is exact by construction.
#[allow(clippy::cast_possible_truncation)]
fn emit_length_distance(length: usize, distance: usize, out: &mut BitWriter) {
    // Codes, bases, and extras all fit in `u32` (lengths cap at 258, distances
    // at the 32 KiB window), so the selection runs in `u32` with no casts.
    let mut code = 285u32;
    for (index, base) in LENGTH_BASE.iter().enumerate() {
        let top = if index + 1 < LENGTH_BASE.len() {
            LENGTH_BASE[index + 1]
        } else {
            usize::MAX
        };
        if length >= *base && length < top {
            code = 257 + index as u32;
            break;
        }
    }
    if code <= 279 {
        out.code(code - 256, 7);
    } else {
        out.code(0xC0 + (code - 280), 8);
    }
    let extra = LENGTH_EXTRA[(code - 257) as usize];
    if extra > 0 {
        out.bits(
            length as u32 - LENGTH_BASE[(code - 257) as usize] as u32,
            extra,
        );
    }
    let mut dist_code = 29u32;
    for (index, base) in DIST_BASE.iter().enumerate() {
        let top = if index + 1 < DIST_BASE.len() {
            DIST_BASE[index + 1]
        } else {
            usize::MAX
        };
        if distance >= *base && distance < top {
            dist_code = index as u32;
            break;
        }
    }
    out.code(dist_code, 5);
    let extra = DIST_EXTRA[dist_code as usize];
    if extra > 0 {
        out.bits(
            distance as u32 - DIST_BASE[dist_code as usize] as u32,
            extra,
        );
    }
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
