//! Incremental interactive viewport renderer for `ae-shell`.
//!
//! Eliminates redundant full-viewport rasterization and cold subresource reloads
//! during idle frames, scrolling, CSS animations, delayed resource arrivals,
//! and localized DOM/input updates by combining:
//! 1. **Persistent [`LiveRenderCache`]** retaining the subresource loader,
//!    decoded `<img>` bitmaps, `@font-face` / system `FontSet`, `@container`
//!    measurements, and warm glyph-mask atlas across frames (auto-clearing on
//!    navigation and bounded by [`DEFAULT_LIVE_CACHE_MAX_BYTES`]).
//! 2. **Exact rounded-rectangle decomposition** of axis-aligned `FillPath`
//!    commands (both solid rounded boxes and two-contour hollow rounded
//!    borders) into exact disjoint integer-bounded `SolidRect` interiors plus
//!    corner-clipped `FillPath`s, avoiding 64× supersampled coverage over flat
//!    interiors while preserving identical corner anti-aliasing.
//! 3. **Scroll-delta pixel blitting + command-level scene diffing** across both
//!    self-contained and external-resource documents (including `position: fixed`
//!    and `position: sticky` overlays on integer DPR surfaces), copying
//!    unchanged viewport rows from the previous frame and rasterizing only newly
//!    exposed scroll strips and exact dirty rectangles of changed commands.
//! 4. **Honest [`DamageReport`] / [`FallbackReason`] telemetry** so full-frame
//!    fallbacks (first frame, surface/DPR change, `backdrop-filter`, large dirty
//!    area, or uncertain fractional-DPR scroll) are always explicitly counted.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use ae_base::NodeSlot;
use ae_css::parse_component_values_str;
use ae_dom::{Document, DomError};
use ae_layout::{Fragment, FragmentKind, FragmentTree};
use ae_paint::{
    AnimatedPropertyHandles, ClipNodeId, DecorationCache, DecorationGeometry, DecorationMetrics,
    DisplayItemKind, DisplayList, DisplayListBuilder, EffectNodeId, FilterEffect, FontFaceId,
    HitTestRegion, HitTestScene, ImagePaintStore, PaintError, PaintPropertyTrees,
    ScrollContainerInfo, TextProvider, fragment_slot, lower_display_list_sharing_lines,
    lower_display_list_with_text_scaled, resolve_animated_property_values,
};
use ae_raster::{
    AffineTransform, DisplayCommand, DisplayScene, FaceId, FastCpuRasterizer, FillRule, GlyphAtlas,
    GlyphKey, GlyphMask, GradientKind, Image, LayerFilter, LinearColor, LinearGradient,
    OutlineSource, Path, PathCommand, Point, RasterError, Rect, SrgbSpriteSurface,
    composite_srgb_sprite_over_bg,
};
use ae_render_tree::StyleMap;
use ae_runtime::dom::layout_tree::viewport_overflow_source;
use ae_shell_headless::render::{
    LiveFrame, LiveRenderCache, RenderOptions, prepare_live_document_scene,
};
use ae_style::PropertyValue;
use ae_text::{FontQuery, FontSet, GlyphOutline, OutlineCommand};

use crate::cpu_trace::{DamageRect, DamageReport, FallbackReason, RenderPath};

const HTML_NAMESPACE: &str = "http://www.w3.org/1999/xhtml";
const TEXT_NODE: u16 = 3;
const AXIS_EPS: f32 = 1e-3;
const FULL_REPAINT_AREA_RATIO: f64 = 0.65;
const MAX_SPRITE_PIXELS: usize = 1_048_576;
const MAX_CLEAN_BG_PIXELS: usize = 1_048_576;
const CLEAN_BG_MARGIN_PX: u32 = 64;

/// Default upper bound on heap bytes retained inside [`ViewportRenderer`]'s
/// live subresource/image/glyph cache (`64 MiB`).
pub const DEFAULT_LIVE_CACHE_MAX_BYTES: usize = 64 * 1024 * 1024;

/// Shared process-wide font set used by `ae-shell` hit-testing, chrome UI,
/// internal pages, and incremental viewport rendering.
#[allow(dead_code)]
pub(crate) fn shared_font_set(system_fonts: bool) -> Result<Arc<FontSet>, String> {
    static SYS_SET: OnceLock<Option<Arc<FontSet>>> = OnceLock::new();
    static BUILTIN_SET: OnceLock<Option<Arc<FontSet>>> = OnceLock::new();
    if system_fonts
        && let Some(set) = SYS_SET
            .get_or_init(|| {
                let builtin = FontSet::builtin().ok()?;
                let faces = ae_text::discover_system_fonts()
                    .map(|system| ae_text::load_standard_system_faces(&system))
                    .unwrap_or_default();
                if faces.is_empty() {
                    return Some(Arc::new(builtin));
                }
                let mut set = FontSet::new(faces);
                for idx in 0..builtin.len() {
                    if let Some(face) = builtin.get(idx) {
                        set.push(face.clone());
                    }
                }
                Some(Arc::new(set))
            })
            .clone()
    {
        return Ok(set);
    }
    if let Some(set) = BUILTIN_SET
        .get_or_init(|| FontSet::builtin().ok().map(Arc::new))
        .clone()
    {
        return Ok(set);
    }
    FontSet::builtin()
        .map(Arc::new)
        .map_err(|err| err.to_string())
}

/// Zero-copy view of the most recently rendered viewport frame retained inside
/// [`ViewportRenderer`], allowing callers to inspect or upload pixels without
/// cloning the full-viewport RGBA buffer on every animation tick.
#[derive(Debug, Clone, Copy)]
pub struct BorrowedLiveFrame<'a> {
    /// Borrowed RGBA8 viewport image stored inside [`ViewportRenderer`].
    pub image: &'a Image,
    /// The laid-out document height in CSS pixels (the scrollable extent).
    pub content_height: f64,
    /// The scroll offset this render used, already clamped to the content.
    pub scroll: (i32, i32),
    /// Whether any element carried a running CSS animation at this sample.
    pub has_active_animations: bool,
    /// Detailed [`DamageReport`] for this render, borrowed concurrently with
    /// [`Self::image`] so callers can patch presentation buffers without
    /// cloning the viewport surface.
    pub damage_report: &'a DamageReport,
}

/// Statistics for the most recent incremental viewport render.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrameRenderStats {
    /// Whether the incremental `ViewportRenderer` handled this frame (false
    /// when delegated to `render_live_document_view`).
    pub incremental: bool,
    /// Whether style/layout/display-list/lowering were skipped (pure scroll).
    pub reused_scene: bool,
    /// Whether unchanged pixels were blitted from the previous viewport frame.
    pub blitted_previous: bool,
    /// Number of dirty rectangles rasterized for this frame.
    pub dirty_rects: usize,
    /// Total dirty pixels rasterized across all dirty rectangles.
    pub dirty_pixels: usize,
}

/// Incremental viewport renderer for one tab or live document session.
pub struct ViewportRenderer {
    live_cache: Option<LiveRenderCache>,
    max_cache_bytes: usize,
    pending_resource_refresh: bool,
    glyph_text: Option<ShellGlyphText>,
    last: Option<CachedViewport>,
    last_stats: FrameRenderStats,
    last_damage_report: DamageReport,
}

impl std::fmt::Debug for ViewportRenderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ViewportRenderer")
            .field("has_cached_frame", &self.last.is_some())
            .field("has_live_cache", &self.live_cache.is_some())
            .field("max_cache_bytes", &self.max_cache_bytes)
            .field("last_stats", &self.last_stats)
            .field("last_damage_report", &self.last_damage_report)
            .finish_non_exhaustive()
    }
}

impl Default for ViewportRenderer {
    fn default() -> Self {
        Self::new()
    }
}

