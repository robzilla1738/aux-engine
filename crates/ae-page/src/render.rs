//! HTML to PNG rendering for in-memory documents, files and HTTP(S) pages.
//!
//! [`render_html`] runs the full render pipeline on a standalone HTML string:
//!
//! 1. Parse into [`ae_dom::Document`] (`set_document_html`).
//! 2. Evaluate classic scripts (parser-inserted and dynamically connected) in
//!    the production heap, then pump at most
//!    32 animation frames so a `requestAnimationFrame` callback can change the
//!    document before style and layout. A script exception is counted and does
//!    not fail the page. Synchronous CSSOM queries rebuild style or layout
//!    with the same page loader, media environment and fonts as paint.
//! 3. Collect document and shadow stylesheets, including imports and linked
//!    sheets when a loader is available. Resolve each scope with
//!    [`ae_render_tree::RenderTree`] and a viewport [`MediaEnvironment`].
//! 4. Project the document onto a [`LayoutArena`] and lay it out under a viewport
//!    [`ConstraintSpace`].
//! 5. Build the paint style table from each fragment's governing DOM slot
//!    ([`ae_layout::Fragment::node`]) and pseudo-element identity.
//! 6. Record a [`DisplayListBuilder`] display list, lower it, rasterize it with the CPU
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
//! [`RenderDiagnostics`] counts skipped SVG transforms and unsupported
//! drawing elements. It does not count every missing filter or paint server.
//! A pixel match alone cannot establish support for those effects.
//!
//! Layout counts out-of-flow subtrees it had to skip in
//! [`RenderDiagnostics::dropped_out_of_flow`]. A positioned ancestor that
//! generates no box this engine can carry a containing block on (CSS Position 3
//! §2 and §3.1) leaves its absolutely positioned descendants without a nearest
//! containing block; layout skips those subtrees and the counter reports them
//! instead of failing the page.
//!
//! - Text fragments carry the element that owns the characters (`Fragment::node`).
//!   `::first-line` recolors that text on the block's first line box unless an
//!   element between the run and the originating block specified a concrete
//!   `color`. A later line keeps the element color. Generated `::before` and
//!   `::after` boxes use their own pseudo-element styles.
//! - Text rasterizes through `ae-raster`'s Tier A glyph atlas: `ae-text` draws each glyph
//!   outline at the run's device size and the atlas caches the coverage mask by
//!   `(face, size, glyph id)`. The atlas key has no variation coordinates, so a variable
//!   face reports [`RenderError::Paint`] instead of drawing the wrong instance.
//! - Text decoration lines lower to solid rectangles, double bands, dotted
//!   and dashed patterns, and wavy sine ribbons.
//! - `ae-codec` at this revision decodes PNG only. The encoder below writes a valid
//!   non-interlaced 8-bit RGBA PNG using one fixed-Huffman DEFLATE block: valid
//!   for every decoder and an order of magnitude smaller than stored blocks on
//!   flat reftest images.
//! - Classic scripts run in tree order before style and layout. A classic
//!   `src` is read from [`RenderOptions::document_dir`] or
//!   [`RenderOptions::server_root`] when that path stays inside the root.
//!   URL documents resolve external scripts against the final page URL.
//!   Without a loader, `src` stays inert. `type=module` and a non-JavaScript MIME
//!   type are skipped and counted, never run as classic. A script inside
//!   `<template>` does not run. A script element connected by a script
//!   (`document.createElement('script')` plus `src`/text and `appendChild`) is
//!   prepared at the next safe point of the same driver: after the mutating
//!   evaluation, after a `load` handler, or after a timer or animation frame.
//!   External dynamic sources use the same loader seam as parser-inserted
//!   scripts. At most once per element: the "already started" flag is set
//!   before evaluation, so moving an element does not run it again. A script
//!   removed before it is prepared does not run.
//! - `defer` on an external script postpones it to the post-parse walk, so
//!   deferred scripts run in document order before `window.onload` and the
//!   `load` event. An inline `defer` script runs immediately. `async` runs as
//!   soon as its source is available; because this offline loader is
//!   synchronous, async scripts execute in registration order rather than
//!   through an out-of-order ready queue.
//! - `document.currentScript` is the executing element during classic script
//!   evaluation (parser-inserted or dynamic) and `null` afterwards. A completed
//!   load fires `load` on the element; an unreadable source fires `error`.
//! - Live document element ids resolve as `window` named properties during
//!   classic and dynamic scripts as well as after DOM mutations (WHATWG HTML
//!   §7.3.3, named access on the `Window` object). After the scripts,
//!   `window.onload` or a `<body onload>` attribute runs, then a `load` event
//!   is dispatched. `document.write` during these scripts is not implemented.
//!   Module graphs, import maps, and an out-of-order `async` ready queue are
//!   not implemented.
//!   XHTML documents use the same post-parse script lifecycle; incremental
//!   parser-blocking execution is not implemented for text/html.
//! - Linked stylesheets use the file or network loader. Without a loader,
//!   [`RenderDiagnostics::inert_stylesheets`] counts inert links.
//! - `@font-face` `url()` sources (TrueType, OpenType, WOFF 1.0, WOFF 2.0, and
//!   font collections) load through the same loader and are appended after the
//!   user-agent faces. The `font-family` and `unicode-range` descriptors are
//!   applied during matching; a `local()` source or unreadable font is counted
//!   in [`RenderDiagnostics::font_faces_skipped`]. An explicit `font-weight`,
//!   `font-style`, or `font-stretch` descriptor is not yet the matching key;
//!   matching uses the font's own tables.
//!
//! Spec: WHATWG HTML §13.2 (parsing), CSS Cascade 5 §6 (cascade), CSS 2.2 §9–§10 (box
//! generation and layout), Aux Engine SPEC §13 (`PaintNG` display lists and raster).

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ae_base::NodeSlot;
use ae_base::phase_trace::{self, Phase, PhaseTrace};
use ae_dom::{Document, DomError};
use ae_layout::{Fragment, PhysicalRect};
use ae_paint::{BuildDiagnostics, PaintError};
use ae_raster::{LinearColor, RasterError};
use ae_render_tree::{CascadeCache, StyleMap};
use ae_runtime::ScriptTier;
use ae_runtime::dom::layout_tree::LayoutTreeError;
use ae_runtime::dom::{AdoptedSheetMap, DocumentView, DomHostError};

pub use crate::load::net_loader::{NetworkError, NetworkPolicy};
use crate::load::page_loader::{PageLoader, ResourceFailure};

pub use crate::load::page_loader::ResourceFailureReason;
use ae_text::FontSet;
use ae_text::TextError;

pub use crate::load::net_loader::SharedSubresourceCache;

use crate::frames::{LoadedFrame, rasterize_nested_frames, sync_live_frames};
use crate::glyph_text::{GlyphText, PaletteRules};
use crate::layout::{
    Cascade, PageLayout, StyleIncrementalCache, StyleResolveCache, layout_page_with_frames,
    layout_with_clamped_scroll, resolve_styles,
};
use crate::load::{OpenedLoader, ParsedSheetCache, open_loader, open_loader_with_profile};
use crate::paint::{
    FontCache, compute_resource_signature, encode_rgba_png, rasterize_document_image,
    rasterize_document_image_with_glyph_cache,
};
use crate::script::{prepare_document_loop, prepare_xhtml_document_loop, run_interaction_probe};
use crate::settle::{PostLoadReport, has_reftest_wait_class};

/// Default layout viewport width in CSS pixels for [`RenderOptions`].
pub const DEFAULT_VIEWPORT_WIDTH: f64 = 1024.0;

/// Default viewport height in CSS pixels used for media-query features.
pub const DEFAULT_VIEWPORT_HEIGHT: f64 = 768.0;
/// Inputs for one offline render.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq)]
pub struct RenderOptions {
    /// Layout viewport width in CSS pixels (the containing block and `@media` width).
    pub viewport_width: f64,
    /// Viewport height in CSS pixels. Layout height stays indefinite. Media
    /// queries always see this height. When [`Self::canvas_covers_viewport`] is
    /// set, the canvas is at least this tall.
    pub viewport_height: f64,
    /// Opaque or transparent canvas background. The document's own backgrounds paint over
    /// it.
    pub background: LinearColor,
    /// Directory of the document being rendered, for relative external
    /// references (`<link rel=stylesheet href>`, images, fonts). `None`
    /// keeps every external reference inert (previous behavior).
    pub document_dir: Option<PathBuf>,
    /// Final document URL. When set, external references resolve against it
    /// and are fetched over `http` or `https`. Filesystem roots are ignored.
    pub document_url: Option<String>,
    /// File-system root for server-absolute (`/...`) references (WPT harness
    /// parity). `None` keeps them inert.
    pub server_root: Option<PathBuf>,
    /// Augment Aux Sans and Aux Mono with system fonts for the generic families.
    ///
    /// Off by default: the builtins are independent of the host, keeping every pixel
    /// deterministic across hosts. When on, glyphs the builtins lack fall
    /// back to system faces (per-cluster fallback in `ae-text`) and
    /// `sans-serif`/`serif`/`monospace` resolve to real faces; pixels then
    /// depend on host fonts and must not be committed as goldens.
    pub system_fonts: bool,
    /// When set, each canvas edge is the larger of the layout root and the
    /// viewport. The layout root stays the border box. Off by default so
    /// fixture canvases stay the border box.
    pub canvas_covers_viewport: bool,
    /// Viewport scroll offset in CSS pixels, when the caller presents a
    /// scrolled viewport rather than the whole document.
    ///
    /// `None` (the default) keeps the document-sized canvas that reftests and
    /// fixtures compare against. `Some((x, y))` paints exactly the viewport:
    /// the fragment tree is translated by `(-x, -y)`, the canvas is
    /// `viewport_width` x `viewport_height`, and the offset is clamped to the
    /// document's scrollable extent, so a stored offset past the content paints
    /// the last full viewport instead of blank space. Layout also receives the
    /// offset, so `position: sticky` boxes resolve against the scrolled
    /// viewport (CSS Position 3 §3.4). This is what an interactive surface
    /// presents.
    pub scroll: Option<(i32, i32)>,
    /// Fetch budgets and prefetch width for HTTP(S) documents and subresources.
    ///
    /// Defaults: 30 s for the document, 10 s per subresource, a 45 s
    /// wall-clock subresource budget for one page render, and 6 concurrent
    /// prefetch workers. Filesystem renders ignore it. An expired budget records
    /// [`ResourceFailureReason::Deadline`] and the page still renders.
    pub network: NetworkPolicy,
    /// Wall-clock budget for the animation-frame pump, after the document's
    /// scripts and `load`.
    ///
    /// `None` (the default) runs the full [`RENDER_ANIMATION_STEPS`] frames, so
    /// conformance renders (reftests, WPT) stay deterministic: the virtual
    /// clock advances by exactly 32 frame intervals whatever the machine does.
    /// `Some(budget)` stops early once the wall clock passes the budget; the
    /// virtual clock then stands at the frame it reached, and a page whose
    /// `requestAnimationFrame` loops are expensive still produces a bounded
    /// snapshot. The CLI render sets 2 s; the interactive window does not (it
    /// re-renders on input anyway).
    pub animation_pump_budget: Option<std::time::Duration>,
    /// Optional cross-repaint subresource cache for HTTP/HTTPS renders.
    pub subresource_cache: Option<SharedSubresourceCache>,
    /// When `true`, HTTP/HTTPS subresource cache misses never block the render
    /// thread on network I/O; misses are queued in `subresource_cache` for a
    /// background [`crate::load::progressive::ProgressiveNavigation`] worker while
    /// the frame paints immediately with available resources. Default `false`.
    pub non_blocking_subresources: bool,
    /// Device scale factor for `HiDPI` scene lowering (`1.0` by default).
    pub device_scale: f64,
    /// Run a non-destructive interaction probe (scroll, focus, click, links, forms) after layout/render.
    pub probe_interactions: bool,
    /// Forced page-script execution tier. Defaults to [`ScriptTier::Tier0Interpreter`]
    /// (the interpreter reference); higher tiers run real `ae-jit` loop OSR
    /// and guarded regions on eligible page scripts and are reflected in the
    /// phase trace's native-script counters.
    pub script_tier: ScriptTier,
}

impl RenderOptions {
    /// Options with a given viewport width and the default height and canvas background.
    #[must_use]
    pub fn new(viewport_width: f64) -> Self {
        Self {
            viewport_width,
            viewport_height: DEFAULT_VIEWPORT_HEIGHT,
            background: LinearColor::WHITE,
            document_dir: None,
            document_url: None,
            server_root: None,
            system_fonts: false,
            canvas_covers_viewport: false,
            scroll: None,
            network: NetworkPolicy::default(),
            animation_pump_budget: None,
            subresource_cache: None,
            non_blocking_subresources: false,
            device_scale: 1.0,
            probe_interactions: false,
            script_tier: ScriptTier::default(),
        }
    }

    /// Options that also resolve external references against the file roots.
    #[must_use]
    pub fn with_resource_dirs(
        viewport_width: f64,
        document_dir: Option<PathBuf>,
        server_root: Option<PathBuf>,
    ) -> Self {
        Self {
            viewport_width,
            viewport_height: DEFAULT_VIEWPORT_HEIGHT,
            background: LinearColor::WHITE,
            document_dir,
            document_url: None,
            server_root,
            system_fonts: false,
            canvas_covers_viewport: false,
            scroll: None,
            network: NetworkPolicy::default(),
            animation_pump_budget: None,
            subresource_cache: None,
            non_blocking_subresources: false,
            device_scale: 1.0,
            probe_interactions: false,
            script_tier: ScriptTier::default(),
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
    /// Subresource fetches that failed. Empty for a filesystem render.
    ///
    /// Each entry is the reference and the reason it was not decoded. The
    /// page does not substitute a blank image or an empty stylesheet.
    pub resource_errors: Vec<ResourceFailure>,
    /// Display text of script exceptions or host errors during page load.
    pub script_error_messages: Vec<String>,
    /// One line per script that the post-load evaluation deadline stopped.
    ///
    /// The page still renders, in the state that script had reached, so a
    /// caller comparing two renders needs to know that one was cut short.
    pub script_cutoff_messages: Vec<String>,
    /// Console messages emitted during page execution (`console.error`, etc.).
    pub console_messages: Vec<String>,
    /// Optional headless interaction probe telemetry (`--probe-interactions`).
    pub interaction_probe: Option<InteractionProbe>,
    /// Always-collected phase trace for this page load (DNS/connect/TLS/fetch,
    /// parse/script/style/layout/paint/raster, IPC, idle wait) with timings and
    /// JSON receipt serialization ([`PhaseTrace::to_json`]).
    pub phase_trace: PhaseTrace,
}

/// Results of probing live DOM & JS interactions after page load.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InteractionProbe {
    /// Initial `window.scrollY` before probing.
    pub scroll_start_y: i32,
    /// `window.scrollY` observed after `window.scrollTo(0, 200)`.
    pub scroll_after_y: i32,
    /// Focusable controls discovered (`a[href]`, `button`, form controls, `[tabindex]`).
    pub focusable_count: usize,
    /// Controls that took focus when `.focus()` was invoked.
    pub focused_count: usize,
    /// Interactive controls discovered (`button`, `summary`, toggles, `[role=button]`).
    pub clickable_count: usize,
    /// Controls clicked via `.click()`.
    pub clicked_count: usize,
    /// Anchor links (`a[href]`) discovered.
    pub link_count: usize,
    /// Anchor links with valid non-`javascript:` resolved `.href`.
    pub valid_link_hrefs: usize,
    /// Input/textarea/select form controls discovered.
    pub form_controls_probed: usize,
    /// Form controls whose value or selection updated under synthetic input events.
    pub form_controls_updated: usize,
    /// Exceptions thrown during interaction probe handlers or post-probe microtask/timer pump.
    pub post_interaction_errors: usize,
    /// Error messages captured during interaction probing.
    pub probe_error_messages: Vec<String>,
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
    /// Out-of-flow subtrees layout skipped because their containing block could
    /// not be represented, for example an absolutely positioned box whose
    /// nearest positioned ancestor generates no box this engine can attach a
    /// containing block to (CSS Position 3 §2 and §3.1).
    ///
    /// Every skipped subtree is counted here and the page still renders; the
    /// count is the status of that gap, not a silent drop.
    pub dropped_out_of_flow: usize,
    /// Unsupported layout values, elements, or depth-guarded subtrees that fell back.
    pub unsupported_layout_values: usize,
    /// Glyph outlines painted from a variable face's default instance because
    /// the glyph atlas key carries no variation coordinates.
    pub variable_font_glyphs: usize,
    /// Elements with a running CSS animation at this sample (`1` when the
    /// style map reports any). An interactive host keeps presenting frames
    /// while this is nonzero.
    pub active_animations: usize,
    /// SVG elements with unsupported geometry, effects, or paint.
    pub unsupported_svg_elements: usize,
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
    /// `@font-face` rules whose bytes were added to the font set.
    pub font_faces_installed: usize,
    /// Classic inline scripts evaluated before style and layout.
    pub scripts_executed: usize,
    /// Classic inline scripts whose evaluation reported an exception or host error.
    pub script_errors: usize,
    /// Post-load scripts stopped by the wall-clock evaluation deadline, in this
    /// document and its frames. They are not counted in [`Self::script_errors`]:
    /// the page did nothing wrong, the host stopped it.
    pub script_cutoffs: usize,
    /// The post-load budget ran out before the animation-frame pump finished.
    /// The render stopped between frames and later callbacks did not run.
    pub post_load_budget_reached: bool,
    /// The document element still carries WPT's `reftest-wait` class after
    /// scripts and the deterministic event loop reached idle. Upstream reftest
    /// harnesses treat that state as a timeout rather than screenshotting.
    pub reftest_wait: bool,
    /// `@font-face` rules with a family and sources that were not installed.
    ///
    /// Counted when `unicode-range` is not the whole codespace, when no `url()`
    /// source uses a format this renderer can parse, or when those bytes are
    /// not a font. `local()` is not a loadable source here.
    pub font_faces_skipped: usize,
    /// Paint builder coverage counters.
    pub paint: BuildDiagnostics,
    /// HTTP subresources that failed. Filesystem misses stay in the existing
    /// script, sheet, and image counters and are not duplicated here.
    pub resource_failures: usize,
    /// Subset of [`Self::resource_failures`] whose per-resource or per-page
    /// fetch budget expired before the bytes arrived.
    pub resource_timeouts: usize,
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
    /// An XHTML document was not well-formed XML, or its tree could not be imported.
    Xml(String),
    /// The script realm, document host, or animation-frame pump failed.
    ///
    /// A script that throws does not use this variant. The page still paints,
    /// and [`RenderDiagnostics::script_errors`] counts the throw.
    Script(ae_runtime::RuntimeError),
    /// The document URL could not be fetched as HTML.
    Network(crate::load::net_loader::NetworkError),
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
            Self::Xml(message) => write!(f, "xhtml parse failed: {message}"),
            Self::Script(error) => write!(f, "script host failed: {error}"),
            Self::Network(error) => write!(f, "{error}"),
        }
    }
}

