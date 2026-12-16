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
use ae_dom::{Document, DomError};
use ae_layout::{Fragment, FragmentKind, FragmentTree};
use ae_paint::{
    DecorationGeometry, DecorationMetrics, DisplayListBuilder, FontFaceId, ImagePaintStore,
    PaintError, TextProvider, fragment_slot, lower_display_list_with_text_scaled,
};
use ae_raster::{
    AffineTransform, CpuRasterizer, DisplayCommand, DisplayScene, FaceId, FillRule, GlyphAtlas,
    GlyphKey, GlyphMask, GradientKind, Image, LayerFilter, LinearColor, LinearGradient,
    OutlineSource, Path, PathCommand, Point, RasterError, Rect,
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

/// Default upper bound on heap bytes retained inside [`ViewportRenderer`]'s
/// live subresource/image/glyph cache (`64 MiB`).
pub const DEFAULT_LIVE_CACHE_MAX_BYTES: usize = 64 * 1024 * 1024;

/// Shared process-wide font set used by `ae-shell` hit-testing, chrome UI,
/// internal pages, and incremental viewport rendering.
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
        let frame = self.last.as_ref().map_or(0, |c| c.image.pixels.len());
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
        let dom_fp = document_fingerprint(document).map_err(|err| err.to_string())?;
        let anim_bits = document.transition_time_ms().to_bits();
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
            && let Some(frame) = self.try_fast_reuse_render(
                surface,
                dpr,
                options,
                &nav_key,
                subresource_cache_len,
                live_rev,
                requested_scroll,
                dom_fp,
                anim_bits,
                started,
            )?
        {
            return Ok(frame);
        }

        let built = self.prepare_built_scene(document, options, css_w, css_h, dpr)?;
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
        }

        let render_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        Ok(self.record_built_frame(
            surface,
            nav_key,
            subresource_cache_len,
            dom_fp,
            anim_bits,
            built,
            result,
            render_us,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn record_built_frame(
        &mut self,
        surface: SurfaceKey,
        nav_key: NavigationKey,
        subresource_cache_len: usize,
        dom_fp: u64,
        anim_bits: u64,
        built: BuiltDocumentScene,
        result: CompositeResult,
        render_us: u64,
    ) -> LiveFrame {
        let pixels_uploaded = if result.path == RenderPath::NoOp {
            0
        } else {
            u64::from(surface.dev_w).saturating_mul(u64::from(surface.dev_h))
        };
        let dirty_rects_count = result.dirty_rects.len();
        let dirty_pixels_count = result.dirty_pixels;
        let blitted = result.blitted;
        let frame = LiveFrame {
            image: result.image.clone(),
            content_height: built.content_height,
            scroll: built.scroll,
            has_active_animations: built.has_active_animations,
        };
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
            anim_time_bits: anim_bits,
            doc_units: built.doc_units,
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
        frame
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

        let doc_units = lower_fragment_tree_to_units(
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
            has_fixed_or_sticky,
            scroll_mode,
            resource_revision: prepared.resource_revision,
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
        anim_bits: u64,
        started: Instant,
    ) -> Result<Option<LiveFrame>, String> {
        let Some(prev) = self.last.as_mut() else {
            return Ok(None);
        };
        if !(prev.surface == surface
            && prev.nav_key == *nav_key
            && prev.subresource_cache_len == subresource_cache_len
            && prev.resource_revision == live_rev
            && prev.dom_fingerprint == dom_fp
            && (!prev.has_active_animations || prev.anim_time_bits == anim_bits))
        {
            return Ok(None);
        }
        let scroll = clamp_scroll_dims(
            requested_scroll,
            prev.root_width,
            prev.content_height.max(prev.root_height),
            options,
        );
        if scroll == prev.scroll {
            let render_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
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
                has_active_animations: prev.has_active_animations,
            };
            return Ok(Some(LiveFrame {
                image: prev.image.clone(),
                content_height: prev.content_height,
                scroll,
                has_active_animations: prev.has_active_animations,
            }));
        }
        // Pure-scroll fast path without re-layout requires no fixed/sticky
        // overlays and exact integer DPR scroll steps.
        if prev.has_fixed_or_sticky || prev.scroll_mode == ScrollMode::Baked || dpr.fract() != 0.0 {
            return Ok(None);
        }
        let result = composite_scroll_only(
            &prev.image,
            prev.scroll,
            scroll,
            dpr,
            options.background,
            &prev.doc_units,
        )?;
        let render_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        prev.scroll = scroll;
        prev.image = result.image.clone();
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
            has_active_animations: prev.has_active_animations,
        };
        Ok(Some(LiveFrame {
            image: result.image,
            content_height: prev.content_height,
            scroll,
            has_active_animations: prev.has_active_animations,
        }))
    }

    fn composite_or_rasterize_built(
        &self,
        surface: SurfaceKey,
        dpr: f64,
        background: LinearColor,
        nav_key: &NavigationKey,
        scene_scroll: (i32, i32),
        built: &BuiltDocumentScene,
    ) -> Result<CompositeResult, String> {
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
                &prev.doc_units,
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
                &prev.doc_units,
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
    scroll_mode: ScrollMode,
    dom_fingerprint: u64,
    anim_time_bits: u64,
    doc_units: Vec<SceneUnit>,
    image: Image,
}

struct BuiltDocumentScene {
    scroll: (i32, i32),
    root_width: f64,
    root_height: f64,
    content_height: f64,
    has_active_animations: bool,
    has_fixed_or_sticky: bool,
    scroll_mode: ScrollMode,
    resource_revision: u64,
    doc_units: Vec<SceneUnit>,
}

/// One top-level atomic command or balanced layer group (`Begin*`..`End*`) in
/// document-space device pixels, with its conservative bounding box and max
/// blur padding.
#[derive(Debug, Clone, PartialEq)]
struct SceneUnit {
    commands: Vec<DisplayCommand>,
    bounds: Option<Rect>,
    blur_pad_px: u32,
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

/// Fast deterministic fingerprint over DOM tree structure (including shadow
/// roots), attributes, text, `<canvas>` bitmaps, stylesheet disabled flags,
/// form control values, focus, hover, and selection so pure scroll / no-op
/// fast-paths never serve stale content after any mutation.
fn document_fingerprint(document: &Document) -> Result<u64, DomError> {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    document.focused_element().hash(&mut hasher);
    document.hovered_element().hash(&mut hasher);
    if let Some(range) = document.selection().range() {
        1u8.hash(&mut hasher);
        range.start().node.hash(&mut hasher);
        range.start().offset.hash(&mut hasher);
        range.end().node.hash(&mut hasher);
        range.end().offset.hash(&mut hasher);
    } else {
        0u8.hash(&mut hasher);
    }
    let mut stack = vec![document.root()];
    while let Some(slot) = stack.pop() {
        slot.hash(&mut hasher);
        let ntype = document.node_type(slot)?;
        ntype.hash(&mut hasher);
        match ntype {
            1 => {
                let tag = document.element_local_name(slot)?;
                tag.hash(&mut hasher);
                for name in document.attribute_names(slot)? {
                    name.hash(&mut hasher);
                    document.attribute(slot, &name)?.hash(&mut hasher);
                }
                if let Some(display) = document.control_display(slot)? {
                    format!("{display:?}").hash(&mut hasher);
                }
                if matches!(tag, "style" | "link") {
                    document.style_sheet_disabled(slot)?.hash(&mut hasher);
                }
                if let Some(bitmap) = document.canvas_bitmap(slot) {
                    1u8.hash(&mut hasher);
                    bitmap.width.hash(&mut hasher);
                    bitmap.height.hash(&mut hasher);
                    bitmap.color_space.as_str().hash(&mut hasher);
                    bitmap.rgba.hash(&mut hasher);
                }
                if let Some(shadow) = document.shadow_root_for_rendering(slot)? {
                    2u8.hash(&mut hasher);
                    stack.push(shadow);
                }
            }
            TEXT_NODE | 4 => {
                document.character_data(slot)?.hash(&mut hasher);
            }
            _ => {}
        }
        let mut child = document.last_child(slot)?;
        while let Some(c) = child {
            stack.push(c);
            child = document.previous_sibling(c)?;
        }
    }
    Ok(hasher.finish())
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
) -> Result<Vec<SceneUnit>, String> {
    let paint_styles = build_paint_styles(fragment_tree, styles, document);
    let mut builder = DisplayListBuilder::with_images(fragment_tree, &paint_styles, image_store);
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
    Ok(group_scene_units(&optimized_cmds))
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
    let image = rasterize_viewport_rect(doc_units, scene_scroll, dpr, full, background)?;
    Ok(CompositeResult {
        image,
        dirty_rects: vec![full.to_damage_rect()],
        dirty_pixels: full.area(),
        blitted: false,
        path: RenderPath::FullFallback(reason),
    })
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
    let has_backdrop = doc_units.iter().any(|u| u.has_backdrop_filter);

    if has_backdrop {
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

    let mut pixels = vec![0_u8; prev_image.pixels.len()];
    blit_shifted_pixels(prev_image, &mut pixels, delta_x, delta_y);
    let dirty = exposed_scroll_strips(dev_w, dev_h, delta_x, delta_y);
    let mut dirty_pixels = 0usize;
    let mut damage_rects = Vec::with_capacity(dirty.len());
    for rect in &dirty {
        dirty_pixels = dirty_pixels.saturating_add(rect.area());
        damage_rects.push(rect.to_damage_rect());
        let patch = rasterize_viewport_rect(doc_units, new_scroll, dpr, *rect, background)?;
        copy_patch_into(&mut pixels, dev_w, &patch, *rect);
    }
    let image = Image::new(dev_w, dev_h, pixels).map_err(|err| err.to_string())?;
    Ok(CompositeResult {
        image,
        dirty_rects: damage_rects,
        dirty_pixels,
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
    let has_backdrop = prev_units.iter().any(|u| u.has_backdrop_filter)
        || new_units.iter().any(|u| u.has_backdrop_filter);

    if has_backdrop {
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

    let mut dirty = exposed_scroll_strips(dev_w, dev_h, delta_x, delta_y);
    let (origin_x, origin_y) = scroll_origin_px(new_scroll, dpr);
    append_diff_dirty_rects(
        prev_units, new_units, origin_x, origin_y, dev_w, dev_h, &mut dirty,
    );
    let merged = coalesce_dirty_rects(dirty);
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
        let patch = rasterize_viewport_rect(new_units, new_scroll, dpr, *rect, background)?;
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
/// viewport device pixels.
fn append_diff_dirty_rects(
    old_units: &[SceneUnit],
    new_units: &[SceneUnit],
    origin_x: f32,
    origin_y: f32,
    dev_w: u32,
    dev_h: u32,
    out: &mut Vec<PixelRect>,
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

    let push_unit = |unit: &SceneUnit, out: &mut Vec<PixelRect>| {
        if let Some(b) = unit.bounds {
            let shifted = Rect {
                x0: b.x0 - origin_x,
                y0: b.y0 - origin_y,
                x1: b.x1 - origin_x,
                y1: b.y1 - origin_y,
            };
            if let Some(pr) = PixelRect::from_device_rect(shifted, unit.blur_pad_px, dev_w, dev_h) {
                out.push(pr);
            }
        }
    };

    for unit in &old_units[prefix..old_units.len() - suffix] {
        push_unit(unit, out);
    }
    for unit in &new_units[prefix..new_units.len() - suffix] {
        push_unit(unit, out);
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
    target: PixelRect,
    background: LinearColor,
) -> Result<Image, String> {
    let (origin_x, origin_y) = scroll_origin_px(scroll, dpr);
    let doc_target = Rect {
        x0: origin_x + f32_from_u32(target.x0),
        y0: origin_y + f32_from_u32(target.y0),
        x1: origin_x + f32_from_u32(target.x1),
        y1: origin_y + f32_from_u32(target.y1),
    };

    // Determine whether any intersecting unit carries a Gaussian blur layer so
    // we pad the local raster surface and crop back cleanly.
    let mut blur_pad = 0u32;
    for unit in doc_units {
        if unit_intersects(unit, doc_target) {
            blur_pad = blur_pad.max(unit.blur_pad_px);
        }
    }

    let pad_left = target.x0.saturating_sub(blur_pad);
    let pad_top = target.y0.saturating_sub(blur_pad);
    let pad_right = target.x1.saturating_add(blur_pad);
    let pad_bottom = target.y1.saturating_add(blur_pad);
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
    let rasterized = CpuRasterizer::new()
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

fn unit_intersects(unit: &SceneUnit, target: Rect) -> bool {
    let Some(b) = unit.bounds else {
        return false;
    };
    let pad = f32_from_u32(unit.blur_pad_px);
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
            let blur_pad_px = command_blur_pad(&commands[i]);
            units.push(SceneUnit {
                commands: vec![commands[i].clone()],
                bounds,
                blur_pad_px,
                has_backdrop_filter,
            });
            i += 1;
            continue;
        }
        let start = i;
        let mut depth = 0usize;
        let mut bounds: Option<Rect> = None;
        let mut blur_pad_px = 0u32;
        let mut has_backdrop_filter = false;
        while i < commands.len() {
            match &commands[i] {
                DisplayCommand::BeginLayer
                | DisplayCommand::BeginClipLayer
                | DisplayCommand::BeginAlphaMask => depth += 1,
                DisplayCommand::EndLayer { filter, .. } => {
                    blur_pad_px = blur_pad_px.max(filter_blur_pad(*filter));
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
                other => {
                    if matches!(other, DisplayCommand::BackdropFilter { .. }) {
                        has_backdrop_filter = true;
                    }
                    blur_pad_px = blur_pad_px.max(command_blur_pad(other));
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
            blur_pad_px,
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
        DisplayCommand::EndLayer { filter, .. } => filter_blur_pad(*filter),
        _ => 0,
    }
}

fn command_bounds(cmd: &DisplayCommand) -> Option<Rect> {
    match cmd {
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
        _ => translate_layer_or_media_command(cmd, dx, dy, shift),
    }
}

fn translate_layer_or_media_command(
    cmd: &DisplayCommand,
    dx: f32,
    dy: f32,
    shift: AffineTransform,
) -> DisplayCommand {
    let shift_clip = |clip: Option<Rect>| clip.map(|r| shift_rect_by(r, dx, dy));
    match cmd {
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
        _ => cmd.clone(),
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

fn build_paint_styles(
    tree: &FragmentTree,
    cascade: &StyleMap,
    document: &Document,
) -> ae_paint::StyleMap {
    let mut styles = ae_paint::StyleMap::new();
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
    styles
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
        let ref_img = CpuRasterizer::new().rasterize(&DisplayScene::new(
            120,
            64,
            LinearColor::WHITE,
            vec![original],
        )?)?;
        let opt_img = CpuRasterizer::new().rasterize(&DisplayScene::new(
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
        let ref_img = CpuRasterizer::new().rasterize(&DisplayScene::new(
            120,
            64,
            LinearColor::WHITE,
            vec![original],
        )?)?;
        let opt_img = CpuRasterizer::new().rasterize(&DisplayScene::new(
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
    fn backdrop_filter_reports_honest_fallback_and_cache_evicts_across_navigation()
    -> Result<(), Box<dyn std::error::Error>> {
        let html = r#"<!doctype html><html><body style="margin:0;background:#fff">
            <div style="height:80px;background:#ef4444"></div>
            <div style="position:fixed;top:0;left:0;width:120px;height:40px;background:rgba(255,255,255,0.4);backdrop-filter:blur(4px)"></div>
            <div style="height:260px;background:#3b82f6"></div>
        </body></html>"#;
        let mut doc = Document::new()?;
        doc.set_document_html(html)?;
        let mut opts = RenderOptions::new(160.0);
        opts.viewport_height = 120.0;
        opts.device_scale = 1.0;
        opts.canvas_covers_viewport = true;
        opts.system_fonts = false;

        let mut renderer = ViewportRenderer::new();
        let f0 = renderer.render_document_view(&doc, &opts)?;
        assert_eq!(f0.image, render_live_document_view(&doc, &opts)?.image);
        doc.set_scroll_offset(0, 20);
        let f1 = renderer.render_document_view(&doc, &opts)?;
        assert_eq!(f1.image, render_live_document_view(&doc, &opts)?.image);
        assert_eq!(
            renderer.last_damage_report().path,
            RenderPath::FullFallback(FallbackReason::BackdropFilter)
        );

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
}