impl ViewportRenderer {
    /// Creates an empty viewport renderer with persistent live-page and glyph
    /// caches bounded by [`DEFAULT_LIVE_CACHE_MAX_BYTES`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            live_cache: None,
            max_cache_bytes: DEFAULT_LIVE_CACHE_MAX_BYTES,
            pending_resource_refresh: false,
            glyph_text: None,
            last: None,
            last_stats: FrameRenderStats {
                incremental: false,
                reused_scene: false,
                blitted_previous: false,
                dirty_rects: 0,
                dirty_pixels: 0,
            },
            last_damage_report: DamageReport {
                path: RenderPath::NoOp,
                reused_scene: false,
                blitted_previous: false,
                dirty_rects: Vec::new(),
                pixels_rasterized: 0,
                pixels_uploaded: 0,
                render_us: 0,
                present_us: 0,
                has_active_animations: false,
            },
        }
    }

    /// Clears cached viewport pixels and scene state while retaining warm
    /// decoded subresource/font/glyph caches (subject to `max_cache_bytes`).
    pub fn invalidate(&mut self) {
        self.last = None;
        self.pending_resource_refresh = false;
        if let Some(cache) = self.live_cache.as_mut() {
            cache.evict_if_over(self.max_cache_bytes);
        }
    }

    /// Signals that an asynchronous subresource (image, stylesheet, or webfont)
    /// arrived so the next render rebuilds the live scene and incrementally
    /// repaints only the affected dirty rectangles while keeping the previous
    /// viewport image for blitting.
    pub fn notify_resource_arrival(&mut self) {
        self.pending_resource_refresh = true;
    }

    /// Signals a targeted background progressive resource arrival from
    /// [`ae_shell_headless::progressive::ProgressiveNavigation`], invalidating
    /// ONLY the affected caches inside [`LiveRenderCache`] (and clearing cached
    /// glyph masks when a webfont arrives) while keeping unaffected images,
    /// fonts, stylesheets, and the previous viewport frame warm for blitting.
    pub fn notify_progressive_resource_arrival(
        &mut self,
        invalidation: ae_shell_headless::progressive::ResourceInvalidation,
        resolved_urls: &[String],
    ) {
        self.pending_resource_refresh = true;
        if let Some(cache) = self.live_cache.as_mut() {
            cache.invalidate_for_resource_arrival(invalidation, resolved_urls);
        }
        if matches!(
            invalidation,
            ae_shell_headless::progressive::ResourceInvalidation::FontsAndLayout
        ) {
            self.glyph_text = None;
        }
    }

    /// Drops all retained viewport pixels, subresource/image/font caches, and
    /// glyph atlas entries (e.g. on memory pressure or tab disposal).
    pub fn clear_caches(&mut self) {
        self.last = None;
        self.pending_resource_refresh = false;
        if let Some(cache) = self.live_cache.as_mut() {
            cache.clear();
        }
        self.live_cache = None;
        self.glyph_text = None;
    }

    /// Configures the upper bound in bytes for retained subresource/image
    /// caches and immediately evicts if currently over budget.
    pub fn set_max_cache_bytes(&mut self, max_bytes: usize) {
        self.max_cache_bytes = max_bytes;
        if let Some(cache) = self.live_cache.as_mut() {
            cache.evict_if_over(max_bytes);
        }
    }

    /// Approximate heap bytes currently retained by decoded images, the cached
    /// viewport framebuffer, and the glyph atlas.
    #[must_use]
    pub fn approx_cache_bytes(&self) -> usize {
        let live = self
            .live_cache
            .as_ref()
            .map_or(0, LiveRenderCache::approx_bytes);
        let frame = self.last.as_ref().map_or(0, |c| {
            let sprite = c
                .retained_paint
                .as_ref()
                .and_then(|r| r.sprite_cache.as_ref())
                .map_or(0, |s| {
                    s.sprite
                        .approx_bytes()
                        .saturating_add(s.clean_bg.approx_bytes())
                        .saturating_add(
                            s.clean_fg
                                .as_ref()
                                .map_or(0, SrgbSpriteSurface::approx_bytes),
                        )
                });
            c.image.pixels.len().saturating_add(sprite)
        });
        let glyphs = self
            .glyph_text
            .as_ref()
            .map_or(0, |gt| gt.atlas.len().saturating_mul(256));
        live.saturating_add(frame).saturating_add(glyphs)
    }

    /// Returns telemetry for the most recently rendered frame.
    #[must_use]
    pub const fn last_stats(&self) -> FrameRenderStats {
        self.last_stats
    }

    /// Returns the detailed [`DamageReport`] for the most recently rendered frame.
    #[must_use]
    pub const fn last_damage_report(&self) -> &DamageReport {
        &self.last_damage_report
    }

    /// Hit-tests a CSS-pixel viewport coordinate `(viewport_x, viewport_y)`
    /// against the most recently rendered frame's exact paint-order
    /// [`HitTestScene`], respecting live compositor animation transforms,
    /// `position: fixed`/`sticky`, nested overflow scrolling, `overflow`/`clip-path`
    /// clips, and CSS 2.2 Appendix E stacking order.
    ///
    /// # Errors
    /// Returns a human-readable error if coordinates are non-finite or property
    /// tree lookup fails.
    pub fn hit_test_viewport_region(
        &self,
        viewport_x: f32,
        viewport_y: f32,
    ) -> Result<Option<HitTestRegion>, String> {
        let Some(last) = self.last.as_ref() else {
            return Ok(None);
        };
        let doc_pt = last.viewport_to_doc_point(viewport_x, viewport_y);
        let props = last.live_hit_test_properties();
        last.hit_test_scene
            .hit_test_point_with(doc_pt, props)
            .map_err(|err| err.to_string())
    }

    /// Returns the topmost interactive DOM element slot at CSS-pixel viewport
    /// coordinate `(viewport_x, viewport_y)` from the last rendered frame.
    ///
    /// # Errors
    /// Returns a human-readable error if coordinates are non-finite or property
    /// tree lookup fails.
    pub fn hit_test_viewport_point(
        &self,
        viewport_x: f32,
        viewport_y: f32,
    ) -> Result<Option<NodeSlot>, String> {
        Ok(self
            .hit_test_viewport_region(viewport_x, viewport_y)?
            .map(|region| region.dom_node))
    }

    /// Returns the transformed, ancestor-clipped viewport-space CSS-pixel
    /// bounding rectangle of `slot` from the most recently rendered frame.
    ///
    /// # Errors
    /// Returns a human-readable error if property tree lookup fails.
    pub fn element_viewport_bounds(&self, slot: NodeSlot) -> Result<Option<Rect>, String> {
        let Some(last) = self.last.as_ref() else {
            return Ok(None);
        };
        let props = last.live_hit_test_properties();
        let Some(doc_rect) = last
            .hit_test_scene
            .bounds_of_with(slot, props)
            .map_err(|err| err.to_string())?
        else {
            return Ok(None);
        };
        Ok(Some(last.doc_to_viewport_rect(doc_rect)))
    }

    /// Returns the innermost nested scrollable container (`overflow: auto |
    /// scroll` with scrollable overflow) containing `(viewport_x, viewport_y)`.
    ///
    /// # Errors
    /// Returns a human-readable error if coordinates are non-finite or property
    /// tree lookup fails.
    pub fn scroll_container_at_viewport_point(
        &self,
        viewport_x: f32,
        viewport_y: f32,
    ) -> Result<Option<ScrollContainerInfo>, String> {
        let Some(last) = self.last.as_ref() else {
            return Ok(None);
        };
        let doc_pt = last.viewport_to_doc_point(viewport_x, viewport_y);
        let props = last.live_hit_test_properties();
        last.hit_test_scene
            .scroll_container_at_with(doc_pt, props)
            .map_err(|err| err.to_string())
    }

    /// Returns the cached paint-order [`HitTestScene`], clamped scroll offset,
    /// and whether scroll was baked into document coordinates (`scroll_baked`)
    /// so callers such as `window_ui` and `InteractiveBrowser` can reuse the
    /// painted frame's exact geometry with zero duplicate layout.
    #[must_use]
    pub fn cached_hit_test_scene(&self) -> Option<(&HitTestScene, (i32, i32), bool)> {
        let last = self.last.as_ref()?;
        Some((
            &last.hit_test_scene,
            last.scroll,
            last.scroll_mode == ScrollMode::Baked,
        ))
    }

    /// Returns the live [`PaintPropertyTrees`] for [`Self::cached_hit_test_scene`]
    /// (reflecting in-place compositor animation transform updates).
    #[must_use]
    pub fn live_hit_test_properties(&self) -> Option<&PaintPropertyTrees> {
        self.last
            .as_ref()
            .map(CachedViewport::live_hit_test_properties)
    }

    /// Renders a self-contained HTML string (such as browser chrome or internal
    /// pages) directly to an RGBA8 [`Image`] using rounded-rect decomposition
    /// and the persistent glyph atlas.
    ///
    /// # Errors
    /// Returns a human-readable error if HTML parsing, layout, lowering, or
    /// rasterization fails.
    pub fn render_static_html_rgba(
        &mut self,
        html: &str,
        width_px: f64,
        height_px: f64,
        system_fonts: bool,
    ) -> Result<Image, String> {
        let mut doc = Document::new().map_err(|err| err.to_string())?;
        doc.set_document_html(html).map_err(|err| err.to_string())?;
        let mut options = RenderOptions::new(width_px);
        options.viewport_height = height_px;
        options.canvas_covers_viewport = true;
        options.system_fonts = system_fonts;
        // Static one-shot UI renders don't share frame history across calls.
        self.invalidate();
        Ok(self.render_document_view(&doc, &options)?.image)
    }

    /// Renders a live [`Document`] viewport, retaining decoded images, fonts,
    /// `@container` measurements, glyph masks, and document-space scene units
    /// across both self-contained and external-resource pages.
    ///
    /// # Errors
    /// Returns a human-readable error on DOM, style, layout, paint, or raster
    /// failure.
    pub fn render_document_view(
        &mut self,
        document: &Document,
        options: &RenderOptions,
    ) -> Result<LiveFrame, String> {
        let started = Instant::now();
        self.render_document_view_into_cache(document, options, started)?;
        let last = self
            .last
            .as_ref()
            .ok_or_else(|| "cached viewport frame missing after render".to_owned())?;
        let frame = LiveFrame {
            image: last.image.clone(),
            content_height: last.content_height,
            scroll: last.scroll,
            has_active_animations: last.has_active_animations,
            image_loads: Vec::new(),
        };
        self.last_damage_report.render_us =
            u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        Ok(frame)
    }

    /// Zero-copy counterpart to [`Self::render_document_view`] returning a
    /// [`BorrowedLiveFrame`] backed directly by the renderer's cached RGBA8
    /// surface without cloning the full viewport buffer.
    ///
    /// # Errors
    /// Returns a human-readable error on DOM, style, layout, paint, or raster
    /// failure.
    pub fn render_document_view_borrowed(
        &mut self,
        document: &Document,
        options: &RenderOptions,
    ) -> Result<BorrowedLiveFrame<'_>, String> {
        let started = Instant::now();
        self.render_document_view_into_cache(document, options, started)?;
        self.last_damage_report.render_us =
            u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        let last = self
            .last
            .as_ref()
            .ok_or_else(|| "cached viewport frame missing after render".to_owned())?;
        Ok(BorrowedLiveFrame {
            image: &last.image,
            content_height: last.content_height,
            scroll: last.scroll,
            has_active_animations: last.has_active_animations,
            damage_report: &self.last_damage_report,
        })
    }

    fn render_document_view_into_cache(
        &mut self,
        document: &Document,
        options: &RenderOptions,
        started: Instant,
    ) -> Result<(), String> {
        let dpr = options.device_scale;
        if !dpr.is_finite() || dpr <= 0.0 {
            return Err(format!(
                "device_scale must be finite and positive, got {dpr}"
            ));
        }
        let css_w = canvas_edge(options.viewport_width)?;
        let css_h = canvas_edge(options.viewport_height)?;
        let dev_w = scale_dimension(css_w, dpr)?;
        let dev_h = scale_dimension(css_h, dpr)?;
        let surface = SurfaceKey::new(css_w, css_h, dev_w, dev_h, dpr, options);
        let requested_scroll = document.scroll_offset();
        let (dom_fp, canvas_fp) = document_fingerprints(document).map_err(|err| err.to_string())?;
        let anim_bits = animation_time_bits(document);
        let nav_key = NavigationKey::from_options(options);
        let subresource_cache_len = options.subresource_cache.as_ref().map_or(
            0,
            ae_shell_headless::net_loader::SharedSubresourceCache::len,
        );
        let live_rev = self
            .live_cache
            .as_ref()
            .map_or(0, LiveRenderCache::resource_revision);

        let force_refresh = std::mem::take(&mut self.pending_resource_refresh);

        // Fast path 1: O(1) idle no-op reuse (including fixed/sticky pages) or
        // pure-scroll blitting on unchanged non-fixed/non-sticky pages.
        if !force_refresh
            && self.try_fast_reuse_render(
                surface,
                dpr,
                options,
                &nav_key,
                subresource_cache_len,
                live_rev,
                requested_scroll,
                dom_fp,
                canvas_fp,
                anim_bits,
                started,
            )?
        {
            return Ok(());
        }

        // Fast path 2: sub-millisecond compositor `@keyframes` property-tree
        // retargeting, cached sprite compositing, offscreen paint-only
        // animation culling, and `<canvas>`-only bitmap swaps with zero
        // cascade, layout, or full display-list rebuild.
        if !force_refresh
            && self.try_fast_property_or_canvas_render(
                document,
                surface,
                dpr,
                options,
                &nav_key,
                subresource_cache_len,
                live_rev,
                requested_scroll,
                dom_fp,
                canvas_fp,
                anim_bits,
                started,
            )?
        {
            return Ok(());
        }

        let mut built = self.prepare_built_scene(document, options, css_w, css_h, dpr)?;
        let scene_scroll = match built.scroll_mode {
            ScrollMode::Baked => (0, 0),
            ScrollMode::DocumentSpace => built.scroll,
        };
        let result = self.composite_or_rasterize_built(
            surface,
            dpr,
            options.background,
            &nav_key,
            scene_scroll,
            &built,
        )?;

        if let Some(cache) = self.live_cache.as_mut() {
            cache.evict_if_over(self.max_cache_bytes);
            built.resource_revision = cache.resource_revision();
        }
        // Snapshot the post-build subresource cache length so resources loaded
        // during `prepare_built_scene` do not force a redundant full rebuild on
        // the immediately following animation/scroll frame.
        let post_subresource_cache_len = options.subresource_cache.as_ref().map_or(
            0,
            ae_shell_headless::net_loader::SharedSubresourceCache::len,
        );

        let render_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        self.record_built_frame(
            surface,
            nav_key,
            post_subresource_cache_len,
            dom_fp,
            canvas_fp,
            anim_bits,
            built,
            result,
            render_us,
        );
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn record_built_frame(
        &mut self,
        surface: SurfaceKey,
        nav_key: NavigationKey,
        subresource_cache_len: usize,
        dom_fp: u64,
        canvas_fp: u64,
        anim_bits: u64,
        built: BuiltDocumentScene,
        result: CompositeResult,
        render_us: u64,
    ) {
        let pixels_uploaded = if result.path == RenderPath::NoOp {
            0
        } else {
            u64::from(surface.dev_w).saturating_mul(u64::from(surface.dev_h))
        };
        let dirty_rects_count = result.dirty_rects.len();
        let dirty_pixels_count = result.dirty_pixels;
        let blitted = result.blitted;
        self.last = Some(CachedViewport {
            surface,
            nav_key,
            subresource_cache_len,
            resource_revision: built.resource_revision,
            scroll: built.scroll,
            root_width: built.root_width,
            root_height: built.root_height,
            content_height: built.content_height,
            has_active_animations: built.has_active_animations,
            has_fixed_or_sticky: built.has_fixed_or_sticky,
            scroll_mode: built.scroll_mode,
            dom_fingerprint: dom_fp,
            canvas_fingerprint: canvas_fp,
            anim_time_bits: anim_bits,
            smil_time_ms: built.smil_time_ms,
            has_stale_offscreen_animations: false,
            retained_paint: built.retained_paint,
            hit_test_scene: built.hit_test_scene,
            doc_units: Some(built.doc_units),
            image: result.image,
        });
        self.last_stats = FrameRenderStats {
            incremental: true,
            reused_scene: false,
            blitted_previous: blitted,
            dirty_rects: dirty_rects_count,
            dirty_pixels: dirty_pixels_count,
        };
        self.last_damage_report = DamageReport {
            path: result.path,
            reused_scene: false,
            blitted_previous: blitted,
            dirty_rects: result.dirty_rects,
            pixels_rasterized: u64::try_from(dirty_pixels_count).unwrap_or(u64::MAX),
            pixels_uploaded,
            render_us,
            present_us: 0,
            has_active_animations: built.has_active_animations,
        };
    }

    fn ensure_prev_doc_units(&mut self) -> Result<(), String> {
        let Some(prev) = self.last.as_mut() else {
            return Ok(());
        };
        if let (Some(retained), Some(glyph_text)) =
            (prev.retained_paint.as_mut(), self.glyph_text.as_mut())
            && !retained.stale_unit_chunks.is_empty()
        {
            let surface = prev.surface;
            let dpr = f64::from_bits(surface.dpr_bits);
            flush_stale_unit_chunks(retained, glyph_text, surface, dpr, surface.background)?;
            prev.doc_units = None;
        }
        prev.ensure_doc_units();
        Ok(())
    }

    fn prepare_built_scene(
        &mut self,
        document: &Document,
        options: &RenderOptions,
        css_w: u32,
        css_h: u32,
        dpr: f64,
    ) -> Result<BuiltDocumentScene, String> {
        let live_cache = self.live_cache.get_or_insert_with(LiveRenderCache::new);
        let mut prepared = prepare_live_document_scene(document, options, live_cache)
            .map_err(|err| err.to_string())?;

        let reuse_glyphs = self
            .glyph_text
            .as_ref()
            .is_some_and(|gt| Arc::ptr_eq(&gt.fonts, &prepared.fonts));
        if !reuse_glyphs {
            self.glyph_text = Some(ShellGlyphText::new(Arc::clone(&prepared.fonts)));
        }

        let root_width = prepared.fragment_tree.root.rect.width;
        let root_height = prepared.fragment_tree.root.rect.height;
        let content_height = prepared.scrollable_height;
        let scroll = prepared.scroll;
        let has_fixed_or_sticky =
            tree_has_fixed_or_sticky(&prepared.fragment_tree.root, &prepared.styles);
        let integer_dpr = dpr.fract() == 0.0;

        // Spec: CSS Position 3 §3.5. On integer DPR surfaces (1x, 2x Retina),
        // keep scrolling fragments in un-scrolled document space and shift only
        // `position: fixed` subtrees by `(+sx, +sy)` into document space so
        // scrolling blits unchanged rows while dirty-recting fixed/sticky
        // overlays. On fractional DPR with fixed/sticky, bake scroll to avoid
        // sub-pixel rounding drift.
        let scroll_mode = if has_fixed_or_sticky && !integer_dpr {
            let (sx, sy) = (f64::from(scroll.0), f64::from(scroll.1));
            prepared.fragment_tree.translate(-sx, -sy);
            restore_fixed_fragments(&mut prepared.fragment_tree.root, &prepared.styles, sx, sy);
            ScrollMode::Baked
        } else {
            if has_fixed_or_sticky && scroll != (0, 0) {
                let (sx, sy) = (f64::from(scroll.0), f64::from(scroll.1));
                restore_fixed_fragments(&mut prepared.fragment_tree.root, &prepared.styles, sx, sy);
            }
            ScrollMode::DocumentSpace
        };

        let (doc_units, retained_paint, hit_test_scene) = lower_fragment_tree_to_units(
            document,
            &prepared.styles,
            &prepared.fragment_tree,
            &prepared.paint_images,
            options,
            css_w,
            css_h,
            dpr,
            scroll_mode == ScrollMode::Baked,
            root_width,
            root_height,
            content_height,
            self.glyph_text
                .as_mut()
                .ok_or_else(|| "glyph text provider missing".to_owned())?,
        )?;

        Ok(BuiltDocumentScene {
            scroll,
            root_width,
            root_height,
            content_height,
            has_active_animations: prepared.has_active_animations,
            smil_time_ms: prepared.smil_time_ms,
            has_fixed_or_sticky,
            scroll_mode,
            resource_revision: prepared.resource_revision,
            retained_paint,
            hit_test_scene,
            doc_units,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn try_fast_reuse_render(
        &mut self,
        surface: SurfaceKey,
        dpr: f64,
        options: &RenderOptions,
        nav_key: &NavigationKey,
        subresource_cache_len: usize,
        live_rev: u64,
        requested_scroll: (i32, i32),
        dom_fp: u64,
        canvas_fp: u64,
        anim_bits: u64,
        started: Instant,
    ) -> Result<bool, String> {
        let scroll = {
            let Some(prev) = self.last.as_ref() else {
                return Ok(false);
            };
            if !(prev.surface == surface
                && prev.nav_key == *nav_key
                && prev.subresource_cache_len == subresource_cache_len
                && prev.resource_revision == live_rev
                && prev.dom_fingerprint == dom_fp
                && prev.canvas_fingerprint == canvas_fp
                && (!prev.has_active_animations || prev.anim_time_bits == anim_bits))
            {
                return Ok(false);
            }
            let clamped = clamp_scroll_dims(
                requested_scroll,
                prev.root_width,
                prev.content_height.max(prev.root_height),
                options,
            );
            if clamped == prev.scroll {
                let render_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
                let has_active_animations = prev.has_active_animations;
                self.last_stats = FrameRenderStats {
                    incremental: true,
                    reused_scene: true,
                    blitted_previous: true,
                    dirty_rects: 0,
                    dirty_pixels: 0,
                };
                self.last_damage_report = DamageReport {
                    path: RenderPath::NoOp,
                    reused_scene: true,
                    blitted_previous: true,
                    dirty_rects: Vec::new(),
                    pixels_rasterized: 0,
                    pixels_uploaded: 0,
                    render_us,
                    present_us: 0,
                    has_active_animations,
                };
                return Ok(true);
            }
            // Pure-scroll fast path without re-layout requires no fixed/sticky
            // overlays, no stale offscreen animations entering view, and exact
            // integer DPR scroll steps.
            if prev.has_fixed_or_sticky
                || prev.has_stale_offscreen_animations
                || prev.scroll_mode == ScrollMode::Baked
                || dpr.fract() != 0.0
            {
                return Ok(false);
            }
            clamped
        };
        self.ensure_prev_doc_units()?;
        let prev = self
            .last
            .as_mut()
            .ok_or_else(|| "cached viewport frame missing".to_owned())?;
        if let Some(retained) = prev.retained_paint.as_mut() {
            retained.sprite_cache = None;
        }
        let result = composite_scroll_only(
            &prev.image,
            prev.scroll,
            scroll,
            dpr,
            options.background,
            prev.doc_units.as_deref().unwrap_or(&[]),
        )?;
        let render_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        prev.scroll = scroll;
        prev.image = result.image;
        let has_active_animations = prev.has_active_animations;
        self.last_stats = FrameRenderStats {
            incremental: true,
            reused_scene: true,
            blitted_previous: result.blitted,
            dirty_rects: result.dirty_rects.len(),
            dirty_pixels: result.dirty_pixels,
        };
        self.last_damage_report = DamageReport {
            path: result.path,
            reused_scene: true,
            blitted_previous: result.blitted,
            dirty_rects: result.dirty_rects,
            pixels_rasterized: u64::try_from(result.dirty_pixels).unwrap_or(u64::MAX),
            pixels_uploaded: u64::from(surface.dev_w).saturating_mul(u64::from(surface.dev_h)),
            render_us,
            present_us: 0,
            has_active_animations,
        };
        Ok(true)
    }

    #[allow(clippy::too_many_arguments)]
    fn try_fast_property_or_canvas_render(
        &mut self,
        document: &Document,
        surface: SurfaceKey,
        dpr: f64,
        options: &RenderOptions,
        nav_key: &NavigationKey,
        subresource_cache_len: usize,
        live_rev: u64,
        requested_scroll: (i32, i32),
        dom_fp: u64,
        canvas_fp: u64,
        anim_bits: u64,
        started: Instant,
    ) -> Result<bool, String> {
        let Some(prev) = self.last.as_mut() else {
            return Ok(false);
        };
        if !prev.can_fast_update(
            document,
            surface,
            nav_key,
            subresource_cache_len,
            live_rev,
            dom_fp,
        ) {
            return Ok(false);
        }
        let scroll = clamp_scroll_dims(
            requested_scroll,
            prev.root_width,
            prev.content_height.max(prev.root_height),
            options,
        );
        if scroll != prev.scroll {
            return Ok(false);
        }
        let Some(retained) = prev.retained_paint.as_mut() else {
            return Ok(false);
        };
        let Some(glyph_text) = self.glyph_text.as_mut() else {
            return Ok(false);
        };

        let anim_changed = prev.has_active_animations && prev.anim_time_bits != anim_bits;
        let canvas_changed = prev.canvas_fingerprint != canvas_fp;
        if !anim_changed && !canvas_changed {
            return Ok(false);
        }

        let scene_scroll = match prev.scroll_mode {
            ScrollMode::Baked => (0, 0),
            ScrollMode::DocumentSpace => prev.scroll,
        };
        let mut dirty_chunks: Vec<usize> = Vec::new();
        let mut any_still_active = prev.has_active_animations;
        let mut skipped_offscreen = prev.has_stale_offscreen_animations;

        if anim_changed {
            // SMIL transforms, geometry, and text are baked into the scene by
            // the full cascade/layout/paint build; the retained CSS compositor
            // fast path cannot resample them, so rebuild when the timeline
            // crossed an active interval or a begin/end instant since sampling.
            if smil_scene_outdated(document, prev.smil_time_ms)? {
                return Ok(false);
            }
            let Some((still_active, offscreen_skipped)) = apply_fast_animation_tick(
                retained,
                document.transition_time_ms(),
                scene_scroll,
                surface,
                dpr,
                &mut dirty_chunks,
            )?
            else {
                if !retained.stale_unit_chunks.is_empty() {
                    // `retained.properties` may have been partially updated while
                    // stale sprite chunks exist; drop `self.last` so the full
                    // build renders cleanly without a mismatched diff.
                    self.last = None;
                }
                return Ok(false);
            };
            any_still_active = still_active;
            skipped_offscreen |= offscreen_skipped;
        }

        if canvas_changed && !apply_fast_canvas_updates(document, retained, &mut dirty_chunks) {
            if !retained.stale_unit_chunks.is_empty() {
                self.last = None;
            }
            return Ok(false);
        }

        prev.anim_time_bits = anim_bits;
        prev.canvas_fingerprint = canvas_fp;
        prev.has_active_animations = any_still_active;
        prev.has_stale_offscreen_animations = skipped_offscreen;

        dirty_chunks.sort_unstable();
        dirty_chunks.dedup();
        let meta = if let Some(sprite_meta) = try_composite_single_sprite(
            prev,
            glyph_text,
            &dirty_chunks,
            canvas_changed,
            scene_scroll,
            surface,
            dpr,
            options.background,
        )? {
            sprite_meta
        } else {
            composite_fast_chunks(
                prev,
                glyph_text,
                &dirty_chunks,
                scene_scroll,
                surface,
                dpr,
                options.background,
            )?
        };
        self.record_reused_frame(surface, any_still_active, meta, started);
        Ok(true)
    }

    fn record_reused_frame(
        &mut self,
        surface: SurfaceKey,
        has_active_animations: bool,
        meta: CompositeMeta,
        started: Instant,
    ) {
        let render_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        let pixels_uploaded = if meta.path == RenderPath::NoOp {
            0
        } else {
            u64::from(surface.dev_w).saturating_mul(u64::from(surface.dev_h))
        };
        self.last_stats = FrameRenderStats {
            incremental: true,
            reused_scene: true,
            blitted_previous: meta.blitted,
            dirty_rects: meta.dirty_rects.len(),
            dirty_pixels: meta.dirty_pixels,
        };
        self.last_damage_report = DamageReport {
            path: meta.path,
            reused_scene: true,
            blitted_previous: meta.blitted,
            dirty_rects: meta.dirty_rects,
            pixels_rasterized: u64::try_from(meta.dirty_pixels).unwrap_or(u64::MAX),
            pixels_uploaded,
            render_us,
            present_us: 0,
            has_active_animations,
        };
    }

    fn composite_or_rasterize_built(
        &mut self,
        surface: SurfaceKey,
        dpr: f64,
        background: LinearColor,
        nav_key: &NavigationKey,
        scene_scroll: (i32, i32),
        built: &BuiltDocumentScene,
    ) -> Result<CompositeResult, String> {
        if self.last.is_none() {
            return rasterize_full_fallback(
                &built.doc_units,
                scene_scroll,
                dpr,
                surface.dev_w,
                surface.dev_h,
                background,
                FallbackReason::FirstFrame,
            );
        }
        self.ensure_prev_doc_units()?;
        let Some(prev) = self.last.as_ref() else {
            return rasterize_full_fallback(
                &built.doc_units,
                scene_scroll,
                dpr,
                surface.dev_w,
                surface.dev_h,
                background,
                FallbackReason::FirstFrame,
            );
        };
        if prev.nav_key != *nav_key {
            return rasterize_full_fallback(
                &built.doc_units,
                scene_scroll,
                dpr,
                surface.dev_w,
                surface.dev_h,
                background,
                FallbackReason::FirstFrame,
            );
        }
        if prev.surface != surface {
            return rasterize_full_fallback(
                &built.doc_units,
                scene_scroll,
                dpr,
                surface.dev_w,
                surface.dev_h,
                background,
                FallbackReason::SurfaceChange,
            );
        }
        let prev_doc_units = prev.doc_units.as_deref().unwrap_or(&[]);
        if prev.scroll_mode == ScrollMode::DocumentSpace
            && built.scroll_mode == ScrollMode::DocumentSpace
        {
            if prev.scroll != built.scroll && dpr.fract() != 0.0 {
                return rasterize_full_fallback(
                    &built.doc_units,
                    scene_scroll,
                    dpr,
                    surface.dev_w,
                    surface.dev_h,
                    background,
                    FallbackReason::UncertainDependency,
                );
            }
            return composite_incremental(
                &prev.image,
                prev.scroll,
                prev_doc_units,
                built.scroll,
                &built.doc_units,
                dpr,
                background,
            );
        }
        if prev.scroll_mode == ScrollMode::Baked
            && built.scroll_mode == ScrollMode::Baked
            && prev.scroll == built.scroll
        {
            return composite_incremental(
                &prev.image,
                scene_scroll,
                prev_doc_units,
                scene_scroll,
                &built.doc_units,
                dpr,
                background,
            );
        }
        rasterize_full_fallback(
            &built.doc_units,
            scene_scroll,
            dpr,
            surface.dev_w,
            surface.dev_h,
            background,
            FallbackReason::UncertainDependency,
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScrollMode {
    DocumentSpace,
    Baked,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct SurfaceKey {
    css_w: u32,
    css_h: u32,
    dev_w: u32,
    dev_h: u32,
    dpr_bits: u64,
    background: LinearColor,
    system_fonts: bool,
    canvas_covers_viewport: bool,
}

impl SurfaceKey {
    fn new(
        css_w: u32,
        css_h: u32,
        dev_w: u32,
        dev_h: u32,
        dpr: f64,
        options: &RenderOptions,
    ) -> Self {
        Self {
            css_w,
            css_h,
            dev_w,
            dev_h,
            dpr_bits: dpr.to_bits(),
            background: options.background,
            system_fonts: options.system_fonts,
            canvas_covers_viewport: options.canvas_covers_viewport,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct NavigationKey {
    document_url: Option<String>,
    document_dir: Option<PathBuf>,
    server_root: Option<PathBuf>,
}

impl NavigationKey {
    fn from_options(options: &RenderOptions) -> Self {
        Self {
            document_url: options.document_url.clone(),
            document_dir: options.document_dir.clone(),
            server_root: options.server_root.clone(),
        }
    }
}

struct CompositeResult {
    image: Image,
    dirty_rects: Vec<DamageRect>,
    dirty_pixels: usize,
    blitted: bool,
    path: RenderPath,
}

struct CompositeMeta {
    dirty_rects: Vec<DamageRect>,
    dirty_pixels: usize,
    blitted: bool,
    path: RenderPath,
}

struct LoweredChunk {
    item_start: usize,
    item_end: usize,
    units: Vec<SceneUnit>,
}

struct AnimatedNodeState {
    style: Arc<ae_style::ComputedStyle>,
    handles: Vec<AnimatedPropertyHandles>,
    chunk_indices: Vec<usize>,
    /// Conservative document-space CSS pixel bounds of this animated element
    /// (used for offscreen culling).
    css_bounds: Option<Rect>,
    /// Whether this entry came from a `::before` / `::after` pseudo-element
    /// (eligible for offscreen culling only; visible pseudo animations fall
    /// back to full cascade).
    is_pseudo: bool,
}

struct RetainedCanvasNode {
    item_indices: Vec<usize>,
    chunk_indices: Vec<usize>,
    width: u32,
    height: u32,
    last_revision: u64,
}

struct CachedCompositorSprite {
    chunk_idx: usize,
    handle: AnimatedPropertyHandles,
    sprite: SrgbSpriteSurface,
    doc_origin_x: i32,
    doc_origin_y: i32,
    clean_bg: SrgbSpriteSurface,
    clean_fg: Option<SrgbSpriteSurface>,
    bg_rect: PixelRect,
    bg_scroll: (i32, i32),
    last_drawn_rect: Option<PixelRect>,
}

struct RetainedPaintScene {
    display_list: DisplayList,
    properties: PaintPropertyTrees,
    chunks: Vec<LoweredChunk>,
    animated_nodes: Vec<AnimatedNodeState>,
    all_animations_non_layout: bool,
    canvas_nodes: HashMap<NodeSlot, RetainedCanvasNode>,
    sprite_cache: Option<CachedCompositorSprite>,
    stale_unit_chunks: Vec<usize>,
    /// Decoration lines the chunks share, however often one is lowered again.
    decoration_cache: DecorationCache,
}

struct CachedViewport {
    surface: SurfaceKey,
    nav_key: NavigationKey,
    subresource_cache_len: usize,
    resource_revision: u64,
    scroll: (i32, i32),
    root_width: f64,
    root_height: f64,
    content_height: f64,
    has_active_animations: bool,
    has_fixed_or_sticky: bool,
    has_stale_offscreen_animations: bool,
    scroll_mode: ScrollMode,
    dom_fingerprint: u64,
    canvas_fingerprint: u64,
    anim_time_bits: u64,
    /// SMIL timeline instant at which this scene sampled SVG animations.
    smil_time_ms: f64,
    retained_paint: Option<RetainedPaintScene>,
    hit_test_scene: HitTestScene,
    /// `None` while `retained_paint.chunks` has newer in-place updates; re-flattened lazily.
    doc_units: Option<Vec<SceneUnit>>,
    image: Image,
}

impl CachedViewport {
    fn live_hit_test_properties(&self) -> &PaintPropertyTrees {
        self.retained_paint
            .as_ref()
            .map_or(&self.hit_test_scene.properties, |r| &r.properties)
    }

    fn viewport_to_doc_point(&self, vx: f32, vy: f32) -> Point {
        match self.scroll_mode {
            ScrollMode::Baked => Point { x: vx, y: vy },
            ScrollMode::DocumentSpace => Point {
                x: vx + f32_from_i32(self.scroll.0),
                y: vy + f32_from_i32(self.scroll.1),
            },
        }
    }

    fn doc_to_viewport_rect(&self, rect: Rect) -> Rect {
        match self.scroll_mode {
            ScrollMode::Baked => rect,
            ScrollMode::DocumentSpace => {
                let sx = f32_from_i32(self.scroll.0);
                let sy = f32_from_i32(self.scroll.1);
                Rect {
                    x0: rect.x0 - sx,
                    y0: rect.y0 - sy,
                    x1: rect.x1 - sx,
                    y1: rect.y1 - sy,
                }
            }
        }
    }
    fn ensure_doc_units(&mut self) {
        if self.doc_units.is_none() {
            let units = self
                .retained_paint
                .as_ref()
                .map_or_else(Vec::new, |r| flatten_chunk_units(&r.chunks));
            self.doc_units = Some(units);
        }
    }

    fn can_fast_update(
        &self,
        document: &Document,
        surface: SurfaceKey,
        nav_key: &NavigationKey,
        subresource_cache_len: usize,
        live_rev: u64,
        dom_fp: u64,
    ) -> bool {
        self.surface == surface
            && self.nav_key == *nav_key
            && self.subresource_cache_len == subresource_cache_len
            && self.resource_revision == live_rev
            && self.dom_fingerprint == dom_fp
            && !document.has_active_transitions()
    }
}

struct BuiltDocumentScene {
    scroll: (i32, i32),
    root_width: f64,
    root_height: f64,
    content_height: f64,
    has_active_animations: bool,
    smil_time_ms: f64,
    has_fixed_or_sticky: bool,
    scroll_mode: ScrollMode,
    resource_revision: u64,
    retained_paint: Option<RetainedPaintScene>,
    hit_test_scene: HitTestScene,
    doc_units: Vec<SceneUnit>,
}

/// One top-level atomic command or balanced layer group (`Begin*`..`End*`) in
/// document-space device pixels, with its conservative bounding box, outward
/// layer-blur bleed (`paint_pad_px`), and inward `backdrop-filter` sample halo
/// (`backdrop_pad_px`).
#[derive(Debug, Clone, PartialEq)]
struct SceneUnit {
    commands: Vec<DisplayCommand>,
    bounds: Option<Rect>,
    paint_pad_px: u32,
    backdrop_pad_px: u32,
    has_backdrop_filter: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PixelRect {
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
}

impl PixelRect {
    const fn new(x0: u32, y0: u32, x1: u32, y1: u32) -> Self {
        Self { x0, y0, x1, y1 }
    }

    const fn width(self) -> u32 {
        self.x1.saturating_sub(self.x0)
    }

    const fn height(self) -> u32 {
        self.y1.saturating_sub(self.y0)
    }

    const fn is_empty(self) -> bool {
        self.x1 <= self.x0 || self.y1 <= self.y0
    }

    const fn area(self) -> usize {
        (self.width() as usize).saturating_mul(self.height() as usize)
    }

    fn union(self, other: Self) -> Self {
        Self {
            x0: self.x0.min(other.x0),
            y0: self.y0.min(other.y0),
            x1: self.x1.max(other.x1),
            y1: self.y1.max(other.y1),
        }
    }

    fn touches_or_overlaps(self, other: Self) -> bool {
        self.x0 <= other.x1 && other.x0 <= self.x1 && self.y0 <= other.y1 && other.y0 <= self.y1
    }

    const fn to_damage_rect(self) -> DamageRect {
        DamageRect {
            x: self.x0,
            y: self.y0,
            width: self.width(),
            height: self.height(),
        }
    }

    fn from_device_rect(rect: Rect, pad: u32, max_w: u32, max_h: u32) -> Option<Self> {
        if !rect.x0.is_finite()
            || !rect.y0.is_finite()
            || !rect.x1.is_finite()
            || !rect.y1.is_finite()
        {
            return None;
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let x0 = (rect.x0.floor().max(0.0) as u32)
            .saturating_sub(pad)
            .min(max_w);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let y0 = (rect.y0.floor().max(0.0) as u32)
            .saturating_sub(pad)
            .min(max_h);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let x1 = (rect.x1.ceil().max(0.0) as u32)
            .saturating_add(pad)
            .min(max_w);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let y1 = (rect.y1.ceil().max(0.0) as u32)
            .saturating_add(pad)
            .min(max_h);
        let r = Self { x0, y0, x1, y1 };
        (!r.is_empty()).then_some(r)
    }
}

/// Fast deterministic fingerprints split into `(dom_structure_fp, canvas_rev)`
/// using O(1) `Document::canvas_revision()` so pure `<canvas>` 2D draws update
/// only the changed canvas tile without hashing megabytes of RGBA or running
/// DOM cascade/layout, while any DOM/shadow/attribute/text/form/selection/
/// focus/hover/stylesheet-disabled mutation invalidates cleanly.
fn smil_scene_outdated(document: &Document, scene_smil_time_ms: f64) -> Result<bool, String> {
    ae_runtime::dom::svg::smil_sample_changed_since(
        document,
        scene_smil_time_ms,
        document.smil_time_ms(),
    )
    .map_err(|err| err.to_string())
}

fn animation_time_bits(document: &Document) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    document.transition_time_ms().to_bits().hash(&mut hasher);
    document.smil_time_ms().to_bits().hash(&mut hasher);
    hasher.finish()
}

fn document_fingerprints(document: &Document) -> Result<(u64, u64), DomError> {
    let mut dom_hasher = std::collections::hash_map::DefaultHasher::new();
    document.smil_revision().hash(&mut dom_hasher);
    document.focused_element().hash(&mut dom_hasher);
    document.hovered_element().hash(&mut dom_hasher);
    if let Some(range) = document.selection().range() {
        1u8.hash(&mut dom_hasher);
        range.start().node.hash(&mut dom_hasher);
        range.start().offset.hash(&mut dom_hasher);
        range.end().node.hash(&mut dom_hasher);
        range.end().offset.hash(&mut dom_hasher);
    } else {
        0u8.hash(&mut dom_hasher);
    }
    let elem_scrolls = document.element_scroll_offsets();
    if !elem_scrolls.is_empty() {
        let mut entries: Vec<(u32, u32, u32)> = elem_scrolls
            .iter()
            .map(|(slot, &(x, y))| (slot.raw_index(), x.to_bits(), y.to_bits()))
            .collect();
        entries.sort_unstable();
        entries.hash(&mut dom_hasher);
    }
    let mut stack = vec![document.root()];
    while let Some(slot) = stack.pop() {
        slot.hash(&mut dom_hasher);
        let ntype = document.node_type(slot)?;
        ntype.hash(&mut dom_hasher);
        match ntype {
            1 => {
                let tag = document.element_local_name(slot)?;
                tag.hash(&mut dom_hasher);
                for name in document.attribute_names(slot)? {
                    name.hash(&mut dom_hasher);
                    document.attribute(slot, &name)?.hash(&mut dom_hasher);
                }
                if let Some(display) = document.control_display(slot)? {
                    format!("{display:?}").hash(&mut dom_hasher);
                }
                if matches!(tag, "style" | "link") {
                    document.style_sheet_disabled(slot)?.hash(&mut dom_hasher);
                }
                if let Some(shadow) = document.shadow_root_for_rendering(slot)? {
                    2u8.hash(&mut dom_hasher);
                    stack.push(shadow);
                }
            }
            TEXT_NODE | 4 => {
                document.character_data(slot)?.hash(&mut dom_hasher);
            }
            _ => {}
        }
        let mut child = document.last_child(slot)?;
        while let Some(c) = child {
            stack.push(c);
            child = document.previous_sibling(c)?;
        }
    }
    Ok((dom_hasher.finish(), document.canvas_revision()))
}

#[allow(clippy::too_many_arguments)]
fn lower_fragment_tree_to_units(
    document: &Document,
    styles: &StyleMap,
    fragment_tree: &FragmentTree,
    image_store: &ImagePaintStore,
    options: &RenderOptions,
    css_w: u32,
    css_h: u32,
    dpr: f64,
    baked_scroll: bool,
    root_width: f64,
    root_height: f64,
    scrollable_height: f64,
    glyph_text: &mut ShellGlyphText,
) -> Result<(Vec<SceneUnit>, Option<RetainedPaintScene>, HitTestScene), String> {
    let (animated_candidates, all_animations_non_layout) =
        collect_animated_candidates(styles, fragment_tree);
    let force_nodes: HashSet<NodeSlot> =
        animated_candidates
            .iter()
            .filter(|cand| {
                !cand.is_pseudo
                    && cand.style.fast_animations.as_ref().is_some_and(|fast| {
                        fast.kind() == ae_style::AnimationFastKind::CompositorOnly
                    })
            })
            .map(|cand| cand.slot)
            .collect();
    let has_canvases = !image_store.canvas.is_empty();
    let retain_chunks = !animated_candidates.is_empty() || has_canvases;

    let (mut paint_styles, decorators) = build_paint_styles(fragment_tree, styles, document);
    apply_svg_root_transforms(
        &mut paint_styles,
        &image_store.svg_root_transforms,
        fragment_tree,
    );
    let mut builder = DisplayListBuilder::with_images(fragment_tree, &paint_styles, image_store);
    builder.set_text_decorators(decorators);
    if !force_nodes.is_empty() {
        builder.set_force_property_nodes(force_nodes);
    }
    if !document.element_scroll_offsets().is_empty() {
        let offsets = document
            .element_scroll_offsets()
            .iter()
            .map(|(&slot, &(x, y))| (slot, Point { x, y }))
            .collect();
        builder.set_element_scroll_offsets(offsets);
    }
    if let Some(root) = fragment_tree.root.node
        && let Some(style) = styles.style(root)
    {
        let body = first_html_body(document, root)
            .map_err(|err| err.to_string())?
            .and_then(|slot| Some((slot, styles.style(slot)?.as_ref())));
        let (bg_w, bg_h) = if baked_scroll {
            (css_w, css_h)
        } else {
            (
                canvas_edge(root_width.max(options.viewport_width))?,
                canvas_edge(
                    scrollable_height
                        .max(root_height)
                        .max(options.viewport_height),
                )?,
            )
        };
        builder.set_canvas_background((root, style), body, bg_w, bg_h);
    }
    builder.set_selected_fragments(
        selected_text_slots(&fragment_tree.root, document).map_err(|err| err.to_string())?,
    );
    builder.set_tree_order(document_tree_order(document, styles).map_err(|err| err.to_string())?);
    let display_list = builder.build();
    let hit_test_scene = builder.hit_test_scene();

    if !retain_chunks {
        let lowered = lower_display_list_with_text_scaled(
            css_w,
            css_h,
            dpr,
            options.background,
            &display_list,
            builder.properties(),
            glyph_text,
        )
        .map_err(|err| err.to_string())?;

        let mut optimized_cmds = Vec::with_capacity(lowered.commands.len());
        for cmd in lowered.commands {
            optimize_command(cmd, &mut optimized_cmds);
        }
        return Ok((group_scene_units(&optimized_cmds), None, hit_test_scene));
    }

    let (units, retained) = build_retained_paint_scene(
        document,
        fragment_tree,
        display_list,
        builder.properties().clone(),
        builder.animated_handles(),
        animated_candidates,
        all_animations_non_layout,
        css_w,
        css_h,
        dpr,
        options.background,
        glyph_text,
    )?;
    Ok((units, retained, hit_test_scene))
}

#[allow(clippy::too_many_arguments)]
fn build_retained_paint_scene(
    document: &Document,
    fragment_tree: &FragmentTree,
    display_list: DisplayList,
    properties: PaintPropertyTrees,
    animated_handles: &HashMap<NodeSlot, Vec<AnimatedPropertyHandles>>,
    animated_candidates: Vec<AnimatedCandidate>,
    all_animations_non_layout: bool,
    css_w: u32,
    css_h: u32,
    dpr: f64,
    background: LinearColor,
    glyph_text: &mut ShellGlyphText,
) -> Result<(Vec<SceneUnit>, Option<RetainedPaintScene>), String> {
    let chunk_ranges = partition_display_list_chunks(&display_list, &properties);
    let mut decoration_cache = DecorationCache::default();
    let mut chunks = Vec::with_capacity(chunk_ranges.len());
    let mut item_to_chunk = vec![0usize; display_list.items.len()];
    for (chunk_idx, (item_start, item_end)) in chunk_ranges.into_iter().enumerate() {
        for slot in &mut item_to_chunk[item_start..item_end] {
            *slot = chunk_idx;
        }
        let units = lower_item_slice_to_units(
            &display_list.items[item_start..item_end],
            &properties,
            css_w,
            css_h,
            dpr,
            background,
            glyph_text,
            &mut decoration_cache,
        )?;
        chunks.push(LoweredChunk {
            item_start,
            item_end,
            units,
        });
    }
    let doc_units = flatten_chunk_units(&chunks);

    let animated_nodes: Vec<AnimatedNodeState> = animated_candidates
        .into_iter()
        .map(|cand| {
            let handles = if cand.is_pseudo {
                Vec::new()
            } else {
                animated_handles
                    .get(&cand.slot)
                    .cloned()
                    .unwrap_or_default()
            };
            let mut chunk_indices = Vec::new();
            for (item_idx, item) in display_list.items.iter().enumerate() {
                let matched = handles.iter().any(|h| {
                    properties
                        .transforms
                        .is_ancestor_of(h.transform, item.transform)
                        || properties.effects.is_ancestor_of(h.effect, item.effect)
                });
                if matched {
                    chunk_indices.push(item_to_chunk[item_idx]);
                }
            }
            chunk_indices.sort_unstable();
            chunk_indices.dedup();
            AnimatedNodeState {
                style: cand.style,
                handles,
                chunk_indices,
                css_bounds: cand.css_bounds,
                is_pseudo: cand.is_pseudo,
            }
        })
        .collect();

    let canvas_nodes =
        map_retained_canvas_nodes(document, fragment_tree, &display_list, &item_to_chunk);

    let retained = RetainedPaintScene {
        display_list,
        properties,
        chunks,
        animated_nodes,
        all_animations_non_layout,
        canvas_nodes,
        sprite_cache: None,
        stale_unit_chunks: Vec::new(),
        decoration_cache,
    };
    Ok((doc_units, Some(retained)))
}

struct AnimatedCandidate {
    slot: NodeSlot,
    style: Arc<ae_style::ComputedStyle>,
    css_bounds: Option<Rect>,
    is_pseudo: bool,
}

fn collect_animated_candidates(
    styles: &StyleMap,
    fragment_tree: &FragmentTree,
) -> (Vec<AnimatedCandidate>, bool) {
    if !styles.has_active_animations() {
        return (Vec::new(), true);
    }
    let mut node_bounds: HashMap<NodeSlot, Rect> = HashMap::new();
    collect_fragment_css_bounds(&fragment_tree.root, &mut node_bounds);

    let mut out = Vec::new();
    let mut all_non_layout = true;

    for (&slot, style) in styles.map() {
        if !style.active_animations.is_empty() {
            if style.fast_animations.is_none() {
                all_non_layout = false;
            }
            out.push(AnimatedCandidate {
                slot,
                style: Arc::clone(style),
                css_bounds: node_bounds.get(&slot).copied(),
                is_pseudo: false,
            });
        }
        if let Some(fl) = styles.first_line(slot)
            && !fl.active_animations.is_empty()
        {
            all_non_layout = false;
        }
        if let Some(fl) = styles.first_letter(slot)
            && !fl.active_animations.is_empty()
        {
            all_non_layout = false;
        }
    }
    for (&slot, style) in styles.befores().iter().chain(styles.afters().iter()) {
        if !style.active_animations.is_empty() {
            if style.fast_animations.is_none() {
                all_non_layout = false;
            }
            out.push(AnimatedCandidate {
                slot,
                style: Arc::clone(style),
                css_bounds: node_bounds.get(&slot).copied(),
                is_pseudo: true,
            });
        }
    }
    if out.is_empty() {
        // Active animation lives on another pseudo-element not enumerated above.
        all_non_layout = false;
    }
    (out, all_non_layout)
}

fn collect_fragment_css_bounds(fragment: &Fragment, out: &mut HashMap<NodeSlot, Rect>) {
    if let Some(node) = fragment.node {
        #[allow(clippy::cast_possible_truncation)]
        let rect = Rect {
            x0: fragment.rect.x as f32,
            y0: fragment.rect.y as f32,
            x1: (fragment.rect.x + fragment.rect.width) as f32,
            y1: (fragment.rect.y + fragment.rect.height) as f32,
        };
        out.entry(node)
            .and_modify(|existing| {
                existing.x0 = existing.x0.min(rect.x0);
                existing.y0 = existing.y0.min(rect.y0);
                existing.x1 = existing.x1.max(rect.x1);
                existing.y1 = existing.y1.max(rect.y1);
            })
            .or_insert(rect);
    }
    for child in &fragment.children {
        collect_fragment_css_bounds(child, out);
    }
}

fn map_retained_canvas_nodes(
    document: &Document,
    fragment_tree: &FragmentTree,
    display_list: &DisplayList,
    item_to_chunk: &[usize],
) -> HashMap<NodeSlot, RetainedCanvasNode> {
    let mut frag_slot_to_dom: HashMap<NodeSlot, NodeSlot> = HashMap::new();
    let mut idx = 0u32;
    collect_canvas_fragment_slots(
        &fragment_tree.root,
        document,
        &mut idx,
        &mut frag_slot_to_dom,
    );

    let mut by_dom: HashMap<NodeSlot, RetainedCanvasNode> = HashMap::new();
    for (item_idx, item) in display_list.items.iter().enumerate() {
        let DisplayItemKind::Image(_) = &item.kind else {
            continue;
        };
        let Some(&dom_slot) = frag_slot_to_dom.get(&item.node) else {
            continue;
        };
        let Some(bitmap) = document.canvas_bitmap(dom_slot) else {
            continue;
        };
        let entry = by_dom
            .entry(dom_slot)
            .or_insert_with(|| RetainedCanvasNode {
                item_indices: Vec::new(),
                chunk_indices: Vec::new(),
                width: bitmap.width,
                height: bitmap.height,
                last_revision: document.canvas_slot_revision(dom_slot),
            });
        entry.item_indices.push(item_idx);
        let chunk_idx = item_to_chunk[item_idx];
        if !entry.chunk_indices.contains(&chunk_idx) {
            entry.chunk_indices.push(chunk_idx);
        }
    }
    by_dom
}

fn collect_canvas_fragment_slots(
    fragment: &Fragment,
    document: &Document,
    index: &mut u32,
    out: &mut HashMap<NodeSlot, NodeSlot>,
) {
    let slot = fragment_slot(*index);
    *index = index.saturating_add(1);
    if let Some(dom_node) = fragment.node
        && document.canvas_bitmap(dom_node).is_some()
    {
        out.insert(slot, dom_node);
    }
    for child in &fragment.children {
        collect_canvas_fragment_slots(child, document, index, out);
    }
}

fn topmost_non_root_effect(
    trees: &PaintPropertyTrees,
    mut id: EffectNodeId,
) -> Option<EffectNodeId> {
    if id == EffectNodeId::ROOT {
        return None;
    }
    let mut last = id;
    for _ in 0..1024 {
        let Ok(node) = trees.effects.node(id) else {
            return Some(last);
        };
        match node.parent {
            Some(parent) if parent != EffectNodeId::ROOT => {
                last = parent;
                id = parent;
            }
            _ => return Some(last),
        }
    }
    Some(last)
}

fn topmost_clip(trees: &PaintPropertyTrees, mut id: ClipNodeId) -> ClipNodeId {
    for _ in 0..1024 {
        let Ok(node) = trees.clips.node(id) else {
            return id;
        };
        match node.parent {
            Some(parent) => id = parent,
            None => return id,
        }
    }
    id
}

/// Partitions `display_list.items` into minimal independent contiguous chunks
/// such that every non-root `EffectNodeId` and every `ClipNodeId` stays
/// strictly inside a single chunk. Lowering each chunk independently produces
/// bit-identical commands to lowering the full display list.
fn partition_display_list_chunks(
    display_list: &DisplayList,
    trees: &PaintPropertyTrees,
) -> Vec<(usize, usize)> {
    let n = display_list.items.len();
    if n == 0 {
        return Vec::new();
    }
    let mut effect_spans: HashMap<EffectNodeId, (usize, usize)> = HashMap::new();
    let mut clip_spans: HashMap<ClipNodeId, (usize, usize)> = HashMap::new();
    for (idx, item) in display_list.items.iter().enumerate() {
        if let Some(root_eff) = topmost_non_root_effect(trees, item.effect) {
            effect_spans
                .entry(root_eff)
                .and_modify(|span| span.1 = idx)
                .or_insert((idx, idx));
        }
        if let Some(clip) = item.clip {
            let root_clip = topmost_clip(trees, clip);
            clip_spans
                .entry(root_clip)
                .and_modify(|span| span.1 = idx)
                .or_insert((idx, idx));
        }
    }
    let mut max_end = vec![0usize; n];
    for (i, slot) in max_end.iter_mut().enumerate() {
        *slot = i;
    }
    for (start, end) in effect_spans.into_values().chain(clip_spans.into_values()) {
        if end > max_end[start] {
            max_end[start] = end;
        }
    }
    let mut ranges = Vec::new();
    let mut start = 0usize;
    while start < n {
        let mut end = max_end[start];
        let mut i = start;
        while i <= end {
            if max_end[i] > end {
                end = max_end[i];
            }
            i += 1;
        }
        ranges.push((start, end + 1));
        start = end + 1;
    }
    ranges
}

#[allow(clippy::too_many_arguments)]
fn lower_item_slice_to_units(
    items: &[ae_paint::DisplayItem],
    properties: &PaintPropertyTrees,
    css_w: u32,
    css_h: u32,
    dpr: f64,
    background: LinearColor,
    glyph_text: &mut ShellGlyphText,
    decoration_cache: &mut DecorationCache,
) -> Result<Vec<SceneUnit>, String> {
    let slice_list = DisplayList {
        items: items.to_vec(),
    };
    let lowered = lower_display_list_sharing_lines(
        css_w,
        css_h,
        dpr,
        background,
        &slice_list,
        properties,
        glyph_text,
        decoration_cache,
    )
    .map_err(|err| err.to_string())?;
    let mut optimized_cmds = Vec::with_capacity(lowered.commands.len());
    for cmd in lowered.commands {
        optimize_command(cmd, &mut optimized_cmds);
    }
    Ok(group_scene_units(&optimized_cmds))
}

fn flatten_chunk_units(chunks: &[LoweredChunk]) -> Vec<SceneUnit> {
    let total: usize = chunks.iter().map(|c| c.units.len()).sum();
    let mut out = Vec::with_capacity(total);
    for chunk in chunks {
        out.extend(chunk.units.iter().cloned());
    }
    out
}

fn rect_intersects_viewport_css(
    bounds: Option<Rect>,
    scroll: (i32, i32),
    surface: SurfaceKey,
) -> bool {
    const OFFSCREEN_MARGIN_CSS: f32 = 256.0;
    let Some(b) = bounds else {
        return true;
    };
    let vx0 = f32_from_i32(scroll.0) - OFFSCREEN_MARGIN_CSS;
    let vy0 = f32_from_i32(scroll.1) - OFFSCREEN_MARGIN_CSS;
    let vx1 = f32_from_i32(scroll.0) + f32_from_u32(surface.css_w) + OFFSCREEN_MARGIN_CSS;
    let vy1 = f32_from_i32(scroll.1) + f32_from_u32(surface.css_h) + OFFSCREEN_MARGIN_CSS;
    b.x1 > vx0 && b.x0 < vx1 && b.y1 > vy0 && b.y0 < vy1
}

/// Applies a wall-clock `@keyframes` tick directly to `retained.properties`,
/// culling offscreen paint-only animations and retargeting visible compositor-
/// only nodes in place. Returns `Ok(None)` when full cascade/layout is needed.
fn apply_fast_animation_tick(
    retained: &mut RetainedPaintScene,
    time_ms: f64,
    scene_scroll: (i32, i32),
    surface: SurfaceKey,
    _dpr: f64,
    dirty_chunks: &mut Vec<usize>,
) -> Result<Option<(bool, bool)>, String> {
    if !retained.all_animations_non_layout {
        return Ok(None);
    }
    let mut any_still_active = false;
    let mut skipped_offscreen = false;
    for anim_node in &mut retained.animated_nodes {
        let Some(fast) = anim_node.style.fast_animations.as_ref() else {
            return Ok(None);
        };
        if !rect_intersects_viewport_css(anim_node.css_bounds, scene_scroll, surface) {
            if fast.has_time_active_at(time_ms) {
                any_still_active = true;
            }
            skipped_offscreen = true;
            continue;
        }
        if anim_node.is_pseudo || anim_node.handles.is_empty() {
            return Ok(None);
        }
        let Some((next_style, node_still_active)) =
            fast.resample_compositor(&anim_node.style, time_ms)
        else {
            return Ok(None);
        };
        if node_still_active {
            any_still_active = true;
        }
        let mut node_changed = false;
        for handle in &anim_node.handles {
            let Some((new_local, new_opacity, new_filter)) =
                resolve_animated_property_values(&next_style, handle.border_box)
            else {
                return Ok(None);
            };
            let prev_tx = retained
                .properties
                .transforms
                .node(handle.transform)
                .map_err(|err| err.to_string())?;
            let prev_eff = retained
                .properties
                .effects
                .node(handle.effect)
                .map_err(|err| err.to_string())?;
            if prev_tx.local != new_local {
                retained
                    .properties
                    .transforms
                    .set_local(handle.transform, new_local)
                    .map_err(|err| err.to_string())?;
                node_changed = true;
            }
            if prev_eff.opacity.to_bits() != new_opacity.to_bits() || prev_eff.filter != new_filter
            {
                retained
                    .properties
                    .effects
                    .set_node(handle.effect, new_opacity, new_filter)
                    .map_err(|err| err.to_string())?;
                node_changed = true;
            }
        }
        if node_changed {
            dirty_chunks.extend_from_slice(&anim_node.chunk_indices);
        }
        anim_node.style = Arc::new(next_style);
    }
    Ok(Some((any_still_active, skipped_offscreen)))
}

fn canvas_bitmap_to_image(bitmap: &ae_dom::CanvasBitmap) -> Option<Arc<Image>> {
    if bitmap.width == 0 || bitmap.height == 0 {
        return None;
    }
    let rgba = if bitmap.color_space == ae_dom::CanvasColorSpace::DisplayP3 {
        let mut converted = bitmap.rgba.clone();
        for px in converted.as_chunks_mut::<4>().0 {
            let mapped = ae_css::color::convert_pixel_color_space(
                [px[0], px[1], px[2], px[3]],
                ae_css::color::PredefinedColorSpace::DisplayP3,
                ae_css::color::PredefinedColorSpace::Srgb,
            );
            px.copy_from_slice(&mapped);
        }
        converted
    } else {
        bitmap.rgba.clone()
    };
    Image::new(bitmap.width, bitmap.height, rgba)
        .ok()
        .map(Arc::new)
}

/// Swaps updated `<canvas>` bitmaps directly inside the retained `DisplayList`
/// without DOM cascade or layout. Returns `false` if any canvas was added,
/// removed, or resized (triggering a one-shot full scene build).
fn apply_fast_canvas_updates(
    document: &Document,
    retained: &mut RetainedPaintScene,
    dirty_chunks: &mut Vec<usize>,
) -> bool {
    let live_bitmaps = document.canvas_bitmaps();
    let live_non_empty = live_bitmaps
        .values()
        .filter(|b| b.width > 0 && b.height > 0)
        .count();
    if live_non_empty != retained.canvas_nodes.len() {
        return false;
    }
    for (&slot, node) in &mut retained.canvas_nodes {
        let Some(bitmap) = live_bitmaps.get(&slot) else {
            return false;
        };
        if bitmap.width != node.width || bitmap.height != node.height {
            return false;
        }
        let slot_rev = document.canvas_slot_revision(slot);
        if slot_rev == node.last_revision {
            continue;
        }
        let Some(new_img) = canvas_bitmap_to_image(bitmap) else {
            return false;
        };
        node.last_revision = slot_rev;
        let mut changed = false;
        for &item_idx in &node.item_indices {
            let Some(item) = retained.display_list.items.get_mut(item_idx) else {
                return false;
            };
            let DisplayItemKind::Image(tile) = &mut item.kind else {
                return false;
            };
            if tile.image.pixels != new_img.pixels {
                tile.image = Arc::clone(&new_img);
                changed = true;
            }
        }
        if changed {
            dirty_chunks.extend_from_slice(&node.chunk_indices);
        }
    }
    true
}

struct DirtyChunkDiff {
    chunk_idx: usize,
    old_units: Vec<SceneUnit>,
}

fn is_pure_translation(tx: AffineTransform) -> bool {
    (tx.a - 1.0).abs() <= 1e-6
        && tx.b.abs() <= 1e-6
        && tx.c.abs() <= 1e-6
        && (tx.d - 1.0).abs() <= 1e-6
        && tx.e.is_finite()
        && tx.f.is_finite()
}

fn has_identity_ancestor_effects(
    properties: &PaintPropertyTrees,
    effect: EffectNodeId,
) -> Result<bool, String> {
    let mut cur = properties
        .effects
        .node(effect)
        .map_err(|err| err.to_string())?
        .parent;
    let mut hops = 0usize;
    while let Some(id) = cur {
        if hops > 1024 {
            return Ok(false);
        }
        let node = properties.effects.node(id).map_err(|err| err.to_string())?;
        if node.filter != FilterEffect::None || (node.opacity - 1.0).abs() > 1e-6 {
            return Ok(false);
        }
        cur = node.parent;
        hops += 1;
    }
    Ok(true)
}

fn validate_sprite_chunk_items(
    retained: &RetainedPaintScene,
    chunk_idx: usize,
    handle: AnimatedPropertyHandles,
) -> Result<bool, String> {
    let Some(chunk) = retained.chunks.get(chunk_idx) else {
        return Ok(false);
    };
    let items = &retained.display_list.items[chunk.item_start..chunk.item_end];
    if items.is_empty() {
        return Ok(false);
    }
    for item in items {
        if matches!(item.kind, DisplayItemKind::BackdropFilter { .. }) {
            return Ok(false);
        }
        if !retained
            .properties
            .transforms
            .is_ancestor_of(handle.transform, item.transform)
            || !retained
                .properties
                .effects
                .is_ancestor_of(handle.effect, item.effect)
        {
            return Ok(false);
        }
        if let Some(clip_id) = item.clip {
            let chain = retained
                .properties
                .clips
                .chain(clip_id)
                .map_err(|err| err.to_string())?;
            if !chain.iter().all(|c| {
                retained
                    .properties
                    .transforms
                    .is_ancestor_of(handle.transform, c.transform)
            }) {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

enum UnitsViewportBounds {
    Bounded(Option<PixelRect>),
    Unbounded,
}

fn units_viewport_rect(
    units: &[SceneUnit],
    origin_x: f32,
    origin_y: f32,
    dev_w: u32,
    dev_h: u32,
) -> UnitsViewportBounds {
    let mut combined: Option<PixelRect> = None;
    for unit in units {
        if unit.has_backdrop_filter {
            return UnitsViewportBounds::Unbounded;
        }
        let Some(b) = unit.bounds else {
            return UnitsViewportBounds::Unbounded;
        };
        let shifted = Rect {
            x0: b.x0 - origin_x,
            y0: b.y0 - origin_y,
            x1: b.x1 - origin_x,
            y1: b.y1 - origin_y,
        };
        if let Some(pr) = PixelRect::from_device_rect(shifted, unit.paint_pad_px, dev_w, dev_h) {
            combined = Some(match combined {
                Some(existing) => existing.union(pr),
                None => pr,
            });
        }
    }
    UnitsViewportBounds::Bounded(combined)
}

/// Returns `true` if any chunk painted AFTER the animated chunk has a
/// `BackdropFilter` whose sample halo overlaps `dirty` (which depends on the
/// animated element's pixels and cannot be decomposed as `fg over (sprite over
/// bg)`), or has an unbounded command.
fn has_later_backdrop_or_unbounded(
    later_chunks: &[LoweredChunk],
    dirty: PixelRect,
    origin_x: f32,
    origin_y: f32,
) -> bool {
    let doc_dirty = Rect {
        x0: origin_x + f32_from_u32(dirty.x0),
        y0: origin_y + f32_from_u32(dirty.y0),
        x1: origin_x + f32_from_u32(dirty.x1),
        y1: origin_y + f32_from_u32(dirty.y1),
    };
    for chunk in later_chunks {
        for unit in &chunk.units {
            if unit.has_backdrop_filter {
                let Some(b) = unit.bounds else {
                    return true;
                };
                let pad = f32_from_u32(unit.backdrop_pad_px);
                if (b.x1 + pad) > doc_dirty.x0
                    && (b.x0 - pad) < doc_dirty.x1
                    && (b.y1 + pad) > doc_dirty.y0
                    && (b.y0 - pad) < doc_dirty.y1
                {
                    return true;
                }
            } else if unit.bounds.is_none() && !unit.commands.is_empty() {
                return true;
            }
        }
    }
    false
}

/// Rasterizes static chunks painted AFTER the animated chunk onto a transparent
/// surface over `bg_rect` when any of them intersects `bg_rect`. Returns
/// `Ok(None)` when the animated chunk is strictly topmost (zero overlapping ink).
fn build_clean_fg_surface(
    later_chunks: &[LoweredChunk],
    scene_scroll: (i32, i32),
    dpr: f64,
    dev_w: u32,
    dev_h: u32,
    bg_rect: PixelRect,
) -> Result<Option<SrgbSpriteSurface>, String> {
    let (origin_x, origin_y) = scroll_origin_px(scene_scroll, dpr);
    let doc_bg = Rect {
        x0: origin_x + f32_from_u32(bg_rect.x0),
        y0: origin_y + f32_from_u32(bg_rect.y0),
        x1: origin_x + f32_from_u32(bg_rect.x1),
        y1: origin_y + f32_from_u32(bg_rect.y1),
    };
    let any_overlap = later_chunks
        .iter()
        .flat_map(|c| c.units.iter())
        .any(|u| unit_intersects(u, doc_bg));
    if !any_overlap {
        return Ok(None);
    }
    let fg_units = later_chunks.iter().flat_map(|c| c.units.iter());
    let fg = rasterize_viewport_rect_sprite_units(
        fg_units,
        scene_scroll,
        dpr,
        dev_w,
        dev_h,
        bg_rect,
        LinearColor::TRANSPARENT,
    )?;
    if fg.srgb.iter().any(|p| p[3] > 0.0) {
        Ok(Some(fg))
    } else {
        Ok(None)
    }
}

fn build_sprite_surface_for_chunk(
    retained: &mut RetainedPaintScene,
    chunk_idx: usize,
    handle: AnimatedPropertyHandles,
    cur_local: AffineTransform,
    cur_opacity: f32,
    surface: SurfaceKey,
    glyph_text: &mut ShellGlyphText,
) -> Result<Option<(SrgbSpriteSurface, i32, i32)>, String> {
    let dpr = f64::from_bits(surface.dpr_bits);
    let background = surface.background;
    let (item_start, item_end) = {
        let Some(chunk) = retained.chunks.get(chunk_idx) else {
            return Ok(None);
        };
        (chunk.item_start, chunk.item_end)
    };

    // Temporarily reset this handle to identity translation and full opacity so
    // the cached sprite is rasterized at its crisp un-shifted phase and can be
    // composited cleanly at any subsequent opacity or translation.
    retained
        .properties
        .transforms
        .set_local(handle.transform, AffineTransform::IDENTITY)
        .map_err(|err| err.to_string())?;
    retained
        .properties
        .effects
        .set_node(handle.effect, 1.0, FilterEffect::None)
        .map_err(|err| err.to_string())?;

    let lowered = lower_item_slice_to_units(
        &retained.display_list.items[item_start..item_end],
        &retained.properties,
        surface.css_w,
        surface.css_h,
        dpr,
        background,
        glyph_text,
        &mut retained.decoration_cache,
    );

    // Always restore the current frame's transform & opacity before checking errors.
    retained
        .properties
        .transforms
        .set_local(handle.transform, cur_local)
        .map_err(|err| err.to_string())?;
    retained
        .properties
        .effects
        .set_node(handle.effect, cur_opacity, FilterEffect::None)
        .map_err(|err| err.to_string())?;

    let sprite_units = lowered?;
    if sprite_units.is_empty() {
        return Ok(None);
    }

    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for unit in &sprite_units {
        if unit.has_backdrop_filter {
            return Ok(None);
        }
        let Some(b) = unit.bounds else {
            return Ok(None);
        };
        if !b.x0.is_finite() || !b.y0.is_finite() || !b.x1.is_finite() || !b.y1.is_finite() {
            return Ok(None);
        }
        let pad = f32_from_u32(unit.paint_pad_px);
        min_x = min_x.min(b.x0 - pad);
        min_y = min_y.min(b.y0 - pad);
        max_x = max_x.max(b.x1 + pad);
        max_y = max_y.max(b.y1 + pad);
    }
    if !(min_x.is_finite() && min_y.is_finite() && max_x > min_x && max_y > min_y) {
        return Ok(None);
    }

    #[allow(clippy::cast_possible_truncation)]
    let left = min_x.floor() as i32;
    #[allow(clippy::cast_possible_truncation)]
    let top = min_y.floor() as i32;
    #[allow(clippy::cast_possible_truncation)]
    let right = max_x.ceil() as i32;
    #[allow(clippy::cast_possible_truncation)]
    let bottom = max_y.ceil() as i32;
    let Ok(sprite_w) = u32::try_from(right.saturating_sub(left)) else {
        return Ok(None);
    };
    let Ok(sprite_h) = u32::try_from(bottom.saturating_sub(top)) else {
        return Ok(None);
    };
    if sprite_w == 0
        || sprite_h == 0
        || (sprite_w as usize).saturating_mul(sprite_h as usize) > MAX_SPRITE_PIXELS
    {
        return Ok(None);
    }

    let shift_x = -f32_from_i32(left);
    let shift_y = -f32_from_i32(top);
    let mut commands = Vec::new();
    for unit in &sprite_units {
        for cmd in &unit.commands {
            commands.push(translate_command(cmd, shift_x, shift_y));
        }
    }
    let scene = DisplayScene::new(sprite_w, sprite_h, LinearColor::TRANSPARENT, commands)
        .map_err(|err| err.to_string())?;
    let sprite = FastCpuRasterizer::new()
        .rasterize_sprite_surface(&scene)
        .map_err(|err| err.to_string())?;
    Ok(Some((sprite, left, top)))
}

fn rect_contains(outer: PixelRect, inner: PixelRect) -> bool {
    inner.x0 >= outer.x0 && inner.y0 >= outer.y0 && inner.x1 <= outer.x1 && inner.y1 <= outer.y1
}

/// Fast compositor-layer path for a single topmost pure-translation/opacity
/// animated chunk. Caches the element's `opacity = 1.0` sprite surface and its
/// clean background (`chunks[..chunk_idx]`) so subsequent ticks composite in
/// `O(dirty_pixels)` without re-lowering display items or re-rasterizing paths,
/// shadows, or glyphs.
///
/// Spec: CSS Transforms 1 §5; CSS Color 4 §3.2; Compositing and Blending 1 §5.1.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn try_composite_single_sprite(
    prev: &mut CachedViewport,
    glyph_text: &mut ShellGlyphText,
    dirty_chunks: &[usize],
    canvas_changed: bool,
    scene_scroll: (i32, i32),
    surface: SurfaceKey,
    dpr: f64,
    background: LinearColor,
) -> Result<Option<CompositeMeta>, String> {
    if canvas_changed || dirty_chunks.len() != 1 {
        return Ok(None);
    }
    let chunk_idx = dirty_chunks[0];
    let (origin_x, origin_y) = scroll_origin_px(scene_scroll, dpr);
    if origin_x.fract().abs() > 1e-4 || origin_y.fract().abs() > 1e-4 {
        return Ok(None);
    }

    let retained = prev
        .retained_paint
        .as_mut()
        .ok_or_else(|| "retained paint scene missing".to_owned())?;
    if !retained.stale_unit_chunks.is_empty()
        && retained.stale_unit_chunks.as_slice() != [chunk_idx]
    {
        return Ok(None);
    }

    let mut owner_handle: Option<AnimatedPropertyHandles> = None;
    let mut owner_count = 0usize;
    for node in &retained.animated_nodes {
        if node.chunk_indices.contains(&chunk_idx) {
            owner_count += 1;
            if node.is_pseudo || node.handles.len() != 1 {
                return Ok(None);
            }
            owner_handle = Some(node.handles[0]);
        }
    }
    if owner_count != 1 {
        return Ok(None);
    }
    let Some(handle) = owner_handle else {
        return Ok(None);
    };

    let cur_local = retained
        .properties
        .transforms
        .node(handle.transform)
        .map_err(|err| err.to_string())?
        .local;
    let cur_world = retained
        .properties
        .transforms
        .to_root(handle.transform)
        .map_err(|err| err.to_string())?;
    if !is_pure_translation(cur_local) || !is_pure_translation(cur_world) {
        return Ok(None);
    }
    let cur_eff = retained
        .properties
        .effects
        .node(handle.effect)
        .map_err(|err| err.to_string())?;
    if cur_eff.filter != FilterEffect::None
        || !cur_eff.opacity.is_finite()
        || !(0.0..=1.0).contains(&cur_eff.opacity)
        || !has_identity_ancestor_effects(&retained.properties, handle.effect)?
    {
        return Ok(None);
    }

    let dev_w = prev.image.width;
    let dev_h = prev.image.height;
    let cache_hit = retained.sprite_cache.as_ref().is_some_and(|c| {
        c.chunk_idx == chunk_idx && c.handle == handle && c.bg_scroll == scene_scroll
    });

    if !cache_hit {
        if !validate_sprite_chunk_items(retained, chunk_idx, handle)? {
            return Ok(None);
        }
        let UnitsViewportBounds::Bounded(prev_rect) = units_viewport_rect(
            &retained.chunks[chunk_idx].units,
            origin_x,
            origin_y,
            dev_w,
            dev_h,
        ) else {
            return Ok(None);
        };
        let Some((sprite, doc_origin_x, doc_origin_y)) = build_sprite_surface_for_chunk(
            retained,
            chunk_idx,
            handle,
            cur_local,
            cur_eff.opacity,
            surface,
            glyph_text,
        )?
        else {
            return Ok(None);
        };

        #[allow(clippy::cast_possible_truncation)]
        let shift_x = (f64::from(cur_local.e) * dpr) as f32;
        #[allow(clippy::cast_possible_truncation)]
        let shift_y = (f64::from(cur_local.f) * dpr) as f32;
        let sprite_vp_x = (f32_from_i32(doc_origin_x) - origin_x) + shift_x;
        let sprite_vp_y = (f32_from_i32(doc_origin_y) - origin_y) + shift_y;
        let cur_rect = if cur_eff.opacity <= 0.0 {
            None
        } else {
            PixelRect::from_device_rect(
                Rect {
                    x0: sprite_vp_x,
                    y0: sprite_vp_y,
                    x1: sprite_vp_x + f32_from_u32(sprite.width),
                    y1: sprite_vp_y + f32_from_u32(sprite.height),
                },
                0,
                dev_w,
                dev_h,
            )
        };
        let Some(dirty_rect) = (match (prev_rect, cur_rect) {
            (Some(a), Some(b)) => Some(a.union(b)),
            (a, b) => a.or(b),
        }) else {
            retained.sprite_cache = None;
            return Ok(Some(CompositeMeta {
                dirty_rects: Vec::new(),
                dirty_pixels: 0,
                blitted: true,
                path: RenderPath::NoOp,
            }));
        };
        let viewport_area = (dev_w as usize).saturating_mul(dev_h as usize).max(1);
        #[allow(clippy::cast_precision_loss)]
        if (dirty_rect.area() as f64) / (viewport_area as f64) >= FULL_REPAINT_AREA_RATIO {
            return Ok(None);
        }
        if has_later_backdrop_or_unbounded(
            &retained.chunks[chunk_idx + 1..],
            dirty_rect,
            origin_x,
            origin_y,
        ) {
            return Ok(None);
        }

        let desired_bg = PixelRect::new(
            dirty_rect.x0.saturating_sub(CLEAN_BG_MARGIN_PX),
            dirty_rect.y0.saturating_sub(CLEAN_BG_MARGIN_PX),
            dirty_rect.x1.saturating_add(CLEAN_BG_MARGIN_PX).min(dev_w),
            dirty_rect.y1.saturating_add(CLEAN_BG_MARGIN_PX).min(dev_h),
        );
        let bg_rect = if desired_bg.area() <= MAX_CLEAN_BG_PIXELS {
            desired_bg
        } else if dirty_rect.area() <= MAX_CLEAN_BG_PIXELS {
            dirty_rect
        } else {
            return Ok(None);
        };
        let bg_units = retained.chunks[..chunk_idx]
            .iter()
            .flat_map(|c| c.units.iter());
        let bg_surface = rasterize_viewport_rect_sprite_units(
            bg_units,
            scene_scroll,
            dpr,
            dev_w,
            dev_h,
            bg_rect,
            background,
        )?;
        let overlay_surface = build_clean_fg_surface(
            &retained.chunks[chunk_idx + 1..],
            scene_scroll,
            dpr,
            dev_w,
            dev_h,
            bg_rect,
        )?;
        composite_srgb_sprite_over_bg(
            &mut prev.image,
            &bg_surface,
            overlay_surface.as_ref(),
            (bg_rect.x0, bg_rect.y0),
            &sprite,
            (sprite_vp_x, sprite_vp_y),
            cur_eff.opacity,
            (dirty_rect.x0, dirty_rect.y0, dirty_rect.x1, dirty_rect.y1),
        );
        retained.sprite_cache = Some(CachedCompositorSprite {
            chunk_idx,
            handle,
            sprite,
            doc_origin_x,
            doc_origin_y,
            clean_bg: bg_surface,
            clean_fg: overlay_surface,
            bg_rect,
            bg_scroll: scene_scroll,
            last_drawn_rect: cur_rect,
        });
        if !retained.stale_unit_chunks.contains(&chunk_idx) {
            retained.stale_unit_chunks.push(chunk_idx);
        }
        prev.doc_units = None;
        return Ok(Some(CompositeMeta {
            dirty_rects: vec![dirty_rect.to_damage_rect()],
            dirty_pixels: dirty_rect.area(),
            blitted: true,
            path: RenderPath::Incremental,
        }));
    }

    // Warm sprite cache hit: O(dirty_pixels) direct sRGB composite with zero
    // display-list lowering, zero LayerSurface allocation, and zero path/glyph
    // re-rasterization.
    let (prev_rect, sprite_vp_x, sprite_vp_y, cur_rect, needs_bg_rebuild) = {
        let Some(cache) = retained.sprite_cache.as_ref() else {
            return Ok(None);
        };
        #[allow(clippy::cast_possible_truncation)]
        let shift_x = (f64::from(cur_local.e) * dpr) as f32;
        #[allow(clippy::cast_possible_truncation)]
        let shift_y = (f64::from(cur_local.f) * dpr) as f32;
        let vp_x = (f32_from_i32(cache.doc_origin_x) - origin_x) + shift_x;
        let vp_y = (f32_from_i32(cache.doc_origin_y) - origin_y) + shift_y;
        let cur_r = if cur_eff.opacity <= 0.0 {
            None
        } else {
            PixelRect::from_device_rect(
                Rect {
                    x0: vp_x,
                    y0: vp_y,
                    x1: vp_x + f32_from_u32(cache.sprite.width),
                    y1: vp_y + f32_from_u32(cache.sprite.height),
                },
                0,
                dev_w,
                dev_h,
            )
        };
        let needs_bg = match (cache.last_drawn_rect, cur_r) {
            (Some(a), Some(b)) => !rect_contains(cache.bg_rect, a.union(b)),
            (Some(a), None) => !rect_contains(cache.bg_rect, a),
            (None, Some(b)) => !rect_contains(cache.bg_rect, b),
            (None, None) => false,
        };
        (cache.last_drawn_rect, vp_x, vp_y, cur_r, needs_bg)
    };

    let Some(dirty_rect) = (match (prev_rect, cur_rect) {
        (Some(a), Some(b)) => Some(a.union(b)),
        (a, b) => a.or(b),
    }) else {
        if let Some(cache) = retained.sprite_cache.as_mut() {
            cache.last_drawn_rect = None;
        }
        if !retained.stale_unit_chunks.contains(&chunk_idx) {
            retained.stale_unit_chunks.push(chunk_idx);
        }
        prev.doc_units = None;
        return Ok(Some(CompositeMeta {
            dirty_rects: Vec::new(),
            dirty_pixels: 0,
            blitted: true,
            path: RenderPath::NoOp,
        }));
    };

    let viewport_area = (dev_w as usize).saturating_mul(dev_h as usize).max(1);
    #[allow(clippy::cast_precision_loss)]
    if (dirty_rect.area() as f64) / (viewport_area as f64) >= FULL_REPAINT_AREA_RATIO {
        return Ok(None);
    }
    if has_later_backdrop_or_unbounded(
        &retained.chunks[chunk_idx + 1..],
        dirty_rect,
        origin_x,
        origin_y,
    ) {
        return Ok(None);
    }

    if needs_bg_rebuild {
        let desired_bg = PixelRect::new(
            dirty_rect.x0.saturating_sub(CLEAN_BG_MARGIN_PX),
            dirty_rect.y0.saturating_sub(CLEAN_BG_MARGIN_PX),
            dirty_rect.x1.saturating_add(CLEAN_BG_MARGIN_PX).min(dev_w),
            dirty_rect.y1.saturating_add(CLEAN_BG_MARGIN_PX).min(dev_h),
        );
        let bg_rect = if desired_bg.area() <= MAX_CLEAN_BG_PIXELS {
            desired_bg
        } else if dirty_rect.area() <= MAX_CLEAN_BG_PIXELS {
            dirty_rect
        } else {
            return Ok(None);
        };
        let bg_units = retained.chunks[..chunk_idx]
            .iter()
            .flat_map(|c| c.units.iter());
        let bg_surface = rasterize_viewport_rect_sprite_units(
            bg_units,
            scene_scroll,
            dpr,
            dev_w,
            dev_h,
            bg_rect,
            background,
        )?;
        let overlay_surface = build_clean_fg_surface(
            &retained.chunks[chunk_idx + 1..],
            scene_scroll,
            dpr,
            dev_w,
            dev_h,
            bg_rect,
        )?;
        if let Some(cache) = retained.sprite_cache.as_mut() {
            cache.clean_bg = bg_surface;
            cache.clean_fg = overlay_surface;
            cache.bg_rect = bg_rect;
        }
    }

    if let Some(cache) = retained.sprite_cache.as_mut() {
        composite_srgb_sprite_over_bg(
            &mut prev.image,
            &cache.clean_bg,
            cache.clean_fg.as_ref(),
            (cache.bg_rect.x0, cache.bg_rect.y0),
            &cache.sprite,
            (sprite_vp_x, sprite_vp_y),
            cur_eff.opacity,
            (dirty_rect.x0, dirty_rect.y0, dirty_rect.x1, dirty_rect.y1),
        );
        cache.last_drawn_rect = cur_rect;
    }
    if !retained.stale_unit_chunks.contains(&chunk_idx) {
        retained.stale_unit_chunks.push(chunk_idx);
    }
    prev.doc_units = None;
    Ok(Some(CompositeMeta {
        dirty_rects: vec![dirty_rect.to_damage_rect()],
        dirty_pixels: dirty_rect.area(),
        blitted: true,
        path: RenderPath::Incremental,
    }))
}

fn flush_stale_unit_chunks(
    retained: &mut RetainedPaintScene,
    glyph_text: &mut ShellGlyphText,
    surface: SurfaceKey,
    dpr: f64,
    background: LinearColor,
) -> Result<(), String> {
    if retained.stale_unit_chunks.is_empty() {
        return Ok(());
    }
    let stale = std::mem::take(&mut retained.stale_unit_chunks);
    let _ = relower_dirty_chunks(
        retained,
        &stale,
        surface.css_w,
        surface.css_h,
        dpr,
        background,
        glyph_text,
    )?;
    Ok(())
}

fn composite_fast_chunks(
    prev: &mut CachedViewport,
    glyph_text: &mut ShellGlyphText,
    dirty_chunks: &[usize],
    scene_scroll: (i32, i32),
    surface: SurfaceKey,
    dpr: f64,
    background: LinearColor,
) -> Result<CompositeMeta, String> {
    if dirty_chunks.is_empty() {
        return Ok(CompositeMeta {
            dirty_rects: Vec::new(),
            dirty_pixels: 0,
            blitted: true,
            path: RenderPath::NoOp,
        });
    }
    let retained = prev
        .retained_paint
        .as_mut()
        .ok_or_else(|| "retained paint scene missing".to_owned())?;
    let extra_dirty = retained
        .sprite_cache
        .take()
        .and_then(|c| c.last_drawn_rect.map(|rect| (c.chunk_idx, rect)));
    let other_stale: Vec<usize> = std::mem::take(&mut retained.stale_unit_chunks)
        .into_iter()
        .filter(|idx| !dirty_chunks.contains(idx))
        .collect();
    if !other_stale.is_empty() {
        let _ = relower_dirty_chunks(
            retained,
            &other_stale,
            surface.css_w,
            surface.css_h,
            dpr,
            background,
            glyph_text,
        )?;
    }
    let diffs = relower_dirty_chunks(
        retained,
        dirty_chunks,
        surface.css_w,
        surface.css_h,
        dpr,
        background,
        glyph_text,
    )?;
    prev.doc_units = None;
    composite_dirty_chunks_in_place(
        &mut prev.image,
        scene_scroll,
        dpr,
        background,
        &retained.chunks,
        &diffs,
        extra_dirty,
    )
}

fn relower_dirty_chunks(
    retained: &mut RetainedPaintScene,
    dirty_chunks: &[usize],
    css_w: u32,
    css_h: u32,
    dpr: f64,
    background: LinearColor,
    glyph_text: &mut ShellGlyphText,
) -> Result<Vec<DirtyChunkDiff>, String> {
    let mut diffs = Vec::with_capacity(dirty_chunks.len());
    for &chunk_idx in dirty_chunks {
        let Some(chunk) = retained.chunks.get_mut(chunk_idx) else {
            continue;
        };
        let replacement = lower_item_slice_to_units(
            &retained.display_list.items[chunk.item_start..chunk.item_end],
            &retained.properties,
            css_w,
            css_h,
            dpr,
            background,
            glyph_text,
            &mut retained.decoration_cache,
        )?;
        let old_units = std::mem::replace(&mut chunk.units, replacement);
        diffs.push(DirtyChunkDiff {
            chunk_idx,
            old_units,
        });
    }
    Ok(diffs)
}

fn tree_has_fixed_or_sticky(fragment: &Fragment, styles: &StyleMap) -> bool {
    if let Some(node) = fragment.node
        && let Some(style) = styles.style(node)
        && matches!(
            style.get("position"),
            Some(PropertyValue::Keyword(kw)) if kw == "fixed" || kw == "sticky"
        )
    {
        return true;
    }
    fragment
        .children
        .iter()
        .any(|child| tree_has_fixed_or_sticky(child, styles))
}

fn rasterize_full_fallback(
    doc_units: &[SceneUnit],
    scene_scroll: (i32, i32),
    dpr: f64,
    dev_w: u32,
    dev_h: u32,
    background: LinearColor,
    reason: FallbackReason,
) -> Result<CompositeResult, String> {
    let full = PixelRect::new(0, 0, dev_w, dev_h);
    let image =
        rasterize_viewport_rect(doc_units, scene_scroll, dpr, dev_w, dev_h, full, background)?;
    Ok(CompositeResult {
        image,
        dirty_rects: vec![full.to_damage_rect()],
        dirty_pixels: full.area(),
        blitted: false,
        path: RenderPath::FullFallback(reason),
    })
}

/// Viewport-space input/output footprints and paint-order key for one
/// `BackdropFilter` unit (Spec: Filter Effects Level 2 §2).
#[derive(Debug, Clone, Copy)]
struct BackdropRegion {
    /// Viewport pixels sampled by the backdrop blur (border-box + blur halo).
    input_rect: PixelRect,
    /// Viewport pixels written by the backdrop filter (clipped to border-box).
    output_rect: PixelRect,
    /// Lexicographical paint-order key `(chunk_idx, local_unit_idx)`.
    paint_order: (usize, usize),
}

#[derive(Debug, Clone, Copy)]
struct DirtyEntry {
    rect: PixelRect,
    paint_order: (usize, usize),
}

/// Collects viewport-space `BackdropRegion`s for every `BackdropFilter` unit.
/// Returns `false` if any backdrop-filter unit is unbounded (requiring honest
/// `FallbackReason::BackdropFilter`).
fn collect_backdrop_regions<'a>(
    units: impl IntoIterator<Item = ((usize, usize), &'a SceneUnit)>,
    origin_x: f32,
    origin_y: f32,
    dev_w: u32,
    dev_h: u32,
    out: &mut Vec<BackdropRegion>,
) -> bool {
    for (paint_order, unit) in units {
        if !unit.has_backdrop_filter {
            continue;
        }
        let Some(b) = unit.bounds else {
            return false;
        };
        let shifted = Rect {
            x0: b.x0 - origin_x,
            y0: b.y0 - origin_y,
            x1: b.x1 - origin_x,
            y1: b.y1 - origin_y,
        };
        let Some(output_rect) = PixelRect::from_device_rect(shifted, 0, dev_w, dev_h) else {
            continue;
        };
        let input_rect = PixelRect::from_device_rect(shifted, unit.backdrop_pad_px, dev_w, dev_h)
            .unwrap_or(output_rect);
        out.push(BackdropRegion {
            input_rect,
            output_rect,
            paint_order,
        });
    }
    true
}

/// Expands `dirty` to include any `BackdropFilter` region whose input pixels
/// behind it changed (on scroll, or by paint-order-aware fixpoint overlap with
/// a dirty unit painted at or before the backdrop).
///
/// Spec: Filter Effects Level 2 §2 — a `backdrop-filter` reads only content
/// painted behind the element and writes only inside the element's border box.
/// Changes strictly painted on top (`dirty.paint_order > backdrop.paint_order`)
/// do not alter the backdrop's input outside the changed child's own dirty rect.
fn expand_dirty_for_backdrops(
    dirty: &mut Vec<DirtyEntry>,
    backdrop_regions: &[BackdropRegion],
    scrolled: bool,
) {
    if backdrop_regions.is_empty() {
        return;
    }
    if scrolled {
        for &bf in backdrop_regions {
            dirty.push(DirtyEntry {
                rect: bf.output_rect,
                paint_order: bf.paint_order,
            });
        }
        return;
    }
    let mut included = vec![false; backdrop_regions.len()];
    loop {
        let mut added = false;
        for (idx, &bf) in backdrop_regions.iter().enumerate() {
            if !included[idx]
                && dirty.iter().any(|d| {
                    d.paint_order <= bf.paint_order && d.rect.touches_or_overlaps(bf.input_rect)
                })
            {
                included[idx] = true;
                dirty.push(DirtyEntry {
                    rect: bf.output_rect,
                    paint_order: bf.paint_order,
                });
                added = true;
            }
        }
        if !added {
            break;
        }
    }
}

fn composite_scroll_only(
    prev_image: &Image,
    prev_scroll: (i32, i32),
    new_scroll: (i32, i32),
    dpr: f64,
    background: LinearColor,
    doc_units: &[SceneUnit],
) -> Result<CompositeResult, String> {
    let dev_w = prev_image.width;
    let dev_h = prev_image.height;
    let (delta_x, delta_y) = scroll_delta_px(prev_scroll, new_scroll, dpr);
    let (origin_x, origin_y) = scroll_origin_px(new_scroll, dpr);
    let mut backdrop_regions = Vec::new();
    if !collect_backdrop_regions(
        doc_units.iter().enumerate().map(|(i, u)| ((0, i), u)),
        origin_x,
        origin_y,
        dev_w,
        dev_h,
        &mut backdrop_regions,
    ) {
        return rasterize_full_fallback(
            doc_units,
            new_scroll,
            dpr,
            dev_w,
            dev_h,
            background,
            FallbackReason::BackdropFilter,
        );
    }
    if delta_x.unsigned_abs() >= dev_w || delta_y.unsigned_abs() >= dev_h {
        return rasterize_full_fallback(
            doc_units,
            new_scroll,
            dpr,
            dev_w,
            dev_h,
            background,
            FallbackReason::LargeDirtyArea,
        );
    }

    let mut dirty: Vec<DirtyEntry> = exposed_scroll_strips(dev_w, dev_h, delta_x, delta_y)
        .into_iter()
        .map(|rect| DirtyEntry {
            rect,
            paint_order: (0, 0),
        })
        .collect();
    expand_dirty_for_backdrops(&mut dirty, &backdrop_regions, true);
    let merged = coalesce_dirty_rects(dirty.into_iter().map(|d| d.rect).collect());
    let total_dirty_area: usize = merged.iter().map(|r| r.area()).sum();
    let viewport_area = (dev_w as usize).saturating_mul(dev_h as usize).max(1);
    #[allow(clippy::cast_precision_loss)]
    if (total_dirty_area as f64) / (viewport_area as f64) >= FULL_REPAINT_AREA_RATIO {
        return rasterize_full_fallback(
            doc_units,
            new_scroll,
            dpr,
            dev_w,
            dev_h,
            background,
            FallbackReason::LargeDirtyArea,
        );
    }

    let mut pixels = vec![0_u8; prev_image.pixels.len()];
    blit_shifted_pixels(prev_image, &mut pixels, delta_x, delta_y);
    let mut damage_rects = Vec::with_capacity(merged.len());
    for rect in &merged {
        damage_rects.push(rect.to_damage_rect());
        let patch =
            rasterize_viewport_rect(doc_units, new_scroll, dpr, dev_w, dev_h, *rect, background)?;
        copy_patch_into(&mut pixels, dev_w, &patch, *rect);
    }
    let image = Image::new(dev_w, dev_h, pixels).map_err(|err| err.to_string())?;
    Ok(CompositeResult {
        image,
        dirty_rects: damage_rects,
        dirty_pixels: total_dirty_area,
        blitted: true,
        path: RenderPath::Incremental,
    })
}

fn composite_incremental(
    prev_image: &Image,
    prev_scroll: (i32, i32),
    prev_units: &[SceneUnit],
    new_scroll: (i32, i32),
    new_units: &[SceneUnit],
    dpr: f64,
    background: LinearColor,
) -> Result<CompositeResult, String> {
    let dev_w = prev_image.width;
    let dev_h = prev_image.height;
    let (delta_x, delta_y) = scroll_delta_px(prev_scroll, new_scroll, dpr);
    let (origin_x, origin_y) = scroll_origin_px(new_scroll, dpr);
    let prev_has_unbounded_backdrop = prev_units
        .iter()
        .any(|u| u.has_backdrop_filter && u.bounds.is_none());
    let mut backdrop_regions = Vec::new();
    if prev_has_unbounded_backdrop
        || !collect_backdrop_regions(
            new_units.iter().enumerate().map(|(i, u)| ((0, i), u)),
            origin_x,
            origin_y,
            dev_w,
            dev_h,
            &mut backdrop_regions,
        )
    {
        return rasterize_full_fallback(
            new_units,
            new_scroll,
            dpr,
            dev_w,
            dev_h,
            background,
            FallbackReason::BackdropFilter,
        );
    }
    if delta_x.unsigned_abs() >= dev_w || delta_y.unsigned_abs() >= dev_h {
        return rasterize_full_fallback(
            new_units,
            new_scroll,
            dpr,
            dev_w,
            dev_h,
            background,
            FallbackReason::LargeDirtyArea,
        );
    }

    let mut dirty: Vec<DirtyEntry> = exposed_scroll_strips(dev_w, dev_h, delta_x, delta_y)
        .into_iter()
        .map(|rect| DirtyEntry {
            rect,
            paint_order: (0, 0),
        })
        .collect();
    append_diff_dirty_rects(
        prev_units, new_units, 0, origin_x, origin_y, dev_w, dev_h, &mut dirty,
    );
    expand_dirty_for_backdrops(&mut dirty, &backdrop_regions, delta_x != 0 || delta_y != 0);
    let merged = coalesce_dirty_rects(dirty.into_iter().map(|d| d.rect).collect());
    if merged.is_empty() && delta_x == 0 && delta_y == 0 {
        return Ok(CompositeResult {
            image: prev_image.clone(),
            dirty_rects: Vec::new(),
            dirty_pixels: 0,
            blitted: true,
            path: RenderPath::NoOp,
        });
    }

    let total_dirty_area: usize = merged.iter().map(|r| r.area()).sum();
    let viewport_area = (dev_w as usize).saturating_mul(dev_h as usize).max(1);
    #[allow(clippy::cast_precision_loss)]
    if (total_dirty_area as f64) / (viewport_area as f64) >= FULL_REPAINT_AREA_RATIO {
        return rasterize_full_fallback(
            new_units,
            new_scroll,
            dpr,
            dev_w,
            dev_h,
            background,
            FallbackReason::LargeDirtyArea,
        );
    }

    let mut pixels = vec![0_u8; prev_image.pixels.len()];
    blit_shifted_pixels(prev_image, &mut pixels, delta_x, delta_y);
    let mut damage_rects = Vec::with_capacity(merged.len());
    for rect in &merged {
        damage_rects.push(rect.to_damage_rect());
        let patch =
            rasterize_viewport_rect(new_units, new_scroll, dpr, dev_w, dev_h, *rect, background)?;
        copy_patch_into(&mut pixels, dev_w, &patch, *rect);
    }
    let image = Image::new(dev_w, dev_h, pixels).map_err(|err| err.to_string())?;
    Ok(CompositeResult {
        image,
        dirty_rects: damage_rects,
        dirty_pixels: total_dirty_area,
        blitted: true,
        path: RenderPath::Incremental,
    })
}

fn rasterize_full_chunks_in_place(
    prev_image: &mut Image,
    chunks: &[LoweredChunk],
    scene_scroll: (i32, i32),
    dpr: f64,
    background: LinearColor,
    reason: FallbackReason,
) -> Result<CompositeMeta, String> {
    let full = PixelRect::new(0, 0, prev_image.width, prev_image.height);
    let all_units = chunks.iter().flat_map(|c| c.units.iter());
    *prev_image = rasterize_viewport_rect_units(
        all_units,
        scene_scroll,
        dpr,
        prev_image.width,
        prev_image.height,
        full,
        background,
    )?;
    Ok(CompositeMeta {
        dirty_rects: vec![full.to_damage_rect()],
        dirty_pixels: full.area(),
        blitted: false,
        path: RenderPath::FullFallback(reason),
    })
}

/// Fast in-place dirty patch composition for zero-scroll compositor animation
/// and `<canvas>` updates where only `diffs` chunks changed. Patches
/// `prev_image.pixels` in place without cloning the full framebuffer or
/// flattening unchanged chunks.
fn composite_dirty_chunks_in_place(
    prev_image: &mut Image,
    scene_scroll: (i32, i32),
    dpr: f64,
    background: LinearColor,
    chunks: &[LoweredChunk],
    diffs: &[DirtyChunkDiff],
    extra_dirty: Option<(usize, PixelRect)>,
) -> Result<CompositeMeta, String> {
    let dev_w = prev_image.width;
    let dev_h = prev_image.height;
    let (origin_x, origin_y) = scroll_origin_px(scene_scroll, dpr);
    let mut backdrop_regions = Vec::new();
    let all_units_with_order = chunks.iter().enumerate().flat_map(|(chunk_idx, chunk)| {
        chunk
            .units
            .iter()
            .enumerate()
            .map(move |(unit_idx, unit)| ((chunk_idx, unit_idx), unit))
    });
    if !collect_backdrop_regions(
        all_units_with_order,
        origin_x,
        origin_y,
        dev_w,
        dev_h,
        &mut backdrop_regions,
    ) {
        return rasterize_full_chunks_in_place(
            prev_image,
            chunks,
            scene_scroll,
            dpr,
            background,
            FallbackReason::BackdropFilter,
        );
    }

    let mut dirty = Vec::new();
    if let Some((chunk_idx, rect)) = extra_dirty {
        dirty.push(DirtyEntry {
            rect,
            paint_order: (chunk_idx, 0),
        });
    }
    for diff in diffs {
        let Some(chunk) = chunks.get(diff.chunk_idx) else {
            continue;
        };
        append_diff_dirty_rects(
            &diff.old_units,
            &chunk.units,
            diff.chunk_idx,
            origin_x,
            origin_y,
            dev_w,
            dev_h,
            &mut dirty,
        );
    }
    expand_dirty_for_backdrops(&mut dirty, &backdrop_regions, false);
    let merged = coalesce_dirty_rects(dirty.into_iter().map(|d| d.rect).collect());
    if merged.is_empty() {
        return Ok(CompositeMeta {
            dirty_rects: Vec::new(),
            dirty_pixels: 0,
            blitted: true,
            path: RenderPath::NoOp,
        });
    }

    let total_dirty_area: usize = merged.iter().map(|r| r.area()).sum();
    let viewport_area = (dev_w as usize).saturating_mul(dev_h as usize).max(1);
    #[allow(clippy::cast_precision_loss)]
    if (total_dirty_area as f64) / (viewport_area as f64) >= FULL_REPAINT_AREA_RATIO {
        return rasterize_full_chunks_in_place(
            prev_image,
            chunks,
            scene_scroll,
            dpr,
            background,
            FallbackReason::LargeDirtyArea,
        );
    }

    let mut damage_rects = Vec::with_capacity(merged.len());
    for rect in &merged {
        damage_rects.push(rect.to_damage_rect());
        let all_units = chunks.iter().flat_map(|c| c.units.iter());
        let patch = rasterize_viewport_rect_units(
            all_units,
            scene_scroll,
            dpr,
            dev_w,
            dev_h,
            *rect,
            background,
        )?;
        copy_patch_into(&mut prev_image.pixels, dev_w, &patch, *rect);
    }
    Ok(CompositeMeta {
        dirty_rects: damage_rects,
        dirty_pixels: total_dirty_area,
        blitted: true,
        path: RenderPath::Incremental,
    })
}

#[allow(clippy::cast_possible_truncation)]
fn scroll_origin_px(scroll: (i32, i32), dpr: f64) -> (f32, f32) {
    (
        (f64::from(scroll.0) * dpr) as f32,
        (f64::from(scroll.1) * dpr) as f32,
    )
}

#[allow(clippy::cast_possible_truncation)]
fn scroll_delta_px(prev_scroll: (i32, i32), new_scroll: (i32, i32), dpr: f64) -> (i32, i32) {
    let dx = (f64::from(new_scroll.0) * dpr).round() - (f64::from(prev_scroll.0) * dpr).round();
    let dy = (f64::from(new_scroll.1) * dpr).round() - (f64::from(prev_scroll.1) * dpr).round();
    (dx as i32, dy as i32)
}

/// Copies overlapping pixels from `prev` shifted by `(-delta_x, -delta_y)` into `dst`.
fn blit_shifted_pixels(prev: &Image, dst: &mut [u8], delta_x: i32, delta_y: i32) {
    let w = prev.width as usize;
    let h = prev.height as usize;
    if delta_x == 0 && delta_y == 0 {
        dst.copy_from_slice(&prev.pixels);
        return;
    }
    let row_bytes = w.saturating_mul(4);
    let abs_x = delta_x.unsigned_abs() as usize;
    let abs_y = delta_y.unsigned_abs() as usize;
    let src_col = if delta_x > 0 { abs_x } else { 0 };
    let dst_col = if delta_x < 0 { abs_x } else { 0 };
    let copy_w = w.saturating_sub(abs_x);
    let src_row = if delta_y > 0 { abs_y } else { 0 };
    let dst_row = if delta_y < 0 { abs_y } else { 0 };
    let copy_h = h.saturating_sub(abs_y);
    if copy_w == 0 || copy_h == 0 {
        return;
    }
    let copy_bytes = copy_w.saturating_mul(4);
    if delta_x == 0 {
        let src_start = src_row * row_bytes;
        let dst_start = dst_row * row_bytes;
        let total = copy_h * row_bytes;
        dst[dst_start..dst_start + total]
            .copy_from_slice(&prev.pixels[src_start..src_start + total]);
        return;
    }
    for row in 0..copy_h {
        let src_off = (src_row + row) * row_bytes + src_col * 4;
        let dst_off = (dst_row + row) * row_bytes + dst_col * 4;
        dst[dst_off..dst_off + copy_bytes]
            .copy_from_slice(&prev.pixels[src_off..src_off + copy_bytes]);
    }
}

/// Returns the newly exposed viewport strip rectangles after scrolling by `(delta_x, delta_y)`.
fn exposed_scroll_strips(dev_w: u32, dev_h: u32, delta_x: i32, delta_y: i32) -> Vec<PixelRect> {
    let mut rects = Vec::new();
    let abs_y = delta_y.unsigned_abs().min(dev_h);
    if delta_y > 0 {
        rects.push(PixelRect::new(0, dev_h - abs_y, dev_w, dev_h));
    } else if delta_y < 0 {
        rects.push(PixelRect::new(0, 0, dev_w, abs_y));
    }
    let inner_top = if delta_y < 0 { abs_y } else { 0 };
    let inner_bottom = if delta_y > 0 {
        dev_h.saturating_sub(abs_y)
    } else {
        dev_h
    };
    if inner_bottom > inner_top {
        let abs_x = delta_x.unsigned_abs().min(dev_w);
        if delta_x > 0 {
            rects.push(PixelRect::new(
                dev_w - abs_x,
                inner_top,
                dev_w,
                inner_bottom,
            ));
        } else if delta_x < 0 {
            rects.push(PixelRect::new(0, inner_top, abs_x, inner_bottom));
        }
    }
    rects
}

/// Diffs two ordered top-level `SceneUnit` slices using common prefix/suffix
/// matching and projects every changed/added/removed unit's bounds into
/// viewport device pixels tagged with its paint-order key `(chunk_idx, idx)`.
#[allow(clippy::too_many_arguments)]
fn append_diff_dirty_rects(
    old_units: &[SceneUnit],
    new_units: &[SceneUnit],
    chunk_idx: usize,
    origin_x: f32,
    origin_y: f32,
    dev_w: u32,
    dev_h: u32,
    out: &mut Vec<DirtyEntry>,
) {
    let min_len = old_units.len().min(new_units.len());
    let mut prefix = 0usize;
    while prefix < min_len && old_units[prefix] == new_units[prefix] {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < (min_len - prefix)
        && old_units[old_units.len() - 1 - suffix] == new_units[new_units.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let push_unit = |idx: usize, unit: &SceneUnit, out: &mut Vec<DirtyEntry>| {
        if let Some(b) = unit.bounds {
            let shifted = Rect {
                x0: b.x0 - origin_x,
                y0: b.y0 - origin_y,
                x1: b.x1 - origin_x,
                y1: b.y1 - origin_y,
            };
            if let Some(pr) = PixelRect::from_device_rect(shifted, unit.paint_pad_px, dev_w, dev_h)
            {
                out.push(DirtyEntry {
                    rect: pr,
                    paint_order: (chunk_idx, idx),
                });
            }
        }
    };

    // Every removed/replaced old unit sat strictly after `new_units[..prefix]`
    // and at or before `new_units[prefix..]`, so tag it at `(chunk_idx, prefix)`
    // in `new_units`'s paint-order coordinate space (preserving soundness even
    // when 2+ units are removed before a matched suffix containing a backdrop).
    for unit in &old_units[prefix..old_units.len() - suffix] {
        push_unit(prefix, unit, out);
    }
    for (offset, unit) in new_units[prefix..new_units.len() - suffix]
        .iter()
        .enumerate()
    {
        push_unit(prefix + offset, unit, out);
    }
}

/// Coalesces overlapping or adjacent dirty rectangles into a minimal disjoint set.
fn coalesce_dirty_rects(rects: Vec<PixelRect>) -> Vec<PixelRect> {
    let mut merged: Vec<PixelRect> = Vec::new();
    for rect in rects {
        if rect.is_empty() {
            continue;
        }
        let mut current = rect;
        while let Some(pos) = merged
            .iter()
            .position(|existing| existing.touches_or_overlaps(current))
        {
            let other = merged.swap_remove(pos);
            current = current.union(other);
        }
        merged.push(current);
    }
    merged
}

/// Copies a rasterized sub-rectangle `patch` into `dst` at `rect`.
fn copy_patch_into(dst: &mut [u8], dst_w: u32, patch: &Image, rect: PixelRect) {
    let pw = rect.width() as usize;
    let ph = rect.height() as usize;
    if pw == 0 || ph == 0 || patch.width != rect.width() || patch.height != rect.height() {
        return;
    }
    let dst_row_bytes = (dst_w as usize).saturating_mul(4);
    let src_row_bytes = pw.saturating_mul(4);
    let dst_x_off = (rect.x0 as usize).saturating_mul(4);
    for row in 0..ph {
        let src_off = row * src_row_bytes;
        let dst_off = ((rect.y0 as usize) + row) * dst_row_bytes + dst_x_off;
        dst[dst_off..dst_off + src_row_bytes]
            .copy_from_slice(&patch.pixels[src_off..src_off + src_row_bytes]);
    }
}

/// Rasterizes ONLY the viewport rectangle `target` from document-space
/// `doc_units` scrolled by `scroll`, culling every non-intersecting unit and
/// preserving exact blur spread at dirty-rect boundaries.
fn rasterize_viewport_rect(
    doc_units: &[SceneUnit],
    scroll: (i32, i32),
    dpr: f64,
    dev_w: u32,
    dev_h: u32,
    target: PixelRect,
    background: LinearColor,
) -> Result<Image, String> {
    rasterize_viewport_rect_units(
        doc_units.iter(),
        scroll,
        dpr,
        dev_w,
        dev_h,
        target,
        background,
    )
}

fn rasterize_viewport_rect_units<'a, I>(
    doc_units: I,
    scroll: (i32, i32),
    dpr: f64,
    dev_w: u32,
    dev_h: u32,
    target: PixelRect,
    background: LinearColor,
) -> Result<Image, String>
where
    I: Iterator<Item = &'a SceneUnit> + Clone,
{
    let (origin_x, origin_y) = scroll_origin_px(scroll, dpr);
    let doc_target = Rect {
        x0: origin_x + f32_from_u32(target.x0),
        y0: origin_y + f32_from_u32(target.y0),
        x1: origin_x + f32_from_u32(target.x1),
        y1: origin_y + f32_from_u32(target.y1),
    };

    // Determine whether any intersecting unit carries a Gaussian blur layer or
    // backdrop-filter so we pad the local raster surface (clamped to the
    // viewport edges so edge sampling matches full-viewport rasterization) and
    // crop back cleanly.
    let mut blur_pad = 0u32;
    for unit in doc_units.clone() {
        if unit_intersects(unit, doc_target) {
            blur_pad = blur_pad.max(unit.paint_pad_px).max(unit.backdrop_pad_px);
        }
    }

    let pad_left = target.x0.saturating_sub(blur_pad);
    let pad_top = target.y0.saturating_sub(blur_pad);
    let pad_right = target.x1.saturating_add(blur_pad).min(dev_w);
    let pad_bottom = target.y1.saturating_add(blur_pad).min(dev_h);
    let padded_w = pad_right.saturating_sub(pad_left);
    let padded_h = pad_bottom.saturating_sub(pad_top);

    let shift_x = -(origin_x + f32_from_u32(pad_left));
    let shift_y = -(origin_y + f32_from_u32(pad_top));
    let padded_doc_target = Rect {
        x0: origin_x + f32_from_u32(pad_left),
        y0: origin_y + f32_from_u32(pad_top),
        x1: origin_x + f32_from_u32(pad_right),
        y1: origin_y + f32_from_u32(pad_bottom),
    };

    let mut commands = Vec::new();
    for unit in doc_units {
        if !unit_intersects(unit, padded_doc_target) {
            continue;
        }
        for cmd in &unit.commands {
            commands.push(translate_command(cmd, shift_x, shift_y));
        }
    }

    let scene = DisplayScene::new(padded_w, padded_h, background, commands)
        .map_err(|err| err.to_string())?;
    let rasterized = FastCpuRasterizer::new()
        .rasterize(&scene)
        .map_err(|err| err.to_string())?;

    if pad_left == target.x0
        && pad_top == target.y0
        && padded_w == target.width()
        && padded_h == target.height()
    {
        return Ok(rasterized);
    }

    // Crop the exact `target` region back out of the blur-padded render.
    let crop_x = (target.x0 - pad_left) as usize;
    let crop_y = (target.y0 - pad_top) as usize;
    let out_w = target.width() as usize;
    let out_h = target.height() as usize;
    let src_stride = (padded_w as usize).saturating_mul(4);
    let dst_stride = out_w.saturating_mul(4);
    let mut cropped = vec![0_u8; dst_stride.saturating_mul(out_h)];
    for row in 0..out_h {
        let src_off = (crop_y + row) * src_stride + crop_x * 4;
        let dst_off = row * dst_stride;
        cropped[dst_off..dst_off + dst_stride]
            .copy_from_slice(&rasterized.pixels[src_off..src_off + dst_stride]);
    }
    Image::new(target.width(), target.height(), cropped).map_err(|err| err.to_string())
}

fn rasterize_viewport_rect_sprite_units<'a, I>(
    doc_units: I,
    scroll: (i32, i32),
    dpr: f64,
    dev_w: u32,
    dev_h: u32,
    target: PixelRect,
    background: LinearColor,
) -> Result<SrgbSpriteSurface, String>
where
    I: Iterator<Item = &'a SceneUnit> + Clone,
{
    let (origin_x, origin_y) = scroll_origin_px(scroll, dpr);
    let doc_target = Rect {
        x0: origin_x + f32_from_u32(target.x0),
        y0: origin_y + f32_from_u32(target.y0),
        x1: origin_x + f32_from_u32(target.x1),
        y1: origin_y + f32_from_u32(target.y1),
    };

    let mut blur_pad = 0u32;
    for unit in doc_units.clone() {
        if unit_intersects(unit, doc_target) {
            blur_pad = blur_pad.max(unit.paint_pad_px).max(unit.backdrop_pad_px);
        }
    }

    let pad_left = target.x0.saturating_sub(blur_pad);
    let pad_top = target.y0.saturating_sub(blur_pad);
    let pad_right = target.x1.saturating_add(blur_pad).min(dev_w);
    let pad_bottom = target.y1.saturating_add(blur_pad).min(dev_h);
    let padded_w = pad_right.saturating_sub(pad_left);
    let padded_h = pad_bottom.saturating_sub(pad_top);

    let shift_x = -(origin_x + f32_from_u32(pad_left));
    let shift_y = -(origin_y + f32_from_u32(pad_top));
    let padded_doc_target = Rect {
        x0: origin_x + f32_from_u32(pad_left),
        y0: origin_y + f32_from_u32(pad_top),
        x1: origin_x + f32_from_u32(pad_right),
        y1: origin_y + f32_from_u32(pad_bottom),
    };

    let mut commands = Vec::new();
    for unit in doc_units {
        if !unit_intersects(unit, padded_doc_target) {
            continue;
        }
        for cmd in &unit.commands {
            commands.push(translate_command(cmd, shift_x, shift_y));
        }
    }

    let scene = DisplayScene::new(padded_w, padded_h, background, commands)
        .map_err(|err| err.to_string())?;
    let rasterized = FastCpuRasterizer::new()
        .rasterize_sprite_surface(&scene)
        .map_err(|err| err.to_string())?;

    if pad_left == target.x0
        && pad_top == target.y0
        && padded_w == target.width()
        && padded_h == target.height()
    {
        return Ok(rasterized);
    }

    rasterized
        .crop(
            target.x0 - pad_left,
            target.y0 - pad_top,
            target.width(),
            target.height(),
        )
        .map_err(|err| err.to_string())
}

/// Returns whether `unit` can paint any pixel inside `target`.
///
/// Spec: Filter Effects Level 2 §2 — a `backdrop-filter` reads from a blur
/// halo (`backdrop_pad_px`) but only writes inside its own border box, so
/// `unit_intersects` inflates strictly by outward layer-blur bleed
/// (`paint_pad_px`), never by `backdrop_pad_px`.
fn unit_intersects(unit: &SceneUnit, target: Rect) -> bool {
    let Some(b) = unit.bounds else {
        return false;
    };
    let pad = f32_from_u32(unit.paint_pad_px);
    (b.x1 + pad) > target.x0
        && (b.x0 - pad) < target.x1
        && (b.y1 + pad) > target.y0
        && (b.y0 - pad) < target.y1
}

/// Groups a flat lowered command stream into balanced top-level `SceneUnit`s.
fn group_scene_units(commands: &[DisplayCommand]) -> Vec<SceneUnit> {
    let mut units = Vec::with_capacity(commands.len());
    let mut i = 0usize;
    while i < commands.len() {
        let is_open = matches!(
            commands[i],
            DisplayCommand::BeginLayer
                | DisplayCommand::BeginClipLayer
                | DisplayCommand::BeginAlphaMask
        );
        if !is_open {
            let bounds = command_bounds(&commands[i]);
            let has_backdrop_filter = matches!(commands[i], DisplayCommand::BackdropFilter { .. });
            let backdrop_pad_px = command_blur_pad(&commands[i]);
            units.push(SceneUnit {
                commands: vec![commands[i].clone()],
                bounds,
                paint_pad_px: 0,
                backdrop_pad_px,
                has_backdrop_filter,
            });
            i += 1;
            continue;
        }
        let start = i;
        let mut depth = 0usize;
        let mut bounds: Option<Rect> = None;
        let mut paint_pad_px = 0u32;
        let mut backdrop_pad_px = 0u32;
        let mut has_backdrop_filter = false;
        while i < commands.len() {
            match &commands[i] {
                DisplayCommand::BeginLayer
                | DisplayCommand::BeginClipLayer
                | DisplayCommand::BeginAlphaMask => depth += 1,
                DisplayCommand::EndLayer { filter, .. }
                | DisplayCommand::EndBlendLayer { filter, .. } => {
                    paint_pad_px = paint_pad_px.max(filter_blur_pad(*filter));
                    depth = depth.saturating_sub(1);
                }
                DisplayCommand::EndClipLayer { path, clip, .. } => {
                    if let Some(cb) = path
                        .control_bounds()
                        .and_then(|r| intersect_opt_rect(r, *clip))
                    {
                        bounds = union_opt_rect(bounds, Some(cb));
                    }
                    depth = depth.saturating_sub(1);
                }
                DisplayCommand::EndAlphaMask => {
                    depth = depth.saturating_sub(1);
                }
                other @ (DisplayCommand::SolidRect { .. }
                | DisplayCommand::TextLines { .. }
                | DisplayCommand::LinearGradientRect { .. }
                | DisplayCommand::FillPath { .. }
                | DisplayCommand::FillGradient { .. }
                | DisplayCommand::BackdropFilter { .. }
                | DisplayCommand::GlyphRun { .. }
                | DisplayCommand::Image { .. }
                | DisplayCommand::RepeatedImage { .. }) => {
                    if matches!(other, DisplayCommand::BackdropFilter { .. }) {
                        has_backdrop_filter = true;
                        backdrop_pad_px = backdrop_pad_px.max(command_blur_pad(other));
                    } else {
                        paint_pad_px = paint_pad_px.max(command_blur_pad(other));
                    }
                    bounds = union_opt_rect(bounds, command_bounds(other));
                }
            }
            i += 1;
            if depth == 0 {
                break;
            }
        }
        units.push(SceneUnit {
            commands: commands[start..i].to_vec(),
            bounds,
            paint_pad_px,
            backdrop_pad_px,
            has_backdrop_filter,
        });
    }
    units
}

fn filter_blur_pad(filter: LayerFilter) -> u32 {
    match filter {
        LayerFilter::Blur { radius } if radius.is_finite() && radius > 0.0 => {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let pad = (radius * 3.0).ceil() as u32;
            pad.saturating_add(1)
        }
        LayerFilter::DropShadow { dx, dy, blur, .. } => {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let blur_pad = if blur.is_finite() && blur > 0.0 {
                (blur * 3.0).ceil() as u32
            } else {
                0
            };
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let off_pad = dx.abs().max(dy.abs()).ceil().max(0.0) as u32;
            blur_pad.saturating_add(off_pad).saturating_add(1)
        }
        _ => 0,
    }
}

fn command_blur_pad(cmd: &DisplayCommand) -> u32 {
    match cmd {
        DisplayCommand::BackdropFilter { filters, .. } => filters
            .iter()
            .map(|f| filter_blur_pad(*f))
            .max()
            .unwrap_or(0),
        DisplayCommand::EndLayer { filter, .. } | DisplayCommand::EndBlendLayer { filter, .. } => {
            filter_blur_pad(*filter)
        }
        DisplayCommand::SolidRect { .. }
        | DisplayCommand::TextLines { .. }
        | DisplayCommand::LinearGradientRect { .. }
        | DisplayCommand::FillPath { .. }
        | DisplayCommand::FillGradient { .. }
        | DisplayCommand::GlyphRun { .. }
        | DisplayCommand::Image { .. }
        | DisplayCommand::RepeatedImage { .. }
        | DisplayCommand::BeginLayer
        | DisplayCommand::BeginClipLayer
        | DisplayCommand::EndClipLayer { .. }
        | DisplayCommand::BeginAlphaMask
        | DisplayCommand::EndAlphaMask => 0,
    }
}

fn command_bounds(cmd: &DisplayCommand) -> Option<Rect> {
    match cmd {
        DisplayCommand::TextLines { lines, span, clip } => lines
            .bounds(span)
            .and_then(|r| intersect_opt_rect(r, *clip)),
        DisplayCommand::SolidRect { rect, clip, .. }
        | DisplayCommand::LinearGradientRect { rect, clip, .. }
        | DisplayCommand::BackdropFilter { rect, clip, .. }
        | DisplayCommand::Image { rect, clip, .. }
        | DisplayCommand::RepeatedImage { rect, clip, .. } => intersect_opt_rect(*rect, *clip),
        DisplayCommand::FillPath { path, clip, .. }
        | DisplayCommand::FillGradient { path, clip, .. }
        | DisplayCommand::EndClipLayer { path, clip, .. } => path
            .control_bounds()
            .and_then(|r| intersect_opt_rect(r, *clip)),
        DisplayCommand::GlyphRun { glyphs, clip, .. } => {
            let mut acc: Option<Rect> = None;
            for g in glyphs {
                if g.mask.width == 0 || g.mask.height == 0 {
                    continue;
                }
                let x0 = g.x + f32_from_i32(g.mask.left);
                let y0 = g.y + f32_from_i32(g.mask.top);
                let r = Rect {
                    x0,
                    y0,
                    x1: x0 + f32_from_u32(g.mask.width),
                    y1: y0 + f32_from_u32(g.mask.height),
                };
                acc = union_opt_rect(acc, Some(r));
            }
            acc.and_then(|r| intersect_opt_rect(r, *clip))
        }
        DisplayCommand::BeginLayer
        | DisplayCommand::EndLayer { .. }
        | DisplayCommand::EndBlendLayer { .. }
        | DisplayCommand::BeginClipLayer
        | DisplayCommand::BeginAlphaMask
        | DisplayCommand::EndAlphaMask => None,
    }
}

fn translate_gradient_kind(kind: GradientKind, dx: f32, dy: f32) -> GradientKind {
    match kind {
        GradientKind::Linear { x0, y0, x1, y1 } => GradientKind::Linear {
            x0: x0 + dx,
            y0: y0 + dy,
            x1: x1 + dx,
            y1: y1 + dy,
        },
        GradientKind::Radial { cx, cy, rx, ry } => GradientKind::Radial {
            cx: cx + dx,
            cy: cy + dy,
            rx,
            ry,
        },
        GradientKind::Conic { cx, cy, angle_rad } => GradientKind::Conic {
            cx: cx + dx,
            cy: cy + dy,
            angle_rad,
        },
    }
}

fn shift_rect_by(r: Rect, dx: f32, dy: f32) -> Rect {
    Rect {
        x0: r.x0 + dx,
        y0: r.y0 + dy,
        x1: r.x1 + dx,
        y1: r.y1 + dy,
    }
}

/// Moves one command by a device-pixel offset. The match names every command,
/// so a new one cannot keep its document coordinates by omission.
#[allow(clippy::too_many_lines)]
fn translate_command(cmd: &DisplayCommand, dx: f32, dy: f32) -> DisplayCommand {
    if dx == 0.0 && dy == 0.0 {
        return cmd.clone();
    }
    let shift = AffineTransform::translation(dx, dy);
    let shift_clip = |clip: Option<Rect>| clip.map(|r| shift_rect_by(r, dx, dy));
    match cmd {
        DisplayCommand::SolidRect { rect, color, clip } => DisplayCommand::SolidRect {
            rect: shift_rect_by(*rect, dx, dy),
            color: *color,
            clip: shift_clip(*clip),
        },
        DisplayCommand::LinearGradientRect {
            rect,
            gradient,
            clip,
        } => DisplayCommand::LinearGradientRect {
            rect: shift_rect_by(*rect, dx, dy),
            gradient: LinearGradient {
                x0: gradient.x0 + dx,
                y0: gradient.y0 + dy,
                x1: gradient.x1 + dx,
                y1: gradient.y1 + dy,
                ..*gradient
            },
            clip: shift_clip(*clip),
        },
        DisplayCommand::FillPath {
            path,
            fill_rule,
            color,
            clip,
        } => DisplayCommand::FillPath {
            path: path.transformed(shift),
            fill_rule: *fill_rule,
            color: *color,
            clip: shift_clip(*clip),
        },
        DisplayCommand::FillGradient {
            path,
            fill_rule,
            kind,
            stops,
            repeating,
            space,
            clip,
        } => DisplayCommand::FillGradient {
            path: path.transformed(shift),
            fill_rule: *fill_rule,
            kind: translate_gradient_kind(*kind, dx, dy),
            stops: stops.clone(),
            repeating: *repeating,
            space: *space,
            clip: shift_clip(*clip),
        },
        DisplayCommand::TextLines { lines, span, clip } => DisplayCommand::TextLines {
            lines: Arc::clone(lines),
            span: span.translated(dx, dy),
            clip: shift_clip(*clip),
        },
        DisplayCommand::BackdropFilter {
            rect,
            mask,
            filters,
            clip,
        } => DisplayCommand::BackdropFilter {
            rect: shift_rect_by(*rect, dx, dy),
            mask: mask.as_ref().map(|p| p.transformed(shift)),
            filters: filters.clone(),
            clip: shift_clip(*clip),
        },
        DisplayCommand::GlyphRun {
            glyphs,
            color,
            clip,
        } => DisplayCommand::GlyphRun {
            glyphs: glyphs
                .iter()
                .map(|g| ae_raster::GlyphPlacement {
                    mask: Arc::clone(&g.mask),
                    x: g.x + dx,
                    y: g.y + dy,
                })
                .collect(),
            color: *color,
            clip: shift_clip(*clip),
        },
        DisplayCommand::Image {
            rect,
            image,
            opacity,
            clip,
        } => DisplayCommand::Image {
            rect: shift_rect_by(*rect, dx, dy),
            image: Arc::clone(image),
            opacity: *opacity,
            clip: shift_clip(*clip),
        },
        DisplayCommand::RepeatedImage {
            rect,
            tile,
            image,
            opacity,
            clip,
        } => DisplayCommand::RepeatedImage {
            rect: shift_rect_by(*rect, dx, dy),
            tile: shift_rect_by(*tile, dx, dy),
            image: Arc::clone(image),
            opacity: *opacity,
            clip: shift_clip(*clip),
        },
        DisplayCommand::EndClipLayer {
            path,
            fill_rule,
            clip,
        } => DisplayCommand::EndClipLayer {
            path: path.transformed(shift),
            fill_rule: *fill_rule,
            clip: shift_clip(*clip),
        },
        DisplayCommand::BeginLayer
        | DisplayCommand::EndLayer { .. }
        | DisplayCommand::EndBlendLayer { .. }
        | DisplayCommand::BeginClipLayer
        | DisplayCommand::BeginAlphaMask
        | DisplayCommand::EndAlphaMask => cmd.clone(),
    }
}

// ---------------------------------------------------------------------------
// Exact geometric rounded-rectangle decomposition
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct RoundedRectContour {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    r_left: f32,
    r_right: f32,
    r_top: f32,
    r_bottom: f32,
    clockwise: bool,
}

/// Decomposes an axis-aligned solid rounded-rect or two-contour hollow
/// rounded-rect border `FillPath` into exact disjoint integer-bounded
/// `SolidRect` fills plus 4 corner-clipped `FillPath`s.
///
/// Any path that does not strictly match an axis-aligned rounded rectangle
/// (or hollow rounded border) is emitted unchanged.
pub(crate) fn optimize_command(cmd: DisplayCommand, out: &mut Vec<DisplayCommand>) {
    let DisplayCommand::FillPath {
        ref path,
        fill_rule,
        color,
        clip,
    } = cmd
    else {
        out.push(cmd);
        return;
    };
    if color.a <= 0.0 {
        return;
    }
    let subpaths = split_subpaths(path.commands());
    match subpaths.as_slice() {
        [single] => {
            if let Some(rr) = recognize_rounded_rect(single)
                && emit_solid_rounded_rect(rr, path, fill_rule, color, clip, out)
            {
                return;
            }
        }
        [first, second] => {
            if let (Some(outer), Some(inner)) = (
                recognize_rounded_rect(first),
                recognize_rounded_rect(second),
            ) && outer.clockwise != inner.clockwise
                && emit_hollow_rounded_border(outer, inner, path, fill_rule, color, clip, out)
            {
                return;
            }
        }
        _ => {}
    }
    out.push(cmd);
}

fn split_subpaths(cmds: &[PathCommand]) -> Vec<&[PathCommand]> {
    let mut subpaths = Vec::new();
    let mut start = 0usize;
    for (idx, cmd) in cmds.iter().enumerate() {
        if matches!(cmd, PathCommand::Close) {
            subpaths.push(&cmds[start..=idx]);
            start = idx + 1;
        }
    }
    if start < cmds.len() {
        subpaths.push(&cmds[start..]);
    }
    subpaths
}

/// Strictly recognizes a 10-command axis-aligned rounded rectangle subpath
/// matching `ae-paint`'s `rounded_rect_path` (either CW or CCW).
fn recognize_rounded_rect(cmds: &[PathCommand]) -> Option<RoundedRectContour> {
    if cmds.len() != 10 || !matches!(cmds[9], PathCommand::Close) {
        return None;
    }
    let PathCommand::MoveTo(p0) = cmds[0] else {
        return None;
    };

    // Clockwise order:
    // 0: MoveTo(x0+tlx, y0)
    // 1: LineTo(x1-trx, y0)       [top edge]
    // 2: CubicTo(..., (x1, y0+try))
    // 3: LineTo(x1, y1-bry)       [right edge]
    // 4: CubicTo(..., (x1-brx, y1))
    // 5: LineTo(x0+blx, y1)       [bottom edge]
    // 6: CubicTo(..., (x0, y1-bly))
    // 7: LineTo(x0, y0+tly)       [left edge]
    // 8: CubicTo(..., (x0+tlx, y0))
    if let (
        PathCommand::LineTo(top_r),
        PathCommand::CubicTo {
            control1: tr_c1,
            control2: tr_c2,
            end: right_t,
        },
        PathCommand::LineTo(right_b),
        PathCommand::CubicTo {
            control1: br_c1,
            control2: br_c2,
            end: bot_r,
        },
        PathCommand::LineTo(bot_l),
        PathCommand::CubicTo {
            control1: bl_c1,
            control2: bl_c2,
            end: left_b,
        },
        PathCommand::LineTo(left_t),
        PathCommand::CubicTo {
            control1: tl_c1,
            control2: tl_c2,
            end: top_l_end,
        },
    ) = (
        cmds[1], cmds[2], cmds[3], cmds[4], cmds[5], cmds[6], cmds[7], cmds[8],
    ) {
        return validate_rounded_rect_geometry(
            p0,
            top_r,
            right_t,
            right_b,
            bot_r,
            bot_l,
            left_b,
            left_t,
            top_l_end,
            (tr_c1, tr_c2),
            (br_c1, br_c2),
            (bl_c1, bl_c2),
            (tl_c1, tl_c2),
            true,
        );
    }

    // Counter-clockwise order:
    // 0: MoveTo(x0+tlx, y0)
    // 1: CubicTo(..., (x0, y0+tly))
    // 2: LineTo(x0, y1-bly)
    // 3: CubicTo(..., (x0+blx, y1))
    // 4: LineTo(x1-brx, y1)
    // 5: CubicTo(..., (x1, y1-bry))
    // 6: LineTo(x1, y0+try)
    // 7: CubicTo(..., (x1-trx, y0))
    // 8: LineTo(x0+tlx, y0)
    if let (
        PathCommand::CubicTo {
            control1: tl_c2,
            control2: tl_c1,
            end: left_t,
        },
        PathCommand::LineTo(left_b),
        PathCommand::CubicTo {
            control1: bl_c2,
            control2: bl_c1,
            end: bot_l,
        },
        PathCommand::LineTo(bot_r),
        PathCommand::CubicTo {
            control1: br_c2,
            control2: br_c1,
            end: right_b,
        },
        PathCommand::LineTo(right_t),
        PathCommand::CubicTo {
            control1: tr_c2,
            control2: tr_c1,
            end: top_r,
        },
        PathCommand::LineTo(top_l_end),
    ) = (
        cmds[1], cmds[2], cmds[3], cmds[4], cmds[5], cmds[6], cmds[7], cmds[8],
    ) {
        return validate_rounded_rect_geometry(
            p0,
            top_r,
            right_t,
            right_b,
            bot_r,
            bot_l,
            left_b,
            left_t,
            top_l_end,
            (tr_c1, tr_c2),
            (br_c1, br_c2),
            (bl_c1, bl_c2),
            (tl_c1, tl_c2),
            false,
        );
    }

    None
}

#[allow(clippy::too_many_arguments)]
fn validate_rounded_rect_geometry(
    top_l: Point,
    top_r: Point,
    right_t: Point,
    right_b: Point,
    bot_r: Point,
    bot_l: Point,
    left_b: Point,
    left_t: Point,
    top_l_end: Point,
    top_right_ctrl: (Point, Point),
    bottom_right_ctrl: (Point, Point),
    bottom_left_ctrl: (Point, Point),
    top_left_ctrl: (Point, Point),
    clockwise: bool,
) -> Option<RoundedRectContour> {
    let x0 = left_t.x;
    let x1 = right_t.x;
    let y0 = top_l.y;
    let y1 = bot_l.y;
    if !(x0.is_finite() && x1.is_finite() && y0.is_finite() && y1.is_finite()) {
        return None;
    }
    if x1 <= x0 + 2.0 || y1 <= y0 + 2.0 {
        return None;
    }

    // Verify all 4 straight sides are strictly axis-aligned and closed.
    if (top_r.y - y0).abs() > AXIS_EPS
        || (top_l_end.x - top_l.x).abs() > AXIS_EPS
        || (top_l_end.y - y0).abs() > AXIS_EPS
        || (right_b.x - x1).abs() > AXIS_EPS
        || (bot_r.y - y1).abs() > AXIS_EPS
        || (left_b.x - x0).abs() > AXIS_EPS
    {
        return None;
    }
    if top_l.x < x0 - AXIS_EPS
        || top_r.x > x1 + AXIS_EPS
        || top_l.x > top_r.x + AXIS_EPS
        || right_t.y < y0 - AXIS_EPS
        || right_b.y > y1 + AXIS_EPS
        || right_t.y > right_b.y + AXIS_EPS
        || bot_l.x < x0 - AXIS_EPS
        || bot_r.x > x1 + AXIS_EPS
        || bot_l.x > bot_r.x + AXIS_EPS
        || left_t.y < y0 - AXIS_EPS
        || left_b.y > y1 + AXIS_EPS
        || left_t.y > left_b.y + AXIS_EPS
    {
        return None;
    }

    let in_box = |p: Point, bx0: f32, by0: f32, bx1: f32, by1: f32| {
        p.x >= bx0 - AXIS_EPS
            && p.x <= bx1 + AXIS_EPS
            && p.y >= by0 - AXIS_EPS
            && p.y <= by1 + AXIS_EPS
    };

    // Each cubic Bezier's convex hull must lie strictly inside its corner box,
    // guaranteeing no curve ever enters the straight middle/top/bottom bands.
    let corner_ok = in_box(top_right_ctrl.0, top_r.x, y0, x1, right_t.y)
        && in_box(top_right_ctrl.1, top_r.x, y0, x1, right_t.y)
        && in_box(bottom_right_ctrl.0, bot_r.x, right_b.y, x1, y1)
        && in_box(bottom_right_ctrl.1, bot_r.x, right_b.y, x1, y1)
        && in_box(bottom_left_ctrl.0, x0, left_b.y, bot_l.x, y1)
        && in_box(bottom_left_ctrl.1, x0, left_b.y, bot_l.x, y1)
        && in_box(top_left_ctrl.0, x0, y0, top_l.x, left_t.y)
        && in_box(top_left_ctrl.1, x0, y0, top_l.x, left_t.y);
    if !corner_ok {
        return None;
    }

    let r_left = (top_l.x - x0).max(bot_l.x - x0).max(0.0);
    let r_right = (x1 - top_r.x).max(x1 - bot_r.x).max(0.0);
    let r_top = (left_t.y - y0).max(right_t.y - y0).max(0.0);
    let r_bottom = (y1 - left_b.y).max(y1 - right_b.y).max(0.0);

    Some(RoundedRectContour {
        x0,
        y0,
        x1,
        y1,
        r_left,
        r_right,
        r_top,
        r_bottom,
        clockwise,
    })
}

fn push_solid_clipped(
    out: &mut Vec<DisplayCommand>,
    rect: Rect,
    color: LinearColor,
    outer_clip: Option<Rect>,
) {
    if rect.x1 > rect.x0
        && rect.y1 > rect.y0
        && let Some(c) = intersect_opt_rect(rect, outer_clip)
        && c.x1 > c.x0
        && c.y1 > c.y0
    {
        out.push(DisplayCommand::SolidRect {
            rect,
            color,
            clip: outer_clip,
        });
    }
}

fn push_corner_clipped(
    out: &mut Vec<DisplayCommand>,
    corner_box: Rect,
    path: &Path,
    fill_rule: FillRule,
    color: LinearColor,
    outer_clip: Option<Rect>,
) {
    if corner_box.x1 > corner_box.x0
        && corner_box.y1 > corner_box.y0
        && let Some(c) = intersect_opt_rect(corner_box, outer_clip)
        && c.x1 > c.x0
        && c.y1 > c.y0
    {
        out.push(DisplayCommand::FillPath {
            path: path.clone(),
            fill_rule,
            color,
            clip: Some(c),
        });
    }
}

fn emit_solid_rounded_rect(
    rr: RoundedRectContour,
    path: &Path,
    fill_rule: FillRule,
    color: LinearColor,
    outer_clip: Option<Rect>,
    out: &mut Vec<DisplayCommand>,
) -> bool {
    let (x0_i, y0_i, x1_i, y1_i) = (rr.x0.floor(), rr.y0.floor(), rr.x1.ceil(), rr.y1.ceil());
    // Snap split lines to exact integer device-pixel coordinates so sibling
    // regions share zero fractional edge pixels (preventing double-blending).
    let cut_left = (rr.x0 + rr.r_left).ceil();
    let cut_right = (rr.x1 - rr.r_right).floor();
    let cut_top = (rr.y0 + rr.r_top).ceil();
    let cut_bottom = (rr.y1 - rr.r_bottom).floor();
    let has_mid_x = cut_right > cut_left;
    let has_mid_y = cut_bottom > cut_top;
    if !has_mid_x && !has_mid_y {
        return false;
    }

    let mk = |x0, y0, x1, y1| Rect { x0, y0, x1, y1 };
    if has_mid_y {
        push_solid_clipped(
            out,
            mk(rr.x0, cut_top, rr.x1, cut_bottom),
            color,
            outer_clip,
        );
        if has_mid_x {
            push_solid_clipped(
                out,
                mk(cut_left, rr.y0, cut_right, cut_top),
                color,
                outer_clip,
            );
            push_solid_clipped(
                out,
                mk(cut_left, cut_bottom, cut_right, rr.y1),
                color,
                outer_clip,
            );
            for box_r in [
                mk(x0_i, y0_i, cut_left, cut_top),
                mk(cut_right, y0_i, x1_i, cut_top),
                mk(x0_i, cut_bottom, cut_left, y1_i),
                mk(cut_right, cut_bottom, x1_i, y1_i),
            ] {
                push_corner_clipped(out, box_r, path, fill_rule, color, outer_clip);
            }
        } else {
            for box_r in [
                mk(x0_i, y0_i, x1_i, cut_top),
                mk(x0_i, cut_bottom, x1_i, y1_i),
            ] {
                push_corner_clipped(out, box_r, path, fill_rule, color, outer_clip);
            }
        }
    } else {
        push_solid_clipped(
            out,
            mk(cut_left, rr.y0, cut_right, rr.y1),
            color,
            outer_clip,
        );
        for box_r in [
            mk(x0_i, y0_i, cut_left, y1_i),
            mk(cut_right, y0_i, x1_i, y1_i),
        ] {
            push_corner_clipped(out, box_r, path, fill_rule, color, outer_clip);
        }
    }
    true
}

fn emit_hollow_rounded_border(
    outer: RoundedRectContour,
    inner: RoundedRectContour,
    path: &Path,
    fill_rule: FillRule,
    color: LinearColor,
    outer_clip: Option<Rect>,
    out: &mut Vec<DisplayCommand>,
) -> bool {
    if inner.x0 < outer.x0 - AXIS_EPS
        || inner.x1 > outer.x1 + AXIS_EPS
        || inner.y0 < outer.y0 - AXIS_EPS
        || inner.y1 > outer.y1 + AXIS_EPS
    {
        return false;
    }

    let (x0_i, y0_i) = (outer.x0.floor(), outer.y0.floor());
    let (x1_i, y1_i) = (outer.x1.ceil(), outer.y1.ceil());
    let cut_left = (outer.x0 + outer.r_left)
        .max(inner.x0 + inner.r_left)
        .ceil();
    let cut_right = (outer.x1 - outer.r_right)
        .min(inner.x1 - inner.r_right)
        .floor();
    let cut_top = (outer.y0 + outer.r_top).max(inner.y0 + inner.r_top).ceil();
    let cut_bottom = (outer.y1 - outer.r_bottom)
        .min(inner.y1 - inner.r_bottom)
        .floor();
    if cut_right <= cut_left || cut_bottom <= cut_top {
        return false;
    }

    let mk = |x0, y0, x1, y1| Rect { x0, y0, x1, y1 };
    // 4 straight border edges (completely skipping the empty hollow interior).
    for edge in [
        mk(cut_left, outer.y0, cut_right, inner.y0),
        mk(cut_left, inner.y1, cut_right, outer.y1),
        mk(outer.x0, cut_top, inner.x0, cut_bottom),
        mk(inner.x1, cut_top, outer.x1, cut_bottom),
    ] {
        push_solid_clipped(out, edge, color, outer_clip);
    }
    // 4 disjoint integer-bounded corner boxes containing the curved border arcs.
    for corner in [
        mk(x0_i, y0_i, cut_left, cut_top),
        mk(cut_right, y0_i, x1_i, cut_top),
        mk(x0_i, cut_bottom, cut_left, y1_i),
        mk(cut_right, cut_bottom, x1_i, y1_i),
    ] {
        push_corner_clipped(out, corner, path, fill_rule, color, outer_clip);
    }
    true
}

// ---------------------------------------------------------------------------
// Persistent GlyphText provider (reusing GlyphAtlas across frames)
// ---------------------------------------------------------------------------

struct ShellGlyphText {
    fonts: Arc<FontSet>,
    atlas: GlyphAtlas,
    instance_keys: HashMap<(usize, u16, bool), u32>,
    instances: Vec<(usize, Vec<(String, f32)>)>,
}

impl ShellGlyphText {
    fn new(fonts: Arc<FontSet>) -> Self {
        Self {
            fonts,
            atlas: GlyphAtlas::new(),
            instance_keys: HashMap::new(),
            instances: Vec::new(),
        }
    }

    fn intern_instance(&mut self, font_index: usize, weight: u16, italic: bool) -> Option<u32> {
        let key = (font_index, weight, italic);
        if let Some(&id) = self.instance_keys.get(&key) {
            return Some(id);
        }
        let id = u32::try_from(self.instances.len()).ok()?;
        let mut coords = Vec::new();
        if let Some(face) = self.fonts.get(font_index)
            && face.is_variable()
        {
            coords.push(("wght".to_owned(), f32::from(weight)));
            if italic {
                coords.push(("ital".to_owned(), 1.0));
            }
        }
        self.instances.push((font_index, coords));
        self.instance_keys.insert(key, id);
        Some(id)
    }
}

impl TextProvider for ShellGlyphText {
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
                stretch: f64::from(face.stretch),
                size_px: f64::from(face.size_px),
                ..FontQuery::default()
            };
            self.fonts.match_family(&query)?
        };
        self.intern_instance(font_index, face.weight, face.italic)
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
        let Self {
            fonts,
            atlas,
            instances,
            ..
        } = self;
        let source = ShellFaceOutlines { fonts, instances };
        match atlas.mask(&source, key) {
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
        let source = ShellFaceOutlines {
            fonts: &self.fonts,
            instances: &self.instances,
        };
        source
            .outline(key)
            .map_err(|error| PaintError::Validation(error.to_string()))
    }

    fn decoration_metrics(&mut self, face_key: u32, size_px: f32) -> Option<DecorationMetrics> {
        let idx = usize::try_from(face_key).ok()?;
        let font_index = self.instances.get(idx).map_or(idx, |(fi, _)| *fi);
        let face = self.fonts.get(font_index)?;
        let metrics = ae_text::DecorationMetrics::for_face(face, f64::from(size_px));
        Some(DecorationMetrics {
            underline: DecorationGeometry {
                offset_px: narrow_f64(metrics.underline.offset_px),
                thickness_px: narrow_f64(metrics.underline.thickness_px),
            },
            overline: DecorationGeometry {
                offset_px: narrow_f64(metrics.overline.offset_px),
                thickness_px: narrow_f64(metrics.overline.thickness_px),
            },
            line_through: DecorationGeometry {
                offset_px: narrow_f64(metrics.line_through.offset_px),
                thickness_px: narrow_f64(metrics.line_through.thickness_px),
            },
        })
    }
}

struct ShellFaceOutlines<'a> {
    fonts: &'a FontSet,
    instances: &'a [(usize, Vec<(String, f32)>)],
}

impl OutlineSource for ShellFaceOutlines<'_> {
    fn outline(&self, key: GlyphKey) -> Result<Option<Path>, RasterError> {
        let idx = usize::try_from(key.face.0)
            .map_err(|_| RasterError::Validation("face key does not fit usize".into()))?;
        let (font_index, coords): (usize, &[(String, f32)]) = self
            .instances
            .get(idx)
            .map_or((idx, &[]), |(fi, coords)| (*fi, coords.as_slice()));
        let Some(face) = self.fonts.get(font_index) else {
            return Ok(None);
        };
        let mut outline = GlyphOutline::default();
        if !face.write_glyph_outline(key.glyph_id, f64::from(key.ppem()), coords, &mut outline) {
            return Ok(None);
        }
        let mut builder = Path::builder();
        for command in outline.commands() {
            match *command {
                OutlineCommand::MoveTo { x, y } => builder.move_to(px_f64(x)?, px_f64(y)?),
                OutlineCommand::LineTo { x, y } => builder.line_to(px_f64(x)?, px_f64(y)?),
                OutlineCommand::QuadTo { cx, cy, x, y } => {
                    builder.quad_to(px_f64(cx)?, px_f64(cy)?, px_f64(x)?, px_f64(y)?)
                }
                OutlineCommand::CubicTo {
                    c1x,
                    c1y,
                    c2x,
                    c2y,
                    x,
                    y,
                } => builder.cubic_to(
                    px_f64(c1x)?,
                    px_f64(c1y)?,
                    px_f64(c2x)?,
                    px_f64(c2y)?,
                    px_f64(x)?,
                    px_f64(y)?,
                ),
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

// ---------------------------------------------------------------------------
// Document fragment / paint-table helpers (matching ae-shell-headless)
// ---------------------------------------------------------------------------

/// Spec: CSS Position 3 §3.5.
fn restore_fixed_fragments(fragment: &mut Fragment, styles: &StyleMap, dx: f64, dy: f64) {
    let fixed = fragment
        .node
        .and_then(|node| styles.style(node))
        .is_some_and(|style| {
            matches!(
                style.get("position"),
                Some(PropertyValue::Keyword(kw)) if kw == "fixed"
            )
        });
    if fixed {
        shift_fragment(fragment, dx, dy);
        return;
    }
    for child in &mut fragment.children {
        restore_fixed_fragments(child, styles, dx, dy);
    }
}

fn shift_fragment(fragment: &mut Fragment, dx: f64, dy: f64) {
    fragment.rect.x += dx;
    fragment.rect.y += dy;
    for glyph in &mut fragment.glyphs {
        glyph.x += dx;
        glyph.y += dy;
    }
    for child in &mut fragment.children {
        shift_fragment(child, dx, dy);
    }
}

/// Spec: CSS Backgrounds 3 §2.11.2.
fn first_html_body(document: &Document, root: NodeSlot) -> Result<Option<NodeSlot>, DomError> {
    if document.element_namespace_uri(root)? != Some(HTML_NAMESPACE)
        || document.element_local_name(root)? != "html"
    {
        return Ok(None);
    }
    let mut child = document.first_child(root)?;
    while let Some(node) = child {
        if document.node_type(node)? == 1
            && document.element_namespace_uri(node)? == Some(HTML_NAMESPACE)
            && document.element_local_name(node)? == "body"
        {
            return Ok(Some(node));
        }
        child = document.next_sibling(node)?;
    }
    Ok(None)
}

/// Spec: CSS 2.2 Appendix E.
fn document_tree_order(
    document: &Document,
    styles: &StyleMap,
) -> Result<HashMap<NodeSlot, u32>, DomError> {
    let mut order = HashMap::new();
    let mut pending = vec![document.root()];
    while let Some(node) = pending.pop() {
        order.insert(
            node,
            u32::try_from(order.len()).map_err(|_| DomError::Capacity)?,
        );
        if document.node_type(node)? == 1
            && let Some(shadow) = document.shadow_root_for_rendering(node)?
        {
            pending.push(shadow);
            continue;
        }
        let assigned = styles.assigned_nodes(node);
        if !assigned.is_empty() {
            pending.extend(assigned.iter().rev());
            continue;
        }
        let mut child = document.last_child(node)?;
        while let Some(slot) = child {
            pending.push(slot);
            child = document.previous_sibling(slot)?;
        }
    }
    Ok(order)
}

fn selected_text_slots(
    root: &Fragment,
    document: &Document,
) -> Result<HashSet<NodeSlot>, DomError> {
    let mut selected = HashSet::new();
    if document.selection().range().is_none() {
        return Ok(selected);
    }
    collect_selected_text(root, document, &mut 0, &mut selected)?;
    Ok(selected)
}

fn collect_selected_text(
    fragment: &Fragment,
    document: &Document,
    index: &mut u32,
    selected: &mut HashSet<NodeSlot>,
) -> Result<(), DomError> {
    let slot = fragment_slot(*index);
    *index = index.saturating_add(1);
    if matches!(fragment.kind, FragmentKind::Text)
        && let Some(node) = fragment.node
        && text_run_is_selected(document, node)?
    {
        selected.insert(slot);
    }
    for child in &fragment.children {
        collect_selected_text(child, document, index, selected)?;
    }
    Ok(())
}

fn text_run_is_selected(document: &Document, node: NodeSlot) -> Result<bool, DomError> {
    let mut current = Some(node);
    while let Some(slot) = current {
        match document.selection_contains_node(slot) {
            Ok(true) => return Ok(true),
            Ok(false) | Err(DomError::WrongDocument) => {}
            Err(err) => return Err(err),
        }
        current = document.parent(slot)?;
    }
    let mut child = document.first_child(node)?;
    let mut saw_text = false;
    while let Some(slot) = child {
        if document.node_type(slot)? == TEXT_NODE && !document.character_data(slot)?.is_empty() {
            saw_text = true;
            if !matches!(document.selection_contains_node(slot), Ok(true)) {
                return Ok(false);
            }
        }
        child = document.next_sibling(slot)?;
    }
    Ok(saw_text)
}

/// Replaces the transform properties of each fragment named in `transforms`
/// with its SMIL-animated outer SVG matrix.
fn apply_svg_root_transforms(
    styles: &mut ae_paint::StyleMap,
    transforms: &HashMap<NodeSlot, [f64; 6]>,
    tree: &FragmentTree,
) {
    if transforms.is_empty() {
        return;
    }
    let mut index = 0u32;
    let mut stack = vec![&tree.root];
    while let Some(fragment) = stack.pop() {
        let slot = fragment_slot(index);
        index = index.saturating_add(1);
        if let Some(node) = fragment.node
            && let Some(matrix) = transforms.get(&node)
            && let Some(style) = styles.get_mut(&slot)
        {
            let style = Arc::make_mut(style);
            style.properties.remove("transform");
            let [m0, m1, m2, m3, m4, m5] = *matrix;
            style.properties.insert(
                "transform",
                PropertyValue::Tokens(parse_component_values_str(&format!(
                    "matrix({m0}, {m1}, {m2}, {m3}, {m4}, {m5})"
                ))),
            );
        }
        stack.extend(fragment.children.iter().rev());
    }
}

fn build_paint_styles(
    tree: &FragmentTree,
    cascade: &StyleMap,
    document: &Document,
) -> (ae_paint::StyleMap, ae_paint::TextDecorators) {
    let mut styles = ae_paint::StyleMap::new();
    let mut decorators = ae_paint::TextDecorators::default();
    let mut index = 0u32;
    let propagated_overflow = viewport_overflow_source(document, cascade);
    key_fragment(
        &tree.root,
        None,
        cascade,
        propagated_overflow,
        &mut styles,
        &mut index,
    );
    decorate_text(&tree.root, &styles, cascade, document, &mut decorators);
    (styles, decorators)
}

/// Records the boxes whose text decorations reach each text fragment, walking
/// the fragments in the same pre-order as the style keys.
///
/// Spec: CSS Text Decoration 4 §2.1.
fn decorate_text(
    root: &Fragment,
    styles: &ae_paint::StyleMap,
    cascade: &StyleMap,
    document: &Document,
    decorators: &mut ae_paint::TextDecorators,
) {
    let mut index = 0u32;
    let slots = std::cell::OnceCell::new();
    let mut stack = vec![(root, None)];
    while let Some((fragment, inherited)) = stack.pop() {
        let slot = fragment_slot(index);
        index = index.saturating_add(1);
        let element = fragment.node.or(inherited);
        if matches!(fragment.kind, FragmentKind::Text)
            && let Some((element, style)) = element.zip(styles.get(&slot))
        {
            decorators.reach(
                ae_paint::DecoratedRun {
                    fragment: slot,
                    element,
                    pseudo: fragment
                        .is_outside_marker()
                        .then_some(ae_style::computed::BoxPseudo::Marker)
                        .or(fragment.box_pseudo),
                    style,
                },
                // A stale node has no ancestors to decorate it.
                |node| document.flat_tree_parent(node, &slots).ok().flatten(),
                |node| cascade.style(node).cloned(),
                |node| {
                    ["lang", "xml:lang"].into_iter().find_map(|name| {
                        let value = document.attribute(node, name).ok().flatten()?;
                        Some(value.to_string())
                    })
                },
            );
        }
        for child in fragment.children.iter().rev() {
            stack.push((child, element));
        }
    }
}

fn key_fragment(
    fragment: &Fragment,
    parent: Option<NodeSlot>,
    cascade: &StyleMap,
    propagated_overflow: Option<NodeSlot>,
    out: &mut ae_paint::StyleMap,
    index: &mut u32,
) {
    let generated = fragment
        .node
        .zip(fragment.box_pseudo)
        .and_then(|(node, pseudo)| cascade.pseudo_style(node, pseudo));
    let slot = fragment_slot(*index);
    *index = index.saturating_add(1);

    let governing = if let Some(style) = generated {
        out.insert(slot, Arc::clone(style));
        fragment.node
    } else if let Some(node) = fragment.node {
        if let Some(style) = cascade.style(node) {
            let paint_style = if propagated_overflow == Some(node) {
                let mut cleared = (**style).clone();
                cleared.properties.remove("overflow-x");
                cleared.properties.remove("overflow-y");
                Arc::new(cleared)
            } else {
                Arc::clone(style)
            };
            out.insert(slot, paint_style);
        }
        Some(node)
    } else {
        if matches!(fragment.kind, FragmentKind::Text)
            && let Some(style) = parent.and_then(|node| cascade.style(node))
        {
            out.insert(slot, Arc::clone(style));
        }
        parent
    };

    for child in &fragment.children {
        key_fragment(child, governing, cascade, propagated_overflow, out, index);
    }
}

// ---------------------------------------------------------------------------
// Numeric / geometry helpers
// ---------------------------------------------------------------------------

fn canvas_edge(size: f64) -> Result<u32, String> {
    let rounded = size.ceil().max(1.0);
    if !rounded.is_finite() || rounded > f64::from(u32::MAX) {
        return Err(format!("invalid canvas dimension {size}"));
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Ok(rounded as u32)
}

fn scale_dimension(dim: u32, scale: f64) -> Result<u32, String> {
    let scaled = (f64::from(dim) * scale).round();
    if !scaled.is_finite() || scaled < 1.0 || scaled > f64::from(u32::MAX) {
        return Err(format!("scaled dimension overflow: {dim} * {scale}"));
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Ok(scaled as u32)
}

fn clamp_scroll_dims(
    request: (i32, i32),
    root_width: f64,
    root_height: f64,
    options: &RenderOptions,
) -> (i32, i32) {
    #[allow(clippy::cast_possible_truncation)]
    let max_x = (root_width - options.viewport_width).max(0.0).round() as i32;
    #[allow(clippy::cast_possible_truncation)]
    let max_y = (root_height - options.viewport_height).max(0.0).round() as i32;
    (request.0.clamp(0, max_x), request.1.clamp(0, max_y))
}

fn intersect_opt_rect(rect: Rect, clip: Option<Rect>) -> Option<Rect> {
    match clip {
        None => Some(rect),
        Some(c) => {
            let x0 = rect.x0.max(c.x0);
            let y0 = rect.y0.max(c.y0);
            let x1 = rect.x1.min(c.x1);
            let y1 = rect.y1.min(c.y1);
            (x1 > x0 && y1 > y0).then_some(Rect { x0, y0, x1, y1 })
        }
    }
}

fn union_opt_rect(a: Option<Rect>, b: Option<Rect>) -> Option<Rect> {
    match (a, b) {
        (Some(ra), Some(rb)) => Some(Rect {
            x0: ra.x0.min(rb.x0),
            y0: ra.y0.min(rb.y0),
            x1: ra.x1.max(rb.x1),
            y1: ra.y1.max(rb.y1),
        }),
        (Some(r), None) | (None, Some(r)) => Some(r),
        (None, None) => None,
    }
}

#[allow(clippy::cast_precision_loss)]
fn f32_from_u32(v: u32) -> f32 {
    v as f32
}

#[allow(clippy::cast_precision_loss)]
fn f32_from_i32(v: i32) -> f32 {
    v as f32
}

#[allow(clippy::cast_possible_truncation)]
fn narrow_f64(value: f64) -> f32 {
    value as f32
}

fn px_f64(value: f64) -> Result<f32, RasterError> {
    #[allow(clippy::cast_possible_truncation)]
    let narrowed = value as f32;
    if narrowed.is_finite() {
        Ok(narrowed)
    } else {
        Err(RasterError::Validation(format!(
            "glyph outline coordinate {value} is not representable"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ae_shell_headless::render::render_live_document_view;

    fn encode_solid_rgba_png(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
        let mut row = Vec::with_capacity(1 + (width as usize) * 4);
        row.push(0); // filter type None
        for _ in 0..width {
            row.extend_from_slice(&rgba);
        }
        let mut raw = Vec::with_capacity((height as usize) * row.len());
        for _ in 0..height {
            raw.extend_from_slice(&row);
        }
        // Uncompressed zlib stream (stored deflate blocks).
        let mut zlib = Vec::with_capacity(raw.len() + 32);
        zlib.extend_from_slice(&[0x78, 0x01]);
        let mut pos = 0;
        while pos < raw.len() {
            let chunk_len = (raw.len() - pos).min(65_535);
            let is_last = pos + chunk_len == raw.len();
            zlib.push(u8::from(is_last));
            let len_u16 = u16::try_from(chunk_len).unwrap_or(u16::MAX);
            zlib.extend_from_slice(&len_u16.to_le_bytes());
            zlib.extend_from_slice(&(!len_u16).to_le_bytes());
            zlib.extend_from_slice(&raw[pos..pos + chunk_len]);
            pos += chunk_len;
        }
        let mut s1 = 1_u32;
        let mut s2 = 0_u32;
        for &b in &raw {
            s1 = (s1 + u32::from(b)) % 65_521;
            s2 = (s2 + s1) % 65_521;
        }
        zlib.extend_from_slice(&((s2 << 16) | s1).to_be_bytes());

        let push_chunk = |out: &mut Vec<u8>, tag: [u8; 4], payload: &[u8]| {
            let len = u32::try_from(payload.len()).unwrap_or(u32::MAX);
            out.extend_from_slice(&len.to_be_bytes());
            out.extend_from_slice(&tag);
            out.extend_from_slice(payload);
            let mut crc = 0xffff_ffff_u32;
            for &b in tag.iter().chain(payload.iter()) {
                crc ^= u32::from(b);
                for _ in 0..8 {
                    crc = if crc & 1 != 0 {
                        (crc >> 1) ^ 0xedb8_8320
                    } else {
                        crc >> 1
                    };
                }
            }
            out.extend_from_slice(&(!crc).to_be_bytes());
        };

        let mut png = vec![137, 80, 78, 71, 13, 10, 26, 10];
        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
        push_chunk(&mut png, *b"IHDR", &ihdr);
        push_chunk(&mut png, *b"IDAT", &zlib);
        push_chunk(&mut png, *b"IEND", &[]);
        png
    }

    fn unique_temp_dir(label: &str) -> Result<PathBuf, std::io::Error> {
        static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "ae-viewport-renderer-{label}-{}-{id}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    fn make_rounded_rect_path(
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        r: f32,
        clockwise: bool,
    ) -> Result<Path, RasterError> {
        const KAPPA: f32 = 0.552_284_8;
        let mut b = Path::builder();
        let k = KAPPA * r;
        b.move_to(x0 + r, y0)?;
        if clockwise {
            b.line_to(x1 - r, y0)?;
            b.cubic_to(x1 - r + k, y0, x1, y0 + r - k, x1, y0 + r)?;
            b.line_to(x1, y1 - r)?;
            b.cubic_to(x1, y1 - r + k, x1 - r + k, y1, x1 - r, y1)?;
            b.line_to(x0 + r, y1)?;
            b.cubic_to(x0 + r - k, y1, x0, y1 - r + k, x0, y1 - r)?;
            b.line_to(x0, y0 + r)?;
            b.cubic_to(x0, y0 + r - k, x0 + r - k, y0, x0 + r, y0)?;
        } else {
            b.cubic_to(x0 + r - k, y0, x0, y0 + r - k, x0, y0 + r)?;
            b.line_to(x0, y1 - r)?;
            b.cubic_to(x0, y1 - r + k, x0 + r - k, y1, x0 + r, y1)?;
            b.line_to(x1 - r, y1)?;
            b.cubic_to(x1 - r + k, y1, x1, y1 - r + k, x1, y1 - r)?;
            b.line_to(x1, y0 + r)?;
            b.cubic_to(x1, y0 + r - k, x1 - r + k, y0, x1 - r, y0)?;
            b.line_to(x0 + r, y0)?;
        }
        b.close();
        Ok(b.finish())
    }

    #[test]
    fn solid_rounded_rect_decomposition_is_pixel_identical()
    -> Result<(), Box<dyn std::error::Error>> {
        let path = make_rounded_rect_path(8.0, 6.0, 112.0, 58.0, 10.0, true)?;
        let color = LinearColor::new(0.15, 0.38, 0.92, 0.7)?;
        let original = DisplayCommand::FillPath {
            path,
            fill_rule: FillRule::NonZero,
            color,
            clip: None,
        };
        let mut decomposed = Vec::new();
        optimize_command(original.clone(), &mut decomposed);
        assert!(
            decomposed.len() >= 5,
            "expected solid interior + 4 corner clips, got {}",
            decomposed.len()
        );
        let ref_img = FastCpuRasterizer::new().rasterize(&DisplayScene::new(
            120,
            64,
            LinearColor::WHITE,
            vec![original],
        )?)?;
        let opt_img = FastCpuRasterizer::new().rasterize(&DisplayScene::new(
            120,
            64,
            LinearColor::WHITE,
            decomposed,
        )?)?;
        assert_eq!(
            ref_img, opt_img,
            "decomposed rounded rect must match pixel-for-pixel"
        );
        Ok(())
    }

    #[test]
    fn hollow_rounded_border_decomposition_is_pixel_identical()
    -> Result<(), Box<dyn std::error::Error>> {
        let outer = make_rounded_rect_path(8.0, 6.0, 112.0, 58.0, 10.0, true)?;
        let inner = make_rounded_rect_path(10.0, 8.0, 110.0, 56.0, 8.0, false)?;
        let mut b = Path::builder();
        for cmd in outer.commands().iter().chain(inner.commands().iter()) {
            match *cmd {
                PathCommand::MoveTo(p) => b.move_to(p.x, p.y)?,
                PathCommand::LineTo(p) => b.line_to(p.x, p.y)?,
                PathCommand::QuadTo { control, end } => {
                    b.quad_to(control.x, control.y, end.x, end.y)?;
                }
                PathCommand::CubicTo {
                    control1,
                    control2,
                    end,
                } => b.cubic_to(control1.x, control1.y, control2.x, control2.y, end.x, end.y)?,
                PathCommand::Close => b.close(),
            }
        }
        let border_path = b.finish();
        let color = LinearColor::new(0.09, 0.09, 0.11, 0.78)?;
        let original = DisplayCommand::FillPath {
            path: border_path,
            fill_rule: FillRule::NonZero,
            color,
            clip: None,
        };
        let mut decomposed = Vec::new();
        optimize_command(original.clone(), &mut decomposed);
        assert!(
            decomposed.len() == 8,
            "expected 4 straight border strips + 4 corners, got {}",
            decomposed.len()
        );
        let ref_img = FastCpuRasterizer::new().rasterize(&DisplayScene::new(
            120,
            64,
            LinearColor::WHITE,
            vec![original],
        )?)?;
        let opt_img = FastCpuRasterizer::new().rasterize(&DisplayScene::new(
            120,
            64,
            LinearColor::WHITE,
            decomposed,
        )?)?;
        assert_eq!(
            ref_img, opt_img,
            "decomposed hollow rounded border must match pixel-for-pixel"
        );
        Ok(())
    }

    #[test]
    fn incremental_scroll_animation_and_input_match_reference_pixels()
    -> Result<(), Box<dyn std::error::Error>> {
        let html = r#"<!doctype html><html><head><style>
            * { box-sizing: border-box; }
            body { margin: 0; background: #fafafb; color: #18181b; }
            @keyframes fade { 0% { opacity: 0.4; } 100% { opacity: 1.0; } }
            .banner { padding: 10px 14px; background: #2563eb; color: #fff; animation: fade 1s linear infinite; }
            input { margin: 8px 14px; width: 180px; height: 26px; }
            .card { margin: 10px 14px; padding: 12px; background: #fff; border: 1px solid #e4e4e7; border-radius: 8px; }
        </style></head><body>
            <div class="banner">Animated Header</div>
            <input id="q" type="text" placeholder="Search">
            <div class="card">Card One</div>
            <div class="card">Card Two</div>
            <div class="card">Card Three</div>
            <div class="card">Card Four</div>
            <div class="card">Card Five</div>
        </body></html>"#;

        let mut doc = Document::new()?;
        doc.set_document_html(html)?;
        doc.set_transition_time_ms(0.0);
        let mut opts = RenderOptions::new(320.0);
        opts.viewport_height = 200.0;
        opts.device_scale = 2.0;
        opts.canvas_covers_viewport = true;
        opts.system_fonts = false;

        let mut renderer = ViewportRenderer::new();

        let assert_same = |got: &Image, want: &Image, label: &str, max_allowed_diff: u8| {
            assert_eq!(
                (got.width, got.height),
                (want.width, want.height),
                "{label} dims"
            );
            let mut diffs = 0usize;
            let mut max_ch_diff = 0u8;
            let mut samples = Vec::new();
            for y in 0..got.height {
                for x in 0..got.width {
                    let g = got.pixel(x, y);
                    let w = want.pixel(x, y);
                    if g != w {
                        diffs += 1;
                        if let (Some(gp), Some(wp)) = (g, w) {
                            for i in 0..4 {
                                max_ch_diff = max_ch_diff.max(gp[i].abs_diff(wp[i]));
                            }
                        }
                        if samples.len() < 5 {
                            samples.push((x, y, g, w));
                        }
                    }
                }
            }
            assert!(
                max_ch_diff <= max_allowed_diff,
                "{label}: {diffs} differing pixels (max_ch_diff={max_ch_diff} > {max_allowed_diff}), samples={samples:?}"
            );
        };

        // 1. Cold render (exact 0-diff)
        let frame0 = renderer.render_document_view(&doc, &opts)?;
        let ref0 = render_live_document_view(&doc, &opts)?;
        assert_same(&frame0.image, &ref0.image, "cold frame", 0);
        assert!(renderer.last_stats().incremental);

        // 2. Scroll + animation advance
        doc.set_transition_time_ms(250.0);
        doc.set_scroll_offset(0, 32);
        let frame1 = renderer.render_document_view(&doc, &opts)?;
        let ref1 = render_live_document_view(&doc, &opts)?;
        assert_same(&frame1.image, &ref1.image, "scrolled + animated frame", 1);
        assert!(renderer.last_stats().blitted_previous);

        // 3. Pure scroll with animation clock unchanged (reuses cached scene)
        doc.set_scroll_offset(0, 72);
        let frame2 = renderer.render_document_view(&doc, &opts)?;
        let ref2 = render_live_document_view(&doc, &opts)?;
        assert_same(
            &frame2.image,
            &ref2.image,
            "pure-scroll cached-scene frame",
            1,
        );
        assert!(renderer.last_stats().reused_scene);
        assert!(renderer.last_stats().blitted_previous);

        // 4. Scroll back up and type into the input control (exact 0-diff)
        doc.set_scroll_offset(0, 0);
        let _ = renderer.render_document_view(&doc, &opts)?;
        let input = doc.get_element_by_id("q")?.ok_or("input #q missing")?;
        doc.set_control_value(input, "aux")?;
        let frame3 = renderer.render_document_view(&doc, &opts)?;
        let ref3 = render_live_document_view(&doc, &opts)?;
        assert_same(&frame3.image, &ref3.image, "localized input frame", 0);
        assert!(renderer.last_stats().blitted_previous);
        assert!(
            renderer.last_stats().dirty_pixels < (640 * 400) / 2,
            "typing into input must only repaint a small dirty region, painted {} px",
            renderer.last_stats().dirty_pixels
        );
        Ok(())
    }

    /// Spec: CSS Text Decoration 4 §2.1: the viewport path propagates an
    /// ancestor's underline like the reference render, which `ae-page` checks.
    #[test]
    fn propagated_underline_matches_reference_pixels() -> Result<(), Box<dyn std::error::Error>> {
        let mut doc = Document::new()?;
        doc.set_document_html(
            "<!doctype html><body><u><span style=\"background: red\">MMMM</span></u></body>",
        )?;
        let mut opts = RenderOptions::new(120.0);
        opts.viewport_height = 60.0;
        opts.system_fonts = false;
        let frame = ViewportRenderer::new().render_document_view(&doc, &opts)?;
        let want = render_live_document_view(&doc, &opts)?;
        for y in 0..want.image.height {
            for x in 0..want.image.width {
                assert_eq!(
                    frame.image.pixel(x, y),
                    want.image.pixel(x, y),
                    "({x}, {y})"
                );
            }
        }
        Ok(())
    }

    /// Spec: CSS Text Decoration 4 §2 and §5.1. A line a child repeats over its
    /// parent's keeps its place through a scroll and through a repaint of
    /// something else, matching a fresh render pixel for pixel.
    #[test]
    fn repeated_underline_survives_scroll_and_repaint() -> Result<(), Box<dyn std::error::Error>> {
        const WRAPPERS: [(&str, &str, &str); 2] = [
            ("nested", "<u><u>", "</u></u>"),
            (
                "link",
                "<a href=#><span style=\"text-decoration: underline\">",
                "</span></a>",
            ),
        ];
        let mut failures = Vec::new();
        for (flow, block) in [
            ("horizontal", "margin: 0 0 0 30px"),
            (
                "vertical",
                "writing-mode: vertical-rl; height: 90px; margin: 0 0 0 30px",
            ),
        ] {
            for line in ["solid", "double", "dotted", "dashed", "wavy"] {
                for (wrapper, open, close) in WRAPPERS {
                    let mut doc = Document::new()?;
                    doc.set_document_html(&format!(
                        "<!doctype html><style>a, u, span {{ text-decoration-style: {line} }}</style>\
                         <body style=\"margin: 0; font: 20px/30px sans-serif\">\
                         <div style=\"height: 60px\"></div>\
                         <p style=\"{block}\">{open}MMMM MMMM{close}</p>\
                         <div id=t style=\"height: 30px; width: 60px; margin-left: 40px; \
                         background: red\"></div><div style=\"height: 1000px\">tail</div>"
                    ))?;
                    let mut opts = RenderOptions::new(300.0);
                    opts.viewport_height = 120.0;
                    opts.system_fonts = false;
                    let mut renderer = ViewportRenderer::new();
                    for (step, scroll) in [0, 0, 40, 55, 0].into_iter().enumerate() {
                        opts.scroll = Some((0, scroll));
                        doc.set_scroll_offset(0, scroll);
                        if step == 1 {
                            let other = doc.get_element_by_id("t")?.ok_or("missing #t")?;
                            doc.set_attribute(other, "style", "background: blue")?;
                        }
                        let got = renderer.render_document_view(&doc, &opts)?;
                        let want = render_live_document_view(&doc, &opts)?;
                        if got.image != want.image {
                            failures.push(format!(
                                "{flow} {line} {wrapper}: step {step}, scroll {scroll}"
                            ));
                        }
                    }
                }
            }
        }
        assert!(failures.is_empty(), "{failures:#?}");
        Ok(())
    }

    #[test]
    fn non_rounded_paths_remain_untouched_by_optimizer() -> Result<(), RasterError> {
        let mut b = Path::builder();
        b.move_to(2.0, 2.0)?;
        b.line_to(40.0, 12.0)?;
        b.line_to(14.0, 38.0)?;
        b.close();
        let original = DisplayCommand::FillPath {
            path: b.finish(),
            fill_rule: FillRule::NonZero,
            color: LinearColor::BLACK,
            clip: None,
        };
        let mut out = Vec::new();
        optimize_command(original.clone(), &mut out);
        assert_eq!(out, vec![original]);
        Ok(())
    }

    #[test]
    fn fixed_positioned_overlay_matches_reference_across_scrolls()
    -> Result<(), Box<dyn std::error::Error>> {
        let html = r#"<!doctype html><html><head><style>
            * { box-sizing: border-box; }
            body { margin: 0; background: #f8fafc; }
            .bar { position: fixed; top: 0; left: 0; width: 100%; height: 28px; background: #1d4ed8; color: #fff; }
            .item { margin: 40px 12px 12px 12px; height: 90px; background: #fff; border: 1px solid #cbd5e1; border-radius: 6px; }
        </style></head><body>
            <div class="bar">Fixed Header</div>
            <div class="item">Item A</div>
            <div class="item">Item B</div>
            <div class="item">Item C</div>
        </body></html>"#;

        let mut doc = Document::new()?;
        doc.set_document_html(html)?;
        let mut opts = RenderOptions::new(240.0);
        opts.viewport_height = 160.0;
        opts.device_scale = 2.0;
        opts.canvas_covers_viewport = true;
        opts.system_fonts = false;

        let mut renderer = ViewportRenderer::new();
        for scroll_y in [0, 48, 96] {
            doc.set_scroll_offset(0, scroll_y);
            let got = renderer.render_document_view(&doc, &opts)?;
            let want = render_live_document_view(&doc, &opts)?;
            assert_eq!(
                got.image, want.image,
                "fixed header frame at scroll_y={scroll_y} must match reference pixel-for-pixel"
            );
        }
        Ok(())
    }

    #[test]
    fn exposed_scroll_strips_and_dirty_coalescing_cover_all_directions() {
        assert_eq!(
            exposed_scroll_strips(200, 100, 0, 20),
            vec![PixelRect::new(0, 80, 200, 100)]
        );
        assert_eq!(
            exposed_scroll_strips(200, 100, 0, -16),
            vec![PixelRect::new(0, 0, 200, 16)]
        );
        assert_eq!(
            exposed_scroll_strips(200, 100, 24, 20),
            vec![
                PixelRect::new(0, 80, 200, 100),
                PixelRect::new(176, 0, 200, 80),
            ]
        );
        let coalesced = coalesce_dirty_rects(vec![
            PixelRect::new(10, 10, 40, 40),
            PixelRect::new(40, 20, 70, 50),
            PixelRect::new(100, 10, 120, 30),
        ]);
        assert_eq!(coalesced.len(), 2);
        assert!(coalesced.contains(&PixelRect::new(10, 10, 70, 50)));
        assert!(coalesced.contains(&PixelRect::new(100, 10, 120, 30)));
    }

    #[test]
    fn selection_move_and_system_font_toggle_invalidate_cached_frame()
    -> Result<(), Box<dyn std::error::Error>> {
        let html = r#"<!doctype html><html><body style="margin:0;padding:12px">
            <p id="p1">First match paragraph</p>
            <p id="p2">Second match paragraph</p>
        </body></html>"#;
        let mut doc = Document::new()?;
        doc.set_document_html(html)?;
        let p1 = doc.get_element_by_id("p1")?.ok_or("missing #p1")?;
        let p2 = doc.get_element_by_id("p2")?.ok_or("missing #p2")?;

        let mut opts = RenderOptions::new(260.0);
        opts.viewport_height = 120.0;
        opts.device_scale = 2.0;
        opts.canvas_covers_viewport = true;
        opts.system_fonts = false;

        let mut renderer = ViewportRenderer::new();
        doc.set_selection(p1, 0, p1, 1)?;
        let first = renderer.render_document_view(&doc, &opts)?;
        let first_ref = render_live_document_view(&doc, &opts)?;
        assert_eq!(first.image, first_ref.image);

        // Moving selection to a second node at the same scroll must repaint.
        doc.set_selection(p2, 0, p2, 1)?;
        let second = renderer.render_document_view(&doc, &opts)?;
        let second_ref = render_live_document_view(&doc, &opts)?;
        assert!(!renderer.last_stats().reused_scene);
        assert_ne!(first.image, second.image);
        assert_eq!(second.image, second_ref.image);

        // Toggling `options.system_fonts` on the same renderer must not reuse
        // the cached frame from the previous font set.
        opts.system_fonts = true;
        let _sys_frame = renderer.render_document_view(&doc, &opts)?;
        assert!(
            !renderer.last_stats().reused_scene,
            "toggling system_fonts must invalidate the cached scene"
        );
        assert!(
            !renderer.last_stats().blitted_previous,
            "toggling system_fonts must not blit pixels from the old font set"
        );
        Ok(())
    }

    #[test]
    fn external_image_and_stylesheet_retain_caches_and_match_cold_pixels()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = unique_temp_dir("ext-img")?;
        std::fs::write(
            dir.join("theme.css"),
            "body { margin: 0; background: #f4f4f5; }
             .hero { height: 72px; padding: 8px; background: #e0f2fe; }
             .card { height: 64px; margin: 8px; background: #ffffff; border: 1px solid #d4d4d8; }",
        )?;
        std::fs::write(
            dir.join("badge.png"),
            encode_solid_rgba_png(32, 32, [220, 38, 38, 255]),
        )?;

        let html = r#"<!doctype html><html><head>
            <link rel="stylesheet" href="theme.css">
        </head><body>
            <div class="hero"><img src="badge.png" width="32" height="32"></div>
            <div id="c1" class="card">Card 1</div>
            <div class="card">Card 2</div>
            <div class="card">Card 3</div>
            <div class="card">Card 4</div>
        </body></html>"#;

        let mut doc = Document::new()?;
        doc.set_document_html(html)?;
        let mut opts = RenderOptions::new(260.0);
        opts.viewport_height = 180.0;
        opts.device_scale = 2.0;
        opts.canvas_covers_viewport = true;
        opts.system_fonts = false;
        opts.document_dir = Some(dir.clone());

        let mut renderer = ViewportRenderer::new();

        // Frame 0: initial load with external stylesheet + <img> (no blanket rejection!).
        let f0 = renderer.render_document_view(&doc, &opts)?;
        let ref0 = render_live_document_view(&doc, &opts)?;
        assert_eq!(f0.image, ref0.image);
        assert!(renderer.last_stats().incremental);
        assert_eq!(
            renderer.last_damage_report().path,
            RenderPath::FullFallback(FallbackReason::FirstFrame)
        );

        // Frame 1: idle re-render hits O(1) NoOp with 0 rasterized/uploaded pixels.
        let f1 = renderer.render_document_view(&doc, &opts)?;
        assert_eq!(f1.image, ref0.image);
        assert_eq!(renderer.last_damage_report().path, RenderPath::NoOp);
        assert_eq!(renderer.last_damage_report().pixels_rasterized, 0);
        assert_eq!(renderer.last_damage_report().pixels_uploaded, 0);

        // Frame 2: scroll down blits unchanged rows on an image-bearing page.
        doc.set_scroll_offset(0, 40);
        let f2 = renderer.render_document_view(&doc, &opts)?;
        let ref2 = render_live_document_view(&doc, &opts)?;
        assert_eq!(f2.image, ref2.image);
        assert_eq!(renderer.last_damage_report().path, RenderPath::Incremental);
        assert!(renderer.last_stats().reused_scene);
        assert!(renderer.last_stats().blitted_previous);
        assert!(renderer.last_stats().dirty_pixels < (520 * 360) / 2);

        // Frame 3: localized DOM edit updates only the changed card dirty rect.
        let c1 = doc.get_element_by_id("c1")?.ok_or("missing #c1")?;
        doc.set_attribute(c1, "style", "background: #fef08a;")?;
        let f3 = renderer.render_document_view(&doc, &opts)?;
        let ref3 = render_live_document_view(&doc, &opts)?;
        assert_eq!(f3.image, ref3.image);
        assert_eq!(renderer.last_damage_report().path, RenderPath::Incremental);
        assert!(renderer.last_stats().blitted_previous);

        // Frame 4: DPR switch reports SurfaceChange and matches cold render bit-identically.
        opts.device_scale = 1.0;
        let f4 = renderer.render_document_view(&doc, &opts)?;
        let ref4 = render_live_document_view(&doc, &opts)?;
        assert_eq!(f4.image, ref4.image);
        assert_eq!(
            renderer.last_damage_report().path,
            RenderPath::FullFallback(FallbackReason::SurfaceChange)
        );

        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn delayed_image_arrival_incrementally_repaints_and_matches_cold_pixels()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = unique_temp_dir("delayed-img")?;
        let html = r#"<!doctype html><html><body style="margin:0;background:#ffffff">
            <div style="height:24px;background:#1d4ed8"></div>
            <img src="late.png" width="40" height="40" style="display:block;margin:8px">
            <div style="height:120px;background:#f3f4f6"></div>
        </body></html>"#;

        let mut doc = Document::new()?;
        doc.set_document_html(html)?;
        let mut opts = RenderOptions::new(220.0);
        opts.viewport_height = 200.0;
        opts.device_scale = 1.0;
        opts.canvas_covers_viewport = true;
        opts.system_fonts = false;
        opts.document_dir = Some(dir.clone());

        let mut renderer = ViewportRenderer::new();
        let before = renderer.render_document_view(&doc, &opts)?;
        let before_ref = render_live_document_view(&doc, &opts)?;
        assert_eq!(before.image, before_ref.image);

        // Simulate delayed image arriving on disk and waking the renderer.
        std::fs::write(
            dir.join("late.png"),
            encode_solid_rgba_png(40, 40, [16, 185, 129, 255]),
        )?;
        renderer.notify_resource_arrival();
        let after = renderer.render_document_view(&doc, &opts)?;
        let after_ref = render_live_document_view(&doc, &opts)?;
        assert_ne!(before.image, after.image);
        assert_eq!(after.image, after_ref.image);
        assert_eq!(renderer.last_damage_report().path, RenderPath::Incremental);
        assert!(renderer.last_stats().blitted_previous);
        assert!(renderer.last_stats().dirty_pixels < (220 * 200) / 3);

        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn fixed_and_sticky_scroll_blits_incrementally_and_matches_cold_pixels()
    -> Result<(), Box<dyn std::error::Error>> {
        let html = r#"<!doctype html><html><head><style>
            body { margin: 0; background: #ffffff; }
            .nav { position: fixed; top: 0; left: 0; right: 0; height: 24px; background: #111827; color: #fff; }
            .spacer { height: 24px; }
            .sticky { position: sticky; top: 24px; height: 20px; background: #0284c7; }
            .row { height: 50px; margin: 6px; background: #e5e7eb; }
        </style></head><body>
            <div class="nav">Nav</div>
            <div class="spacer"></div>
            <div class="sticky">Sub</div>
            <div class="row">1</div><div class="row">2</div><div class="row">3</div>
            <div class="row">4</div><div class="row">5</div><div class="row">6</div>
        </body></html>"#;

        let mut doc = Document::new()?;
        doc.set_document_html(html)?;
        let mut opts = RenderOptions::new(240.0);
        opts.viewport_height = 200.0;
        opts.device_scale = 2.0;
        opts.canvas_covers_viewport = true;
        opts.system_fonts = false;

        let mut renderer = ViewportRenderer::new();
        for (idx, scroll_y) in [0, 0, 32, 64, 24].into_iter().enumerate() {
            doc.set_scroll_offset(0, scroll_y);
            let got = renderer.render_document_view(&doc, &opts)?;
            let want = render_live_document_view(&doc, &opts)?;
            assert_eq!(
                got.image, want.image,
                "fixed+sticky frame step={idx} scroll_y={scroll_y} must match cold reference"
            );
            if idx == 1 {
                assert_eq!(renderer.last_damage_report().path, RenderPath::NoOp);
            } else if idx >= 2 {
                assert_eq!(
                    renderer.last_damage_report().path,
                    RenderPath::Incremental,
                    "step={idx} scroll_y={scroll_y} should scroll-blit incrementally"
                );
                assert!(renderer.last_stats().blitted_previous);
            }
        }
        Ok(())
    }

    #[test]
    fn scoped_backdrop_filter_stays_incremental_and_cache_evicts_across_navigation()
    -> Result<(), Box<dyn std::error::Error>> {
        // Fixed blurred header + animated dot well below the header:
        // 1) Animating the dot below the header stays incremental AND skips the header.
        // 2) Scrolling shifts content behind the fixed backdrop-filter header,
        //    incrementally updating header + exposed strip with 0-LSB pixel parity.
        let html = r#"<!doctype html><html><head><style>
            body { margin: 0; background: #fff; }
            @keyframes pulse { 0%, 100% { opacity: 0.35; } 50% { opacity: 1.0; } }
            .nav { position: fixed; top: 0; left: 0; width: 240px; height: 28px;
                   background: rgba(255,255,255,0.45); backdrop-filter: blur(4px); }
            .dot { width: 16px; height: 16px; margin-top: 120px; margin-left: 24px;
                   background: #2563eb; animation: pulse 1s linear infinite; }
        </style></head><body>
            <div class="nav"></div>
            <div style="height:60px;background:#ef4444"></div>
            <div class="dot"></div>
            <div style="height:260px;background:#3b82f6"></div>
        </body></html>"#;
        let mut doc = Document::new()?;
        doc.set_document_html(html)?;
        let mut opts = RenderOptions::new(240.0);
        opts.viewport_height = 240.0;
        opts.device_scale = 1.0;
        opts.canvas_covers_viewport = true;
        opts.system_fonts = false;

        let mut renderer = ViewportRenderer::new();
        doc.set_transition_time_ms(0.0);
        let f0 = renderer.render_document_view(&doc, &opts)?;
        assert_eq!(f0.image, render_live_document_view(&doc, &opts)?.image);

        // Advance animation below the blurred header: zero cascade/layout AND
        // zero BackdropFilter fallback, dirty rect strictly below header!
        doc.set_transition_time_ms(250.0);
        let f_anim = renderer.render_document_view(&doc, &opts)?;
        assert_eq!(f_anim.image, render_live_document_view(&doc, &opts)?.image);
        assert_eq!(renderer.last_damage_report().path, RenderPath::Incremental);
        assert!(renderer.last_stats().reused_scene);
        assert!(renderer.last_stats().blitted_previous);
        assert!(
            renderer.last_stats().dirty_pixels < (240 * 240) / 10,
            "localized dot animation below backdrop-filter header dirtied {} px",
            renderer.last_stats().dirty_pixels
        );

        // Scroll behind the fixed blurred header: incremental blit + exact match.
        doc.set_scroll_offset(0, 20);
        let f_scroll = renderer.render_document_view(&doc, &opts)?;
        assert_eq!(
            f_scroll.image,
            render_live_document_view(&doc, &opts)?.image
        );
        assert_eq!(renderer.last_damage_report().path, RenderPath::Incremental);
        assert!(renderer.last_stats().blitted_previous);

        // Bounded cache byte eviction across repeated navigations.
        let dir_a = unique_temp_dir("nav-a")?;
        let dir_b = unique_temp_dir("nav-b")?;
        std::fs::write(
            dir_a.join("big.png"),
            encode_solid_rgba_png(64, 64, [20, 40, 200, 255]),
        )?;
        std::fs::write(
            dir_b.join("big.png"),
            encode_solid_rgba_png(64, 64, [200, 40, 20, 255]),
        )?;
        let mut nav_doc = Document::new()?;
        nav_doc.set_document_html(
            r#"<!doctype html><html><body style="margin:0"><img src="big.png" width="64" height="64"></body></html>"#,
        )?;
        renderer.set_max_cache_bytes(4096);
        for nav_dir in [&dir_a, &dir_b] {
            opts.document_dir = Some(nav_dir.clone());
            let frame = renderer.render_document_view(&nav_doc, &opts)?;
            assert_eq!(
                frame.image,
                render_live_document_view(&nav_doc, &opts)?.image
            );
            assert_eq!(
                renderer.last_damage_report().path,
                RenderPath::FullFallback(FallbackReason::FirstFrame)
            );
            assert!(
                renderer
                    .live_cache
                    .as_ref()
                    .map_or(0, LiveRenderCache::approx_bytes)
                    <= 4096
            );
        }
        renderer.clear_caches();
        assert_eq!(renderer.approx_cache_bytes(), 0);

        let _ = std::fs::remove_dir_all(&dir_a);
        let _ = std::fs::remove_dir_all(&dir_b);
        Ok(())
    }

    #[test]
    fn compositor_keyframes_retarget_without_cascade_and_cull_offscreen_paint_animations()
    -> Result<(), Box<dyn std::error::Error>> {
        // Combines:
        // 1) A visible finite opacity + transform animation (compositor-only).
        // 2) An offscreen `mask-position` paint-only animation below the fold
        //    (like `withaux.com`'s `.read--lit`/`.motif--dots`), which must be
        //    culled while offscreen without disqualifying the visible fast path!
        let html = r#"<!doctype html><html><head><style>
            body { margin: 0; background: #ffffff; }
            @keyframes slideFade {
                0% { opacity: 0.25; transform: translateX(0px); }
                100% { opacity: 1.0; transform: translateX(40px); }
            }
            @keyframes offscreenMask {
                0% { mask-position: 0% 0%; }
                100% { mask-position: 100% 0%; }
            }
            .pill { width: 32px; height: 20px; margin: 16px; background: #0ea5e9;
                    border-radius: 6px; animation: slideFade 400ms linear 1 forwards; }
            .spacer { height: 900px; background: #f8fafc; }
            .offscreen { width: 80px; height: 40px; background: #10b981;
                         animation: offscreenMask 2s linear infinite; }
        </style></head><body>
            <div class="pill"></div>
            <div class="spacer"></div>
            <div class="offscreen"></div>
        </body></html>"#;

        let mut doc = Document::new()?;
        doc.set_document_html(html)?;
        let mut opts = RenderOptions::new(220.0);
        opts.viewport_height = 160.0;
        opts.device_scale = 2.0;
        opts.canvas_covers_viewport = true;
        opts.system_fonts = false;

        let mut renderer = ViewportRenderer::new();
        for (idx, t_ms) in [0.0, 200.0, 400.0, 600.0].into_iter().enumerate() {
            doc.set_transition_time_ms(t_ms);
            let got = renderer.render_document_view(&doc, &opts)?;
            let want = render_live_document_view(&doc, &opts)?;
            assert_eq!(
                got.image, want.image,
                "fast compositor animation frame idx={idx} t={t_ms} must match cold reference"
            );
            if idx == 1 || idx == 2 {
                assert!(renderer.last_stats().reused_scene);
                assert_eq!(renderer.last_damage_report().path, RenderPath::Incremental);
                assert!(renderer.last_stats().dirty_pixels < (440 * 320) / 4);
            } else if idx == 3 {
                // Visible finite animation settled; only offscreen animation remains -> NoOp!
                assert!(renderer.last_stats().reused_scene);
                assert_eq!(renderer.last_damage_report().path, RenderPath::NoOp);
                assert_eq!(renderer.last_damage_report().pixels_rasterized, 0);
            }
        }
        Ok(())
    }

    #[test]
    fn canvas_only_draws_reuse_scene_and_match_cold_pixels()
    -> Result<(), Box<dyn std::error::Error>> {
        let html = r#"<!doctype html><html><body style="margin:0;background:#ffffff">
            <div style="height:28px;background:#0f172a"></div>
            <canvas id="c" width="60" height="40" style="display:block;margin:12px"></canvas>
            <div style="height:140px;background:#e2e8f0"></div>
        </body></html>"#;

        let mut doc = Document::new()?;
        doc.set_document_html(html)?;
        let canvas = doc.get_element_by_id("c")?.ok_or("missing #c")?;
        let mut fill = ae_dom::CanvasFill {
            bitmap_width: 60,
            bitmap_height: 40,
            color_space: ae_dom::CanvasColorSpace::Srgb,
            x: 0.0,
            y: 0.0,
            width: 60.0,
            height: 40.0,
            color: [37, 99, 235, 255],
        };
        doc.fill_canvas_rect(canvas, fill)?;

        let mut opts = RenderOptions::new(220.0);
        opts.viewport_height = 200.0;
        opts.device_scale = 2.0;
        opts.canvas_covers_viewport = true;
        opts.system_fonts = false;

        let mut renderer = ViewportRenderer::new();
        let f0 = renderer.render_document_view(&doc, &opts)?;
        assert_eq!(f0.image, render_live_document_view(&doc, &opts)?.image);

        // Mutate ONLY the `<canvas>` bitmap (zero DOM/style mutations):
        fill.x = 10.0;
        fill.y = 8.0;
        fill.width = 24.0;
        fill.height = 20.0;
        fill.color = [234, 88, 12, 255];
        doc.fill_canvas_rect(canvas, fill)?;

        let f1 = renderer.render_document_view(&doc, &opts)?;
        let ref1 = render_live_document_view(&doc, &opts)?;
        assert_ne!(f0.image, f1.image);
        assert_eq!(f1.image, ref1.image);
        assert!(renderer.last_stats().reused_scene);
        assert!(renderer.last_stats().blitted_previous);
        assert_eq!(renderer.last_damage_report().path, RenderPath::Incremental);
        assert!(
            renderer.last_stats().dirty_pixels < (440 * 400) / 8,
            "canvas-only update dirtied {} px",
            renderer.last_stats().dirty_pixels
        );
        Ok(())
    }

    #[test]
    fn backdrop_filter_child_animation_does_not_expand_header_dirty_rect()
    -> Result<(), Box<dyn std::error::Error>> {
        // 1. An animated child `.dot` painted ON TOP of a full-width blurred header
        //    must keep dirty area confined to the dot (not the entire header) while
        //    matching cold full-frame pixels bit-for-bit.
        let html_child_above = r#"<!doctype html><html><head><style>
            body { margin: 0; background: #0b0d10; }
            .stripes { position: absolute; left: 0; top: 0; width: 480px; height: 140px;
                       background: linear-gradient(90deg, #ef4444, #3b82f6, #10b981); }
            header { position: fixed; top: 0; left: 0; right: 0; height: 52px;
                     background: rgba(11, 13, 16, 0.55); backdrop-filter: blur(14px);
                     display: flex; align-items: center; padding: 0 20px; }
            @keyframes pulse { 0% { opacity: 0.3; } 100% { opacity: 1.0; } }
            .dot { width: 12px; height: 12px; border-radius: 6px; background: #22c55e;
                   animation: pulse 400ms linear infinite; }
        </style></head><body>
            <div class="stripes"></div>
            <header><div class="dot"></div></header>
        </body></html>"#;

        let mut doc = Document::new()?;
        doc.set_document_html(html_child_above)?;
        let mut opts = RenderOptions::new(480.0);
        opts.viewport_height = 140.0;
        opts.device_scale = 2.0;
        opts.canvas_covers_viewport = true;
        opts.system_fonts = false;

        let mut renderer = ViewportRenderer::new();
        doc.set_transition_time_ms(0.0);
        let f0 = renderer.render_document_view(&doc, &opts)?;
        assert_eq!(f0.image, render_live_document_view(&doc, &opts)?.image);

        doc.set_transition_time_ms(200.0);
        let f1 = renderer.render_document_view(&doc, &opts)?;
        let ref1 = render_live_document_view(&doc, &opts)?;
        assert_eq!(
            f1.image, ref1.image,
            "child animated on top of backdrop-filter must match cold reference bit-for-bit"
        );
        assert!(renderer.last_stats().reused_scene);
        assert_eq!(renderer.last_damage_report().path, RenderPath::Incremental);
        // Header is 960 x 104 = 99,840 dev px; dot is only 24 x 24 = 576 dev px.
        assert!(
            renderer.last_stats().dirty_pixels <= 2_500,
            "child painted above backdrop expanded dirty area to {} px (header is ~99,840 px)",
            renderer.last_stats().dirty_pixels
        );

        // 2. Conversely, an animated element painted BEHIND the blurred header
        //    overlapping its blur halo MUST expand the header output rect and
        //    match cold full-frame pixels bit-for-bit.
        let html_behind = r#"<!doctype html><html><head><style>
            body { margin: 0; background: #0b0d10; }
            @keyframes drift { 0% { transform: translateX(0px); } 100% { transform: translateX(40px); } }
            .behind { position: absolute; left: 40px; top: 8px; width: 40px; height: 36px;
                      background: #f59e0b; animation: drift 400ms linear infinite; }
            header { position: fixed; top: 0; left: 0; right: 0; height: 52px;
                     background: rgba(11, 13, 16, 0.45); backdrop-filter: blur(8px); }
        </style></head><body>
            <div class="behind"></div>
            <header></header>
        </body></html>"#;

        let mut doc2 = Document::new()?;
        doc2.set_document_html(html_behind)?;
        let mut renderer2 = ViewportRenderer::new();
        doc2.set_transition_time_ms(0.0);
        let g0 = renderer2.render_document_view(&doc2, &opts)?;
        assert_eq!(g0.image, render_live_document_view(&doc2, &opts)?.image);

        doc2.set_transition_time_ms(200.0);
        let g1 = renderer2.render_document_view(&doc2, &opts)?;
        let ref_g1 = render_live_document_view(&doc2, &opts)?;
        assert_eq!(
            g1.image, ref_g1.image,
            "element animated behind backdrop-filter must expand header and match cold reference"
        );
        assert_eq!(renderer2.last_damage_report().path, RenderPath::Incremental);
        assert!(
            renderer2.last_stats().dirty_pixels >= 960 * 104,
            "element behind backdrop must dirty header output rect, got {} px",
            renderer2.last_stats().dirty_pixels
        );
        Ok(())
    }

    #[test]
    fn removing_multiple_elements_before_backdrop_filter_invalidates_backdrop()
    -> Result<(), Box<dyn std::error::Error>> {
        // Removing 2+ elements before a matched suffix containing a blurred
        // header (where the second removed element overlaps the backdrop halo)
        // must still invalidate the header and match cold pixels bit-for-bit.
        let html_remove = r#"<!doctype html><html><head><style>
            body { margin: 0; background: #0b0d10; }
            #a { position: absolute; left: 10px; top: 90px; width: 30px; height: 20px; background: #3b82f6; }
            #b { position: absolute; left: 80px; top: 10px; width: 60px; height: 32px; background: #f97316; }
            header { position: fixed; top: 0; left: 0; right: 0; height: 52px;
                     background: rgba(11, 13, 16, 0.45); backdrop-filter: blur(10px); }
        </style></head><body id="root">
            <div id="a"></div>
            <div id="b"></div>
            <header></header>
        </body></html>"#;

        let mut opts = RenderOptions::new(480.0);
        opts.viewport_height = 140.0;
        opts.device_scale = 2.0;
        opts.canvas_covers_viewport = true;
        opts.system_fonts = false;

        let mut doc = Document::new()?;
        doc.set_document_html(html_remove)?;
        let mut renderer = ViewportRenderer::new();
        let before_remove = renderer.render_document_view(&doc, &opts)?;
        assert_eq!(
            before_remove.image,
            render_live_document_view(&doc, &opts)?.image
        );

        let body = doc.get_element_by_id("root")?.ok_or("missing #root")?;
        let el_a = doc.get_element_by_id("a")?.ok_or("missing #a")?;
        let el_b = doc.get_element_by_id("b")?.ok_or("missing #b")?;
        doc.remove_child(body, el_a)?;
        doc.remove_child(body, el_b)?;

        let after_remove = renderer.render_document_view(&doc, &opts)?;
        let cold_after_remove = render_live_document_view(&doc, &opts)?;
        assert_eq!(
            after_remove.image, cold_after_remove.image,
            "removing 2+ elements before a backdrop-filter header must invalidate the backdrop"
        );
        assert_ne!(before_remove.image, after_remove.image);
        Ok(())
    }

    #[test]
    fn aux_trigger_reduced_reuses_scene_from_frame_one_and_skips_unrelated_backdrop()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicBool, Ordering};

        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        listener.set_nonblocking(true)?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let png = encode_solid_rgba_png(320, 180, [37, 99, 235, 255]);
        let server = std::thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                if let Ok((mut stream, _)) = listener.accept() {
                    let _ = stream.set_nonblocking(false);
                    let mut buf = [0u8; 2048];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req.split_whitespace().nth(1).unwrap_or("/");
                    let (ct, body): (&str, &[u8]) = if path == "/assets/delayed.css" {
                        (
                            "text/css; charset=utf-8",
                            b"body{border-top:6px solid #2563eb;}\n",
                        )
                    } else {
                        ("image/png", &png)
                    };
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(header.as_bytes());
                    let _ = stream.write_all(body);
                } else {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
            }
        });

        let html = "<!doctype html><html lang='en'><head><meta charset='utf-8'>\
            <link rel='stylesheet' href='/assets/delayed.css'>\
            <style>\
            body{margin:0;background:#0b0d10;color:#f4f4f5}\
            nav{position:sticky;top:0;height:44px;background:rgba(11,13,16,0.78);backdrop-filter:blur(12px);border-bottom:1px solid #27272a}\
            .hero{max-width:480px;margin:28px auto;text-align:center;container-type:inline-size}\
            .badge{display:inline-block;padding:6px 14px;border-radius:999px;background:#1d4ed8;color:#fff;box-shadow:0 6px 20px rgba(29,78,216,0.35)}\
            .hero-img{display:block;margin:18px auto;border-radius:12px;box-shadow:0 12px 32px rgba(0,0,0,0.45)}\
            @keyframes pulse { 0% { opacity: 0.65; transform: translateY(0px); } 50% { opacity: 1; transform: translateY(-4px); } 100% { opacity: 0.65; transform: translateY(0px); } }\
            .badge { animation: pulse 2s ease-in-out infinite; }\
            </style></head><body>\
            <nav>Sticky Nav</nav>\
            <section class='hero'><div class='badge'>Active</div>\
            <img class='hero-img' src='/img/card-1.png' width='320' height='180' alt='Hero'></section>\
            </body></html>";
        let mut doc = Document::new()?;
        doc.set_document_html(html)?;
        let cache = ae_shell_headless::net_loader::SharedSubresourceCache::new();
        let mut opts = RenderOptions::new(480.0);
        opts.viewport_height = 360.0;
        opts.device_scale = 2.0;
        opts.canvas_covers_viewport = true;
        opts.system_fonts = false;
        opts.subresource_cache = Some(cache);
        opts.document_url = Some(format!("http://127.0.0.1:{port}/aux-trigger-reduced"));

        let mut renderer = ViewportRenderer::new();
        for (idx, t_ms) in [0.0, 200.0, 333.0, 400.0, 1000.0].into_iter().enumerate() {
            doc.set_transition_time_ms(t_ms);
            let got = renderer.render_document_view(&doc, &opts)?;
            let want = render_live_document_view(&doc, &opts)?;
            if idx >= 1 {
                let has_sprite = renderer
                    .last
                    .as_ref()
                    .and_then(|c| c.retained_paint.as_ref())
                    .is_some_and(|r| r.sprite_cache.is_some());
                assert!(has_sprite, "frame {idx} (t={t_ms}) must use sprite cache");
                assert!(renderer.last_stats().reused_scene);
                assert_eq!(renderer.last_damage_report().path, RenderPath::Incremental);
                assert!(renderer.last_stats().dirty_pixels <= 90_000);
            }
            assert_eq!(got.image, want.image, "frame {idx} (t={t_ms}) mismatch");
        }
        doc.set_transition_time_ms(1000.0);
        let owned_ref = render_live_document_view(&doc, &opts)?;
        let borrowed = renderer.render_document_view_borrowed(&doc, &opts)?;
        assert_eq!(*borrowed.image, owned_ref.image);
        assert_eq!(borrowed.scroll, owned_ref.scroll);
        assert_eq!(
            borrowed.has_active_animations,
            owned_ref.has_active_animations
        );

        stop.store(true, Ordering::Relaxed);
        let _ = server.join();
        Ok(())
    }

    #[test]
    fn sprite_cache_composites_under_static_foreground_and_flushes_on_scroll()
    -> Result<(), Box<dyn std::error::Error>> {
        // Animated pill slides behind both a semi-transparent and an opaque
        // static foreground overlay, then scrolls cleanly without ghosting.
        let html = r#"<!doctype html><html><head><style>
            body { margin: 0; background: #0f172a; }
            @keyframes slide {
                0% { opacity: 0.5; transform: translateX(0px); }
                100% { opacity: 1.0; transform: translateX(40px); }
            }
            .pill { position: absolute; left: 20px; top: 30px; width: 32px; height: 24px;
                    border-radius: 8px; background: #38bdf8; animation: slide 400ms linear infinite; }
            .veil { position: absolute; left: 36px; top: 24px; width: 24px; height: 36px;
                    background: rgba(244, 63, 94, 0.45); }
            .cap { position: absolute; left: 60px; top: 24px; width: 20px; height: 36px;
                   background: #22c55e; }
            .spacer { height: 500px; }
        </style></head><body>
            <div class="pill"></div>
            <div class="veil"></div>
            <div class="cap"></div>
            <div class="spacer"></div>
        </body></html>"#;

        let mut doc = Document::new()?;
        doc.set_document_html(html)?;
        let mut opts = RenderOptions::new(200.0);
        opts.viewport_height = 160.0;
        opts.device_scale = 2.0;
        opts.canvas_covers_viewport = true;
        opts.system_fonts = false;

        let mut renderer = ViewportRenderer::new();
        for (idx, t_ms) in [0.0, 200.0, 400.0].into_iter().enumerate() {
            doc.set_transition_time_ms(t_ms);
            let got = renderer.render_document_view(&doc, &opts)?;
            let want = render_live_document_view(&doc, &opts)?;
            assert_eq!(
                got.image, want.image,
                "foreground-overlaid sprite frame {idx} (t={t_ms}) must match cold pixels bit-for-bit"
            );
            if idx >= 1 {
                let cache = renderer
                    .last
                    .as_ref()
                    .and_then(|c| c.retained_paint.as_ref())
                    .and_then(|r| r.sprite_cache.as_ref());
                assert!(cache.is_some(), "frame {idx} must hit sprite cache");
                assert!(
                    cache.is_some_and(|c| c.clean_fg.is_some()),
                    "frame {idx} must retain static foreground overlay"
                );
            }
        }

        // Scroll after sprite-cached frames: must flush stale chunk units and match cold render.
        doc.set_scroll_offset(0, 16);
        let scrolled = renderer.render_document_view(&doc, &opts)?;
        let want_scrolled = render_live_document_view(&doc, &opts)?;
        assert_eq!(
            scrolled.image, want_scrolled.image,
            "scrolling after sprite-cached animation must match cold reference bit-for-bit"
        );
        Ok(())
    }

    #[test]
    fn sprite_cache_falls_back_cleanly_when_entering_later_backdrop_filter()
    -> Result<(), Box<dyn std::error::Error>> {
        // Animated box starts clear of a later backdrop-filter overlay (using
        // the sprite cache at t=200ms), then translates under the backdrop at
        // t=400ms — triggering safe fallback with zero ghosting at t=200ms pos.
        let html = r#"<!doctype html><html><head><style>
            body { margin: 0; background: #0b0d10; }
            @keyframes move {
                0% { transform: translateX(0px); }
                50% { transform: translateX(30px); }
                100% { transform: translateX(120px); }
            }
            .box { position: absolute; left: 8px; top: 20px; width: 24px; height: 24px;
                   background: #f59e0b; animation: move 400ms linear 1 forwards; }
            .glass { position: absolute; left: 100px; top: 0px; width: 80px; height: 80px;
                     background: rgba(255, 255, 255, 0.25); backdrop-filter: blur(6px); }
        </style></head><body>
            <div class="box"></div>
            <div class="glass"></div>
        </body></html>"#;

        let mut doc = Document::new()?;
        doc.set_document_html(html)?;
        let mut opts = RenderOptions::new(220.0);
        opts.viewport_height = 100.0;
        opts.device_scale = 2.0;
        opts.canvas_covers_viewport = true;
        opts.system_fonts = false;

        let mut renderer = ViewportRenderer::new();
        for (idx, t_ms) in [0.0, 200.0, 400.0].into_iter().enumerate() {
            doc.set_transition_time_ms(t_ms);
            let got = renderer.render_document_view(&doc, &opts)?;
            let want = render_live_document_view(&doc, &opts)?;
            assert_eq!(
                got.image, want.image,
                "backdrop transition frame {idx} (t={t_ms}) must match cold pixels bit-for-bit"
            );
            if idx == 1 {
                assert!(
                    renderer
                        .last
                        .as_ref()
                        .and_then(|c| c.retained_paint.as_ref())
                        .and_then(|r| r.sprite_cache.as_ref())
                        .is_some(),
                    "frame 1 clear of backdrop should use sprite cache"
                );
            } else if idx == 2 {
                assert!(
                    renderer
                        .last
                        .as_ref()
                        .and_then(|c| c.retained_paint.as_ref())
                        .and_then(|r| r.sprite_cache.as_ref())
                        .is_none(),
                    "frame 2 entering later backdrop must fall back cleanly"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn hit_test_matches_painted_pixels_across_transform_fixed_sticky_and_nested_scroll()
    -> Result<(), Box<dyn std::error::Error>> {
        let html = r#"<!doctype html><html><head><style>
            body { margin: 0; height: 900px; background: #ffffff; }
            #hdr { position: fixed; left: 0; top: 0; width: 200px; height: 40px;
                   background: #102030; z-index: 5; }
            .spacer { height: 80px; }
            #sticky { position: sticky; top: 40px; width: 120px; height: 30px;
                      background: #204060; z-index: 4; }
            #shifted { position: absolute; left: 10px; top: 180px; width: 50px; height: 30px;
                       transform: translate(90px, 10px); background: #cc2222; }
            #scroller { position: absolute; left: 10px; top: 240px; width: 140px; height: 60px;
                        overflow-y: auto; background: #eeeeee; }
            #item-a { width: 120px; height: 50px; background: #22aa22; }
            #item-b { width: 120px; height: 50px; background: #2222cc; }
        </style></head><body>
            <div id="hdr"></div>
            <div class="spacer"></div>
            <div id="sticky"></div>
            <div id="shifted"></div>
            <div id="scroller">
                <div id="item-a"></div>
                <div id="item-b"></div>
            </div>
        </body></html>"#;

        let mut doc = Document::new()?;
        doc.set_document_html(html)?;
        let hdr = doc.get_element_by_id("hdr")?.ok_or("missing #hdr")?;
        let sticky = doc.get_element_by_id("sticky")?.ok_or("missing #sticky")?;
        let shifted = doc
            .get_element_by_id("shifted")?
            .ok_or("missing #shifted")?;
        let scroller = doc
            .get_element_by_id("scroller")?
            .ok_or("missing #scroller")?;
        let item_a = doc.get_element_by_id("item-a")?.ok_or("missing #item-a")?;
        let item_b = doc.get_element_by_id("item-b")?.ok_or("missing #item-b")?;

        let mut opts = RenderOptions::new(240.0);
        opts.viewport_height = 360.0;
        opts.device_scale = 2.0;
        opts.canvas_covers_viewport = true;
        opts.system_fonts = false;

        let mut renderer = ViewportRenderer::new();
        let _ = renderer.render_document_view(&doc, &opts)?;

        // Transformed `#shifted` lives visually at x=[100,150], y=[190,220].
        assert_ne!(
            renderer.hit_test_viewport_point(25.0, 195.0)?,
            Some(shifted)
        );
        assert_eq!(
            renderer.hit_test_viewport_point(120.0, 200.0)?,
            Some(shifted)
        );
        let shifted_bounds = renderer
            .element_viewport_bounds(shifted)?
            .ok_or("missing shifted bounds")?;
        assert!((shifted_bounds.x0 - 100.0).abs() <= 0.5);
        assert!((shifted_bounds.y0 - 190.0).abs() <= 0.5);

        // Nested scroller starts showing `#item-a` at y=[240,290].
        assert_eq!(renderer.hit_test_viewport_point(50.0, 265.0)?, Some(item_a));
        let scroller_info = renderer
            .scroll_container_at_viewport_point(50.0, 265.0)?
            .ok_or("missing nested scroll container")?;
        assert_eq!(scroller_info.dom_node, scroller);
        assert!((scroller_info.max_scroll_y - 40.0).abs() <= 0.5);

        // Scroll nested `#scroller` down 40px: both painted pixels and hit-test move to `#item-b`.
        doc.set_element_scroll_offset(scroller, 0.0, 40.0);
        let frame_nested = renderer.render_document_view(&doc, &opts)?;
        assert_eq!(renderer.hit_test_viewport_point(50.0, 275.0)?, Some(item_b));
        // Sample pixel at CSS (50, 275) => device (100, 550) at 2x DPR: must be blue `#2222cc`!
        let px_idx = ((550 * frame_nested.image.width as usize) + 100) * 4;
        assert!(
            frame_nested.image.pixels[px_idx + 2] > 180 && frame_nested.image.pixels[px_idx] < 60,
            "nested scroll pixel at (50,275) should be blue #item-b, got {:?}",
            &frame_nested.image.pixels[px_idx..px_idx + 4]
        );

        // Scroll page down by 100px: fixed `#hdr` stays at y=[0,40], sticky `#sticky` pins at y=[40,70],
        // and `#shifted` moves up by 100px to viewport y=[90,120].
        doc.set_scroll_offset(0, 100);
        let _ = renderer.render_document_view(&doc, &opts)?;
        assert_eq!(renderer.hit_test_viewport_point(50.0, 20.0)?, Some(hdr));
        assert_eq!(renderer.hit_test_viewport_point(50.0, 55.0)?, Some(sticky));
        assert_eq!(
            renderer.hit_test_viewport_point(120.0, 100.0)?,
            Some(shifted)
        );
        Ok(())
    }

    #[test]
    fn hit_test_tracks_live_compositor_animation_and_dpr_zoom()
    -> Result<(), Box<dyn std::error::Error>> {
        let html = r#"<!doctype html><html><head><style>
            body { margin: 0; background: #ffffff; }
            @keyframes slide {
                0% { transform: translateX(0px); }
                100% { transform: translateX(100px); }
            }
            #pill { position: absolute; left: 10px; top: 20px; width: 40px; height: 30px;
                    background: #e11d48; animation: slide 1000ms linear 1 forwards; }
        </style></head><body><div id="pill"></div></body></html>"#;

        let mut doc = Document::new()?;
        doc.set_document_html(html)?;
        let pill = doc.get_element_by_id("pill")?.ok_or("missing #pill")?;

        // Simulate 1.25x zoom on a 2.0x Retina display (effective device_scale = 2.5,
        // CSS viewport = window_pt / 1.25).
        let mut opts = RenderOptions::new(240.0 / 1.25);
        opts.viewport_height = 120.0 / 1.25;
        opts.device_scale = 2.5;
        opts.canvas_covers_viewport = true;
        opts.system_fonts = false;

        let mut renderer = ViewportRenderer::new();
        doc.set_transition_time_ms(0.0);
        let _ = renderer.render_document_view(&doc, &opts)?;
        assert_eq!(renderer.hit_test_viewport_point(30.0, 35.0)?, Some(pill));
        assert_ne!(renderer.hit_test_viewport_point(120.0, 35.0)?, Some(pill));

        // Advance to t=1000ms on the compositor fast path (no full layout rebuild!):
        // live `PaintPropertyTrees` moves `#pill` to x=[110,150].
        doc.set_transition_time_ms(1000.0);
        let _ = renderer.render_document_view(&doc, &opts)?;
        assert!(
            renderer.last_stats().reused_scene,
            "compositor keyframe advance should reuse scene"
        );
        assert_ne!(renderer.hit_test_viewport_point(30.0, 35.0)?, Some(pill));
        assert_eq!(renderer.hit_test_viewport_point(125.0, 35.0)?, Some(pill));
        let bounds = renderer
            .element_viewport_bounds(pill)?
            .ok_or("missing animated pill bounds")?;
        assert!((bounds.x0 - 110.0).abs() <= 0.5);
        assert!((bounds.x1 - 150.0).abs() <= 0.5);
        Ok(())
    }
}