impl From<crate::load::net_loader::NetworkError> for RenderError {
    fn from(error: crate::load::net_loader::NetworkError) -> Self {
        Self::Network(error)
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
            Self::Encode(_) | Self::Xml(_) => None,
            Self::Script(error) => Some(error),
            Self::Network(error) => Some(error),
        }
    }
}
/// Renders an HTML string and records diagnostics for skipped content.
///
/// # Errors
/// Returns [`RenderError`] if parsing, resource loading, layout, paint
/// lowering, rasterization or PNG encoding rejects the page.
pub fn render_html(html: &str, base: &RenderOptions) -> Result<RenderedPage, RenderError> {
    let (result, trace) = phase_trace::collect_page(|| {
        let view = Rc::new(PageView::new(base.clone(), open_loader(base)?));
        render_html_with(html, base, &view)
    });
    let mut page = result?;
    page.phase_trace = trace;
    Ok(page)
}

/// Rasterizes an already-live [`Document`] (as held by an interactive
/// embedder session) at `base`'s viewport, returning the CPU RGBA image.
///
/// This is the seam that lets a headed host re-render after input without
/// re-parsing: the document — form values, focus, scroll state, and all —
/// is laid out and painted exactly as [`render_html`] would paint a freshly
/// parsed one, minus script execution (scripts already ran in the live
/// session; this fn never executes any). External references resolve
/// through a loader opened from `base`, exactly as in [`render_html`];
/// nested frames are not rasterized (the frames map is empty), matching a
/// root-document-only headed present.
///
/// # Errors
/// Returns [`RenderError`] if resource loading, layout, paint lowering, or
/// rasterization rejects the document.
pub fn render_live_document(
    document: &Document,
    base: &RenderOptions,
) -> Result<ae_raster::Image, RenderError> {
    Ok(render_live_document_view(document, base)?.image)
}

/// One live-document viewport render plus the geometry a scrollbar needs.
#[derive(Debug, Clone)]
pub struct LiveFrame {
    /// The presented viewport image.
    pub image: ae_raster::Image,
    /// The laid-out document height in CSS pixels (the scrollable extent).
    pub content_height: f64,
    /// The scroll offset this render used, already clamped to the content.
    pub scroll: (i32, i32),
    /// Whether any element carried a running CSS animation or pending/active
    /// SMIL animation at this sample, so an interactive host knows it must
    /// keep presenting frames.
    pub has_active_animations: bool,
}

/// Document-space live layout and resolved resources prepared with a retained
/// [`LiveRenderCache`], ready for incremental dirty-rect or compositor
/// rendering without falling back to cold full-page reloads.
pub struct PreparedLiveScene {
    /// Resolved computed styles for the document.
    pub styles: Arc<StyleMap>,
    /// Assembled font set (including any authored `@font-face` faces).
    pub fonts: Arc<FontSet>,
    /// The document's `@font-palette-values` rules, which
    /// [`GlyphText`] resolves `font-palette` against.
    pub palette_rules: PaletteRules,
    /// Un-scrolled document-space fragment tree.
    pub fragment_tree: ae_layout::FragmentTree,
    /// Decoded `<img>`, inline `<svg>`, `<canvas>`, and nested frame bitmaps.
    pub paint_images: ae_paint::ImagePaintStore,
    /// Clamped viewport scroll offset in CSS pixels.
    pub scroll: (i32, i32),
    /// Scrollable overflow height in CSS pixels (CSS Overflow 3 §2.2).
    pub scrollable_height: f64,
    /// Whether any element carries a running CSS animation or SMIL animation
    /// with pending or active work at this sample.
    pub has_active_animations: bool,
    /// SMIL timeline instant in milliseconds at which this scene sampled SVG
    /// animations, so a retained scene can detect an end-crossing frame.
    pub smil_time_ms: f64,
    /// Whether the document used external stylesheets, images, fonts, or frames.
    pub used_external_resources: bool,
    /// Whether this pass ran the second `@container` cascade/layout pass.
    pub container_second_pass: bool,
    /// Monotonic revision incremented whenever stylesheets, decoded images,
    /// authored fonts, canvas bitmaps, or nested frames change.
    pub resource_revision: u64,
}

impl fmt::Debug for PreparedLiveScene {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedLiveScene")
            .field("scroll", &self.scroll)
            .field("scrollable_height", &self.scrollable_height)
            .field("has_active_animations", &self.has_active_animations)
            .field("smil_time_ms", &self.smil_time_ms)
            .field("used_external_resources", &self.used_external_resources)
            .field("container_second_pass", &self.container_second_pass)
            .field("resource_revision", &self.resource_revision)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LiveLoaderKey {
    document_url: Option<String>,
    document_dir: Option<std::path::PathBuf>,
    server_root: Option<std::path::PathBuf>,
    non_blocking_subresources: bool,
}

impl LiveLoaderKey {
    fn from_options(base: &RenderOptions) -> Self {
        Self {
            document_url: base.document_url.clone(),
            document_dir: base.document_dir.clone(),
            server_root: base.server_root.clone(),
            non_blocking_subresources: base.non_blocking_subresources,
        }
    }
}

/// Persistent per-tab live-document render cache retaining the opened
/// subresource loader, parsed stylesheets, decoded images, assembled font set,
/// `@container` box measurements, and glyph atlas across frames.
///
/// Automatically clears when the document URL/dir/server-root changes
/// (navigation) and supports bounded byte eviction via
/// [`LiveRenderCache::evict_if_over`].
#[derive(Default)]
pub struct LiveRenderCache {
    loader_key: Option<LiveLoaderKey>,
    opened: Option<OpenedLoader>,
    brokered_fonts: Option<Arc<FontSet>>,
    frames: HashMap<NodeSlot, LoadedFrame>,
    caches: PageRenderCaches,
    /// Caches for script measurements of nested documents, so laying one out
    /// never disturbs the containing page's frames and images.
    nested_caches: PageRenderCaches,
    glyph_text: Option<GlyphText>,
    resource_revision: u64,
    last_resource_signature: Option<u64>,
}

impl fmt::Debug for LiveRenderCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LiveRenderCache")
            .field("loader_key", &self.loader_key)
            .field("decoded_images", &self.caches.decoded_images.len())
            .field("container_boxes", &self.caches.container_boxes.len())
            .field("resource_revision", &self.resource_revision)
            .finish_non_exhaustive()
    }
}

impl LiveRenderCache {
    /// Creates an empty live-document render cache.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Drops all retained loader, image, font, container-query, and glyph
    /// caches and advances [`Self::resource_revision`].
    ///
    /// Host-brokered fonts are retained across navigations because they belong
    /// to the process rather than one document.
    pub fn clear(&mut self) {
        self.loader_key = None;
        self.opened = None;
        self.frames.clear();
        let brokered_fonts = self.brokered_fonts.clone();
        self.caches = PageRenderCaches {
            brokered_fonts,
            ..PageRenderCaches::default()
        };
        self.glyph_text = None;
        self.last_resource_signature = None;
        self.resource_revision = self.resource_revision.wrapping_add(1);
    }

    /// Installs or clears host-brokered read-only font faces for sandboxed
    /// child renderers so no filesystem access is required.
    pub fn set_brokered_fonts(&mut self, fonts: Option<Arc<FontSet>>) {
        self.brokered_fonts.clone_from(&fonts);
        self.nested_caches = PageRenderCaches {
            brokered_fonts: fonts.clone(),
            ..PageRenderCaches::default()
        };
        self.caches.brokered_fonts = fonts;
        self.caches.fonts.set = None;
        self.glyph_text = None;
        self.last_resource_signature = None;
        self.resource_revision = self.resource_revision.wrapping_add(1);
    }

    /// Lays out a nested document (`iframe`, `object`) in its own `viewport`
    /// for a script that measures it.
    ///
    /// # Errors
    /// Returns [`RenderError`] if the loader, the cascade or layout fails.
    pub fn layout_nested_document(
        &mut self,
        document: &Document,
        base: &RenderOptions,
        viewport: (f64, f64),
        sheet_overrides: &HashMap<NodeSlot, String>,
        adopted_sheets: &AdoptedSheetMap,
    ) -> Result<(StyleMap, Fragment), RenderError> {
        self.sync_loader(base)?;
        lay_out_nested(
            document,
            base,
            viewport,
            (sheet_overrides, adopted_sheets),
            self.opened.as_mut().and_then(OpenedLoader::as_page),
            &mut self.nested_caches,
        )
    }

    /// Synchronizes active CSSOM stylesheet rule overrides and
    /// `adoptedStyleSheets` before rendering or live layout queries.
    pub fn set_cssom_state(
        &mut self,
        overrides: HashMap<NodeSlot, String>,
        adopted: AdoptedSheetMap,
    ) {
        let changed =
            self.caches.cssom_overrides != overrides || self.caches.adopted_sheets != adopted;
        if changed {
            self.caches.cssom_overrides = overrides;
            self.caches.adopted_sheets = adopted;
            self.caches.fonts.set = None;
            self.caches.last_styles = None;
            self.caches.style_incremental.clear();
            self.last_resource_signature = None;
            self.resource_revision = self.resource_revision.wrapping_add(1);
        }
    }

    /// Approximate heap bytes currently held by cached decoded images and the
    /// glyph mask atlas.
    #[must_use]
    pub fn approx_bytes(&self) -> usize {
        let image_bytes = self.caches.decoded_images.byte_len();
        let glyph_bytes = self
            .glyph_text
            .as_ref()
            .map_or(0, |gt| gt.atlas().len().saturating_mul(256));
        image_bytes.saturating_add(glyph_bytes)
    }

    /// Evicts decoded image and glyph caches when [`Self::approx_bytes`]
    /// exceeds `max_bytes`, returning whether eviction occurred.
    pub fn evict_if_over(&mut self, max_bytes: usize) -> bool {
        if self.approx_bytes() <= max_bytes {
            return false;
        }
        self.caches.decoded_images.clear();
        self.glyph_text = None;
        self.last_resource_signature = None;
        self.resource_revision = self.resource_revision.wrapping_add(1);
        true
    }

    /// How long until a font's block period ends and its text must be painted
    /// in the fallback font, or `None` when no text is waiting (CSS Fonts 4
    /// §4.9). The host renders again then.
    #[must_use]
    pub fn font_period_ends_in(&self) -> Option<Duration> {
        self.caches
            .fonts
            .timeline
            .next_change()
            .map(|end| end.saturating_duration_since(Instant::now()))
    }

    /// Ends the block periods that are over, so the next render paints their
    /// text in the fallback font. Returns whether any had ended.
    pub fn end_font_periods(&mut self) -> bool {
        if !self.caches.fonts.timeline.expired(Instant::now()) {
            return false;
        }
        self.caches.fonts.timeline.begin_assembly();
        self.caches.fonts.set = None;
        self.caches.style_incremental.clear();
        self.glyph_text = None;
        self.last_resource_signature = None;
        self.resource_revision = self.resource_revision.wrapping_add(1);
        true
    }

    /// Current monotonic resource revision.
    #[must_use]
    pub const fn resource_revision(&self) -> u64 {
        self.resource_revision
    }

    /// Work counters of the most recent style resolution through this cache.
    ///
    /// `full_rebuild` distinguishes a full cascade from an incremental update
    /// reusing the previous [`ae_render_tree::StyleMap`].
    #[must_use]
    pub fn last_incremental_style_stats(&self) -> Option<ae_render_tree::IncrementalStyleStats> {
        self.caches.style_incremental.last_stats()
    }

    /// Invalidates ONLY the cached render state affected by a background
    /// progressive resource arrival so unaffected images, fonts, or sheets stay
    /// warm.
    pub fn invalidate_for_resource_arrival(
        &mut self,
        invalidation: crate::load::progressive::ResourceInvalidation,
        resolved_urls: &[String],
    ) {
        // A font that a render did without can arrive under any kind.
        let now = Instant::now();
        let mut font_arrived = false;
        for url in resolved_urls {
            font_arrived |= self.caches.fonts.timeline.arrived(url, now);
        }
        if font_arrived {
            self.caches.fonts.set = None;
            self.caches.style_incremental.clear();
            self.glyph_text = None;
        }
        match invalidation {
            crate::load::progressive::ResourceInvalidation::ImagesOnly => {
                for url in resolved_urls {
                    self.caches.decoded_images.remove(url);
                }
            }
            crate::load::progressive::ResourceInvalidation::FontsAndLayout => {
                self.caches.fonts.set = None;
                self.caches.style_incremental.clear();
                self.glyph_text = None;
            }
            crate::load::progressive::ResourceInvalidation::StylesAndLayout => {
                self.caches.fonts.set = None;
                self.caches.container_boxes.clear();
                self.caches.style_incremental.clear();
            }
        }
        self.last_resource_signature = None;
        self.resource_revision = self.resource_revision.wrapping_add(1);
    }

    fn sync_loader(&mut self, base: &RenderOptions) -> Result<(), RenderError> {
        let key = LiveLoaderKey::from_options(base);
        if self.loader_key.as_ref() != Some(&key) || self.opened.is_none() {
            self.clear();
            self.opened = Some(open_loader(base)?);
            self.loader_key = Some(key);
        }
        Ok(())
    }

    fn update_resource_revision(&mut self, signature: u64) -> u64 {
        if self.last_resource_signature != Some(signature) {
            self.last_resource_signature = Some(signature);
            self.resource_revision = self.resource_revision.wrapping_add(1);
        }
        self.resource_revision
    }
}

/// Rasterizes a live [`Document`] using a persistent [`LiveRenderCache`] so
/// external stylesheets, decoded images, `@font-face` faces, `@container` box
/// sizes, and glyph masks are retained across frames.
///
/// # Errors
/// Returns the same errors as [`render_live_document_view`].
pub fn render_live_document_view_cached(
    document: &Document,
    base: &RenderOptions,
    cache: &mut LiveRenderCache,
) -> Result<LiveFrame, RenderError> {
    cache.sync_loader(base)?;
    sync_live_frames(document, base, &mut cache.frames)?;
    let mut options = base.clone();
    options.scroll = Some(document.scroll_offset());
    let loader = cache.opened.as_mut().and_then(OpenedLoader::as_page);
    let (image, layout_root, scrollable_height, diagnostics, resource_sig) =
        rasterize_document_image_with_glyph_cache(
            document,
            &options,
            loader,
            &cache.frames,
            &mut cache.caches,
            Some(&mut cache.glyph_text),
        )?;
    let _ = cache.update_resource_revision(resource_sig);
    let smil_pending =
        ae_runtime::dom::svg::has_pending_smil_work(document, document.smil_time_ms())
            .map_err(RenderError::Layout)?;
    #[allow(clippy::cast_possible_truncation)]
    let scroll = (
        (-layout_root.x).round() as i32,
        (-layout_root.y).round() as i32,
    );
    Ok(LiveFrame {
        image,
        content_height: scrollable_height,
        scroll,
        has_active_animations: diagnostics.active_animations > 0 || smil_pending,
    })
}

/// Resolves only the live [`Document`]'s computed [`ae_render_tree::StyleMap`]
/// using `cache`'s shared subresource loader, skipping box layout, image
/// decoding, SVG viewport layout, and nested frame rasterization.
///
/// Intended for [`ae_runtime::dom::DocumentView::styles`] implementations such
/// as `ae-shell`'s `ShellDocumentView` so `getComputedStyle()` stays fast.
///
/// # Errors
/// Returns [`RenderError`] when stylesheet loading or cascade resolution fails.
pub fn resolve_live_document_styles(
    document: &Document,
    base: &RenderOptions,
    cache: &mut LiveRenderCache,
) -> Result<ae_render_tree::StyleMap, RenderError> {
    let empty_overrides = HashMap::new();
    let empty_adopted = AdoptedSheetMap::new();
    resolve_live_document_styles_with_cssom(document, base, &empty_overrides, &empty_adopted, cache)
}

/// Resolves computed styles including live CSSOM stylesheet overrides and
/// `adoptedStyleSheets` (`R03`).
///
/// # Errors
/// Returns [`RenderError`] when stylesheet loading or cascade resolution fails.
#[allow(clippy::implicit_hasher)]
pub fn resolve_live_document_styles_with_cssom(
    document: &Document,
    base: &RenderOptions,
    sheet_overrides: &HashMap<NodeSlot, String>,
    adopted_sheets: &AdoptedSheetMap,
    cache: &mut LiveRenderCache,
) -> Result<ae_render_tree::StyleMap, RenderError> {
    cache.sync_loader(base)?;
    let mut options = base.clone();
    options.scroll = Some(document.scroll_offset());
    let loader = cache.opened.as_mut().and_then(OpenedLoader::as_page);
    let empty_containers = HashMap::new();
    let cascade = resolve_styles(
        document,
        &options,
        loader,
        sheet_overrides,
        adopted_sheets,
        &empty_containers,
        StyleResolveCache {
            cascades: &mut cache.caches.cascades,
            parsed_sheets: &mut cache.caches.parsed_sheets,
            incremental: &mut cache.caches.style_incremental,
            fonts: &mut cache.caches.fonts,
            brokered_fonts: cache.brokered_fonts.as_ref(),
        },
    )?;
    Ok(cascade.styles)
}

/// Resolves computed styles and box layout for a live [`Document`] using
/// `cache`'s shared subresource loader, skipping SVG viewport layout and nested
/// frame rasterization.
///
/// Intended for [`ae_runtime::dom::DocumentView::layout`] implementations so
/// synchronous `getBoundingClientRect()` / `offsetWidth` queries do not pay for
/// paint-only resources.
///
/// # Errors
/// Returns [`RenderError`] when stylesheet loading, cascade, or layout fails.
pub fn layout_live_document(
    document: &Document,
    base: &RenderOptions,
    cache: &mut LiveRenderCache,
) -> Result<(ae_render_tree::StyleMap, ae_layout::Fragment), RenderError> {
    let empty_overrides = HashMap::new();
    let empty_adopted = AdoptedSheetMap::new();
    layout_live_document_with_cssom(document, base, &empty_overrides, &empty_adopted, cache)
}

/// Resolves computed styles and box layout including live CSSOM overrides and
/// `adoptedStyleSheets` (`R03`).
///
/// # Errors
/// Returns [`RenderError`] when stylesheet loading, cascade, or layout fails.
#[allow(clippy::implicit_hasher)]
pub fn layout_live_document_with_cssom(
    document: &Document,
    base: &RenderOptions,
    sheet_overrides: &HashMap<NodeSlot, String>,
    adopted_sheets: &AdoptedSheetMap,
    cache: &mut LiveRenderCache,
) -> Result<(ae_render_tree::StyleMap, ae_layout::Fragment), RenderError> {
    cache.sync_loader(base)?;
    sync_live_frames(document, base, &mut cache.frames)?;
    cache.set_cssom_state(sheet_overrides.clone(), adopted_sheets.clone());
    let mut options = base.clone();
    options.scroll = Some(document.scroll_offset());
    let loader = cache.opened.as_mut().and_then(OpenedLoader::as_page);
    let (layout, _) =
        layout_with_clamped_scroll(document, &options, loader, &cache.frames, &mut cache.caches)?;
    Ok((layout.cascade.styles, layout.laid.fragment_tree.root))
}

/// One nested document laid out in its own viewport, as its frame is painted.
fn lay_out_nested(
    document: &Document,
    base: &RenderOptions,
    (width, height): (f64, f64),
    (sheet_overrides, adopted_sheets): (&HashMap<NodeSlot, String>, &AdoptedSheetMap),
    loader: Option<&mut dyn PageLoader>,
    caches: &mut PageRenderCaches,
) -> Result<(StyleMap, Fragment), RenderError> {
    let mut options = base.clone();
    // A zero-sized frame still has a layout.
    options.viewport_width = width.max(f64::MIN_POSITIVE);
    options.viewport_height = height;
    caches.cssom_overrides.clone_from(sheet_overrides);
    caches.adopted_sheets.clone_from(adopted_sheets);
    let page = layout_page_with_frames(
        document,
        &options,
        loader,
        &HashMap::new(),
        caches,
        false,
        None,
    )?;
    Ok((page.cascade.styles, page.laid.fragment_tree.root))
}

/// Prepares document-space styles, layout, and paint images using a persistent
/// [`LiveRenderCache`], enabling interactive renderers to run incremental
/// dirty-rect diffing and scroll-blitting on external-resource pages.
///
/// # Errors
/// Returns [`RenderError`] if subresource loading, style resolution, or layout
/// fails.
pub fn prepare_live_document_scene(
    document: &Document,
    base: &RenderOptions,
    cache: &mut LiveRenderCache,
) -> Result<PreparedLiveScene, RenderError> {
    cache.sync_loader(base)?;
    sync_live_frames(document, base, &mut cache.frames)?;
    let smil_time_ms = document.smil_time_ms();
    let mut options = base.clone();
    options.scroll = Some(document.scroll_offset());
    let loader = cache.opened.as_mut().and_then(OpenedLoader::as_page);
    let (layout, scroll) =
        layout_with_clamped_scroll(document, &options, loader, &cache.frames, &mut cache.caches)?;
    let PageLayout {
        cascade,
        fonts,
        font_faces_installed,
        font_faces_skipped,
        mut image_store,
        laid,
        container_second_pass,
    } = layout;
    let scrollable_height = laid.fragment_tree.scrollable_overflow_height();
    let smil_pending = ae_runtime::dom::svg::has_pending_smil_work(document, smil_time_ms)
        .map_err(RenderError::Layout)?;
    let has_active_animations = cascade.styles.has_active_animations() || smil_pending;
    let used_external_resources = font_faces_installed > 0
        || !image_store.paint.by_url.is_empty()
        || !image_store.paint.frames.is_empty()
        || cascade.sheet_count > cascade.inline_styles;
    let svg = match ae_runtime::dom::svg::layout_viewports(
        document,
        &cascade.styles,
        &laid.fragment_tree,
        &fonts,
        &|href| image_store.paint.svg_image_sizes(href),
    ) {
        Ok(svg) => svg,
        Err(LayoutTreeError::Unsupported { .. }) => ae_runtime::dom::svg::SvgContent::default(),
        Err(err) => return Err(RenderError::Layout(err)),
    };
    image_store.paint.svg = svg.fills;
    image_store.paint.svg_root_transforms = svg.root_transforms;
    image_store.paint.frames = rasterize_nested_frames(
        &laid.fragment_tree.root,
        &cascade.styles,
        &options,
        &cache.frames,
        cache.brokered_fonts.as_ref(),
    )?;
    let resource_sig = compute_resource_signature(
        &cascade,
        &fonts,
        font_faces_installed,
        font_faces_skipped,
        &image_store.paint,
    );
    let resource_revision = cache.update_resource_revision(resource_sig);
    Ok(PreparedLiveScene {
        palette_rules: PaletteRules::collect(&cascade.sheets),
        styles: Arc::new(cascade.styles),
        fonts,
        fragment_tree: laid.fragment_tree,
        paint_images: image_store.paint,
        scroll: scroll.unwrap_or((0, 0)),
        scrollable_height,
        has_active_animations,
        smil_time_ms,
        used_external_resources,
        container_second_pass,
        resource_revision,
    })
}

/// Rasterizes a live [`Document`] and reports its scrollable extent.
///
/// The image is the scrolled viewport (`RenderOptions::scroll` is set from the
/// document), and `content_height` is the laid-out root border-box height in
/// CSS pixels, so a host can draw a proportional scrollbar without a second
/// layout pass.
///
/// # Errors
/// Returns the same errors as [`render_live_document`].
pub fn render_live_document_view(
    document: &Document,
    base: &RenderOptions,
) -> Result<LiveFrame, RenderError> {
    let mut loader = open_loader(base)?;
    let frames = HashMap::new();
    // The live document owns its scroll state, so it is the source of truth
    // rather than a copied option: a caller that scrolled the document and
    // then renders gets the scrolled viewport without a second bookkeeping
    // step that could drift.
    let mut options = base.clone();
    options.scroll = Some(document.scroll_offset());
    let mut caches = PageRenderCaches::default();
    let (image, layout_root, scrollable_height, diagnostics) =
        rasterize_document_image(document, &options, loader.as_page(), &frames, &mut caches)?;
    // `layout_root` was translated by the scroll offset; its origin is the
    // negative scroll. Layout produced that origin from an `i32` scroll offset,
    // so the narrowing cast is exact. `scrollable_height` carries the CSS
    // Overflow 3 §2.2 scrollable overflow extent even when `html`/`body` has a
    // viewport-clamped height (`height: 100%`).
    let smil_pending =
        ae_runtime::dom::svg::has_pending_smil_work(document, document.smil_time_ms())
            .map_err(RenderError::Layout)?;
    #[allow(clippy::cast_possible_truncation)]
    let scroll = (
        (-layout_root.x).round() as i32,
        (-layout_root.y).round() as i32,
    );
    Ok(LiveFrame {
        image,
        content_height: scrollable_height,
        scroll,
        has_active_animations: diagnostics.active_animations > 0 || smil_pending,
    })
}

/// Fetches `url` and renders it.
///
/// The client follows redirects. The base URL for subresources is the final
/// response URL. Status outside 200–299 and a non-HTML content type fail the
/// render. Subresource failures stay on [`RenderedPage::resource_errors`].
///
/// # Errors
/// Returns [`RenderError::Network`] when the document itself cannot be fetched,
/// and the same later-stage errors as [`render_html`].
pub fn render_url(url: &str, options: &RenderOptions) -> Result<RenderedPage, RenderError> {
    let profile = crate::load::net_loader::NetworkProfile::default_profile()?;
    render_url_with_profile(url, options, profile)
}

/// Fetches `url` and renders it using `profile`'s shared
/// [`ae_net::service::NetworkService`] so cookies, HSTS, and pooled TLS/H2
/// connections persist across navigations, subresources, `fetch()`, and iframes.
///
/// # Errors
/// Returns [`RenderError::Network`] when the document itself cannot be fetched,
/// and the same later-stage errors as [`render_html`].
pub fn render_url_with_profile(
    url: &str,
    options: &RenderOptions,
    profile: &crate::load::net_loader::NetworkProfile,
) -> Result<RenderedPage, RenderError> {
    let (result, trace) = phase_trace::collect_page(|| -> Result<RenderedPage, RenderError> {
        let document = crate::load::net_loader::fetch_document_with_profile(
            profile,
            url,
            options.network.document_timeout,
        )?;
        let mut options = options.clone();
        phase_trace::record_page_url(&document.final_url);
        options.document_url = Some(document.final_url);
        options.document_dir = None;
        options.server_root = None;
        let view = Rc::new(PageView::new(
            options.clone(),
            open_loader_with_profile(&options, Some(profile))?,
        ));
        render_html_with(&document.html, &options, &view)
    });
    let mut page = result?;
    page.phase_trace = trace;
    Ok(page)
}
#[derive(Default)]
pub(crate) struct PageRenderCaches {
    pub(crate) decoded_images: crate::load::images::ImageLruCache,
    pub(crate) brokered_fonts: Option<Arc<FontSet>>,
    pub(crate) fonts: FontCache,
    pub(crate) cssom_overrides: HashMap<NodeSlot, String>,
    pub(crate) adopted_sheets: AdoptedSheetMap,
    /// Last measured `@container` size boxes (CSS Conditional Rules 5 §5),
    /// seeded into the first cascade pass so unchanged container sizes skip
    /// the second full style + layout pass.
    pub(crate) container_boxes: HashMap<NodeSlot, ae_style::ContainerBox>,
    /// Resolvers of the last cascade, which the next one continues from.
    pub(crate) cascades: CascadeCache,
    /// Parsed author stylesheets reused by identity across collections.
    pub(crate) parsed_sheets: ParsedSheetCache,
    /// Previous incremental style map and delta cursor for live mutations.
    pub(crate) style_incremental: StyleIncrementalCache,
    /// The cascade of the last style read, for a layout that follows it over an
    /// unchanged document.
    pub(crate) last_styles: Option<Cascade>,
    /// Text, used values and item layouts of the last layout.
    pub(crate) layouts: ae_layout::LayoutReuse,
}

/// CSSOM and paint share one loader. A classic script releases the loader
/// before executing, so a synchronous layout can resolve the same resources.
pub(crate) struct PageView {
    pub(crate) options: RenderOptions,
    pub(crate) opened: RefCell<OpenedLoader>,
    pub(crate) frames: RefCell<HashMap<NodeSlot, LoadedFrame>>,
    pub(crate) caches: RefCell<PageRenderCaches>,
    pub(crate) post_load: RefCell<PostLoadReport>,
    /// See [`LiveRenderCache`]'s field of the same name.
    nested_caches: RefCell<PageRenderCaches>,
}
impl PageView {
    pub(crate) fn new(options: RenderOptions, opened: OpenedLoader) -> Self {
        Self {
            options,
            opened: RefCell::new(opened),
            frames: RefCell::new(HashMap::new()),
            caches: RefCell::new(PageRenderCaches::default()),
            post_load: RefCell::new(PostLoadReport::default()),
            nested_caches: RefCell::new(PageRenderCaches::default()),
        }
    }
}

impl DocumentView for PageView {
    fn viewport(&self) -> (f64, f64) {
        (self.options.viewport_width, self.options.viewport_height)
    }

    fn layout_in_viewport(
        &self,
        document: &Document,
        viewport: (f64, f64),
        sheet_overrides: &HashMap<NodeSlot, String>,
        adopted_sheets: &AdoptedSheetMap,
    ) -> Result<(StyleMap, Fragment), DomHostError> {
        let mut opened = self
            .opened
            .try_borrow_mut()
            .map_err(|error| DomHostError::Host(error.to_string()))?;
        let mut caches = self
            .nested_caches
            .try_borrow_mut()
            .map_err(|error| DomHostError::Host(error.to_string()))?;
        lay_out_nested(
            document,
            &self.options,
            viewport,
            (sheet_overrides, adopted_sheets),
            opened.as_page(),
            &mut caches,
        )
        .map_err(|error| DomHostError::Host(error.to_string()))
    }

    fn samples_live_animation_clock(&self) -> bool {
        true
    }

    fn styles(&self, document: &Document) -> Result<StyleMap, DomHostError> {
        self.styles_with_cssom(document, &HashMap::new(), &HashMap::new())
    }

    fn styles_with_cssom(
        &self,
        document: &Document,
        sheet_overrides: &HashMap<NodeSlot, String>,
        adopted_sheets: &AdoptedSheetMap,
    ) -> Result<StyleMap, DomHostError> {
        let mut opened = self
            .opened
            .try_borrow_mut()
            .map_err(|error| DomHostError::Host(error.to_string()))?;
        let mut caches = self
            .caches
            .try_borrow_mut()
            .map_err(|error| DomHostError::Host(error.to_string()))?;
        let caches = &mut *caches;
        let brokered_fonts = caches.brokered_fonts.clone();
        resolve_styles(
            document,
            &self.options,
            opened.as_page(),
            sheet_overrides,
            adopted_sheets,
            &HashMap::new(),
            StyleResolveCache {
                cascades: &mut caches.cascades,
                parsed_sheets: &mut caches.parsed_sheets,
                incremental: &mut caches.style_incremental,
                fonts: &mut caches.fonts,
                brokered_fonts: brokered_fonts.as_ref(),
            },
        )
        .map(|cascade| {
            let styles = cascade.styles.clone();
            caches.last_styles = Some(cascade);
            styles
        })
        .map_err(|error| DomHostError::Host(error.to_string()))
    }

    fn layout_styles_answer_cssom(&self) -> bool {
        true
    }

    fn layout(&self, document: &Document) -> Result<(StyleMap, Fragment), DomHostError> {
        self.layout_with_cssom(document, &HashMap::new(), &HashMap::new())
    }

    fn sheet_css_text(
        &self,
        document: &Document,
        owner: NodeSlot,
        sheet_overrides: &HashMap<NodeSlot, String>,
    ) -> Result<Option<String>, DomHostError> {
        let mut opened = self
            .opened
            .try_borrow_mut()
            .map_err(|error| DomHostError::Host(error.to_string()))?;
        if let Some(loader) = opened.as_page() {
            ae_runtime::dom::stylesheets::effective_sheet_text(
                document,
                owner,
                loader,
                sheet_overrides,
            )
            .map_err(|error| DomHostError::Host(error.to_string()))
        } else {
            let mut loader = ae_runtime::dom::stylesheets::NoLoader;
            ae_runtime::dom::stylesheets::effective_sheet_text(
                document,
                owner,
                &mut loader,
                sheet_overrides,
            )
            .map_err(|error| DomHostError::Host(error.to_string()))
        }
    }

    fn load_linked_stylesheet(
        &self,
        document: &Document,
        owner: NodeSlot,
    ) -> Result<Option<bool>, DomHostError> {
        let mut opened = self
            .opened
            .try_borrow_mut()
            .map_err(|error| DomHostError::Host(error.to_string()))?;
        let Some(loader) = opened.as_page() else {
            return Ok(None);
        };
        let Some(request) = ae_runtime::dom::stylesheets::link_request_for_element(document, owner)
            .map_err(|error| DomHostError::Host(error.to_string()))?
        else {
            return Ok(None);
        };
        Ok(Some(loader.load(&request).is_some()))
    }

    fn layout_with_cssom(
        &self,
        document: &Document,
        sheet_overrides: &HashMap<NodeSlot, String>,
        adopted_sheets: &AdoptedSheetMap,
    ) -> Result<(StyleMap, Fragment), DomHostError> {
        self.layout_with_cssom_classified(document, sheet_overrides, adopted_sheets)
            .map(|(styles, fragment, _)| (styles, fragment))
    }

    fn layout_with_cssom_classified(
        &self,
        document: &Document,
        sheet_overrides: &HashMap<NodeSlot, String>,
        adopted_sheets: &AdoptedSheetMap,
    ) -> Result<(StyleMap, Fragment, ae_runtime::dom::AnimationLayoutImpact), DomHostError> {
        self.layout_for_script(document, sheet_overrides, adopted_sheets, false)
    }

    fn layout_after_styles(
        &self,
        document: &Document,
        sheet_overrides: &HashMap<NodeSlot, String>,
        adopted_sheets: &AdoptedSheetMap,
    ) -> Result<(StyleMap, Fragment, ae_runtime::dom::AnimationLayoutImpact), DomHostError> {
        self.layout_for_script(document, sheet_overrides, adopted_sheets, true)
    }
}

impl PageView {
    /// Lays the page out for a script that measures it. `styles_current` says
    /// that nothing changed since the last style read, so its cascade serves.
    fn layout_for_script(
        &self,
        document: &Document,
        sheet_overrides: &HashMap<NodeSlot, String>,
        adopted_sheets: &AdoptedSheetMap,
        styles_current: bool,
    ) -> Result<(StyleMap, Fragment, ae_runtime::dom::AnimationLayoutImpact), DomHostError> {
        let mut opened = self
            .opened
            .try_borrow_mut()
            .map_err(|error| DomHostError::Host(error.to_string()))?;
        let frames = self
            .frames
            .try_borrow()
            .map_err(|error| DomHostError::Host(error.to_string()))?;
        let mut caches = self
            .caches
            .try_borrow_mut()
            .map_err(|error| DomHostError::Host(error.to_string()))?;
        caches.cssom_overrides.clone_from(sheet_overrides);
        caches.adopted_sheets.clone_from(adopted_sheets);
        let kept = caches.last_styles.take();
        layout_page_with_frames(
            document,
            &self.options,
            opened.as_page(),
            &frames,
            &mut caches,
            false,
            kept.filter(|_| styles_current),
        )
        .map(|page| {
            let impact = ae_runtime::dom::classify_animation_layout_impact(
                &page.cascade.styles,
                &page.cascade.sheets,
                &page.cascade.shadow_sheets,
            );
            (page.cascade.styles, page.laid.fragment_tree.root, impact)
        })
        .map_err(|error| DomHostError::Host(error.to_string()))
    }
}
fn render_html_with(
    html: &str,
    base: &RenderOptions,
    view: &Rc<PageView>,
) -> Result<RenderedPage, RenderError> {
    let (event_loop, scripts) = prepare_document_loop(html, base, view, 0)?;
    render_prepared_document(event_loop, &scripts, base, view)
}

fn render_xhtml_with(
    xhtml: &str,
    base: &RenderOptions,
    view: &Rc<PageView>,
) -> Result<RenderedPage, RenderError> {
    let (event_loop, scripts) = prepare_xhtml_document_loop(xhtml, base, view, 0)?;
    render_prepared_document(event_loop, &scripts, base, view)
}

fn render_prepared_document(
    mut event_loop: ae_runtime::EventLoop,
    scripts: &ae_runtime::ClassicScriptReport,
    base: &RenderOptions,
    view: &Rc<PageView>,
) -> Result<RenderedPage, RenderError> {
    let console_messages: Vec<String> = event_loop
        .window()
        .console_records()
        .into_iter()
        .map(|record| format!("{:?}: {}", record.level, record.text))
        .collect();
    let (cssom_overrides, adopted_sheets) = event_loop.window().cssom_state();
    let document_ref = event_loop
        .window()
        .document_ref()
        .ok_or(RenderError::Script(ae_runtime::RuntimeError::Dom(
            ae_dom::DomError::InvalidState,
        )))?;
    let frames = view.frames.borrow().clone();
    let mut caches = view.caches.borrow_mut();
    caches.cssom_overrides = cssom_overrides;
    caches.adopted_sheets = adopted_sheets;
    let mut event_loop = if base.probe_interactions {
        Some(event_loop)
    } else {
        // Release the JS realm and GC cage before font loading, layout, and
        // rasterization so their peak memory footprints do not overlap.
        drop(event_loop);
        None
    };
    let mut page = {
        let document = document_ref.try_borrow().map_err(|_| {
            RenderError::Script(ae_runtime::RuntimeError::Dom(
                ae_dom::DomError::InvalidState,
            ))
        })?;
        let mut page = render_document_with_caches(
            &document,
            base,
            view.opened.borrow_mut().as_page(),
            &frames,
            &mut caches,
        )?;
        page.diagnostics.reftest_wait = has_reftest_wait_class(&document)?;
        page
    };
    drop(caches);
    drop(document_ref);
    page.diagnostics.scripts_executed = scripts.executed;
    page.diagnostics.script_errors = scripts.errors.len();
    page.script_error_messages.clone_from(&scripts.errors);
    let post_load = view.post_load.borrow();
    page.diagnostics.script_cutoffs = post_load.cutoffs.len();
    page.diagnostics.post_load_budget_reached = post_load.budget_reached;
    page.script_cutoff_messages.clone_from(&post_load.cutoffs);
    drop(post_load);
    page.console_messages = console_messages;
    if let Some(ref mut live_loop) = event_loop {
        page.interaction_probe = Some(run_interaction_probe(live_loop));
    }
    Ok(page)
}
/// Renders one XHTML document.
///
/// The input is parsed as XML, so a stylesheet or classic script wrapped in
/// `<![CDATA[ ... ]]>` is the element's character data. Scripts run after the
/// well-formed document is installed, before style and layout.
///
/// # Errors
/// Returns [`RenderError::Xml`] when the document is not well-formed, and the
/// same later-stage errors as [`render_html`].
pub fn render_xhtml(xhtml: &str, base: &RenderOptions) -> Result<RenderedPage, RenderError> {
    let (result, trace) = phase_trace::collect_page(|| {
        let view = Rc::new(PageView::new(base.clone(), open_loader(base)?));
        render_xhtml_with(xhtml, base, &view)
    });
    let mut page = result?;
    page.phase_trace = trace;
    Ok(page)
}
fn render_document_with_caches(
    document: &Document,
    base: &RenderOptions,
    mut loader: Option<&mut dyn PageLoader>,
    frames: &HashMap<NodeSlot, LoadedFrame>,
    caches: &mut PageRenderCaches,
) -> Result<RenderedPage, RenderError> {
    let (image, layout_root, _, mut diagnostics) = rasterize_document_image(
        document,
        base,
        loader
            .as_mut()
            .map(|loader| &mut **loader as &mut dyn PageLoader),
        frames,
        caches,
    )?;
    let png = {
        let _raster_span = phase_trace::span(Phase::Raster);
        encode_rgba_png(image.width, image.height, &image.pixels)?
    };
    let resource_errors = loader
        .as_deref()
        .map(PageLoader::failures)
        .unwrap_or_default();
    diagnostics.resource_failures = resource_errors.len();
    diagnostics.resource_timeouts = resource_errors
        .iter()
        .filter(|failure| matches!(&failure.reason, ResourceFailureReason::Deadline))
        .count();

    Ok(RenderedPage {
        png,
        width: image.width,
        height: image.height,
        layout_root,
        diagnostics,
        resource_errors,
        script_error_messages: Vec::new(),
        script_cutoff_messages: Vec::new(),
        console_messages: Vec::new(),
        interaction_probe: None,
        phase_trace: PhaseTrace::default(),
    })
}
#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    use ae_raster::LinearColor;

    use super::{RenderError, RenderOptions, render_html, render_live_document, render_xhtml};

    type TestResult = Result<(), Box<dyn Error>>;

    fn options(width: f64) -> RenderOptions {
        RenderOptions {
            viewport_width: width,
            ..RenderOptions::default()
        }
    }

    #[test]
    fn render_html_window_named_access_covers_canonical_numeric_ids() -> TestResult {
        let html = r#"<!doctype html><html><body style="margin:0">
            <div id="0">zero</div>
            <div id="123">one-two-three</div>
            <div id="4294967294">edge</div>
            <div id="4294967295">non-index</div>
            <script>
              (function () {
                var ok = window[0] === document.getElementById('0')
                  && (0 in window)
                  && window[123] === document.getElementById('123')
                  && (123 in window)
                  && window[4294967294] === document.getElementById('4294967294')
                  && (4294967294 in window)
                  && window[4294967295] === document.getElementById('4294967295')
                  && (4294967295 in window)
                  && window[7] === undefined && !(7 in window);
                document.getElementById('0').id = 'renamed-zero';
                ok = ok && window[0] === undefined && !(0 in window)
                  && window['renamed-zero'] === document.getElementById('renamed-zero');
                var made = document.createElement('div');
                made.id = '77';
                ok = ok && typeof window[77] === 'undefined' && !(77 in window);
                document.body.appendChild(made);
                ok = ok && window[77] === made && (77 in window);
                made.remove();
                ok = ok && typeof window[77] === 'undefined' && !(77 in window);
                if (!ok) throw new Error('numeric window named access failed');
                console.log('numeric-window-named-ok');
              })();
            </script>
        </body></html>"#;
        let rendered = render_html(html, &options(200.0))?;
        assert_eq!(
            rendered.diagnostics.script_errors, 0,
            "{:?}",
            rendered.script_error_messages
        );
        assert_eq!(rendered.diagnostics.scripts_executed, 1);
        assert!(
            rendered
                .console_messages
                .iter()
                .any(|message| message.contains("numeric-window-named-ok")),
            "{:?}",
            rendered.console_messages
        );

        let xhtml = r#"<!DOCTYPE html>
<html xmlns="http://www.w3.org/1999/xhtml"><body>
<div id="0">zero</div>
<div id="123">one-two-three</div>
<script type="text/javascript"><![CDATA[
if (window[0] !== document.getElementById('0')
    || window[123] !== document.getElementById('123')
    || !(123 in window)) {
  throw new Error('xhtml numeric window named access failed');
}
console.log('xhtml-numeric-window-named-ok');
]]></script>
</body></html>"#;
        let xhtml_rendered = render_xhtml(xhtml, &options(200.0))?;
        assert_eq!(
            xhtml_rendered.diagnostics.script_errors, 0,
            "{:?}",
            xhtml_rendered.script_error_messages
        );
        assert!(
            xhtml_rendered
                .console_messages
                .iter()
                .any(|message| message.contains("xhtml-numeric-window-named-ok")),
            "{:?}",
            xhtml_rendered.console_messages
        );
        Ok(())
    }

    #[test]
    fn render_live_document_rasterizes_a_live_document() -> TestResult {
        let mut document = ae_dom::Document::new()?;
        document.set_document_html(
            "<!doctype html><html><body>\
             <div style=\"background:#ff0000;width:50px;height:40px\"></div>\
             </body></html>",
        )?;
        let image = render_live_document(&document, &options(200.0))?;
        assert!(image.width > 0 && image.height > 0);
        let expected = usize::try_from(image.width)
            .unwrap_or(0)
            .saturating_mul(usize::try_from(image.height).unwrap_or(0))
            .saturating_mul(4);
        assert_eq!(image.pixels.len(), expected);
        assert!(
            image
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .any(|px| px == &[255, 0, 0, 255]),
            "live-document raster has no red pixel from the styled div"
        );
        Ok(())
    }

    #[test]
    fn live_document_scroll_paints_the_viewport_at_the_offset() -> TestResult {
        let mut document = ae_dom::Document::new()?;
        document.set_document_html(
            "<!doctype html><html><body style=\"margin:0\">\
             <div style=\"height:500px;background:#ffffff\"></div>\
             <div style=\"height:100px;background:#ff0000\"></div>\
             </body></html>",
        )?;
        let mut scrolled = options(200.0);
        scrolled.viewport_height = 100.0;
        scrolled.scroll = Some((0, 0));
        // Scroll 450 down: the red block spans content y 500..600, so it
        // paints at viewport y 50..100.
        document.set_scroll_offset(0, 450);
        let image = render_live_document(&document, &scrolled)?;
        assert_eq!((image.width, image.height), (200, 100));
        let pixel = |x: u32, y: u32| -> [u8; 4] {
            let index = usize::try_from(y).unwrap_or(0) * usize::try_from(image.width).unwrap_or(0)
                + usize::try_from(x).unwrap_or(0);
            let start = index.saturating_mul(4);
            image
                .pixels
                .get(start..start.saturating_add(4))
                .map_or([0, 0, 0, 0], |chunk| {
                    [chunk[0], chunk[1], chunk[2], chunk[3]]
                })
        };
        assert_eq!(pixel(10, 10), [255, 255, 255, 255], "band above the block");
        assert_eq!(pixel(10, 75), [255, 0, 0, 255], "block after scrolling");
        assert_eq!(pixel(10, 5), [255, 255, 255, 255]);

        // A live document always presents its viewport: at offset zero the
        // block is below the fold and every pixel is the white band.
        document.set_scroll_offset(0, 0);
        let top = render_live_document(&document, &scrolled)?;
        assert_eq!((top.width, top.height), (200, 100));
        assert!(
            top.pixels
                .as_chunks::<4>()
                .0
                .iter()
                .all(|px| px == &[255, 255, 255, 255]),
            "unscrolled viewport must not show the block below the fold"
        );

        // A scroll past the content clamps to the last full viewport.
        document.set_scroll_offset(0, 99_999);
        let clamped = render_live_document(&document, &scrolled)?;
        assert_eq!((clamped.width, clamped.height), (200, 100));
        let last = 95_usize.saturating_mul(200) + 10;
        let start = last.saturating_mul(4);
        assert_eq!(
            clamped.pixels.get(start..start.saturating_add(4)),
            Some(&[255_u8, 0, 0, 255][..]),
            "a clamped scroll still shows the bottom of the document"
        );
        Ok(())
    }

    /// A compact 2,000-element page whose frame loop rewrites one element's
    /// text on every animation frame, plus a CSS fade that must still advance.
    fn animation_loop_page() -> String {
        use std::fmt::Write as _;

        let mut cells = String::with_capacity(2000 * 40);
        for index in 0..2000 {
            // The push cannot fail for a `String`.
            let _ = write!(cells, "<span class=\"cell\">{index}</span>");
        }
        format!(
            "<!doctype html><html><head><meta charset=\"utf-8\"><style>\
             html, body {{ margin: 0; font: 12px/14px sans-serif; background: #ffffff; }}\
             .cell {{ display: inline-block; width: 40px; height: 14px; color: #223344; }}\
             #out {{ display: inline-block; background: #ff0000; color: #ffffff; \
             font: 12px/14px monospace; }}\
             @keyframes fade {{ from {{ opacity: 0 }} to {{ opacity: 1 }} }}\
             #fade {{ width: 100px; height: 40px; background: #000000; \
             animation: fade 1000ms linear forwards; }}\
             </style></head><body>\
             <div>{cells}</div>\
             <div id=\"out\">frame 0</div>\
             <div id=\"fade\"></div>\
             <script>\
             var n = 0;\
             requestAnimationFrame(function tick() {{\
               n += 1;\
               document.getElementById('out').textContent = 'frame ' + n + ' ' + '#'.repeat(n);\
               requestAnimationFrame(tick);\
             }});\
             </script></body></html>"
        )
    }

    /// Spec: WHATWG HTML, "update the rendering", and CSSOM §5.2. The 32-frame
    /// pump must advance the document clock without cascading per frame, so a
    /// page whose animation loop rewrites a label renders once and still paints
    /// the final label and an advanced CSS animation.
    #[test]
    fn animation_frame_loop_paints_final_text_without_per_frame_restyle() -> TestResult {
        use std::rc::Rc;
        use std::time::{Duration, Instant};

        use super::{PageView, render_prepared_document};
        use crate::load::open_loader;
        use crate::script::prepare_document_loop;

        let html = animation_loop_page();
        let base = options(1024.0);
        let view = Rc::new(PageView::new(base.clone(), open_loader(&base)?));

        let started = Instant::now();
        let (mut event_loop, scripts) = prepare_document_loop(&html, &base, &view, 0)?;
        // The pump ran 32 frames. Only the first one cascaded (the installed
        // tree is styled once); the text rewrites are layout changes and the
        // running CSS animation samples from the clock at paint time.
        assert_eq!(
            event_loop.window().style_builds(),
            1,
            "the 32-frame pump must not rebuild the cascade per frame"
        );
        let final_text = {
            let document = event_loop
                .window()
                .document()
                .ok_or("the prepared loop has no document")?;
            let out = document
                .get_element_by_id("out")?
                .ok_or("the page has no #out element")?;
            document.text_content(out)?
        };
        let page = render_prepared_document(event_loop, &scripts, &base, &view)?;
        let elapsed = started.elapsed();
        // Debug test builds spend most of this in unoptimized layout and raster;
        // the same page renders end to end in ~0.2 s with `--release`. A
        // per-frame cascade regression adds roughly ten seconds here.
        assert!(
            elapsed < Duration::from_secs(5),
            "a 2,000-element animation-loop page rendered in {elapsed:?}"
        );

        // The document state and the painted pixels both show the last frame.
        let frames = crate::settle::RENDER_ANIMATION_STEPS;
        let expected = format!("frame {frames} {}", "#".repeat(frames));
        assert_eq!(final_text, expected);
        let image = ae_codec::decode_png(&page.png)?;
        let width = usize::try_from(image.width())?;
        let rgba = image.rgba();
        let pixel = |x: usize, y: usize| -> [u8; 4] {
            let start = (y * width + x) * 4;
            let bytes = rgba.get(start..start + 4).unwrap_or(&[0, 0, 0, 0]);
            [bytes[0], bytes[1], bytes[2], bytes[3]]
        };
        let mut widest_red = 0;
        let mut painted_red = 0;
        let mut mid_fade = 0;
        for y in 0..usize::try_from(image.height())? {
            let mut run = 0;
            for x in 0..width {
                let [red, green, blue, alpha] = pixel(x, y);
                if red > 200 && green < 80 && blue < 80 && alpha == 255 {
                    run += 1;
                    painted_red += 1;
                } else {
                    run = 0;
                }
                widest_red = widest_red.max(run);
                // Equal channels come only from the black fade: text ink is
                // `#223344` (blue) and the background is pure white.
                if red == green && green == blue && (50..210).contains(&red) {
                    mid_fade += 1;
                }
            }
        }
        // "frame 0" is 7 monospace cells wide; the final 41-character label is
        // hundreds of pixels, so the run length distinguishes final from first.
        assert!(
            widest_red > 300,
            "#out paints {widest_red} px, expected the final 41-character label"
        );
        assert!(
            painted_red > 3_000,
            "#out painted only {painted_red} red pixels"
        );
        // 32 frames are ~533 ms of the 1000 ms fade: neither 0 nor 1.
        assert!(
            mid_fade > 100,
            "the CSS fade painted {mid_fade} intermediate pixels, expected an advanced opacity"
        );
        Ok(())
    }

    #[test]
    fn live_document_scroll_keeps_fixed_fragments_anchored() -> TestResult {
        let mut document = ae_dom::Document::new()?;
        document.set_document_html(
            "<!doctype html><html><body style=\"margin:0\">\
             <div style=\"position:fixed;left:0;top:0;width:200px;height:20px;\
             background:#ff0000\"></div>\
             <div style=\"height:900px;background:#ffffff\"></div>\
             </body></html>",
        )?;
        let mut scrolled = options(200.0);
        scrolled.viewport_height = 100.0;
        scrolled.scroll = Some((0, 0));
        document.set_scroll_offset(0, 300);
        let image = render_live_document(&document, &scrolled)?;
        assert_eq!((image.width, image.height), (200, 100));
        let pixel = |x: u32, y: u32| -> [u8; 4] {
            let index = usize::try_from(y).unwrap_or(0) * 200 + usize::try_from(x).unwrap_or(0);
            let start = index.saturating_mul(4);
            image
                .pixels
                .get(start..start.saturating_add(4))
                .map_or([0, 0, 0, 0], |chunk| {
                    [chunk[0], chunk[1], chunk[2], chunk[3]]
                })
        };
        assert_eq!(
            pixel(10, 5),
            [255, 0, 0, 255],
            "fixed header stays at the top"
        );
        assert_eq!(pixel(10, 50), [255, 255, 255, 255]);
        assert_eq!(pixel(10, 95), [255, 255, 255, 255]);
        Ok(())
    }

    #[test]
    fn srcset_candidates_parse_first_url() {
        assert_eq!(
            crate::load::srcset_first_candidate("a.png 1x, b.png 2x"),
            Some("a.png".to_owned())
        );
        assert_eq!(
            crate::load::srcset_first_candidate("  c.png   400w "),
            Some("c.png".to_owned())
        );
        assert_eq!(crate::load::srcset_first_candidate(""), None);
        assert_eq!(crate::load::srcset_first_candidate(" , ,"), None);
    }

    #[test]
    fn picture_source_selects_supported_mime_media_and_srcset_candidate() -> Result<(), String> {
        let html = r#"<!doctype html><html><body>
          <picture>
            <source media="(min-width: 800px)" type="image/x-unsupported" srcset="desktop.unknown">
            <source media="(min-width: 800px)" type="image/webp" srcset="https://cdn.example/w_600,f_auto/d-sm.webp 600w, https://cdn.example/w_1600,f_auto/d-lg.webp 1600w" sizes="100vw">
            <source media="(min-width: 800px)" type="image/png" srcset="desktop.png">
            <img src="mobile-fallback.png" alt="hero">
          </picture>
        </body></html>"#;
        let mut doc = ae_dom::Document::new().map_err(|e| e.to_string())?;
        doc.set_document_html(html).map_err(|e| e.to_string())?;
        let desktop = ae_css::media::MediaEnvironment {
            width: 1440.0,
            height: 900.0,
            resolution_dppx: 1.0,
            ..ae_css::media::MediaEnvironment::default()
        };
        let mobile = ae_css::media::MediaEnvironment {
            width: 390.0,
            height: 844.0,
            resolution_dppx: 1.0,
            ..ae_css::media::MediaEnvironment::default()
        };
        let desktop_refs =
            crate::load::img_references(&doc, &desktop).map_err(|e| e.to_string())?;
        assert_eq!(
            desktop_refs,
            vec!["https://cdn.example/w_1600,f_auto/d-lg.webp".to_owned()],
            "skips unsupported image/x-unsupported, matches (min-width: 800px), preserves comma in URL, selects 1600w for 1440px viewport"
        );
        let modern_html = r#"<!doctype html><html><body>
          <picture>
            <source type="image/jxl" srcset="hero.jxl">
            <source type="image/avif" srcset="hero.avif">
            <img src="fallback.png" alt="hero">
          </picture>
        </body></html>"#;
        let mut modern_doc = ae_dom::Document::new().map_err(|e| e.to_string())?;
        modern_doc
            .set_document_html(modern_html)
            .map_err(|e| e.to_string())?;
        assert_eq!(
            crate::load::img_references(&modern_doc, &desktop).map_err(|e| e.to_string())?,
            vec!["hero.jxl".to_owned()],
            "accepts decoded image/jxl source"
        );
        let mobile_refs = crate::load::img_references(&doc, &mobile).map_err(|e| e.to_string())?;
        assert_eq!(
            mobile_refs,
            vec!["mobile-fallback.png".to_owned()],
            "falls back to img[src] when no <source media> matches"
        );
        Ok(())
    }

    #[test]
    fn lazy_cjk_fallback_detects_cjk_and_skips_latin_documents() -> Result<(), String> {
        let mut latin_doc = ae_dom::Document::new().map_err(|e| e.to_string())?;
        latin_doc
            .set_document_html(
                "<!doctype html><html><body><p>Hello Aux Engine — café naïve!</p></body></html>",
            )
            .map_err(|e| e.to_string())?;
        let latin_charset = crate::paint::DocumentCharset::collect(
            &latin_doc,
            &[],
            &std::collections::HashMap::new(),
        );
        assert!(
            !latin_charset.needs_cjk_fallback(),
            "Latin-only document must not trigger lazy CJK fallback loading"
        );

        let mut cjk_doc = ae_dom::Document::new().map_err(|e| e.to_string())?;
        cjk_doc
            .set_document_html(
                "<!doctype html><html><body><p>日本語テスト / 中文 / 한국어</p></body></html>",
            )
            .map_err(|e| e.to_string())?;
        let cjk_charset = crate::paint::DocumentCharset::collect(
            &cjk_doc,
            &[],
            &std::collections::HashMap::new(),
        );
        assert!(
            cjk_charset.needs_cjk_fallback(),
            "CJK document must trigger lazy CJK fallback loading"
        );
        Ok(())
    }

    #[test]
    fn iframe_about_blank_loads_without_network_error_and_srcdoc_wins_over_src()
    -> Result<(), String> {
        let html = r#"<!doctype html><html><body style="margin:0">
          <iframe src="about:blank" width="40" height="20"></iframe>
          <iframe src="about:blank#frag" srcdoc="<!doctype html><html><body style='margin:0;background:rgb(0,180,0)'></body></html>" width="40" height="20" style="border:0;display:block"></iframe>
        </body></html>"#;
        let opts = options(100.0);
        let page = super::render_html(html, &opts).map_err(|e| e.to_string())?;
        assert_eq!(
            page.diagnostics.resource_failures, 0,
            "about:blank must not record UnsupportedScheme resource failure: {:?}",
            page.resource_errors
        );
        assert!(crate::frames::is_about_blank_url("about:blank"));
        assert!(crate::frames::is_about_blank_url("ABOUT:BLANK#top"));
        assert!(!crate::frames::is_about_blank_url("https://example.com"));
        Ok(())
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
        if png.get(..8)? != crate::paint::PNG_SIGNATURE {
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

        /// Pixels in `x0..x1` × `y0..y1` that are darker than white.
        fn ink_count(&self, x0: u32, x1: u32, y0: u32, y1: u32) -> u32 {
            let mut count = 0;
            for y in y0..y1.min(self.height) {
                for x in x0..x1.min(self.width) {
                    let [red, green, blue, _] = self.pixel(x, y);
                    if red < 250 || green < 250 || blue < 250 {
                        count += 1;
                    }
                }
            }
            count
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

        fn same_pixels(&self, other: &Self) -> bool {
            self.rgba == other.rgba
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

    /// Renders `body` under `rules` at 200 px with 16/24 text.
    fn decorated_page(rules: &str, body: &str) -> Result<DecodedImage, Box<dyn Error>> {
        let html = format!(
            "<!doctype html><html><head><style>\
             html, body {{ margin: 0 }}\
             body {{ font-size: 16px; line-height: 24px; color: black }}\
             br {{ line-height: 0 }}\
             {rules}\
             </style></head><body>{body}</body></html>"
        );
        decode(&render_html(&html, &options(200.0))?)
    }

    /// A page's commands grow with its text runs, not with the boxes decorating
    /// them or the dashes their lines break into.
    #[test]
    fn deeply_nested_decorations_add_no_commands() -> TestResult {
        let commands = |style: &str, depth: usize| -> Result<usize, Box<dyn Error>> {
            let html = format!(
                "<!doctype html><style>u {{ text-decoration-style: {style} }}</style>{}{}{}",
                "<u>".repeat(depth),
                "<span>word </span>".repeat(40),
                "</u>".repeat(depth)
            );
            Ok(render_html(&html, &options(200.0))?
                .diagnostics
                .scene_commands)
        };
        for style in ["solid", "double", "dotted", "wavy"] {
            let shallow = commands(style, 1)?;
            // A line command and a glyph command for each word.
            assert_eq!(shallow, 80, "{style}");
            assert_eq!(commands(style, 60)?, shallow, "{style}");
        }
        Ok(())
    }

    /// Spec: CSS Text Decoration 4 §2.7 and Appendix B: vertical Japanese is
    /// underlined on the right unless the page says otherwise, and turned text
    /// has one under side whatever it says.
    #[test]
    fn a_vertical_underline_takes_its_side_from_the_language_and_the_property() -> TestResult {
        let page = |lang: &str, rules: &str| {
            decorated_page(
                &format!("div {{ writing-mode: vertical-rl; height: 80px }} {rules}"),
                &format!("<div lang=\"{lang}\"><u>MMMM</u></div>"),
            )
        };
        let right = page("en", "u { text-underline-position: right }")?;
        let left = page("en", "")?;
        assert!(!right.same_pixels(&left));
        assert!(page("ja-JP", "")?.same_pixels(&right));
        assert!(page("zh", "")?.same_pixels(&left));
        assert!(page("ja", "u { text-underline-position: left }")?.same_pixels(&left));
        for turned in [
            "div { writing-mode: sideways-rl }",
            "div { writing-mode: sideways-lr }",
            "div { text-orientation: sideways }",
        ] {
            assert!(
                page("ja", turned)?.same_pixels(&page("en", turned)?),
                "{turned}"
            );
        }
        Ok(())
    }

    /// Spec: CSS Values 4 §6: a zero length needs no unit.
    #[test]
    fn a_unitless_zero_underline_offset_keeps_the_underline() -> TestResult {
        let page = |offset: &str| {
            decorated_page(
                &format!("u {{ text-underline-offset: {offset} }}"),
                "<u>MMMM</u>",
            )
        };
        let unitless = page("0")?;
        assert!(unitless.same_pixels(&page("0px")?));
        assert!(!unitless.same_pixels(&decorated_page("", "MMMM")?));
        Ok(())
    }

    /// Spec: CSS Text Decoration 4 §2.1 and §5.1.
    #[test]
    fn an_ancestors_underline_paints_over_a_descendants_background() -> TestResult {
        let page = decorated_page(
            "u { text-decoration-color: rgb(0, 128, 0); text-decoration-thickness: 2px;\
                 text-underline-offset: 1px }\
             span { background: red; color: blue }",
            "<u><span>MMMM</span></u>",
        )?;
        // Baseline 16.8 px plus the 1 px offset is rows 18..=19, inside the
        // span's background.
        assert_eq!(page.pixel(9, 18), [0, 128, 0, 255]);
        assert_eq!(page.pixel(9, 5), [255, 0, 0, 255]);
        Ok(())
    }

    /// Spec: CSS Text Decoration 4 §2: the decorating box keeps the position of
    /// its line, and each ancestor contributes its own.
    #[test]
    fn descendants_do_not_move_or_replace_an_ancestors_lines() -> TestResult {
        let geometry = "text-decoration-thickness: 2px; text-underline-offset: 3px;";
        let rules = format!(
            "p {{ margin: 0; text-decoration: underline; {geometry} }}\
             s {{ text-decoration-color: rgb(0, 128, 0); text-decoration-thickness: 2px }}\
             i {{ font-style: normal; vertical-align: super; font-size: 8px }}"
        );
        let page = decorated_page(&rules, "<p><s><i>MMMM</i></s></p>")?;
        assert_eq!(page.pixel(2, 20), [0, 0, 0, 255], "the block's underline");
        // The `s` box sits on the line's baseline, though its text is raised.
        assert!(
            (10..13).any(|y| page.pixel(2, y) == [0, 128, 0, 255]),
            "the line-through stays half an ascent above the line's baseline"
        );
        Ok(())
    }

    /// Spec: CSS Text Decoration 4 §2.1 and CSS Lists 3 §3.3: an inside marker
    /// is decorated with its list item's content, an outside one is not.
    #[test]
    fn inside_markers_are_decorated_and_outside_markers_are_not() -> TestResult {
        for (position, decorated) in [("inside", true), ("outside", false)] {
            let rules = format!(
                "ul {{ margin: 0; padding-left: 40px; list-style-position: {position} }}\
                 li {{ list-style-type: \"M \" }}"
            );
            let body = "<ul><li></li></ul>";
            let plain = decorated_page(&rules, body)?;
            let underlined = decorated_page(
                &format!("{rules} ul {{ text-decoration: underline }}"),
                body,
            )?;
            assert_ne!(plain.same_pixels(&underlined), decorated, "{position}");
        }
        Ok(())
    }

    /// Spec: CSS Text Decoration 4 §2.1: a block's decorations reach text
    /// through an anonymous inline box, placed with the text's block's font.
    #[test]
    fn a_blocks_underline_is_placed_with_the_font_of_the_lines_block() -> TestResult {
        let body = "<div><p>MMMM</p></div>";
        let rules = "div { font-size: 64px } p { font-size: 16px; margin: 0 }";
        let outer = decorated_page(
            &format!("{rules} div {{ text-decoration: underline }}"),
            body,
        )?;
        let inner = decorated_page(&format!("{rules} p {{ text-decoration: underline }}"), body)?;
        assert!(outer.same_pixels(&inner));
        Ok(())
    }

    /// Spec: CSS Text Decoration 4 §2.1: no propagation into floats,
    /// out-of-flow boxes, or atomic inlines.
    #[test]
    fn decorations_stop_at_floats_out_of_flow_boxes_and_atomic_inlines() -> TestResult {
        for boundary in ["display: inline-block", "float: left", "position: absolute"] {
            let body = "<p><span>MMMM</span></p>";
            let rules = format!("p {{ margin: 0 }} span {{ {boundary} }}");
            let plain = decorated_page(&rules, body)?;
            let underlined =
                decorated_page(&format!("{rules} p {{ text-decoration: underline }}"), body)?;
            assert!(plain.same_pixels(&underlined), "{boundary}");
        }
        Ok(())
    }

    /// Spec: CSS Fragmentation 3 §5.4: every fragment of a cloned inline has
    /// its own edges, and the line has room for them.
    #[test]
    fn cloned_inline_edges_take_room_on_every_line() -> TestResult {
        let rules = "div { width: 50px }\
                     span { box-decoration-break: clone; border: 5px solid green }";
        let apart = "<div><span>MMMM</span></div><div><span>MMMM</span></div>";
        for broken in [
            "<div><span>MMMM<br>MMMM</span></div>",
            "<div><span>MMMM MMMM</span></div>",
        ] {
            assert!(
                decorated_page(rules, broken)?.same_pixels(&decorated_page(rules, apart)?),
                "{broken}"
            );
        }
        // Without the two borders, "MM MM" (48 px) fits one 50 px line.
        let wrapped = decorated_page(rules, "<div><span>MM MM</span></div>")?;
        assert!(
            wrapped.has_ink_in(0, 50, 30, 45),
            "the cloned edges force a second line"
        );
        Ok(())
    }

    /// Spec: CSS Fragmentation 3 §5.4: a box sized to its content counts the
    /// cloned edges of every line, after a forced break and at each soft one.
    #[test]
    fn cloned_edges_count_in_shrink_to_fit_widths() -> TestResult {
        let rules = "span { box-decoration-break: clone; border: 3px solid green; padding: 0 9px }\
                     .w { border: 1px solid blue } table { border-spacing: 0 } td { padding: 0 }";
        let apart = "<div><span>MM</span></div><div><span>MMMMMMMM</span></div>";
        let broken = "<span>MM<br>MMMMMMMM</span>";
        for (open, close) in [
            ("<div class=w style=float:left>", "</div>"),
            ("<div class=w style=display:inline-block>", "</div>"),
            ("<div style=display:flex><div class=w>", "</div></div>"),
            ("<table class=w><tr><td>", "</td></tr></table>"),
        ] {
            let got = decorated_page(rules, &format!("{open}{broken}{close}"))?;
            let want = decorated_page(rules, &format!("{open}{apart}{close}"))?;
            assert!(got.same_pixels(&want), "{open}");
        }
        // Min-content: each word is a line of its own, inside both boxes.
        let open = "<div class=w style=\"float: left; width: min-content\">";
        let got = decorated_page(
            rules,
            &format!("{open}<span><span>MM MMMM</span></span></div>"),
        )?;
        let want = decorated_page(
            rules,
            &format!(
                "{open}<div><span><span>MM</span></span></div>\
                 <div><span><span>MMMM</span></span></div></div>"
            ),
        )?;
        // The wrapped line keeps its trailing space, so compare the box edges.
        for y in 0..got.height {
            for x in 0..got.width {
                let blue = [0, 0, 255, 255];
                assert_eq!(
                    got.pixel(x, y) == blue,
                    want.pixel(x, y) == blue,
                    "({x}, {y})"
                );
            }
        }
        Ok(())
    }

    /// Spec: CSS Pseudo-Elements 4 §2.1: on the first line an inline box that
    /// sets no color inherits the first-line color, and so do its lines.
    #[test]
    fn inline_decorating_boxes_take_the_first_line_color() -> TestResult {
        let body = "<u>MM <b>MM</b> MM</u> <u><b>M</b></u> \
                    <u style=\"color: blue\"><b>M</b></u>";
        let split = decorated_page(
            "div { color: red } div::first-line { color: green }",
            &format!("<div>{body}</div>"),
        )?;
        let whole = decorated_page("div { color: green }", &format!("<div>{body}</div>"))?;
        assert!(split.same_pixels(&whole));
        Ok(())
    }

    /// Spec: CSS Pseudo-Elements 4 §2.1: `currentcolor` in an inline box's
    /// filter is the first-line color on the first line only.
    #[test]
    fn filter_currentcolor_follows_the_first_line_color() -> TestResult {
        let rules = "div { color: red }\
                     span { filter: drop-shadow(100px 0 0 currentColor) }";
        let first_line = format!("{rules} div::first-line {{ color: green }}");
        let split = decorated_page(&first_line, "<div><span>MMMM<br>MMMM</span></div>")?;
        let apart = decorated_page(
            rules,
            "<div style=\"color: green\"><span>MMMM</span></div><div><span>MMMM</span></div>",
        )?;
        assert!(split.same_pixels(&apart));
        Ok(())
    }

    #[test]
    fn reftest_wait_is_reported_only_when_the_class_survives_idle() -> TestResult {
        let waiting = render_html(
            "<!doctype html><html class=\"reftest-wait\"><body>wait</body></html>",
            &options(80.0),
        )?;
        assert!(waiting.diagnostics.reftest_wait);

        let released = render_html(
            "<!doctype html><html class=\"reftest-wait\"><script>             requestAnimationFrame(() => document.documentElement.classList.remove('reftest-wait'));             </script><body>ready</body></html>",
            &options(80.0),
        )?;
        assert!(!released.diagnostics.reftest_wait);
        Ok(())
    }

    #[test]
    fn preload_link_load_fires_and_can_release_reftest_wait() -> TestResult {
        // Spec: WHATWG HTML §4.6.7.12 — a successful preload resource queues
        // the link element's load event.
        let dir = ScopedTempDir::new("preload-link")?;
        let html = r#"<!doctype html><html class="reftest-wait"><head>
            <link rel="preload" as="image" href="data:image/png;base64,AA=="
                  onload="document.documentElement.classList.remove('reftest-wait')">
            </head><body></body></html>"#;
        let mut opts = options(80.0);
        opts.document_dir = Some(dir.0.clone());
        let page = render_html(html, &opts)?;
        assert_eq!(
            page.diagnostics.script_errors, 0,
            "{:?}",
            page.script_error_messages
        );
        assert!(!page.diagnostics.reftest_wait);
        Ok(())
    }

    #[test]
    fn xhtml_inline_script_runs_before_layout() -> TestResult {
        let xhtml = r#"<!DOCTYPE html>
<html xmlns="http://www.w3.org/1999/xhtml"><head>
<style type="text/css">html,body{margin:0}#t{width:20px;height:20px;background-color:#000}</style>
</head><body><div id="t"></div><script type="text/javascript"><![CDATA[
document.getElementById('t').style.backgroundColor = 'green';
]]></script></body></html>"#;
        let page = render_xhtml(xhtml, &options(80.0))?;
        assert_eq!(page.diagnostics.scripts_executed, 1);
        assert_eq!(page.diagnostics.script_errors, 0);
        let image = decode(&page)?;
        assert_eq!(image.pixel(4, 4), [0, 128, 0, 255]);
        Ok(())
    }

    #[test]
    fn inline_script_animation_frame_paints_the_assigned_background() -> TestResult {
        let html = "<!doctype html><style>html,body{margin:0}#t{width:20px;height:20px;background-color:#000}</style>\
                    <div id=\"t\"></div><script>\
                    requestAnimationFrame(() => { requestAnimationFrame(() => {\
                      document.getElementById('t').style.backgroundColor = 'green';\
                    }); });</script>";
        let page = render_html(html, &options(80.0))?;
        assert_eq!(page.diagnostics.scripts_executed, 1);
        assert_eq!(page.diagnostics.script_errors, 0);
        let image = decode(&page)?;
        assert_eq!(image.pixel(4, 4), [0, 128, 0, 255]);
        Ok(())
    }

    /// Spec: CSS Transitions Level 2 §§2.1, 2.3, 4 and CSS Color 3 §3.2. The
    /// `transition` shorthand starts an opacity transition when the class
    /// changes in the second frame; after the active phase elapses on the
    /// virtual frame clock, `transitionend` fires and clears `reftest-wait`,
    /// leaving the faded blue bar (opacity 0.2 over white).
    #[test]
    fn opacity_transition_end_clears_reftest_wait() -> TestResult {
        let html = "<!doctype html><html class=\"reftest-wait\"><head><style>\
                    html,body{margin:0;background:#fff}\
                    #t{width:20px;height:20px;background:blue;transition:opacity 50ms step-start}\
                    #t.fade{opacity:0.2}\
                    </style></head><body><div id=\"t\"></div><script>\
                    document.getElementById('t').addEventListener('transitionend', function () {\
                      document.documentElement.classList.remove('reftest-wait');\
                    });\
                    requestAnimationFrame(function () {\
                      document.elementFromPoint(10, 10);\
                      requestAnimationFrame(function () {\
                        document.getElementById('t').classList.add('fade');\
                        document.elementFromPoint(10, 10);\
                      });\
                    });\
                    </script></body></html>";
        let page = render_html(html, &options(80.0))?;
        assert_eq!(page.diagnostics.scripts_executed, 1);
        assert_eq!(page.diagnostics.script_errors, 0);
        assert!(!page.diagnostics.reftest_wait);
        let image = decode(&page)?;
        assert_eq!(image.pixel(4, 4), [204, 204, 255, 255]);
        Ok(())
    }

    #[test]
    fn local_classic_script_and_window_onload_paint_before_layout() -> TestResult {
        let dir = std::env::temp_dir().join(format!("ae-classic-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        std::fs::write(
            dir.join("extra.js"),
            "document.getElementById('t').style.backgroundColor = 'green';",
        )?;
        let html = "<!doctype html><style>html,body{margin:0}#t{width:20px;height:20px;background:#000}</style>\
                    <div id=\"t\"></div><script src=\"extra.js\"></script>";
        let mut opts = options(80.0);
        opts.document_dir = Some(dir);
        let page = render_html(html, &opts)?;
        assert_eq!(page.diagnostics.scripts_executed, 1);
        assert_eq!(page.diagnostics.script_errors, 0);
        assert_eq!(decode(&page)?.pixel(4, 4), [0, 128, 0, 255]);

        let onload = "<!doctype html><style>html,body{margin:0}#t{width:20px;height:20px;background:#000}</style>\
                      <div id=\"t\"></div><script>window.onload = function () {\
                        document.getElementById('t').style.backgroundColor = 'green';\
                      };</script>";
        let page = render_html(onload, &options(80.0))?;
        assert_eq!(page.diagnostics.script_errors, 0);
        assert_eq!(decode(&page)?.pixel(4, 4), [0, 128, 0, 255]);
        Ok(())
    }

    #[test]
    fn script_built_element_list_still_paints() -> TestResult {
        let mut markup = String::from(
            "<!doctype html><style>html,body{margin:0}div{height:2px;background:#000}</style><script>",
        );
        markup.push_str(
            "for (let i = 0; i < 800; i++) document.body.appendChild(document.createElement('div'));",
        );
        markup.push_str("</script>");
        let page = render_html(&markup, &options(40.0))?;
        assert_eq!(page.diagnostics.scripts_executed, 1);
        assert_eq!(page.diagnostics.script_errors, 0);
        assert!(
            page.height > 400,
            "the created blocks must extend the page, height was {}",
            page.height
        );
        Ok(())
    }

    #[test]
    fn renders_block_page_with_canvas_from_the_layout_root() -> TestResult {
        let html = "<!doctype html><html><head><style>\
                    html, body { margin: 0 }\
                    div { width: 120px; height: 60px; background-color: #3366cc }\
                    </style></head><body><div></div></body></html>";
        let inline_options = options(320.0);
        let page = render_html(html, &inline_options)?;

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

    /// An absolute and a fixed box inside `opacity: 0.5` stay in that one group.
    /// The inner overflow does not clip them; the transform containing block does.
    #[test]
    fn absolute_in_opacity_group_escapes_inner_clip() -> TestResult {
        let html = "<!doctype html><style>html,body{margin:8px}</style>\
            <div style=\"overflow:hidden;width:250px;height:250px;will-change:transform\">\
            <div style=\"overflow:hidden;width:300px;height:300px;transform:translateX(0)\">\
            <div style=\"overflow:hidden;width:200px;height:200px\">\
            <div style=\"width:300px;height:300px;background:red;opacity:0.5\">\
            <div style=\"width:400px;height:400px;background:yellow\">\
            <div style=\"position:absolute;width:400px;height:100px;background:blue\"></div>\
            <div style=\"position:fixed;width:100px;height:400px;background:green\"></div>\
            </div></div></div></div></div>";
        let mut viewport = options(800.0);
        viewport.viewport_height = 600.0;
        viewport.canvas_covers_viewport = true;
        let page = render_html(html, &viewport)?;
        assert_eq!((page.width, page.height), (800, 600));
        assert!(
            page.layout_root.height < 600.0,
            "layout root {} must stay the border box",
            page.layout_root.height
        );
        let image = decode(&page)?;
        // x=228 is past the inner 200px clip and past the 100px green, inside the
        // outer 250px clip and the 100px-tall blue. One group fades blue over white.
        let blue = image.pixel(228, 28);
        assert!(
            blue[0] > 80 && blue[0] < 180 && blue[1] > 80 && blue[1] < 180 && blue[2] > 240,
            "escaped grouped blue was {blue:?}"
        );
        // The corner is blue under green. One group keeps the later opaque green,
        // then fades it once. Separate groups would blend the two fades.
        let overlap = image.pixel(18, 18);
        assert!(
            overlap[0] > 80 && overlap[0] < 180 && overlap[1] > 160 && overlap[2] < 180,
            "single-group green was {overlap:?}"
        );
        // Below the blue, still past the inner clip: the fixed green, faded once.
        let green = image.pixel(28, 228);
        assert!(
            green[0] > 80 && green[0] < 180 && green[1] > 160 && green[2] < 180,
            "escaped fixed green was {green:?}"
        );
        let outside = image.pixel(268, 28);
        assert!(
            outside[0] > 250 && outside[1] > 250 && outside[2] > 250,
            "outer clip leaked {outside:?}"
        );
        Ok(())
    }

    #[test]
    fn renders_block_with_border_and_background() -> TestResult {
        let html = "<!doctype html><html><head><style>\
                    html, body { margin: 0 }\
                    .card { width: 200px; height: 100px;\
                            background-color: #ffffff;\
                            border: 4px solid #101010 }\
                    </style></head><body><div class=\"card\"></div></body></html>";
        let inline_options = options(480.0);
        let page = render_html(html, &inline_options)?;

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
        let inline_options = options(360.0);
        let page = render_html(html, &inline_options)?;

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
        let inline_options = options(240.0);
        let page = render_html(html, &inline_options)?;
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
        let inline_options = options(240.0);
        let page = render_html(html, &inline_options)?;
        let image = decode(&page)?;
        // The dot of an `i` or `j` is a band of its own: join it to its line.
        let mut bands: Vec<(u32, u32)> = Vec::new();
        for (top, bottom) in image.ink_row_bands(0, 80) {
            match bands.last_mut() {
                Some(last) if top.saturating_sub(last.1) <= 2 => last.1 = bottom,
                _ => bands.push((top, bottom)),
            }
        }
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
            render_html(&html, &options(240.0))
        };
        let base = "text-decoration-line:";

        // Aux Sans M spans x 0.8..8.8, so column 9 carries decoration ink only.
        let plain = decode(&page_for("text-decoration-line: none")?)?;
        assert!(
            !plain.has_ink_in(9, 10, 0, plain.height),
            "the undecorated page has no ink at the fragment edge"
        );

        // Computed 3 px underline offset and 2 px thickness for every line.
        let geometry = "text-decoration-thickness: 2px; text-underline-offset: 3px;";
        let underline = decode(&page_for(&format!("{base} underline; {geometry}"))?)?;
        assert!(
            underline.has_ink_in(9, 10, 19, 22),
            "2 px underline at baseline + 3 px is rows 19..=21"
        );
        assert!(!underline.has_ink_in(9, 10, 0, 19));
        assert!(!underline.has_ink_in(9, 10, 22, underline.height));

        let overline = decode(&page_for(&format!("{base} overline; {geometry}"))?)?;
        assert!(
            overline.has_ink_in(9, 10, 4, 6),
            "auto overline sits on the 12.8 px ascent, rows 4..=5"
        );
        assert!(!overline.has_ink_in(9, 10, 6, overline.height));

        let line_through = decode(&page_for(&format!("{base} line-through; {geometry}"))?)?;
        assert!(
            line_through.has_ink_in(9, 10, 10, 13),
            "auto line-through sits half an ascent above the baseline, rows 10..=12"
        );
        assert!(!line_through.has_ink_in(9, 10, 13, line_through.height));

        // Without explicit metrics the face's suggested thickness (0.8 px, floored
        // to one device pixel) and offset (1.6 px) apply.
        let automatic = decode(&page_for(&format!("{base} underline"))?)?;
        assert!(
            automatic.has_ink_in(9, 10, 18, 20),
            "auto underline is rows 18..=19 at baseline 16.8"
        );
        assert!(!automatic.has_ink_in(9, 10, 0, 18));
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
        let inline_options = options(240.0);
        let page = render_html(html, &inline_options)?;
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
        let empty_options = RenderOptions {
            viewport_width: 200.0,
            background: LinearColor::WHITE,
            ..RenderOptions::default()
        };
        let page = render_html("<!doctype html><html><body></body></html>", &empty_options)?;
        assert!(page.width >= 1 && page.height >= 1);
        assert_ne!(page.png.len(), 0);
        assert_file_round_trip("empty", &page.png)
    }

    #[test]
    fn opacity_on_an_inline_hides_its_float_and_matches_xhtml() -> TestResult {
        let html = "<!doctype html><style>\
            html, body, p { margin: 0 } \
            p { font-size: 20px; line-height: 20px } \
            </style>\
            <p>Test passes if there is a filled green square and no red.</p>\
            <div style=\"width: 100px; height: 100px; background: green\">\
            <span style=\"opacity: 0\">\
            <div style=\"width: 100px; height: 100px; float: left; background: red\"></div>\
            </span></div>";
        let xhtml = r#"<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.0 Strict//EN" "http://www.w3.org/TR/xhtml1/DTD/xhtml1-strict.dtd">
            <html xmlns="http://www.w3.org/1999/xhtml"><head>
            <style type="text/css"><![CDATA[
            html, body, p { margin: 0 }
            p { font-size: 20px; line-height: 20px }
            div { background-color: green; height: 100px; width: 100px; }
            ]]></style></head><body>
            <p>Test passes if there is a filled green square and no red.</p>
            <div></div>
            </body></html>"#;
        let viewport = options(800.0);
        let actual = decode(&render_html(html, &viewport)?)?;
        let expected = decode(&render_xhtml(xhtml, &viewport)?)?;
        if actual.width != expected.width || actual.height != expected.height {
            return Err(format!(
                "size {}x{} vs {}x{}",
                actual.width, actual.height, expected.width, expected.height
            )
            .into());
        }
        let mut red = 0u32;
        let mut differ = 0u32;
        for y in 0..actual.height {
            for x in 0..actual.width {
                let left = actual.pixel(x, y);
                let right = expected.pixel(x, y);
                if left[0] > 200 && left[1] < 80 {
                    red += 1;
                }
                if left != right {
                    differ += 1;
                }
            }
        }
        if red != 0 || differ != 0 {
            return Err(format!("{red} red pixels, {differ} differing pixels").into());
        }
        Ok(())
    }

    #[test]
    fn authored_font_face_uses_the_declared_family_and_size() -> TestResult {
        let corpus = PathBuf::from(env!("AUX_CORPORA_DIR")).join("wpt");
        let html =
            std::fs::read_to_string(corpus.join("css/css-color/opacity-overlapping-letters.html"))?;
        let with_fonts = RenderOptions::with_resource_dirs(800.0, None, Some(corpus.clone()));
        let page = render_html(&html, &with_fonts)?;
        assert_eq!(page.diagnostics.font_faces_installed, 1);
        assert_eq!(page.diagnostics.font_faces_skipped, 0);
        assert!(
            page.height >= 100,
            "the font shorthand must use 100px, got height {}",
            page.height
        );
        // Ahem's em box is solid. The builtin face is a sparse 5×8 outline, so
        // the same 100px run stays mostly white. Body margin is 8px.
        let image = decode(&page)?;
        let ahem_ink = image.ink_count(12, 90, 12, 90);
        assert!(
            ahem_ink > 5000,
            "Ahem should fill the first em, ink pixels {ahem_ink}"
        );

        let bare = render_html(&html, &options(800.0))?;
        assert_eq!(bare.diagnostics.font_faces_installed, 0);
        assert!(
            bare.height >= 100,
            "the shorthand sets 100px even before the face loads, got {}",
            bare.height
        );
        let bare_image = decode(&bare)?;
        let builtin_ink = bare_image.ink_count(12, 90, 12, 90);
        assert!(
            builtin_ink < ahem_ink / 2,
            "the builtin outline must stay sparser than Ahem ({builtin_ink} vs {ahem_ink})"
        );

        let relative = "<!doctype html><html><head><style>\
            @font-face { font-family: \"Ahem\"; src: url(\"Ahem.ttf\") format(\"truetype\"); }\
            html, body { margin: 0 }\
            div { font: 50px/1 Ahem }\
            </style></head><body><div>X</div></body></html>";
        let relative_options =
            RenderOptions::with_resource_dirs(200.0, Some(corpus.join("fonts")), None);
        let relative_page = render_html(relative, &relative_options)?;
        assert_eq!(relative_page.diagnostics.font_faces_installed, 1);
        assert!(
            relative_page.height >= 50,
            "relative url() must load Ahem, got {}",
            relative_page.height
        );
        Ok(())
    }

    #[test]
    fn rejects_a_non_positive_viewport() {
        let inline_options = options(0.0);
        let result = render_html("<html></html>", &inline_options);
        assert!(
            matches!(result, Err(RenderError::Encode(ref message)) if message.contains("viewport")),
            "zero viewport must be rejected"
        );
    }

    fn is_green(pixel: [u8; 4]) -> bool {
        let [red, green, blue, _] = pixel;
        green > 60 && green > red.saturating_add(20) && green > blue.saturating_add(20)
    }

    fn is_red(pixel: [u8; 4]) -> bool {
        let [red, green, blue, _] = pixel;
        red > 60 && red > green.saturating_add(20) && red > blue.saturating_add(20)
    }

    fn is_blue(pixel: [u8; 4]) -> bool {
        let [red, green, blue, _] = pixel;
        blue > 60 && blue > red.saturating_add(20) && blue > green.saturating_add(20)
    }

    fn first_row(image: &DecodedImage, ink: impl Fn([u8; 4]) -> bool) -> Option<u32> {
        for y in 0..image.height {
            for x in 0..image.width {
                if ink(image.pixel(x, y)) {
                    return Some(y);
                }
            }
        }
        None
    }

    #[test]
    fn first_line_paints_green_above_the_red_second_line() -> TestResult {
        let html = "<!doctype html><style>\
            body { margin: 0 }\
            div { color: red }\
            div::first-line { color: green }\
            </style><div>AAAA<br>BBBB</div>";
        let page = render_html(html, &options(200.0))?;
        let image = decode(&page)?;
        let green = first_row(&image, is_green).ok_or("no green ink")?;
        let red = first_row(&image, is_red).ok_or("no red ink")?;
        assert!(
            green < red,
            "green row {green} should be above red row {red}"
        );
        Ok(())
    }

    #[test]
    fn specified_inline_color_beats_first_line() -> TestResult {
        let html = "<!doctype html><style>\
            body { margin: 0 }\
            div { color: red }\
            div::first-line { color: green }\
            span { color: blue }\
            </style><div><span>AAAA<br>BBBB</span></div>";
        let page = render_html(html, &options(200.0))?;
        let image = decode(&page)?;
        assert!(
            first_row(&image, is_green).is_none(),
            "span color stays blue"
        );
        let blue = first_row(&image, is_blue).ok_or("no blue ink")?;
        assert!(image.height > blue + 8, "the second line must also paint");
        let mut lower_blue = false;
        for y in (blue + 8)..image.height {
            for x in 0..image.width {
                if is_blue(image.pixel(x, y)) {
                    lower_blue = true;
                }
            }
        }
        assert!(lower_blue, "both lines stay blue");
        Ok(())
    }

    #[test]
    fn solid_column_rule_paints_red_in_the_gap() -> TestResult {
        let html = "<!doctype html><style>\
            body { margin: 0 }\
            div {\
              width: 220px;\
              column-count: 2;\
              column-gap: 20px;\
              column-rule-style: solid;\
              column-rule-width: 10px;\
              column-rule-color: red;\
              height: 16px;\
              font-size: 16px;\
              color: black;\
            }\
            </style><div>A<br>B</div>";
        let page = render_html(html, &options(320.0))?;
        let image = decode(&page)?;
        let [red, green, blue, alpha] = image.pixel(110, 8);
        assert!(
            red > 200 && green < 40 && blue < 40 && alpha > 200,
            "gap pixel ({red}, {green}, {blue}, {alpha})"
        );
        Ok(())
    }

    struct ScopedTempDir(PathBuf);

    impl ScopedTempDir {
        fn new(tag: &str) -> Result<Self, Box<dyn Error>> {
            let dir = std::env::temp_dir().join(format!("ae-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir)?;
            Ok(Self(dir))
        }
    }

    impl Drop for ScopedTempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn inline_svg_paths_shapes_use_and_linear_gradient_paint() -> TestResult {
        let html = r##"<!doctype html><body style="margin:0">
          <svg style="display:block" width="60" height="20" viewBox="0 0 60 20">
            <defs>
              <linearGradient id="g"><stop offset="0%" stop-color="blue"/><stop offset="100%" stop-color="blue"/></linearGradient>
              <symbol id="dot"><circle cx="10" cy="10" r="8" fill="url(#g)"/></symbol>
            </defs>
            <path d="M0 0 H20 V20 H0 Z" fill="green"/>
            <use href="#dot" x="20" y="0"/>
            <line x1="42" y1="10" x2="58" y2="10" stroke="red" stroke-width="6"/>
          </svg>
        </body>"##;
        let page = render_html(html, &options(60.0))?;
        assert_eq!(page.diagnostics.unsupported_svg_elements, 0);
        let image = decode(&page)?;
        assert!(is_green(image.pixel(10, 10)), "path fill should be green");
        assert!(
            is_blue(image.pixel(30, 10)),
            "use+circle+gradient should be blue"
        );
        assert!(is_red(image.pixel(50, 10)), "line stroke should be red");
        Ok(())
    }

    #[test]
    fn svg_img_decodes_and_paints_vector_pixels() -> TestResult {
        let dir = ScopedTempDir::new("svg-img")?;
        std::fs::write(
            dir.0.join("icon.svg"),
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24"><path d="M0 0 H24 V24 H0 Z" fill="#008000"/></svg>"##,
        )?;
        let opts = RenderOptions::with_resource_dirs(64.0, Some(dir.0.clone()), None);
        let page = render_html(
            r#"<!doctype html><body style="margin:0"><img src="icon.svg"></body>"#,
            &opts,
        )?;
        let image = decode(&page)?;
        assert_eq!(image.width, 64);
        assert!(image.height >= 24);
        assert!(is_green(image.pixel(12, 12)));
        Ok(())
    }

    #[test]
    fn css_mask_image_collects_and_masks_background() -> TestResult {
        let dir = ScopedTempDir::new("css-mask")?;
        std::fs::write(
            dir.0.join("half.svg"),
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20"><rect x="0" y="0" width="10" height="20" fill="black"/></svg>"#,
        )?;
        let opts = RenderOptions::with_resource_dirs(40.0, Some(dir.0.clone()), None);
        let html = r#"<!doctype html><body style="margin:0">
          <div style="width:20px;height:20px;background-color:green;-webkit-mask-image:url(half.svg);mask-image:url(half.svg)"></div>
        </body>"#;
        let page = render_html(html, &opts)?;
        let image = decode(&page)?;
        assert!(is_green(image.pixel(4, 10)), "left half must be green");
        let [r, g, b, _] = image.pixel(16, 10);
        assert!(
            r > 200 && g > 200 && b > 200,
            "right half must be masked out: ({r},{g},{b})"
        );
        Ok(())
    }

    fn wrap_sfnt_as_uncompressed_woff1(sfnt: &[u8]) -> Result<Vec<u8>, Box<dyn Error>> {
        let num_tables = u16::from_be_bytes([sfnt[4], sfnt[5]]);
        let table_count = usize::from(num_tables);
        let woff_header = 44usize;
        let mut data_offset = woff_header + table_count * 20;
        let mut dir_bytes = Vec::with_capacity(table_count * 20);
        let mut body_bytes = Vec::new();
        for i in 0..table_count {
            let rec = 12 + i * 16;
            let offset =
                u32::from_be_bytes([sfnt[rec + 8], sfnt[rec + 9], sfnt[rec + 10], sfnt[rec + 11]])
                    as usize;
            let length = u32::from_be_bytes([
                sfnt[rec + 12],
                sfnt[rec + 13],
                sfnt[rec + 14],
                sfnt[rec + 15],
            ]) as usize;
            let padded = (length + 3) & !3;
            dir_bytes.extend_from_slice(&sfnt[rec..rec + 4]);
            dir_bytes.extend_from_slice(&u32::try_from(data_offset)?.to_be_bytes());
            dir_bytes.extend_from_slice(&u32::try_from(length)?.to_be_bytes());
            dir_bytes.extend_from_slice(&u32::try_from(length)?.to_be_bytes());
            dir_bytes.extend_from_slice(&sfnt[rec + 4..rec + 8]);
            body_bytes.extend_from_slice(&sfnt[offset..offset + length]);
            body_bytes.resize(body_bytes.len() + (padded - length), 0);
            data_offset += padded;
        }
        let mut woff = Vec::with_capacity(data_offset);
        woff.extend_from_slice(b"wOFF");
        woff.extend_from_slice(&sfnt[0..4]);
        woff.extend_from_slice(&u32::try_from(data_offset)?.to_be_bytes());
        woff.extend_from_slice(&num_tables.to_be_bytes());
        woff.extend_from_slice(&0u16.to_be_bytes());
        woff.extend_from_slice(&u32::try_from(sfnt.len())?.to_be_bytes());
        woff.resize(woff_header, 0);
        woff.extend_from_slice(&dir_bytes);
        woff.extend_from_slice(&body_bytes);
        Ok(woff)
    }

    #[test]
    fn woff1_font_face_installs_and_renders_glyphs() -> TestResult {
        let dir = ScopedTempDir::new("woff1")?;
        let sfnt =
            std::fs::read(PathBuf::from(env!("AUX_CORPORA_DIR")).join("wpt/fonts/Ahem.ttf"))?;
        std::fs::write(
            dir.0.join("ahem.woff"),
            wrap_sfnt_as_uncompressed_woff1(&sfnt)?,
        )?;
        let opts = RenderOptions::with_resource_dirs(200.0, Some(dir.0.clone()), None);
        let html = r"<!doctype html><style>
          @font-face { font-family: AhemWoff; src: url(ahem.woff) format('woff'); }
          body { margin: 0; font: 40px/1 AhemWoff; color: black; }
        </style>X";
        let page = render_html(html, &opts)?;
        assert_eq!(page.diagnostics.font_faces_installed, 1);
        assert_eq!(page.diagnostics.font_faces_skipped, 0);
        let image = decode(&page)?;
        assert!(
            image.ink_count(0, 40, 0, 40) > 800,
            "Ahem WOFF1 glyph must fill em square"
        );
        Ok(())
    }

    #[test]
    fn woff2_font_face_installs_and_renders_glyphs() -> TestResult {
        let dir = ScopedTempDir::new("woff2")?;
        let woff2 = std::fs::read(
            PathBuf::from(env!("AUX_CORPORA_DIR"))
                .join("wpt/fonts/hasubi-mono/HasubiMono-Regular.woff2"),
        )?;
        std::fs::write(dir.0.join("hasubi.woff2"), woff2)?;
        let opts = RenderOptions::with_resource_dirs(200.0, Some(dir.0.clone()), None);
        let html = r"<!doctype html><style>
          @font-face { font-family: HasubiTest; src: url(hasubi.woff2) format('woff2'); }
          body { margin: 0; font: 40px/1.2 HasubiTest; color: black; }
        </style>HELLO";
        let page = render_html(html, &opts)?;
        assert_eq!(page.diagnostics.font_faces_installed, 1);
        assert_eq!(page.diagnostics.font_faces_skipped, 0);
        assert!(page.diagnostics.glyph_runs >= 1);
        let image = decode(&page)?;
        assert!(
            image.ink_count(0, 180, 0, 50) > 200,
            "HasubiMono WOFF2 glyphs must rasterize visible ink"
        );
        Ok(())
    }

    #[test]
    fn device_scale_scales_rendered_png_dimensions() -> TestResult {
        let mut opts = options(40.0);
        opts.device_scale = 2.0;
        let page = render_html(
            r#"<!doctype html><body style="margin:0"><div style="width:40px;height:20px;background:blue"></div></body>"#,
            &opts,
        )?;
        assert_eq!((page.width, page.height), (80, 40));
        let image = decode(&page)?;
        assert!(is_blue(image.pixel(70, 30)));
        Ok(())
    }

    #[test]
    fn combobox_select_renders_only_selected_option_not_all_options() -> TestResult {
        let one = render_html(
            "<!doctype html><body style='margin:0'><select><option>One</option></select></body>",
            &options(200.0),
        )?;
        let many = render_html(
            "<!doctype html><body style='margin:0'><select><option selected>One</option><option>Two</option><option>Three</option><option>Four</option></select></body>",
            &options(200.0),
        )?;
        assert_eq!(one.diagnostics.glyph_runs, many.diagnostics.glyph_runs);
        assert_eq!(one.png, many.png);
        Ok(())
    }

    #[test]
    fn interaction_probe_exercises_scroll_focus_click_links_and_forms() -> TestResult {
        let mut opts = options(320.0);
        opts.viewport_height = 200.0;
        opts.probe_interactions = true;
        let html = r#"<!doctype html><body style="height:1200px">
          <a href="https://example.com/docs">Docs</a>
          <button onclick="document.body.dataset.clicked = 'yes'">Go</button>
          <input id="q" type="text">
          <select><option>A</option><option>B</option></select>
          <script>
            try { localStorage; } catch (e) { if (e.name !== 'SecurityError') throw e; }
          </script>
        </body>"#;
        let page = render_html(html, &opts)?;
        assert_eq!(page.diagnostics.script_errors, 0);
        let probe = page.interaction_probe.ok_or("missing interaction_probe")?;
        assert_eq!(probe.scroll_after_y, 200);
        assert!(probe.focused_count >= 3, "{probe:?}");
        assert_eq!(probe.clicked_count, 1);
        assert_eq!(probe.valid_link_hrefs, 1);
        assert_eq!(probe.form_controls_updated, 2);
        assert_eq!(probe.post_interaction_errors, 0);
        Ok(())
    }

    #[test]
    fn http_origin_render_exposes_functional_web_storage() -> TestResult {
        let mut opts = options(100.0);
        opts.document_url = Some("https://example.com/page".to_owned());
        let page = render_html(
            "<!doctype html><script>localStorage.setItem('a','b');if(localStorage.getItem('a')!=='b')throw new Error('storage');</script>",
            &opts,
        )?;
        assert_eq!(
            page.diagnostics.script_errors, 0,
            "{:?}",
            page.script_error_messages
        );
        Ok(())
    }

    #[test]
    fn runaway_animation_frame_records_cutoff_and_still_renders_page() -> TestResult {
        let html = "<!doctype html><body style=\"margin:0\"><p>Rendered</p><script>requestAnimationFrame(function () { while (true) {} });</script></body>";
        let mut opts = options(120.0);
        opts.animation_pump_budget = Some(std::time::Duration::from_millis(100));
        let page = render_html(html, &opts)?;
        assert!(page.diagnostics.glyph_runs > 0);
        assert_eq!(page.diagnostics.script_errors, 0);
        assert_eq!(page.diagnostics.script_cutoffs, 1);
        assert!(
            page.script_cutoff_messages[0].contains("animation-frame script stopped"),
            "{:?}",
            page.script_cutoff_messages
        );
        Ok(())
    }

    /// A script stopped by the evaluation deadline leaves a page that looks
    /// finished, so the drain must say that it was cut short, and must not
    /// blame the page with a script error.
    #[test]
    fn evaluation_deadline_is_reported_as_a_cutoff() -> TestResult {
        use std::time::Duration;

        let mut event_loop = ae_runtime::EventLoop::for_document()?;
        event_loop.window().install_dom()?;
        event_loop
            .window()
            .eval("requestAnimationFrame(function () { while (true) {} });")?;
        let mut errors = Vec::new();
        let report = crate::settle::pump_animation_frames(
            &mut event_loop,
            Some(Duration::from_millis(1)),
            Duration::ZERO,
            &mut errors,
        );
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(report.cutoffs.len(), 1, "{report:?}");
        assert!(
            report.cutoffs[0].contains("animation-frame script stopped"),
            "{report:?}"
        );
        Ok(())
    }

    #[test]
    fn a_page_that_finishes_reports_no_cutoff() -> TestResult {
        let mut opts = options(120.0);
        opts.animation_pump_budget = Some(std::time::Duration::from_secs(30));
        let page = render_html(
            "<!doctype html><p id=p>a</p><script>requestAnimationFrame(function(){p.textContent='b';});</script>",
            &opts,
        )?;
        assert_eq!(page.diagnostics.script_cutoffs, 0);
        assert!(!page.diagnostics.post_load_budget_reached);
        assert_eq!(page.script_cutoff_messages, Vec::<String>::new());
        Ok(())
    }

    #[test]
    fn frame_cutoffs_reach_the_page_report() {
        let mut page = crate::settle::PostLoadReport::default();
        page.absorb_frame(
            crate::frames::frame_label("srcdoc\0<p>x</p>"),
            &crate::settle::PostLoadReport {
                cutoffs: vec!["timer script stopped".to_owned()],
                budget_reached: true,
            },
        );
        assert_eq!(page.cutoffs, ["frame srcdoc: timer script stopped"]);
        assert!(page.budget_reached);
    }

    #[test]
    fn light_dom_selection_paints_cleanly_alongside_shadow_dom_text() -> TestResult {
        let html = "<!doctype html><body>\
            <p id=\"light\">Light text</p>\
            <div id=\"host\"><template shadowrootmode=\"open\"><p>Shadow text</p></template></div>\
            <script>\
              var p = document.getElementById('light');\
              var r = document.createRange();\
              r.selectNodeContents(p);\
              var sel = window.getSelection();\
              sel.removeAllRanges();\
              sel.addRange(r);\
            </script>\
            </body>";
        let page = render_html(html, &options(320.0))?;
        assert_eq!(
            page.diagnostics.script_errors, 0,
            "{:?}",
            page.script_error_messages
        );
        assert!(page.diagnostics.glyph_runs > 0);
        Ok(())
    }

    /// Spec: CSS Overflow 3 §2.2 — `html, body { height: 100% }` clamps the
    /// root border box to the viewport, but overflowing descendants still
    /// expand the document's scrollable overflow height and scroll clamp.
    #[test]
    fn live_document_scroll_uses_scrollable_overflow_height_when_body_is_viewport_tall()
    -> TestResult {
        let html = "<!doctype html><style>html, body { margin: 0; height: 100%; } .tall { height: 600px; }</style><body><div class=\"tall\"></div></body>";
        let mut doc = ae_dom::Document::new()?;
        doc.set_document_html(html)?;
        let mut opts = options(200.0);
        opts.viewport_height = 200.0;
        doc.set_scroll_offset(0, 300);
        let frame = super::render_live_document_view(&doc, &opts)?;
        assert!(
            frame.content_height >= 599.0,
            "expected scrollable overflow height >= 600, got {}",
            frame.content_height
        );
        assert_eq!(frame.scroll, (0, 300));
        Ok(())
    }

    /// Spec: CSSOM §6.4.3 (`CSSStyleSheet.insertRule`) & Constructable
    /// Stylesheets (`Document.adoptedStyleSheets`) — rules injected via CSSOM
    /// after clearing `<style>` text (e.g. styled-components speedy mode) and
    /// adopted stylesheets must survive into the final rendered cascade.
    #[test]
    fn cssom_insert_rule_and_adopted_stylesheets_paint_in_rendered_page() -> TestResult {
        let html = "<!doctype html>\
            <style id=\"sc\">#a { background: rgb(255, 0, 0); }</style>\
            <body style=\"margin:0\">\
              <div id=\"a\" style=\"width:40px;height:40px\"></div>\
              <div id=\"b\" style=\"width:40px;height:40px\"></div>\
              <script>\
                var st = document.getElementById('sc');\
                st.textContent = '';\
                st.sheet.insertRule('#a { background: rgb(0, 180, 0); }', 0);\
                var adopted = new CSSStyleSheet();\
                adopted.replaceSync('#b { background: rgb(0, 0, 220); }');\
                document.adoptedStyleSheets = [adopted];\
              </script>\
            </body>";
        let page = render_html(html, &options(100.0))?;
        assert_eq!(
            page.diagnostics.script_errors, 0,
            "{:?}",
            page.script_error_messages
        );
        let img = ae_codec::decode_png(&page.png)?;
        let w = usize::try_from(img.width())?;
        let px = |x: usize, y: usize| -> [u8; 4] {
            let i = (y * w + x) * 4;
            [
                img.rgba()[i],
                img.rgba()[i + 1],
                img.rgba()[i + 2],
                img.rgba()[i + 3],
            ]
        };
        assert_eq!(px(20, 20), [0, 180, 0, 255]);
        assert_eq!(px(20, 60), [0, 0, 220, 255]);
        Ok(())
    }

    /// Spec: CSS Fonts Level 4 §4.5 (`unicode-range`) — faces whose declared
    /// `unicode-range` does not intersect any rendered character in the document
    /// or its CSS `content` strings are skipped without loading, while matching
    /// subsets are installed.
    #[test]
    fn unicode_range_skips_unused_subsets_and_installs_matching_subsets() -> TestResult {
        let fonts = PathBuf::from(env!("AUX_CORPORA_DIR")).join("wpt/fonts");
        let opts = RenderOptions::with_resource_dirs(200.0, Some(fonts), None);
        let latin_only = r"<!doctype html><style>
          @font-face { font-family: Sub; src: url('Ahem.ttf'); unicode-range: U+0041-005A; }
          @font-face { font-family: Sub; src: url('Ahem.ttf'); unicode-range: U+0400-04FF; }
          body { font: 20px Sub; }
        </style><body>HELLO</body>";
        let page = render_html(latin_only, &opts)?;
        assert_eq!(page.diagnostics.font_faces_installed, 1);
        assert_eq!(page.diagnostics.font_faces_skipped, 1);

        let with_css_content = "<!doctype html><style>\
          @font-face { font-family: Sub; src: url('Ahem.ttf'); unicode-range: U+0041-005A; }\
          @font-face { font-family: Sub; src: url('Ahem.ttf'); unicode-range: U+0400-04FF; }\
          p::before { content: '\u{0416}'; }\
          body { font: 20px Sub; }\
        </style><body><p>HELLO</p></body>";
        let page_both = render_html(with_css_content, &opts)?;
        assert_eq!(page_both.diagnostics.font_faces_installed, 2);
        assert_eq!(page_both.diagnostics.font_faces_skipped, 0);
        Ok(())
    }

    /// Spec: WHATWG HTML §8.1.7 — interaction probing runs per-gesture tasks
    /// with fresh bounded instruction fuel so heavy load scripts do not starve
    /// post-load clicks, focus, scroll, and form updates.
    #[test]
    fn interaction_probe_runs_with_fresh_per_gesture_fuel() -> TestResult {
        let mut opts = options(400.0);
        opts.probe_interactions = true;
        let html = r#"<!doctype html><body style="height:2000px">
          <a href="https://example.com/a">A</a>
          <button id="b1" onclick="window.__clicks = (window.__clicks || 0) + 1">Go</button>
          <input id="inp" type="text" value="">
          <script>
            var acc = 0;
            for (var i = 0; i < 50000; i++) acc += i;
            window.__acc = acc;
          </script>
        </body>"#;
        let page = render_html(html, &opts)?;
        assert_eq!(page.diagnostics.script_errors, 0);
        let probe = page
            .interaction_probe
            .ok_or("expected interaction_probe telemetry")?;
        assert_eq!(
            probe.post_interaction_errors, 0,
            "{:?}",
            probe.probe_error_messages
        );
        assert_eq!(probe.link_count, 1);
        assert_eq!(probe.valid_link_hrefs, 1);
        assert_eq!(probe.clickable_count, 1);
        assert_eq!(probe.clicked_count, 1);
        assert_eq!(probe.form_controls_probed, 1);
        assert_eq!(probe.form_controls_updated, 1);
        Ok(())
    }

    /// Spec: WHATWG HTML §4.12.5.1.12 (`Path2D`) & SVG 2 §9.3 (path data) —
    /// `new Path2D(svgPath)` builds a reusable local-space path and `ctx.fill(path)`
    /// applies the context's current transformation matrix.
    #[test]
    fn path2d_svg_path_fills_canvas_with_context_transform() -> TestResult {
        let html = r#"<!doctype html><body style="margin:0;background:white">
          <canvas id="c" width="80" height="80" style="display:block;width:80px;height:80px"></canvas>
          <script>
            var ctx = document.getElementById('c').getContext('2d');
            var p = new Path2D('M 0 0 L 20 0 L 20 20 L 0 20 Z');
            ctx.translate(20, 20);
            ctx.scale(2, 2);
            ctx.fillStyle = 'rgb(200, 40, 120)';
            ctx.fill(p);
          </script>
        </body>"#;
        let page = render_html(html, &options(80.0))?;
        assert_eq!(
            page.diagnostics.script_errors, 0,
            "{:?}",
            page.script_error_messages
        );
        let img = ae_codec::decode_png(&page.png)?;
        let w = usize::try_from(img.width())?;
        let px = |x: usize, y: usize| -> [u8; 4] {
            let i = (y * w + x) * 4;
            [
                img.rgba()[i],
                img.rgba()[i + 1],
                img.rgba()[i + 2],
                img.rgba()[i + 3],
            ]
        };
        assert_eq!(px(5, 5), [255, 255, 255, 255]);
        assert_eq!(px(40, 40), [200, 40, 120, 255]);
        Ok(())
    }

    /// Spec: SVG 2 §13.5 (`opacity`) & §13.3 (`fill-opacity`) — element `opacity`
    /// scales the painted fill alpha on inline SVG `<rect>` elements.
    #[test]
    fn svg_rect_opacity_scales_fill_alpha() -> TestResult {
        let html = r#"<!doctype html><body style="margin:0;background:rgb(255,255,255)">
          <svg width="40" height="40" style="display:block">
            <rect width="40" height="40" fill="rgb(0,0,0)" opacity="0.10"/>
          </svg>
        </body>"#;
        let page = render_html(html, &options(40.0))?;
        let img = ae_codec::decode_png(&page.png)?;
        let w = usize::try_from(img.width())?;
        let i = (20 * w + 20) * 4;
        let r = img.rgba()[i];
        assert!(
            (215..=245).contains(&r),
            "expected translucent 10% black over white (~230), got {r}"
        );
        Ok(())
    }

    /// Spec: CSS Conditional Rules 5 §5 — `LiveRenderCache` seeds previously
    /// measured `@container` boxes so repeat frames with unchanged container
    /// dimensions skip the redundant second cascade+layout pass while keeping
    /// pixel output byte-for-byte identical to a cold render, and re-runs the
    /// second pass immediately when viewport/container size changes.
    #[test]
    fn live_render_cache_skips_second_container_pass_and_matches_cold_pixels() -> TestResult {
        use super::{
            Document, LiveRenderCache, prepare_live_document_scene, render_live_document_view,
            render_live_document_view_cached,
        };
        let mut doc = Document::new()?;
        doc.set_document_html(
            r#"<!doctype html>
            <style>
              body { margin: 0; background: white; }
              .wrap { container-type: inline-size; width: 100%; }
              .card { height: 40px; background: rgb(200, 20, 20); }
              @container (min-width: 200px) {
                .card { background: rgb(20, 180, 40); }
              }
            </style>
            <div class="wrap"><div class="card">Hello</div></div>"#,
        )?;
        let mut cache = LiveRenderCache::new();
        let wide = options(300.0);

        let scene1 = prepare_live_document_scene(&doc, &wide, &mut cache)?;
        assert!(
            scene1.container_second_pass,
            "first frame must run container second pass to populate box measurements"
        );
        let rev1 = scene1.resource_revision;

        let scene2 = prepare_live_document_scene(&doc, &wide, &mut cache)?;
        assert!(
            !scene2.container_second_pass,
            "second frame with identical container sizes must skip second pass"
        );
        assert_eq!(scene2.resource_revision, rev1);

        let cold = render_live_document_view(&doc, &wide)?;
        let cached = render_live_document_view_cached(&doc, &wide, &mut cache)?;
        assert_eq!(cached.image.width, cold.image.width);
        assert_eq!(cached.image.height, cold.image.height);
        assert_eq!(cached.image.pixels, cold.image.pixels);

        // Shrinking viewport below 200px changes the container box -> triggers 2nd pass.
        let narrow = options(150.0);
        let scene3 = prepare_live_document_scene(&doc, &narrow, &mut cache)?;
        assert!(
            scene3.container_second_pass,
            "resized container must re-run container second pass"
        );
        let cold_narrow = render_live_document_view(&doc, &narrow)?;
        let cached_narrow = render_live_document_view_cached(&doc, &narrow, &mut cache)?;
        assert_eq!(cached_narrow.image.pixels, cold_narrow.image.pixels);

        // Eviction drops cached glyph/image buffers and advances resource_revision.
        let before_evict = cache.resource_revision();
        assert!(cache.approx_bytes() > 0);
        assert!(cache.evict_if_over(0));
        assert_eq!(cache.approx_bytes(), 0);
        assert_ne!(cache.resource_revision(), before_evict);
        Ok(())
    }

    /// Spec: Web Animations 1 §4.8 — `prepare_live_document_scene` syncs
    /// document-space animation bounds so an offscreen infinite animation does
    /// not schedule event-loop wakes while at scroll `y = 0`, wakes when
    /// scrolled into view, and never throttles `position: fixed` or finite
    /// animations.
    #[test]
    fn prepare_live_scene_throttles_offscreen_infinite_animation_but_not_fixed_or_finite()
    -> TestResult {
        use super::{Document, LiveRenderCache, prepare_live_document_scene};

        let mut doc = Document::new()?;
        doc.set_transition_time_ms(0.0);
        doc.set_document_html(
            r#"<!doctype html>
            <style>
              body { margin: 0; }
              @keyframes spin { from { opacity: 0.5; } to { opacity: 1; } }
              .spacer { height: 2000px; }
              .below { width: 80px; height: 80px; animation: spin 1s linear infinite; }
            </style>
            <div class="spacer"></div>
            <div class="below"></div>"#,
        )?;
        let mut cache = LiveRenderCache::new();
        let mut opts = options(800.0);
        opts.viewport_height = 600.0;

        let _ = prepare_live_document_scene(&doc, &opts, &mut cache)?;
        assert!(doc.has_any_tracked_animations());
        assert_eq!(
            doc.next_animation_event_deadline_ms(),
            None,
            "infinite animation at y=2000 must be throttled at scroll y=0"
        );

        // Scroll down so y=2000..2080 is inside viewport [1600, 2200].
        doc.set_scroll_offset(0, 1600);
        assert!(
            doc.next_animation_event_deadline_ms().is_some(),
            "scrolling infinite animation into view must immediately schedule its deadline"
        );
        // Re-running prepare_live_document_scene while scrolled must preserve
        // document-space bounds (no double-shift bug).
        let _ = prepare_live_document_scene(&doc, &opts, &mut cache)?;
        assert!(
            doc.next_animation_event_deadline_ms().is_some(),
            "re-preparing scene while scrolled must keep the visible animation unthrottled"
        );

        // `position: fixed` infinite animation is never throttled.
        let mut fixed_doc = Document::new()?;
        fixed_doc.set_transition_time_ms(0.0);
        fixed_doc.set_document_html(
            r#"<!doctype html>
            <style>
              body { margin: 0; }
              @keyframes spin { from { opacity: 0.5; } to { opacity: 1; } }
              .pin { position: fixed; top: 20px; left: 20px; width: 40px; height: 40px; animation: spin 1s linear infinite; }
            </style>
            <div class="pin"></div>"#,
        )?;
        let mut fixed_cache = LiveRenderCache::new();
        let _ = prepare_live_document_scene(&fixed_doc, &opts, &mut fixed_cache)?;
        assert!(
            fixed_doc.next_animation_event_deadline_ms().is_some(),
            "position: fixed infinite animation must never be throttled"
        );
        Ok(())
    }

    #[test]
    fn svg_natural_intrinsic_px_uses_css_images_ratio_sizing() {
        let square = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 300 300"></svg>"#;
        assert_eq!(
            crate::load::svg_natural_intrinsic_px(square),
            Some((150, 150))
        );
        let wide = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 400 100"></svg>"#;
        assert_eq!(crate::load::svg_natural_intrinsic_px(wide), Some((300, 75)));
        let explicit =
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24"></svg>"#;
        assert_eq!(
            crate::load::svg_natural_intrinsic_px(explicit),
            Some((24, 24))
        );
    }

    #[test]
    fn style_image_references_includes_pseudo_elements_and_multiple_urls() -> TestResult {
        use super::{Document, LiveRenderCache, prepare_live_document_scene};

        let mut doc = Document::new()?;
        doc.set_document_html(
            r#"<!doctype html>
            <style>
              .card { background-image: url("/a.png"), url("/b.png"); }
              .card::before { content: ""; mask-image: url("/icon-before.svg"); }
              .card::after { content: ""; background-image: url("/icon-after.svg"); }
            </style>
            <div class="card">hi</div>"#,
        )?;
        let mut cache = LiveRenderCache::new();
        let scene = prepare_live_document_scene(&doc, &options(800.0), &mut cache)?;
        let refs = crate::load::style_image_references(&scene.styles);
        assert!(refs.iter().any(|u| u == "/a.png"), "refs={refs:?}");
        assert!(refs.iter().any(|u| u == "/b.png"), "refs={refs:?}");
        assert!(
            refs.iter().any(|u| u == "/icon-before.svg"),
            "refs={refs:?}"
        );
        assert!(refs.iter().any(|u| u == "/icon-after.svg"), "refs={refs:?}");
        Ok(())
    }

    #[test]
    fn render_html_fires_ready_state_dom_content_loaded_and_body_onload() -> TestResult {
        let html = r#"<!doctype html>
            <html>
              <body onload="console.log('body-onload:' + document.readyState)">
                <div id="out">initial</div>
                <script>
                  window.__log = [document.readyState];
                  document.addEventListener('readystatechange', function () {
                    window.__log.push('rs:' + document.readyState);
                  });
                  document.addEventListener('DOMContentLoaded', function (e) {
                    window.__log.push('dcl:' + document.readyState + ':' + e.isTrusted);
                  });
                  window.addEventListener('load', function (e) {
                    window.__log.push('load:' + document.readyState + ':' + e.isTrusted);
                    document.getElementById('out').textContent = window.__log.join(',');
                    console.log(window.__log.join(','));
                  });
                </script>
              </body>
            </html>"#;
        let rendered = render_html(html, &options(400.0))?;
        assert_eq!(rendered.diagnostics.scripts_executed, 1);
        assert_eq!(
            rendered.diagnostics.script_errors, 0,
            "{:?}",
            rendered.script_error_messages
        );
        assert!(rendered.diagnostics.glyph_runs > 0);
        assert!(
            rendered.console_messages.iter().any(|m| m.contains(
                "loading,rs:interactive,dcl:interactive:true,rs:complete,load:complete:true"
            )),
            "console={:?}",
            rendered.console_messages
        );
        assert!(
            rendered
                .console_messages
                .iter()
                .any(|m| m.contains("body-onload:complete")),
            "console={:?}",
            rendered.console_messages
        );
        Ok(())
    }

    #[test]
    fn resolve_live_document_styles_and_layout_load_external_css() -> TestResult {
        use super::{
            Document, LiveRenderCache, layout_live_document, resolve_live_document_styles,
        };

        let dir = std::env::temp_dir().join(format!("ae-live-styles-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("ext.css"), "#card { width: 240px; height: 80px; }")?;
        let mut doc = Document::new()?;
        doc.set_document_html(
            "<!doctype html><head><link rel='stylesheet' href='ext.css'></head><body><div id='card'>hi</div></body>",
        )?;
        let mut opts = options(800.0);
        opts.document_dir = Some(dir.clone());
        let mut cache = LiveRenderCache::new();
        let styles = resolve_live_document_styles(&doc, &opts, &mut cache)?;
        let (laid_styles, root) = layout_live_document(&doc, &opts, &mut cache)?;
        let _ = std::fs::remove_dir_all(&dir);
        assert!(styles.map().len() >= 3);
        assert_eq!(styles.map().len(), laid_styles.map().len());
        assert!(root.rect.height >= 80.0);
        Ok(())
    }
}
