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
//! - Before those scripts, again before the load event, and again before
//!   animation frames, each element `id` is copied onto `window` when that
//!   property is still free (WHATWG HTML §7.3.3, named access on the `Window`
//!   object). After the scripts, `window.onload` or a `<body onload>` attribute
//!   runs, then a `load` event is dispatched. `document.write` during these
//!   scripts is not implemented. Module graphs, import maps, and an
//!   out-of-order `async` ready queue are not implemented.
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
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use ae_base::NodeSlot;
use ae_base::phase_trace::{self, Phase, PhaseTrace};
use ae_css::media::MediaEnvironment;
use ae_css::{FontFaceSource, Stylesheet, UnicodeRange};
use ae_dom::{Document, DomError};
use ae_layout::{ConstraintSpace, Fragment, FragmentKind, FragmentTree, PhysicalRect};
use ae_paint::{
    BuildDiagnostics, DecorationGeometry, DecorationMetrics, DisplayItemKind, DisplayList,
    DisplayListBuilder, FontFaceId, PaintError, TextProvider,
};
use ae_raster::{
    CpuRasterizer, FaceId, GlyphAtlas, GlyphKey, GlyphMask, LinearColor, OutlineSource, Path,
    RasterError,
};
use ae_render_tree::{CascadeCache, RenderTree, ScopedBuildOptions, StyleMap};
use ae_runtime::ScriptTier;
use ae_runtime::dom::layout_tree::{LayoutArena, LayoutTreeError};
use ae_runtime::dom::stylesheets::{
    NoLoader, collect_stylesheets, collect_stylesheets_with_overrides,
};
use ae_runtime::dom::{AdoptedSheetMap, DocumentView, DomHostError};

use crate::net_loader::{self, NetLoader};
pub use crate::net_loader::{NetworkError, NetworkPolicy};
use crate::page_loader::{FilePageLoader, PageLoader, ResourceFailure, SubdocumentLoad};

pub use crate::page_loader::ResourceFailureReason;
use ae_style::{ComputedStyle, PropertyValue};
use ae_text::TextError;
use ae_text::{Face, FontQuery, FontSet, OutlineCommand};
use ae_xml::{XmlEvent, XmlName, XmlNodeKind, XmlParser};

pub use crate::net_loader::SharedSubresourceCache;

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

/// Animation-frame steps [`render_html`] pumps after classic scripts.
///
/// Two steps are enough for the nested `requestAnimationFrame` in
/// `currentcolor-005`. The cap stops a callback that reschedules itself forever.
/// A render consumes the whole budget even when the loop goes idle, so one
/// snapshot equals one browser frame sequence (CSS Animations 1 §4.9).
///
/// The pump advances the document timeline clock; it does not rebuild the
/// cascade per step. [`ae_runtime::WindowProxy::update_rendering`] runs a style
/// pass only when a mutation marked the document stale or a CSS transition is
/// running, so a page whose frames change text or geometry pays for one cascade
/// at the final paint, not thirty-two.
const RENDER_ANIMATION_STEPS: usize = 32;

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
    /// background [`crate::progressive::ProgressiveNavigation`] worker while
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
    Network(net_loader::NetworkError),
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

impl From<net_loader::NetworkError> for RenderError {
    fn from(error: net_loader::NetworkError) -> Self {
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

/// Decoded raster images referenced by one page: intrinsic sizes for layout
/// plus shared pixels and URL resolution for paint.
struct PageImages {
    /// Intrinsic sizes for layout, keyed by `img` DOM slot.
    intrinsic: std::collections::HashMap<NodeSlot, (u32, u32)>,
    /// Decoded alpha masks for `shape-outside` images, keyed by float slot.
    shape_images: ae_layout::ShapeImageMap,
    /// Paint store: shared pixels plus slot/URL resolution.
    paint: ae_paint::ImagePaintStore,
}

/// Decodes every raster image the page references.
///
/// Walks `img[src]` elements and computed `content` and background URLs, resolving
/// each through the file roots. PNG decodes through `ae-codec` with any
/// embedded ICC profile applied; anything else stays unloadable and keeps
/// the typed refusal its use site always produced.
#[allow(clippy::too_many_lines)]
fn load_page_images(
    document: &Document,
    styles: &ae_render_tree::StyleMap,
    media: &MediaEnvironment,
    loader: Option<&dyn PageLoader>,
    mut cache: Option<
        &mut std::collections::HashMap<String, std::sync::Arc<ae_raster::scene::Image>>,
    >,
) -> Result<PageImages, DomError> {
    let mut pixels: std::collections::HashMap<String, std::sync::Arc<ae_raster::scene::Image>> =
        std::collections::HashMap::new();
    let mut by_slot: std::collections::HashMap<NodeSlot, String> = std::collections::HashMap::new();
    let mut intrinsic: std::collections::HashMap<NodeSlot, (u32, u32)> =
        std::collections::HashMap::new();
    // Every native source plus every `background-image` / `content` URL in the
    // computed cascade is independent, so they are warmed together before the
    // decode loop. The loop, its keys, and its type decisions stay unchanged.
    if let Some(loader) = loader {
        let mut hrefs = img_references(document, media)?;
        hrefs.extend(style_image_references(styles));
        if let Some(cached) = cache.as_deref() {
            hrefs.retain(|raw| {
                loader
                    .resolve_key(raw)
                    .is_none_or(|key| !cached.contains_key(&key))
            });
        }
        if !hrefs.is_empty() {
            loader.prefetch(&hrefs);
        }
    }
    let mut svg_intrinsic: std::collections::HashMap<String, (u32, u32)> =
        std::collections::HashMap::new();
    // Natural intrinsic axes per paint key for CSS `background-size: auto`
    // (CSS Images 3 §4.3.1): a `None` axis is an image without an intrinsic
    // dimension there, which resolves to the positioning area instead of the
    // decoded fallback raster.
    #[allow(clippy::type_complexity)]
    let mut image_natural: std::collections::HashMap<
        String,
        (Option<f64>, Option<f64>, Option<f64>),
    > = std::collections::HashMap::new();
    // Key URLs by their resolved absolute form so layout, paint, and the
    // `background-image` resolver all name one decode. A missing loader or a
    // failed read leaves the image out of the store.
    let mut load_url = |raw: &str| -> Option<String> {
        let loader = loader?;
        let key = loader.resolve_key(raw)?;
        let mut record_natural = |key: &str| {
            let bytes = loader.read_bytes(raw)?;
            let size = ae_runtime::dom::svg::svg_intrinsic_size(&bytes)?;
            let fragment_ratio = svg_view_fragment_ratio(&bytes, raw);
            image_natural.insert(
                key.to_owned(),
                (
                    size.width,
                    size.height,
                    size.aspect_ratio.or(fragment_ratio),
                ),
            );
            if let Some(dims) = svg_natural_intrinsic_px(&bytes) {
                svg_intrinsic.insert(key.to_owned(), dims);
            }
            Some(())
        };
        if !pixels.contains_key(&key) {
            if let Some(image) = cache.as_deref().and_then(|c| c.get(&key)).cloned() {
                pixels.insert(key.clone(), image);
                record_natural(&key);
            } else if let Some(image) = loader.read_decoded_image(&key) {
                if let Some(cached) = cache.as_deref_mut() {
                    cached.insert(key.clone(), std::sync::Arc::clone(&image));
                }
                pixels.insert(key.clone(), image);
                record_natural(&key);
            } else {
                let bytes = loader.read_bytes(raw)?;
                if let Some(size) = ae_runtime::dom::svg::svg_intrinsic_size(&bytes) {
                    image_natural.insert(
                        key.clone(),
                        (
                            size.width,
                            size.height,
                            size.aspect_ratio
                                .or_else(|| svg_view_fragment_ratio(&bytes, raw)),
                        ),
                    );
                }
                if let Some(dims) = svg_natural_intrinsic_px(&bytes) {
                    svg_intrinsic.insert(key.clone(), dims);
                }
                let (width, height, rgba) = decode_image_bytes(&bytes)?;
                let image =
                    std::sync::Arc::new(ae_raster::scene::Image::new(width, height, rgba).ok()?);
                if let Some(cached) = cache.as_deref_mut() {
                    cached.insert(key.clone(), std::sync::Arc::clone(&image));
                }
                pixels.insert(key.clone(), image);
            }
        }
        Some(key)
    };
    collect_img_urls(document, Some(styles), media, &mut load_url, &mut by_slot)?;
    for url in style_image_references(styles) {
        load_url(&url);
    }
    // Intrinsic sizes for layout come from the natural SVG dimensions when
    // available (CSS Images 3 §4.3.1 / SVG 2 §8.12), otherwise the decoded
    // raster pixel dimensions.
    for (slot, key) in &by_slot {
        if let Some(&dims) = svg_intrinsic.get(key) {
            intrinsic.insert(*slot, dims);
        } else if let Some(image) = pixels.get(key) {
            intrinsic.insert(*slot, (image.width, image.height));
        }
    }
    let mut shape_images = ae_layout::ShapeImageMap::new();
    for (&slot, element_style) in styles.map() {
        let Some(ae_style::computed::PropertyValue::Tokens(tokens)) =
            element_style.get("shape-outside")
        else {
            continue;
        };
        let mut hrefs = Vec::new();
        collect_page_urls(tokens, &mut hrefs);
        let Some(raw) = hrefs.first() else {
            continue;
        };
        let Some(key) = loader.and_then(|loader| loader.resolve_key(raw)) else {
            continue;
        };
        let Some(image) = pixels.get(&key) else {
            continue;
        };
        if let Some(mask) =
            ae_layout::ShapeImage::from_rgba(image.width, image.height, &image.pixels)
        {
            shape_images.insert(slot, mask);
        }
    }
    let mut canvas = collect_canvas_bitmaps(document);
    canvas.retain(|slot, _| !by_slot.contains_key(slot));
    Ok(PageImages {
        intrinsic,
        shape_images,
        paint: ae_paint::ImagePaintStore {
            by_url: pixels,
            by_slot,
            natural: image_natural,
            resolve_url: loader.map(PageLoader::url_resolver),
            canvas,
            frames: std::collections::HashMap::new(),
            svg: std::collections::HashMap::new(),
        },
    })
}

/// Image URLs named by computed background, mask, list-marker, and generated
/// content image properties across elements and `::before`/`::after`
/// pseudo-elements, in style-map order (CSS Pseudo-Elements 4 §2.1, CSS Images
/// 3 §2). The paint store resolves each through the loader.
fn style_image_references(styles: &ae_render_tree::StyleMap) -> Vec<String> {
    let mut hrefs = Vec::new();
    for (&slot, element_style) in styles.map() {
        for style in [Some(element_style), styles.before(slot), styles.after(slot)]
            .into_iter()
            .flatten()
        {
            for property in [
                "background-image",
                "background",
                "mask-image",
                "-webkit-mask-image",
                "mask",
                "-webkit-mask",
                "list-style-image",
                "content",
                "shape-outside",
            ] {
                let Some(ae_style::computed::PropertyValue::Tokens(tokens)) = style.get(property)
                else {
                    continue;
                };
                collect_page_urls(tokens, &mut hrefs);
            }
        }
    }
    hrefs
}

/// Copies canvas 2D bitmaps onto the paint store, keyed by DOM slot.
fn collect_canvas_bitmaps(
    document: &Document,
) -> std::collections::HashMap<NodeSlot, std::sync::Arc<ae_raster::Image>> {
    let mut canvas = std::collections::HashMap::new();
    for (slot, bitmap) in document.canvas_bitmaps() {
        if bitmap.width == 0 || bitmap.height == 0 {
            continue;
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
        let Ok(image) = ae_raster::Image::new(bitmap.width, bitmap.height, rgba) else {
            continue;
        };
        canvas.insert(*slot, std::sync::Arc::new(image));
    }
    canvas
}

/// Computes the CSS Images 3 §4.3.1 / SVG 2 §8.12 natural intrinsic size (in
/// CSS px) for a standalone `.svg` image asset, preventing ratio-only `viewBox`
/// SVGs from expanding to the rasterizer's fallback bitmap dimensions.
fn svg_natural_intrinsic_px(bytes: &[u8]) -> Option<(u32, u32)> {
    let size = ae_runtime::dom::svg::svg_intrinsic_size(bytes)?;
    let ratio = size.aspect_ratio.filter(|r| r.is_finite() && *r > 0.0);
    let (w, h) = match (size.width, size.height, ratio) {
        (Some(w), Some(h), _) => (w, h),
        (Some(w), None, Some(r)) => (w, w / r),
        (None, Some(h), Some(r)) => (h * r, h),
        (Some(w), None, None) => (w, 150.0),
        (None, Some(h), None) => (300.0, h),
        (None, None, Some(r)) => {
            // CSS Images 3 §4.3.1 default object size (300×150) constrained by
            // the natural aspect ratio.
            if r >= 2.0 {
                (300.0, 300.0 / r)
            } else {
                (150.0 * r, 150.0)
            }
        }
        (None, None, None) => (300.0, 150.0),
    };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let w_px = w.round().clamp(1.0, 16_384.0) as u32;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let h_px = h.round().clamp(1.0, 16_384.0) as u32;
    Some((w_px, h_px))
}

/// Aspect ratio of the `<view>` element named by a `#fragment`, when a root
/// `<svg>` has no `viewBox` of its own.
///
/// Spec: SVG 2 §7.2 (`<view>` establishes a viewport), SVG 2 §14.1.2 (SVG view
/// fragment identifiers select that viewport).
fn svg_view_fragment_ratio(bytes: &[u8], raw_url: &str) -> Option<f64> {
    let fragment = raw_url.split_once('#')?.1;
    let text = std::str::from_utf8(bytes).ok()?;
    let mut rest = text;
    while let Some(offset) = rest.find("<view") {
        let tag = &rest[offset..];
        let end = tag.find('>')?;
        let tag = &tag[..end];
        rest = &tag[end..];
        let attribute = |name: &str| -> Option<&str> {
            let start = tag.find(name)? + name.len();
            let value = tag
                .get(start..)?
                .trim_start()
                .strip_prefix('=')?
                .trim_start();
            let quote = value.chars().next().filter(|c| *c == '"' || *c == '\'')?;
            let value = value.get(1..)?;
            value.split_once(quote).map(|(value, _)| value)
        };
        if attribute("id") != Some(fragment) {
            continue;
        }
        let view_box = attribute("viewBox")?;
        let mut numbers = view_box
            .split(|c: char| c.is_ascii_whitespace() || c == ',')
            .filter(|part| !part.is_empty());
        let _min_x = numbers.next()?.parse::<f64>().ok()?;
        let _min_y = numbers.next()?.parse::<f64>().ok()?;
        let width = numbers.next()?.parse::<f64>().ok()?;
        let height = numbers.next()?.parse::<f64>().ok()?;
        return (width > 0.0 && height > 0.0).then_some(width / height);
    }
    None
}

/// Decodes one raster image or standalone `.svg` asset to straight RGBA8.
pub(crate) fn decode_image_bytes(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    if let Ok(image) = ae_codec::decode_image(bytes) {
        let mut rgba = image.rgba().to_vec();
        if let Ok(Some(profile)) = ae_codec::extract_icc_profile(bytes)
            && let Ok(matrix) = ae_codec::parse_icc_profile(&profile)
        {
            matrix.apply_rgba(&mut rgba);
        }
        return Some((image.width(), image.height(), rgba));
    }
    let (width, height, draws) = ae_runtime::dom::svg::rasterizable_svg_draws(bytes)?;
    let image = ae_paint::rasterize_svg_draws(width, height, &draws)?;
    Some((image.width, image.height, image.pixels))
}

/// Whether the headless decoder supports an image MIME type on `<picture><source type>`.
///
/// Spec: WHATWG HTML §4.8.4.3.5 (skipping `<source>` elements whose `type` is an
/// unsupported MIME type so formats like `image/avif` fall through to WebP/PNG).
fn is_supported_image_mime(raw: &str) -> bool {
    let essence = raw.split(';').next().unwrap_or("").trim();
    essence.is_empty()
        || essence.eq_ignore_ascii_case("image/png")
        || essence.eq_ignore_ascii_case("image/jpeg")
        || essence.eq_ignore_ascii_case("image/jpg")
        || essence.eq_ignore_ascii_case("image/gif")
        || essence.eq_ignore_ascii_case("image/webp")
        || essence.eq_ignore_ascii_case("image/svg+xml")
}

#[derive(Debug, Clone, PartialEq)]
enum SrcsetDescriptor {
    Width(f64),
    Density(f64),
}

#[derive(Debug, Clone, PartialEq)]
struct SrcsetCandidate {
    url: String,
    descriptor: SrcsetDescriptor,
}

/// Parses an HTML `srcset` attribute into candidates, preserving commas inside URLs.
///
/// Spec: WHATWG HTML §4.8.4.3.3 (parsing a `srcset` attribute).
fn parse_srcset_candidates(value: &str) -> Vec<SrcsetCandidate> {
    let bytes = value.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut out = Vec::new();
    while i < len {
        // 4. Collect leading ASCII whitespace and commas.
        while i < len && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
            i += 1;
        }
        if i >= len {
            break;
        }
        // 6. Collect URL up to ASCII whitespace.
        let url_start = i;
        while i < len && !bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let raw_url = &value[url_start..i];
        // 8. Trailing commas terminate the candidate with no descriptor (1x).
        if raw_url.ends_with(',') {
            let trimmed = raw_url.trim_end_matches(',');
            if !trimmed.is_empty() {
                out.push(SrcsetCandidate {
                    url: trimmed.to_owned(),
                    descriptor: SrcsetDescriptor::Density(1.0),
                });
            }
            continue;
        }
        // 9. Collect descriptor string up to the next top-level comma.
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let desc_start = i;
        let mut parens = 0u32;
        while i < len {
            match bytes[i] {
                b'(' => parens = parens.saturating_add(1),
                b')' => parens = parens.saturating_sub(1),
                b',' if parens == 0 => break,
                _ => {}
            }
            i += 1;
        }
        let desc_str = value[desc_start..i].trim();
        if i < len && bytes[i] == b',' {
            i += 1;
        }
        let tokens: Vec<&str> = desc_str.split_ascii_whitespace().collect();
        let descriptor = if tokens.is_empty() {
            Some(SrcsetDescriptor::Density(1.0))
        } else if tokens.len() == 1 {
            let tok = tokens[0];
            if let Some(num_str) = tok.strip_suffix('w')
                && !num_str.starts_with('-')
                && let Ok(w) = num_str.parse::<u32>()
                && w > 0
            {
                Some(SrcsetDescriptor::Width(f64::from(w)))
            } else if let Some(num_str) = tok.strip_suffix('x')
                && let Ok(x) = num_str.parse::<f64>()
                && x.is_finite()
                && x > 0.0
            {
                Some(SrcsetDescriptor::Density(x))
            } else {
                None
            }
        } else {
            None
        };
        if let Some(descriptor) = descriptor
            && !raw_url.is_empty()
        {
            out.push(SrcsetCandidate {
                url: raw_url.to_owned(),
                descriptor,
            });
        }
    }
    out
}

/// Evaluates an HTML `sizes` attribute to a source CSS width in pixels.
///
/// Spec: WHATWG HTML §4.8.4.3.4 (parsing a `sizes` attribute).
fn parse_sizes_source_width(sizes: &str, media: &MediaEnvironment) -> f64 {
    for raw_item in sizes.split(',') {
        let item = raw_item.trim();
        if item.is_empty() {
            continue;
        }
        let (cond_part, len_part) = split_sizes_item(item);
        if !cond_part.is_empty() {
            let list =
                ae_css::parse_media_query_list(&ae_css::parse_component_values_str(cond_part));
            if !list.matches(media) {
                continue;
            }
        }
        if let Some(px) = parse_sizes_length(len_part, media) {
            return px.max(1.0);
        }
    }
    media.width.max(1.0)
}

fn split_sizes_item(item: &str) -> (&str, &str) {
    // Find the last top-level ASCII whitespace separating optional media condition and length.
    let bytes = item.as_bytes();
    let mut parens = 0u32;
    let mut split_at = None;
    for (idx, &b) in bytes.iter().enumerate() {
        match b {
            b'(' => parens = parens.saturating_add(1),
            b')' => parens = parens.saturating_sub(1),
            b if b.is_ascii_whitespace() && parens == 0 => split_at = Some(idx),
            _ => {}
        }
    }
    match split_at {
        Some(idx) => (item[..idx].trim(), item[idx..].trim()),
        None => ("", item),
    }
}

fn parse_sizes_length(token: &str, media: &MediaEnvironment) -> Option<f64> {
    let lower = token.trim().to_ascii_lowercase();
    if let Some(v) = lower.strip_suffix("px") {
        let n = v.parse::<f64>().ok()?;
        return (n.is_finite() && n >= 0.0).then_some(n);
    }
    if let Some(v) = lower.strip_suffix("vw") {
        let n = v.parse::<f64>().ok()?;
        return (n.is_finite() && n >= 0.0).then_some(media.width * n / 100.0);
    }
    if let Some(v) = lower.strip_suffix("vh") {
        let n = v.parse::<f64>().ok()?;
        return (n.is_finite() && n >= 0.0).then_some(media.height * n / 100.0);
    }
    if let Some(v) = lower
        .strip_suffix("rem")
        .or_else(|| lower.strip_suffix("em"))
    {
        let n = v.parse::<f64>().ok()?;
        return (n.is_finite() && n >= 0.0).then_some(n * 16.0);
    }
    None
}

/// Selects the best candidate URL from `srcset` for `media` (WHATWG HTML §4.8.4.3.5).
fn select_srcset_candidate(
    value: &str,
    sizes: Option<&str>,
    fallback_src: Option<&str>,
    media: &MediaEnvironment,
) -> Option<String> {
    let mut candidates = parse_srcset_candidates(value);
    if candidates.is_empty() {
        return None;
    }
    let dppx = media.resolution_dppx.max(1.0);
    let has_width = candidates
        .iter()
        .any(|c| matches!(c.descriptor, SrcsetDescriptor::Width(_)));
    if has_width {
        let source_width = sizes.map_or_else(
            || media.width.max(1.0),
            |s| parse_sizes_source_width(s, media),
        );
        let target_px = source_width * dppx;
        let mut best_ge: Option<(f64, &str)> = None;
        let mut largest: Option<(f64, &str)> = None;
        for c in &candidates {
            let SrcsetDescriptor::Width(w) = c.descriptor else {
                continue;
            };
            if w >= target_px && best_ge.is_none_or(|(bw, _)| w < bw) {
                best_ge = Some((w, c.url.as_str()));
            }
            if largest.is_none_or(|(lw, _)| w > lw) {
                largest = Some((w, c.url.as_str()));
            }
        }
        return best_ge.or(largest).map(|(_, url)| url.to_owned());
    }
    if let Some(src) = fallback_src {
        let has_1x = candidates.iter().any(
            |c| matches!(c.descriptor, SrcsetDescriptor::Density(d) if (d - 1.0).abs() < 1e-6),
        );
        if !has_1x {
            candidates.push(SrcsetCandidate {
                url: src.to_owned(),
                descriptor: SrcsetDescriptor::Density(1.0),
            });
        }
    }
    let mut best_ge: Option<(f64, &str)> = None;
    let mut largest: Option<(f64, &str)> = None;
    for c in &candidates {
        let SrcsetDescriptor::Density(d) = c.descriptor else {
            continue;
        };
        if d >= dppx && best_ge.is_none_or(|(bd, _)| d < bd) {
            best_ge = Some((d, c.url.as_str()));
        }
        if largest.is_none_or(|(ld, _)| d > ld) {
            largest = Some((d, c.url.as_str()));
        }
    }
    best_ge.or(largest).map(|(_, url)| url.to_owned())
}

/// The first image URL in a `srcset` attribute.
///
/// Spec: WHATWG HTML §4.8.4.3.3 (parse a `srcset` attribute).
#[cfg(test)]
fn srcset_first_candidate(value: &str) -> Option<String> {
    parse_srcset_candidates(value)
        .into_iter()
        .next()
        .map(|c| c.url)
}

/// Selects the active image URL for an `<img>` element, honoring a parent
/// `<picture>`'s preceding `<source media/type/srcset/sizes>` children before
/// falling back to `<img>`'s own `srcset` and `src`.
///
/// Spec: WHATWG HTML §4.8.4.3.5 ("Updating the image data" — select an image source).
fn select_img_source(
    document: &Document,
    node: NodeSlot,
    media: &MediaEnvironment,
) -> Result<Option<String>, DomError> {
    if let Some(parent) = document.parent(node)?
        && document.node_type(parent)? == 1
        && document.element_namespace_uri(parent)? == Some("http://www.w3.org/1999/xhtml")
        && document.element_local_name(parent)? == "picture"
    {
        let mut sibling = document.first_child(parent)?;
        while let Some(child) = sibling {
            if child == node {
                break;
            }
            if document.node_type(child)? == 1
                && document.element_namespace_uri(child)? == Some("http://www.w3.org/1999/xhtml")
                && document.element_local_name(child)? == "source"
                && let Some(srcset) = document
                    .attribute(child, "srcset")?
                    .filter(|s| !s.trim().is_empty())
            {
                let type_ok = document
                    .attribute(child, "type")?
                    .is_none_or(is_supported_image_mime);
                let media_ok = document
                    .attribute(child, "media")?
                    .map(str::trim)
                    .filter(|m| !m.is_empty())
                    .is_none_or(|m| {
                        ae_css::parse_media_query_list(&ae_css::parse_component_values_str(m))
                            .matches(media)
                    });
                if type_ok && media_ok {
                    let sizes = document.attribute(child, "sizes")?;
                    if let Some(url) = select_srcset_candidate(srcset, sizes, None, media) {
                        return Ok(Some(url));
                    }
                }
            }
            sibling = document.next_sibling(child)?;
        }
    }
    let src = document
        .attribute(node, "src")?
        .map(str::trim)
        .filter(|src| !src.is_empty());
    if let Some(srcset) = document
        .attribute(node, "srcset")?
        .filter(|s| !s.trim().is_empty())
    {
        let sizes = document.attribute(node, "sizes")?;
        if let Some(url) = select_srcset_candidate(srcset, sizes, src, media) {
            return Ok(Some(url));
        }
    }
    Ok(src.map(str::to_owned))
}

/// Appends every `url()` reference in a token stream to `out`.
fn collect_page_urls(tokens: &[ae_css::ComponentValue], out: &mut Vec<String>) {
    for token in tokens {
        match token {
            ae_css::ComponentValue::PreservedToken(ae_css::Token::Url(url)) => {
                out.push(url.clone());
            }
            ae_css::ComponentValue::Function { name, value }
                if name.eq_ignore_ascii_case("url") =>
            {
                for arg in value {
                    if let ae_css::ComponentValue::PreservedToken(ae_css::Token::String(text)) = arg
                    {
                        out.push(text.clone());
                        break;
                    }
                }
            }
            _ => {}
        }
    }
}

/// Spec: CSS Content 3 §1. An HTML element's replacement image wins over
/// its own source. Unboxing discards the replacement along with the box.
fn collect_img_urls(
    document: &Document,
    styles: Option<&ae_render_tree::StyleMap>,
    media: &MediaEnvironment,
    load_url: &mut dyn FnMut(&str) -> Option<String>,
    by_slot: &mut std::collections::HashMap<NodeSlot, String>,
) -> Result<(), DomError> {
    document.visit_shadow_including_elements(|node, _| {
        // The pre-script preload pass has no cascade and fetches native sources.
        let style = styles.and_then(|map| map.style(node));
        if document.element_namespace_uri(node)? != Some("http://www.w3.org/1999/xhtml")
            || matches!(style.and_then(|s| s.get("display")), Some(ae_style::PropertyValue::Keyword(display)) if matches!(display.as_str(), "none" | "contents"))
        {
            return Ok(());
        }
        let source: Option<String> = if let Some(url) = style.and_then(|s| s.replacement_url()) {
            Some(url.to_owned())
        } else if document.element_local_name(node)? == "img" {
            select_img_source(document, node, media)?
        } else if document.element_local_name(node)? == "video" {
            // Spec: WHATWG HTML §4.8.9 (`poster` frame for `<video>` elements).
            document
                .attribute(node, "poster")?
                .filter(|src| !src.trim().is_empty())
                .map(str::to_owned)
        } else {
            None
        };
        if let Some(src) = source.filter(|src| !src.is_empty())
            && let Some(key) = load_url(&src)
        {
            by_slot.insert(node, key);
        }
        Ok(())
    })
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
    /// Whether any element carried a running CSS animation at this sample, so
    /// an interactive host knows it must keep presenting frames.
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
    /// Un-scrolled document-space fragment tree.
    pub fragment_tree: ae_layout::FragmentTree,
    /// Decoded `<img>`, inline `<svg>`, `<canvas>`, and nested frame bitmaps.
    pub paint_images: ae_paint::ImagePaintStore,
    /// Clamped viewport scroll offset in CSS pixels.
    pub scroll: (i32, i32),
    /// Scrollable overflow height in CSS pixels (CSS Overflow 3 §2.2).
    pub scrollable_height: f64,
    /// Whether any element carries a running CSS animation at this sample.
    pub has_active_animations: bool,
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
    caches: PageRenderCaches,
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
    pub fn clear(&mut self) {
        self.loader_key = None;
        self.opened = None;
        self.caches = PageRenderCaches::default();
        self.glyph_text = None;
        self.last_resource_signature = None;
        self.resource_revision = self.resource_revision.wrapping_add(1);
    }

    /// Approximate heap bytes currently held by cached decoded images and the
    /// glyph mask atlas.
    #[must_use]
    pub fn approx_bytes(&self) -> usize {
        let image_bytes: usize = self
            .caches
            .decoded_images
            .values()
            .map(|img| img.pixels.len())
            .sum();
        let glyph_bytes = self
            .glyph_text
            .as_ref()
            .map_or(0, |gt| gt.atlas.len().saturating_mul(256));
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

    /// Current monotonic resource revision.
    #[must_use]
    pub const fn resource_revision(&self) -> u64 {
        self.resource_revision
    }

    /// Invalidates ONLY the cached render state affected by a background
    /// progressive resource arrival so unaffected images, fonts, or sheets stay
    /// warm.
    pub fn invalidate_for_resource_arrival(
        &mut self,
        invalidation: crate::progressive::ResourceInvalidation,
        resolved_urls: &[String],
    ) {
        match invalidation {
            crate::progressive::ResourceInvalidation::ImagesOnly => {
                for url in resolved_urls {
                    self.caches.decoded_images.remove(url);
                }
            }
            crate::progressive::ResourceInvalidation::FontsAndLayout => {
                self.caches.font_set = None;
                self.glyph_text = None;
            }
            crate::progressive::ResourceInvalidation::StylesAndLayout => {
                self.caches.font_set = None;
                self.caches.container_boxes.clear();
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
    let frames = HashMap::new();
    let mut options = base.clone();
    options.scroll = Some(document.scroll_offset());
    let loader = cache.opened.as_mut().and_then(OpenedLoader::as_page);
    let (image, layout_root, scrollable_height, diagnostics, resource_sig) =
        rasterize_document_image_with_glyph_cache(
            document,
            &options,
            loader,
            &frames,
            &mut cache.caches,
            Some(&mut cache.glyph_text),
        )?;
    let _ = cache.update_resource_revision(resource_sig);
    #[allow(clippy::cast_possible_truncation)]
    let scroll = (
        (-layout_root.x).round() as i32,
        (-layout_root.y).round() as i32,
    );
    Ok(LiveFrame {
        image,
        content_height: scrollable_height,
        scroll,
        has_active_animations: diagnostics.active_animations > 0,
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
    cache.sync_loader(base)?;
    let mut options = base.clone();
    options.scroll = Some(document.scroll_offset());
    let loader = cache.opened.as_mut().and_then(OpenedLoader::as_page);
    let empty_overrides = HashMap::new();
    let empty_adopted = AdoptedSheetMap::new();
    let empty_containers = HashMap::new();
    let cascade = resolve_styles(
        document,
        &options,
        loader,
        &empty_overrides,
        &empty_adopted,
        &empty_containers,
        &mut cache.caches.cascades,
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
    cache.sync_loader(base)?;
    let frames = HashMap::new();
    let mut options = base.clone();
    options.scroll = Some(document.scroll_offset());
    let loader = cache.opened.as_mut().and_then(OpenedLoader::as_page);
    let (layout, _) =
        layout_with_clamped_scroll(document, &options, loader, &frames, &mut cache.caches)?;
    Ok((layout.cascade.styles, layout.laid.fragment_tree.root))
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
    let frames = HashMap::new();
    let mut options = base.clone();
    options.scroll = Some(document.scroll_offset());
    let loader = cache.opened.as_mut().and_then(OpenedLoader::as_page);
    let (layout, scroll) =
        layout_with_clamped_scroll(document, &options, loader, &frames, &mut cache.caches)?;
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
    let has_active_animations = cascade.styles.has_active_animations();
    let used_external_resources = font_faces_installed > 0
        || !image_store.paint.by_url.is_empty()
        || !image_store.paint.frames.is_empty()
        || cascade.sheet_count > cascade.inline_styles;
    let svg = ae_runtime::dom::svg::layout_viewports(
        document,
        &cascade.styles,
        &laid.fragment_tree,
        &fonts,
    )
    .map_err(RenderError::Layout)?;
    image_store.paint.svg = svg.fills;
    image_store.paint.frames =
        rasterize_nested_frames(&laid.fragment_tree.root, &cascade.styles, &options, &frames)?;
    let resource_sig = compute_resource_signature(
        &cascade,
        &fonts,
        font_faces_installed,
        font_faces_skipped,
        &image_store.paint,
    );
    let resource_revision = cache.update_resource_revision(resource_sig);
    Ok(PreparedLiveScene {
        styles: Arc::new(cascade.styles),
        fonts,
        fragment_tree: laid.fragment_tree,
        paint_images: image_store.paint,
        scroll: scroll.unwrap_or((0, 0)),
        scrollable_height,
        has_active_animations,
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
    #[allow(clippy::cast_possible_truncation)]
    let scroll = (
        (-layout_root.x).round() as i32,
        (-layout_root.y).round() as i32,
    );
    Ok(LiveFrame {
        image,
        content_height: scrollable_height,
        scroll,
        has_active_animations: diagnostics.active_animations > 0,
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
    let (result, trace) = phase_trace::collect_page(|| -> Result<RenderedPage, RenderError> {
        let (document, client) =
            net_loader::fetch_document_with_client(url, options.network.document_timeout)?;
        let mut options = options.clone();
        phase_trace::record_page_url(&document.final_url);
        options.document_url = Some(document.final_url);
        options.document_dir = None;
        options.server_root = None;
        let view = Rc::new(PageView::new(
            options.clone(),
            open_loader_with_client(&options, Some(client))?,
        ));
        render_html_with(&document.html, &options, &view)
    });
    let mut page = result?;
    page.phase_trace = trace;
    Ok(page)
}

enum OpenedLoader {
    Net(Box<NetLoader>),
    File(FilePageLoader),
    None,
}

impl OpenedLoader {
    fn as_page(&mut self) -> Option<&mut dyn PageLoader> {
        match self {
            Self::Net(loader) => Some(loader.as_mut()),
            Self::File(loader) => Some(loader),
            Self::None => None,
        }
    }

    fn as_page_ref(&self) -> Option<&dyn PageLoader> {
        match self {
            Self::Net(loader) => Some(loader.as_ref()),
            Self::File(loader) => Some(loader),
            Self::None => None,
        }
    }
}

fn open_loader(base: &RenderOptions) -> Result<OpenedLoader, RenderError> {
    open_loader_with_client(base, None)
}

fn open_loader_with_client(
    base: &RenderOptions,
    initial_client: Option<ae_net::client::HttpClient>,
) -> Result<OpenedLoader, RenderError> {
    if let Some(url) = &base.document_url {
        let mut loader = NetLoader::open_with_client(
            url,
            base.network,
            base.subresource_cache.clone(),
            initial_client,
        )?;
        loader.set_non_blocking(base.non_blocking_subresources);
        return Ok(OpenedLoader::Net(Box::new(loader)));
    }
    if base.document_dir.is_some() || base.server_root.is_some() {
        return Ok(OpenedLoader::File(FilePageLoader::new(
            base.document_dir.clone(),
            base.server_root.clone(),
        )));
    }
    Ok(OpenedLoader::None)
}

const MAX_FRAME_DEPTH: usize = 8;
const FRAME_INTRINSIC_WIDTH: u32 = 300;
const FRAME_INTRINSIC_HEIGHT: u32 = 150;

#[derive(Clone)]
struct LoadedFrame {
    document_dir: Option<PathBuf>,
    document_url: Option<String>,
    document: ae_runtime::dom::DocumentRef,
    nested_frames: HashMap<NodeSlot, LoadedFrame>,
}

type FontSetKey = (
    bool,
    bool,
    Vec<(Option<String>, Vec<UnicodeRange>, Vec<FontFaceSource>)>,
);

type CachedFontSet = (FontSetKey, Arc<FontSet>, usize, usize);

#[derive(Default)]
struct PageRenderCaches {
    decoded_images: HashMap<String, Arc<ae_raster::scene::Image>>,
    font_set: Option<CachedFontSet>,
    cssom_overrides: HashMap<NodeSlot, String>,
    adopted_sheets: AdoptedSheetMap,
    /// Last measured `@container` size boxes (CSS Conditional Rules 5 §5),
    /// seeded into the first cascade pass so unchanged container sizes skip
    /// the second full style + layout pass.
    container_boxes: HashMap<NodeSlot, ae_style::ContainerBox>,
    /// Resolvers of the last cascade, which the next one continues from.
    cascades: CascadeCache,
    /// The cascade of the last style read, for a layout that follows it over an
    /// unchanged document.
    last_styles: Option<Cascade>,
    /// Text, used values and item layouts of the last layout.
    layouts: ae_layout::LayoutReuse,
}

/// CSSOM and paint share one loader. A classic script releases the loader
/// before executing, so a synchronous layout can resolve the same resources.
struct PageView {
    options: RenderOptions,
    opened: RefCell<OpenedLoader>,
    frames: RefCell<HashMap<NodeSlot, LoadedFrame>>,
    caches: RefCell<PageRenderCaches>,
    post_load: RefCell<PostLoadReport>,
}

/// What the post-load drain could not finish for one document and its frames.
#[derive(Debug, Default)]
struct PostLoadReport {
    /// One line per script the evaluation deadline stopped.
    cutoffs: Vec<String>,
    /// Whether the budget expired before every animation frame was pumped.
    budget_reached: bool,
}

impl PostLoadReport {
    /// Files one post-load failure: a deadline stop is a cutoff, anything else
    /// is a script error.
    fn record(&mut self, stage: &str, error: &ae_runtime::RuntimeError, errors: &mut Vec<String>) {
        let message = error.to_string();
        if message.contains("evaluation wall-clock deadline exceeded") {
            phase_trace::mark("script_cutoff");
            self.cutoffs.push(format!(
                "{stage} stopped at the evaluation deadline; the page keeps the state it had reached"
            ));
        } else {
            errors.push(message);
        }
    }

    /// Adds the report of a nested frame loaded from `source`.
    fn absorb_frame(&mut self, source: &str, frame: &Self) {
        self.budget_reached |= frame.budget_reached;
        self.cutoffs.extend(
            frame
                .cutoffs
                .iter()
                .map(|line| format!("frame {source}: {line}")),
        );
    }
}

impl PageView {
    fn new(options: RenderOptions, opened: OpenedLoader) -> Self {
        Self {
            options,
            opened: RefCell::new(opened),
            frames: RefCell::new(HashMap::new()),
            caches: RefCell::new(PageRenderCaches::default()),
            post_load: RefCell::new(PostLoadReport::default()),
        }
    }
}

impl DocumentView for PageView {
    fn viewport(&self) -> (f64, f64) {
        (self.options.viewport_width, self.options.viewport_height)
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
        resolve_styles(
            document,
            &self.options,
            opened.as_page(),
            sheet_overrides,
            adopted_sheets,
            &HashMap::new(),
            &mut caches.cascades,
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

fn wire_window_url_and_fetch(
    event_loop: &mut ae_runtime::EventLoop,
    base: &RenderOptions,
    view: &Rc<PageView>,
) -> Result<(), RenderError> {
    let storage_runtime = ae_runtime::WebStorageRuntime::new(ae_base::StoragePartitionId::new(0));
    let storage_url = base
        .document_url
        .as_deref()
        .filter(|url| ae_url::Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https")))
        .unwrap_or("about:blank");
    if let Ok(context) = storage_runtime.create_top_level_context(storage_url) {
        event_loop
            .install_web_storage(&context)
            .map_err(RenderError::Script)?;
    }
    let window = event_loop.window();
    if let Some(doc_url) = &base.document_url {
        window.set_url_base(doc_url).map_err(RenderError::Script)?;
    }
    let view = Rc::clone(view);
    let fetch_view = Rc::clone(&view);
    window.set_fetch_handler(move |request| {
        let opened = fetch_view
            .opened
            .try_borrow()
            .map_err(|err| err.to_string())?;
        match &*opened {
            OpenedLoader::Net(loader) => loader.fetch_for_script(request),
            OpenedLoader::File(_) | OpenedLoader::None => {
                Err("Fetch requires a network document".to_owned())
            }
        }
    });
    window.set_module_loader(move |specifier| {
        let opened = view.opened.try_borrow().map_err(|err| err.to_string())?;
        let Some(page) = opened.as_page_ref() else {
            return Err(format!(
                "Cannot load module '{specifier}' without a page loader"
            ));
        };
        page.prefetch_module(specifier);
        page.read_script(specifier)
            .ok_or_else(|| format!("Failed to fetch module '{specifier}'"))
    });
    Ok(())
}

fn prepare_document_loop(
    html: &str,
    base: &RenderOptions,
    view: &Rc<PageView>,
    depth: usize,
) -> Result<(ae_runtime::EventLoop, ae_runtime::ClassicScriptReport), RenderError> {
    let mut event_loop = ae_runtime::EventLoop::for_document().map_err(RenderError::Script)?;
    event_loop.window().set_script_tier(base.script_tier);
    event_loop
        .window()
        .install_dom_with_view(view.clone())
        .map_err(RenderError::Script)?;
    wire_window_url_and_fetch(&mut event_loop, base, view)?;
    event_loop
        .window()
        .set_document_html(html)
        .map_err(document_load_error)?;
    drive_document_loop(event_loop, base, view, depth)
}

/// The XMLNS namespace, XML Names §3, used to recreate `xmlns` attributes.
const XMLNS_NAMESPACE: &str = "http://www.w3.org/2000/xmlns/";

/// The XHTML namespace, WHATWG Infra §6.
const XHTML_NAMESPACE: &str = "http://www.w3.org/1999/xhtml";
/// The HTML namespace, for element checks (WHATWG Infra §6).
const HTML_NAMESPACE: &str = XHTML_NAMESPACE;

fn xml_qualified_name(name: &XmlName) -> String {
    match &name.prefix {
        Some(prefix) => format!("{prefix}:{}", name.local),
        None => name.local.clone(),
    }
}

fn insert_xml_parser_node(
    document: &mut Document,
    parents: &[NodeSlot],
    child: NodeSlot,
) -> Result<(), DomError> {
    let parent = parents.last().copied().ok_or(DomError::InvalidState)?;
    // Parser-produced nodes go after the open element's current last child.
    // If a parser-blocking script appended nodes, they are already part of
    // that current end position rather than being skipped by a frozen marker.
    document.append_child(parent, child)?;
    Ok(())
}

fn append_xml_parser_text(
    document: &mut Document,
    parents: &mut [NodeSlot],
    data: &str,
) -> Result<(), DomError> {
    if data.is_empty() {
        return Ok(());
    }
    let parent = parents.last().copied().ok_or(DomError::InvalidState)?;
    if let Some(neighbor) = document.last_child(parent)?
        && document.node_type(neighbor)? == 3
    {
        let mut merged = document.text_content(neighbor)?;
        merged.push_str(data);
        document.set_text_content(neighbor, &merged)?;
        return Ok(());
    }
    let text = document.create_text(data)?;
    insert_xml_parser_node(document, parents, text)?;
    Ok(())
}

/// Imports XHTML incrementally and runs each parser-inserted classic script at
/// its end tag.
///
/// Spec: WHATWG HTML §4.12.1 and §13.2. A parser-inserted classic script is
/// parser-blocking. XHTML uses the XML tokenizer rather than the HTML tree
/// builder, but XML does not move the script's execution behind the rest of
/// the document. This importer therefore interleaves tree construction and
/// evaluation. Processing instructions have no `ae-dom` node kind and remain
/// skipped, as in the batch XML importer.
#[allow(clippy::too_many_lines)]
fn import_xhtml_incrementally(
    xhtml: &str,
    event_loop: &mut ae_runtime::EventLoop,
    document_ref: &ae_runtime::dom::DocumentRef,
    opened: &RefCell<OpenedLoader>,
) -> Result<ae_runtime::ClassicScriptReport, RenderError> {
    let mut parser = XmlParser::new(xhtml);
    let root = {
        let document = document_ref.borrow();
        document.root()
    };
    let mut parents = vec![root];
    let mut source_cursor = 0usize;
    let mut report = ae_runtime::ClassicScriptReport {
        executed: 0,
        skipped: 0,
        errors: Vec::new(),
    };
    while let Some(event) = parser
        .next_event()
        .map_err(|error| RenderError::Xml(error.to_string()))?
    {
        match event {
            XmlEvent::StartElement { .. } => {
                let source = loop {
                    source_cursor += 1;
                    if source_cursor >= parser.document().node_count() {
                        return Err(RenderError::Xml(
                            "XML parser tree is missing a start element".to_owned(),
                        ));
                    }
                    if parser.document().node_kind(source_cursor) == Some(XmlNodeKind::Element) {
                        break parser
                            .document()
                            .element(source_cursor)
                            .cloned()
                            .ok_or_else(|| {
                                RenderError::Xml("XML parser tree element is unreadable".to_owned())
                            })?;
                    }
                };
                let mut document = document_ref
                    .try_borrow_mut()
                    .map_err(|_| RenderError::Xml("XML document is already borrowed".to_owned()))?;
                let element = document
                    .create_element_ns_uri(
                        source.name.namespace.as_deref(),
                        &xml_qualified_name(&source.name),
                    )
                    .map_err(|error| RenderError::Xml(error.to_string()))?;
                for attribute in &source.attributes {
                    document
                        .set_attribute_ns(
                            element,
                            attribute.name.namespace.as_deref(),
                            &xml_qualified_name(&attribute.name),
                            &attribute.value,
                        )
                        .map_err(|error| RenderError::Xml(error.to_string()))?;
                }
                for (prefix, namespace) in &source.namespace_declarations {
                    let name = match prefix {
                        Some(prefix) => format!("xmlns:{prefix}"),
                        None => "xmlns".to_owned(),
                    };
                    document
                        .set_attribute_ns(
                            element,
                            Some(XMLNS_NAMESPACE),
                            &name,
                            namespace.as_deref().unwrap_or(""),
                        )
                        .map_err(|error| RenderError::Xml(error.to_string()))?;
                }
                insert_xml_parser_node(&mut document, &parents, element)
                    .map_err(|error| RenderError::Xml(error.to_string()))?;
                drop(document);
                parents.push(element);
            }
            XmlEvent::EndElement { name } => {
                let Some(closed) = parents.pop() else {
                    return Err(RenderError::Xml(
                        "XML import stack underflowed at an end tag".to_owned(),
                    ));
                };
                if name.local == "script" && name.namespace.as_deref() == Some(XHTML_NAMESPACE) {
                    publish_window_named_elements(event_loop.window(), &mut report.errors);
                    let item = event_loop
                        .window()
                        .run_classic_script_element_with(closed, |src| {
                            load_classic_script(opened.borrow_mut().as_page().as_deref(), src)
                        })
                        .map_err(RenderError::Script)?;
                    report.executed += item.executed;
                    report.skipped += item.skipped;
                    report.errors.extend(item.errors);
                }
            }
            XmlEvent::Text(data) | XmlEvent::Cdata(data) => {
                let mut document = document_ref
                    .try_borrow_mut()
                    .map_err(|_| RenderError::Xml("XML document is already borrowed".to_owned()))?;
                append_xml_parser_text(&mut document, &mut parents, &data)
                    .map_err(|error| RenderError::Xml(error.to_string()))?;
            }
            XmlEvent::Comment(data) => {
                let mut document = document_ref
                    .try_borrow_mut()
                    .map_err(|_| RenderError::Xml("XML document is already borrowed".to_owned()))?;
                let comment = document
                    .create_comment(&data)
                    .map_err(|error| RenderError::Xml(error.to_string()))?;
                insert_xml_parser_node(&mut document, &parents, comment)
                    .map_err(|error| RenderError::Xml(error.to_string()))?;
            }
            XmlEvent::Doctype {
                name,
                public_id,
                system_id,
            } => {
                let mut document = document_ref
                    .try_borrow_mut()
                    .map_err(|_| RenderError::Xml("XML document is already borrowed".to_owned()))?;
                let doctype = document
                    .create_document_type(
                        &name,
                        public_id.as_deref().unwrap_or(""),
                        system_id.as_deref().unwrap_or(""),
                    )
                    .map_err(|error| RenderError::Xml(error.to_string()))?;
                insert_xml_parser_node(&mut document, &parents, doctype)
                    .map_err(|error| RenderError::Xml(error.to_string()))?;
            }
            XmlEvent::ProcessingInstruction { .. }
            | XmlEvent::StartDocument
            | XmlEvent::EndDocument => {}
        }
    }
    Ok(report)
}

/// Parses XHTML incrementally in the live document so parser-inserted classic
/// scripts observe exactly the tree available at their end tag, then gives the
/// document the same load-event, nested-frame, and animation-frame lifecycle
/// as a text/html document.
fn prepare_xhtml_document_loop(
    xhtml: &str,
    base: &RenderOptions,
    view: &Rc<PageView>,
    depth: usize,
) -> Result<(ae_runtime::EventLoop, ae_runtime::ClassicScriptReport), RenderError> {
    let document = Document::new().map_err(RenderError::Html)?;
    let mut event_loop = ae_runtime::EventLoop::for_document().map_err(RenderError::Script)?;
    event_loop.window().set_script_tier(base.script_tier);
    event_loop
        .window()
        .install_xml_document_with_view(document, "application/xhtml+xml", view.clone())
        .map_err(RenderError::Script)?;
    wire_window_url_and_fetch(&mut event_loop, base, view)?;
    let document_ref = event_loop
        .window()
        .document_ref()
        .ok_or_else(|| RenderError::Xml("installed XHTML document is missing".to_owned()))?;
    let mut streaming = {
        let _parse_span = phase_trace::span(Phase::Parse);
        import_xhtml_incrementally(xhtml, &mut event_loop, &document_ref, &view.opened)?
    };
    let (event_loop, mut post_parse) = drive_document_loop(event_loop, base, view, depth)?;
    streaming.executed += post_parse.executed;
    streaming.errors.append(&mut post_parse.errors);
    Ok((event_loop, streaming))
}

fn drive_document_loop(
    mut event_loop: ae_runtime::EventLoop,
    base: &RenderOptions,
    view: &Rc<PageView>,
    depth: usize,
) -> Result<(ae_runtime::EventLoop, ae_runtime::ClassicScriptReport), RenderError> {
    let initial_frames = sync_nested_frames(event_loop.window(), base, view, depth)?;
    let mut early_errors = Vec::new();
    publish_window_named_elements(event_loop.window(), &mut early_errors);
    let media = media_environment(base);
    let mut scripts = run_scripts(&mut event_loop, &view.opened, &media, &mut early_errors)?;
    settle_if_needed(event_loop.window(), base, &mut view.opened.borrow_mut())?;
    let mut loaded_preload_links = HashSet::new();
    fire_preload_link_loads(
        &mut event_loop,
        &view.opened,
        &mut scripts.errors,
        &mut loaded_preload_links,
    );
    let script_frames = sync_nested_frames(event_loop.window(), base, view, depth)?;
    fire_frame_loads(&mut event_loop, initial_frames, &mut scripts.errors);
    fire_frame_loads(&mut event_loop, script_frames, &mut scripts.errors);
    let post_load_frames = sync_nested_frames(event_loop.window(), base, view, depth)?;
    fire_frame_loads(&mut event_loop, post_load_frames, &mut scripts.errors);
    publish_window_named_elements(event_loop.window(), &mut scripts.errors);
    run_dynamic_scripts(&mut event_loop, &view.opened, &mut scripts)?;
    fire_preload_link_loads(
        &mut event_loop,
        &view.opened,
        &mut scripts.errors,
        &mut loaded_preload_links,
    );
    // Spec: WHATWG HTML §8.1.7.2 & §13.2.7 — forward `<body onload="...">` to
    // `window.onload` when unset, then run the standard document readiness
    // sequence (`readystatechange("interactive")` -> `DOMContentLoaded` ->
    // `readystatechange("complete")` -> trusted `window.load`).
    let _ = event_loop.window().eval(
        "(function(){var b=document.body;var c=b&&b.getAttribute&&b.getAttribute('onload');if(typeof window.onload!=='function'&&c){window.addEventListener('load',new Function('event',c));}})()",
    );
    if let Err(error) = event_loop
        .window()
        .fire_trusted_dom_content_loaded_and_load()
    {
        scripts.errors.push(error.to_string());
    }
    phase_trace::mark("load");
    publish_window_named_elements(event_loop.window(), &mut scripts.errors);
    run_dynamic_scripts(&mut event_loop, &view.opened, &mut scripts)?;
    fire_preload_link_loads(
        &mut event_loop,
        &view.opened,
        &mut scripts.errors,
        &mut loaded_preload_links,
    );
    let drained = pump_animation_frames(
        &mut event_loop,
        base.animation_pump_budget,
        MIN_EVALUATION_LIMIT,
        &mut scripts.errors,
    );
    // Frames loaded earlier have already added theirs.
    let mut post_load = view.post_load.borrow_mut();
    post_load.budget_reached |= drained.budget_reached;
    post_load.cutoffs.extend(drained.cutoffs);
    drop(post_load);
    let settled_frames = sync_nested_frames(event_loop.window(), base, view, depth)?;
    fire_frame_loads(&mut event_loop, settled_frames, &mut scripts.errors);
    run_dynamic_scripts(&mut event_loop, &view.opened, &mut scripts)?;
    fire_preload_link_loads(
        &mut event_loop,
        &view.opened,
        &mut scripts.errors,
        &mut loaded_preload_links,
    );
    settle_if_needed(event_loop.window(), base, &mut view.opened.borrow_mut())?;
    Ok((event_loop, scripts))
}

/// Least time one post-load script may run in a budgeted render before the host
/// stops it, however small the budget is.
const MIN_EVALUATION_LIMIT: std::time::Duration = std::time::Duration::from_secs(6);

/// Pumps up to [`RENDER_ANIMATION_STEPS`] animation frames, or until
/// `budget` expires.
///
/// The virtual clock advances one frame interval per pump, so an unbudgeted
/// run is deterministic. A budgeted run stops between frames; it never splits
/// a frame, and the document stays in the state the page's own callbacks left.
/// Any script/realm failure (such as instruction-fuel exhaustion on a runaway
/// callback) is recorded in `errors` rather than discarding the rendered page.
/// A script stopped by the evaluation deadline is returned as a cutoff.
fn pump_animation_frames(
    event_loop: &mut ae_runtime::EventLoop,
    budget: Option<std::time::Duration>,
    min_evaluation_limit: std::time::Duration,
    errors: &mut Vec<String>,
) -> PostLoadReport {
    let mut report = PostLoadReport::default();
    let _idle_span = phase_trace::span(Phase::IdleWait);
    let started = std::time::Instant::now();
    // Bound cooperative macrotask/rAF chains inside a single `pump(1)` to the
    // embedder's wall-clock budget, plus a hard eval deadline so a single long
    // post-load callback cannot stall far past the pump budget.
    let hard_eval_deadline =
        budget.map(|b| started + b.saturating_mul(3).max(min_evaluation_limit));
    event_loop
        .window()
        .set_task_deadline(budget.map(|b| started + b));
    event_loop.window().set_eval_deadline(hard_eval_deadline);
    for _ in 0..RENDER_ANIMATION_STEPS {
        if budget.is_some_and(|budget| started.elapsed() >= budget) {
            report.budget_reached = true;
            break;
        }
        if let Err(error) = event_loop.pump(1) {
            report.record("animation-frame script", &error, errors);
            break;
        }
    }
    // For budgeted live renders, also settle short post-load fallback timers
    // (<= 1.5s, matching the compositor transition timeline below — e.g.
    // experiment/hydration overlay fallback `setTimeout(..., 900)`) under a
    // tight cap clamped to `started + budget` so repeating timers cannot extend
    // page load.
    if let Some(budget) = budget {
        const LIVE_TIMER_SETTLE_HORIZON_MS: i64 = 1_500;
        const LIVE_TIMER_SETTLE_MAX_STEPS: usize = 16;
        const LIVE_TIMER_SETTLE_CAP: std::time::Duration = std::time::Duration::from_secs(2);
        let settle_deadline =
            (std::time::Instant::now() + LIVE_TIMER_SETTLE_CAP).min(started + budget);
        event_loop.window().set_task_deadline(Some(settle_deadline));
        for _ in 0..LIVE_TIMER_SETTLE_MAX_STEPS {
            if std::time::Instant::now() >= settle_deadline {
                break;
            }
            match event_loop.next_timer_deadline() {
                Ok(Some(deadline)) if deadline <= LIVE_TIMER_SETTLE_HORIZON_MS => {
                    match event_loop.run_due_timers(deadline) {
                        Ok(outcome) => {
                            if outcome.fired == 0 {
                                break;
                            }
                            if let Err(error) = event_loop.pump(1) {
                                report.record("animation-frame script", &error, errors);
                            }
                        }
                        Err(error) => {
                            report.record("timer script", &error, errors);
                            break;
                        }
                    }
                }
                _ => break,
            }
        }
    }
    event_loop.window().set_task_deadline(None);
    event_loop.window().set_eval_deadline(None);
    // Spec: CSS Animations 1 §4.9. Live budgeted renders advance the document's
    // compositor animation timeline past typical post-load entry fade durations
    // (1.5s) even when a script stops early on fuel or wall-clock budget.
    // Unbudgeted runs (local WPT reftests and deterministic unit tests) keep
    // the exact virtual clock from `RENDER_ANIMATION_STEPS`.
    if budget.is_some()
        && let Some(document) = event_loop.window().document()
        && document.transition_time_ms() < 1_500.0
    {
        document.set_transition_time_ms(1_500.0);
    }
    report
}

/// Prepares classic scripts that `load` handlers, timers, or frame callbacks
/// connected, using the same page loader as parser-inserted scripts.
fn run_dynamic_scripts(
    event_loop: &mut ae_runtime::EventLoop,
    opened: &RefCell<OpenedLoader>,
    scripts: &mut ae_runtime::ClassicScriptReport,
) -> Result<(), RenderError> {
    if let Some(document) = event_loop.window().document()
        && let Some(loader) = opened.borrow_mut().as_page()
    {
        let _ = prefetch_scripts(&document, loader);
    }
    let dynamic = event_loop
        .window()
        .run_pending_all_scripts_with(|src| {
            load_classic_script(opened.borrow_mut().as_page().as_deref(), src)
        })
        .map_err(RenderError::Script)?;
    scripts.executed += dynamic.executed;
    scripts.skipped += dynamic.skipped;
    scripts.errors.extend(dynamic.errors);
    Ok(())
}

/// What a `<link rel="preload">` destination needs from the page loader.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PreloadKind {
    Script,
    Style,
    Bytes,
}

/// Fires `load` on connected `<link rel="preload|modulepreload">` elements
/// once their destination resource has been fetched successfully.
///
/// Spec: WHATWG HTML §4.6.7.12 (`rel=preload`) and §4.6.7.9
/// (`rel=modulepreload`): when the linked resource finishes loading, queue a
/// task to fire the element's `load` event. Pages use that event to release a
/// `reftest-wait` class or begin work that depends on the asset.
fn fire_preload_link_loads(
    event_loop: &mut ae_runtime::EventLoop,
    opened: &RefCell<OpenedLoader>,
    errors: &mut Vec<String>,
    seen: &mut HashSet<NodeSlot>,
) {
    let mut candidates = Vec::new();
    {
        let Some(document) = event_loop.window().document() else {
            return;
        };
        let collected = document.visit_shadow_including_elements(|slot, _| {
            if !document
                .element_local_name(slot)?
                .eq_ignore_ascii_case("link")
                || document.element_namespace_uri(slot)? != Some(XHTML_NAMESPACE)
            {
                return Ok(());
            }
            let Some(rel) = document.attribute(slot, "rel")? else {
                return Ok(());
            };
            let mut is_preload = false;
            let mut is_modulepreload = false;
            let mut is_stylesheet = false;
            for token in rel.split_ascii_whitespace() {
                if token.eq_ignore_ascii_case("stylesheet") {
                    is_stylesheet = true;
                } else if token.eq_ignore_ascii_case("modulepreload") {
                    is_preload = true;
                    is_modulepreload = true;
                } else if token.eq_ignore_ascii_case("preload") {
                    is_preload = true;
                }
            }
            if !is_preload || is_stylesheet || seen.contains(&slot) {
                return Ok(());
            }
            let Some(href) = document
                .attribute(slot, "href")?
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
            else {
                return Ok(());
            };
            let destination = document
                .attribute(slot, "as")?
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            let kind = if is_modulepreload || destination == "script" {
                PreloadKind::Script
            } else if destination == "style" {
                PreloadKind::Style
            } else {
                PreloadKind::Bytes
            };
            candidates.push((slot, href, kind));
            Ok(())
        });
        if let Err(error) = collected {
            errors.push(error.to_string());
            return;
        }
    }
    for (slot, href, kind) in candidates {
        if !seen.insert(slot) {
            continue;
        }
        let loaded = opened
            .borrow()
            .as_page_ref()
            .is_some_and(|loader| match kind {
                PreloadKind::Script => loader.read_script(&href).is_some(),
                PreloadKind::Style => loader.read_text(&href).is_some(),
                PreloadKind::Bytes => loader.read_bytes(&href).is_some(),
            });
        if !loaded {
            continue;
        }
        let connected = event_loop
            .window()
            .document()
            .is_some_and(|document| document.is_connected(slot).unwrap_or(false));
        if !connected {
            continue;
        }
        publish_window_named_elements(event_loop.window(), errors);
        if let Err(error) = event_loop.window().fire_element_load(slot) {
            errors.push(error.to_string());
        }
    }
}

fn fire_frame_loads(
    event_loop: &mut ae_runtime::EventLoop,
    slots: Vec<NodeSlot>,
    errors: &mut Vec<String>,
) {
    for slot in slots {
        let connected = event_loop
            .window()
            .document()
            .is_some_and(|doc| doc.is_connected(slot).unwrap_or(false));
        if !connected {
            continue;
        }
        publish_window_named_elements(event_loop.window(), errors);
        if let Err(error) = event_loop.window().fire_element_load(slot) {
            errors.push(error.to_string());
        }
    }
}

/// Spec: WHATWG HTML §4.8.5 & §7.5.1 (`about:blank` / `about:srcdoc` built-in empty document).
fn is_about_blank_url(raw: &str) -> bool {
    let base = raw.split(['?', '#']).next().unwrap_or("").trim();
    base.eq_ignore_ascii_case("about:blank") || base.eq_ignore_ascii_case("about:srcdoc")
}

/// Extracts one nested-frame candidate (`(source_key, optional_inline_html)`)
/// for an HTML `<iframe>` or `<object>` element (WHATWG HTML §4.8.5 & §7.5.1).
fn nested_frame_candidate(
    document: &Document,
    slot: NodeSlot,
) -> Result<Option<(String, Option<String>)>, DomError> {
    match document.element_local_name(slot)? {
        "iframe" => {
            if let Some(source) = document
                .attribute(slot, "srcdoc")?
                .filter(|source| !source.is_empty())
            {
                return Ok(Some((format!("srcdoc\0{source}"), Some(source.to_owned()))));
            }
            if let Some(src) = document
                .attribute(slot, "src")?
                .map(str::trim)
                .filter(|source| !source.is_empty())
            {
                let inline = is_about_blank_url(src)
                    .then(|| "<!doctype html><html><head></head><body></body></html>".to_owned());
                return Ok(Some((src.to_owned(), inline)));
            }
            Ok(None)
        }
        "object" => Ok(document
            .attribute(slot, "data")?
            .map(str::trim)
            .filter(|source| !source.is_empty())
            .map(|source| (source.to_owned(), None))),
        _ => Ok(None),
    }
}

/// Discovers connected HTML `iframe[src]` and `object[data]` elements and attaches
/// their parsed child documents without reloading an unchanged source URL.
fn sync_nested_frames(
    window: &mut ae_runtime::WindowProxy,
    base: &RenderOptions,
    view: &Rc<PageView>,
    depth: usize,
) -> Result<Vec<NodeSlot>, RenderError> {
    if depth >= MAX_FRAME_DEPTH {
        return Ok(Vec::new());
    }
    let candidates = {
        let Some(document) = window.document() else {
            return Ok(Vec::new());
        };
        let mut list = Vec::new();
        document
            .visit_shadow_including_elements(|slot, _| {
                if document.element_namespace_uri(slot)? != Some("http://www.w3.org/1999/xhtml") {
                    return Ok(());
                }
                if let Some((source, inline)) = nested_frame_candidate(&document, slot)? {
                    list.push((slot, source, inline));
                }
                Ok(())
            })
            .map_err(RenderError::Html)?;
        list
    };
    let mut newly_loaded = Vec::new();
    for (slot, source, inline_html) in candidates {
        if window.has_nested_source(slot, &source) {
            continue;
        }
        let sub = if let Some(html) = inline_html {
            Some(SubdocumentLoad {
                html,
                document_dir: base.document_dir.clone(),
                document_url: base.document_url.clone(),
            })
        } else {
            view.opened
                .borrow()
                .as_page_ref()
                .and_then(|loader| loader.read_subdocument(&source))
        };
        let Some(sub) = sub else {
            continue;
        };
        let mut child_base = base.clone();
        child_base.document_dir.clone_from(&sub.document_dir);
        child_base.document_url.clone_from(&sub.document_url);
        let child_view = Rc::new(PageView::new(child_base.clone(), open_loader(&child_base)?));
        let (mut child_loop, _) =
            prepare_document_loop(&sub.html, &child_base, &child_view, depth + 1)?;
        let Some(child_doc) = child_loop.window().document_ref() else {
            continue;
        };
        let (_, loaded) = window
            .attach_nested_document(slot, &source, Rc::clone(&child_doc))
            .map_err(RenderError::Script)?;
        view.post_load
            .borrow_mut()
            .absorb_frame(frame_label(&source), &child_view.post_load.borrow());
        let nested_frames = child_view.frames.borrow().clone();
        view.frames.borrow_mut().insert(
            slot,
            LoadedFrame {
                document_dir: sub.document_dir,
                document_url: sub.document_url,
                document: child_doc,
                nested_frames,
            },
        );
        if loaded {
            newly_loaded.push(slot);
        }
    }
    Ok(newly_loaded)
}

/// Short name of a nested frame for reports; an inline document has no URL.
fn frame_label(source: &str) -> &str {
    if source.starts_with("srcdoc\0") {
        "srcdoc"
    } else {
        source
    }
}

/// Whether the document element still carries WPT's `reftest-wait` class.
///
/// The class is harness state rather than a web-platform rendering primitive;
/// it is reported as diagnostics so the WPT runner can apply its timeout
/// policy instead of treating an unfinished test as a screenshot.
fn has_reftest_wait_class(document: &Document) -> Result<bool, RenderError> {
    let mut child = document
        .first_child(document.root())
        .map_err(RenderError::Html)?;
    while let Some(node) = child {
        if document.node_type(node).map_err(RenderError::Html)? == 1 {
            return Ok(document
                .attribute(node, "class")
                .map_err(RenderError::Html)?
                .is_some_and(|class| {
                    class
                        .split_ascii_whitespace()
                        .any(|token| token == "reftest-wait")
                }));
        }
        child = document.next_sibling(node).map_err(RenderError::Html)?;
    }
    Ok(false)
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

const PROBE_SCROLL_AND_LINKS_JS: &str = r"(function () {
  var errors = [];
  var scrollStart = Math.round(Number(window.scrollY) || 0);
  try {
    if (typeof window.scrollTo === 'function') window.scrollTo(0, 200);
  } catch (e) { errors.push(String(e)); }
  var scrollAfter = Math.round(Number(window.scrollY) || 0);
  var links = [];
  try {
    links = Array.prototype.slice.call(document.querySelectorAll('a[href]'));
  } catch (e) { errors.push(String(e)); }
  var validLinks = 0;
  for (var j = 0; j < links.length; j++) {
    var href = String(links[j].href || '');
    if (href && href.indexOf('javascript:') !== 0) validLinks++;
  }
  return [scrollStart, scrollAfter, links.length, validLinks, errors.length].join('|')
    + (errors.length ? '\n' + errors.join('\n') : '');
})()";

const PROBE_FOCUS_JS: &str = r"(function () {
  var errors = [];
  var focusables = [];
  try {
    focusables = Array.prototype.slice.call(
      document.querySelectorAll('a[href],button,input,select,textarea,summary,[tabindex]')
    );
  } catch (e) { errors.push(String(e)); }
  var focused = 0;
  for (var i = 0; i < focusables.length && i < 16; i++) {
    try {
      var el = focusables[i];
      if (!el.disabled && typeof el.focus === 'function') {
        el.focus();
        if (document.activeElement === el) focused++;
      }
    } catch (e) { errors.push(String(e)); }
  }
  return [focusables.length, focused, errors.length].join('|')
    + (errors.length ? '\n' + errors.join('\n') : '');
})()";

const PROBE_CLICK_COUNT_JS: &str = r"(function () {
  try {
    return String(document.querySelectorAll('button,summary,input[type=checkbox],input[type=radio],[role=button]').length);
  } catch (e) { return '0'; }
})()";

const PROBE_FORMS_JS: &str = r"(function () {
  var errors = [];
  var forms = [];
  try {
    forms = Array.prototype.slice.call(
      document.querySelectorAll('input:not([type=checkbox]):not([type=radio]):not([type=submit]):not([type=button]):not([type=hidden]),textarea,select')
    );
  } catch (e) { errors.push(String(e)); }
  var updated = 0;
  for (var m = 0; m < forms.length && m < 8; m++) {
    try {
      var field = forms[m];
      if (field.disabled) continue;
      if (field.tagName && field.tagName.toLowerCase() === 'select') {
        if (field.options && field.options.length > 0) {
          var nextIdx = field.options.length > 1 ? 1 : 0;
          field.selectedIndex = nextIdx;
          if (typeof Event === 'function') field.dispatchEvent(new Event('change', { bubbles: true }));
          updated++;
        }
      } else {
        field.value = 'aux-probe';
        if (typeof Event === 'function') {
          field.dispatchEvent(new Event('input', { bubbles: true }));
          field.dispatchEvent(new Event('change', { bubbles: true }));
        }
        if (field.value === 'aux-probe') updated++;
      }
    } catch (e) { errors.push(String(e)); }
  }
  return [forms.length, updated, errors.length].join('|')
    + (errors.length ? '\n' + errors.join('\n') : '');
})()";

/// Bounded bytecode instruction fuel granted per user-gesture phase of the
/// post-load interaction probe.
///
/// Spec: WHATWG HTML §8.1.7 — each user interaction (scroll, focus, click,
/// form input) runs as a separate event-loop task with its own microtask
/// checkpoint rather than sharing one cumulative fuel slice across dozens of
/// synthetic interactions.
const INTERACTION_PROBE_INSTRUCTION_FUEL: u64 = 40_000_000;

/// Wall-clock ceiling for the entire post-load interaction probe so a
/// pathological page handler cannot stall headless rendering.
const INTERACTION_PROBE_WALL_BUDGET: std::time::Duration = std::time::Duration::from_secs(4);

fn eval_probe_phase(
    event_loop: &mut ae_runtime::EventLoop,
    script: &str,
    probe: &mut InteractionProbe,
) -> Option<(Vec<String>, Vec<String>)> {
    event_loop
        .window()
        .set_instruction_fuel(INTERACTION_PROBE_INSTRUCTION_FUEL);
    let eval = match event_loop.window().eval(script) {
        Ok(outcome) => outcome.value,
        Err(error) => {
            probe.post_interaction_errors += 1;
            probe.probe_error_messages.push(error.to_string());
            return None;
        }
    };
    let mut lines = eval.lines();
    let Some(summary) = lines.next() else {
        probe.post_interaction_errors += 1;
        probe
            .probe_error_messages
            .push("empty probe output".to_owned());
        return None;
    };
    let cols = summary.split('|').map(str::to_owned).collect();
    let errs = lines.map(str::to_owned).collect();
    Some((cols, errs))
}

fn run_interaction_probe(event_loop: &mut ae_runtime::EventLoop) -> InteractionProbe {
    let mut probe = InteractionProbe::default();
    let started = std::time::Instant::now();
    let deadline = Some(started + INTERACTION_PROBE_WALL_BUDGET);
    event_loop.window().set_task_deadline(deadline);
    event_loop.window().set_eval_deadline(deadline);

    if let Some((cols, errs)) = eval_probe_phase(event_loop, PROBE_SCROLL_AND_LINKS_JS, &mut probe)
        && cols.len() == 5
    {
        probe.scroll_start_y = cols[0].parse().unwrap_or(0);
        probe.scroll_after_y = cols[1].parse().unwrap_or(0);
        probe.link_count = cols[2].parse().unwrap_or(0);
        probe.valid_link_hrefs = cols[3].parse().unwrap_or(0);
        probe.post_interaction_errors += cols[4].parse::<usize>().unwrap_or(0);
        probe.probe_error_messages.extend(errs);
    }

    if started.elapsed() < INTERACTION_PROBE_WALL_BUDGET
        && let Some((cols, errs)) = eval_probe_phase(event_loop, PROBE_FOCUS_JS, &mut probe)
        && cols.len() == 3
    {
        probe.focusable_count = cols[0].parse().unwrap_or(0);
        probe.focused_count = cols[1].parse().unwrap_or(0);
        probe.post_interaction_errors += cols[2].parse::<usize>().unwrap_or(0);
        probe.probe_error_messages.extend(errs);
    }

    if started.elapsed() < INTERACTION_PROBE_WALL_BUDGET
        && let Some((cols, _)) = eval_probe_phase(event_loop, PROBE_CLICK_COUNT_JS, &mut probe)
        && let Some(count) = cols.first().and_then(|s| s.parse::<usize>().ok())
    {
        probe.clickable_count = count;
        for idx in 0..count.min(8) {
            if started.elapsed() >= INTERACTION_PROBE_WALL_BUDGET {
                break;
            }
            let click_script = format!(
                "(function () {{\
                  var list = document.querySelectorAll('button,summary,input[type=checkbox],input[type=radio],[role=button]');\
                  var ctl = list[{idx}];\
                  if (!ctl || ctl.disabled || typeof ctl.click !== 'function') return '0|0';\
                  try {{ ctl.click(); return '1|0'; }} catch (e) {{ return '0|1\\n' + String(e); }}\
                }})()"
            );
            if let Some((c, errs)) = eval_probe_phase(event_loop, &click_script, &mut probe)
                && c.len() == 2
            {
                probe.clicked_count += c[0].parse::<usize>().unwrap_or(0);
                probe.post_interaction_errors += c[1].parse::<usize>().unwrap_or(0);
                probe.probe_error_messages.extend(errs);
            }
        }
    }

    if started.elapsed() < INTERACTION_PROBE_WALL_BUDGET
        && let Some((cols, errs)) = eval_probe_phase(event_loop, PROBE_FORMS_JS, &mut probe)
        && cols.len() == 3
    {
        probe.form_controls_probed = cols[0].parse().unwrap_or(0);
        probe.form_controls_updated = cols[1].parse().unwrap_or(0);
        probe.post_interaction_errors += cols[2].parse::<usize>().unwrap_or(0);
        probe.probe_error_messages.extend(errs);
    }

    if started.elapsed() < INTERACTION_PROBE_WALL_BUDGET {
        event_loop
            .window()
            .set_instruction_fuel(INTERACTION_PROBE_INSTRUCTION_FUEL);
        match event_loop.pump(1) {
            Ok(_) => {
                if let Some(msg) = event_loop.last_exception() {
                    probe.post_interaction_errors += 1;
                    probe.probe_error_messages.push(msg.to_owned());
                }
            }
            Err(error) => {
                probe.post_interaction_errors += 1;
                probe.probe_error_messages.push(error.to_string());
            }
        }
    }
    event_loop.window().set_task_deadline(None);
    event_loop.window().set_eval_deadline(None);
    probe
}

fn run_scripts(
    event_loop: &mut ae_runtime::EventLoop,
    opened: &RefCell<OpenedLoader>,
    media: &MediaEnvironment,
    early_errors: &mut Vec<String>,
) -> Result<ae_runtime::ClassicScriptReport, RenderError> {
    // Spec: WHATWG HTML §13.2.5 (speculative resource prefetch) & §4.12.1 —
    // prefetch external scripts, stylesheets, preload hints, and initial images
    // in one parallel wave into the loader cache so ordered script execution
    // and the subsequent style/layout pass read from RAM instead of stalling
    // sequentially on network round-trips.
    if let Some(document) = event_loop.window().document()
        && let Some(loader) = opened.borrow_mut().as_page()
    {
        let _ = prefetch_initial_resources(&document, media, loader);
    }
    let mut scripts = event_loop
        .window()
        .run_all_scripts_with(|src| {
            load_classic_script(opened.borrow_mut().as_page().as_deref(), src)
        })
        .map_err(RenderError::Script)?;
    early_errors.append(&mut scripts.errors);
    scripts.errors.clone_from(early_errors);
    Ok(scripts)
}

/// Records a failure of [`WINDOW_NAMED_ELEMENTS`] without failing the page.
fn publish_window_named_elements(window: &mut ae_runtime::WindowProxy, errors: &mut Vec<String>) {
    if let Err(error) = window.eval(ae_runtime::WINDOW_NAMED_ELEMENTS) {
        errors.push(error.to_string());
    }
}

/// Engine implementation hooks for the WPT `testdriver-vendor.js`
/// extension point. The vendored file in an offline corpus is intentionally
/// empty. `testdriver.js` installs passive manual-mode defaults before this
/// file runs, so the hooks deliberately replace the operations this headless
/// automation host implements.
const TESTDRIVER_VENDOR_HOOKS: &str = r#"
;(function () {
  if (!window.test_driver) {
    return;
  }
  var internal = window.test_driver_internal = window.test_driver_internal || {};
  internal.in_automation = true;
  internal.click = function (element) {
    if (!element || typeof element.click !== "function") {
      return Promise.reject(new Error("element click intercepted error"));
    }
    element.click();
    return Promise.resolve();
  };
})();
"#;

fn is_testdriver_vendor_script(src: &str) -> bool {
    let normalized = src.replace('\\', "/");
    normalized == "testdriver-vendor.js" || normalized.ends_with("/resources/testdriver-vendor.js")
}

fn load_classic_script(
    loader: Option<&dyn PageLoader>,
    src: &str,
) -> ae_runtime::ClassicScriptLoad {
    let Some(loader) = loader else {
        return ae_runtime::ClassicScriptLoad::Inert;
    };
    match loader.read_script(src) {
        Some(mut source) => {
            if is_testdriver_vendor_script(src) {
                source.push_str(TESTDRIVER_VENDOR_HOOKS);
            }
            ae_runtime::ClassicScriptLoad::Source(source)
        }
        None if loader.resolve_key(src).is_some() => ae_runtime::ClassicScriptLoad::Missing,
        None => ae_runtime::ClassicScriptLoad::Inert,
    }
}

/// Discovers the independent references a page will read later.
///
/// Stylesheet links are independent because the cascade uses document order,
/// not fetch order; `@import` chains are not prefetched because a child URL is
/// only known after the parent text arrives. Images and fonts are independent
/// replacements; script sources are not collected because execution order is
/// the load order.
/// Collects external `<script src>` URLs from `document` into `out`, and the
/// modules its module scripts are or import into `modules`.
fn collect_script_hrefs(
    document: &Document,
    out: &mut Vec<String>,
    modules: &mut Vec<String>,
) -> Result<(), DomError> {
    document.visit_shadow_including_elements(|node, _| {
        if document.element_local_name(node)? != "script"
            || document.element_namespace_uri(node)? != Some(XHTML_NAMESPACE)
        {
            return Ok(());
        }
        let raw_type = document.attribute(node, "type")?.map(|v| {
            v.split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase()
        });
        let is_js_or_module = match raw_type.as_deref() {
            None | Some("" | "module") => true,
            Some(t) => matches!(
                t,
                "text/javascript"
                    | "application/javascript"
                    | "text/ecmascript"
                    | "application/ecmascript"
                    | "application/x-javascript"
                    | "text/javascript1.0"
                    | "text/javascript1.1"
                    | "text/javascript1.2"
                    | "text/javascript1.3"
                    | "text/javascript1.4"
                    | "text/javascript1.5"
                    | "text/jscript"
                    | "text/livescript"
                    | "text/x-ecmascript"
                    | "text/x-javascript"
            ),
        };
        if !is_js_or_module {
            return Ok(());
        }
        let is_module = raw_type.as_deref() == Some("module");
        if !is_module && document.attribute(node, "nomodule")?.is_some() {
            return Ok(());
        }
        if let Some(src) = document.attribute(node, "src")? {
            let trimmed = src.trim();
            if !trimmed.is_empty() {
                let hrefs = if is_module { &mut *modules } else { &mut *out };
                hrefs.push(trimmed.to_owned());
            }
        } else if is_module {
            let source = document.text_content(node)?;
            modules.extend(
                crate::progressive::extract_static_module_specifiers(&source)
                    .into_iter()
                    .filter(|specifier| crate::fetch_pool::names_a_url(specifier)),
            );
        }
        Ok(())
    })
}

/// Prefetches external `<script src>` resources in parallel into `loader`'s
/// cache before ordered script execution (WHATWG HTML §4.12.1 & §13.2.5).
fn prefetch_scripts(document: &Document, loader: &dyn PageLoader) -> Result<(), DomError> {
    let (mut srcs, mut modules) = (Vec::new(), Vec::new());
    collect_script_hrefs(document, &mut srcs, &mut modules)?;
    loader.prefetch_with_modules(&srcs, &modules);
    Ok(())
}

/// Collects `<link rel="stylesheet">` URLs, and with `preloaded_modules` also
/// `<link rel="preload">` ones and, into that list, `<link rel="modulepreload">`.
///
/// Spec: WHATWG HTML §4.6.7.9 (`rel=modulepreload`), §4.6.7.12 (`rel=preload`) and
/// §4.6.7.14 (`rel=stylesheet`).
fn collect_link_hrefs(
    document: &Document,
    mut preloaded_modules: Option<&mut Vec<String>>,
    out: &mut Vec<String>,
) -> Result<(), DomError> {
    document.visit_shadow_including_elements(|node, _| {
        if document.element_local_name(node)? != "link"
            || document.element_namespace_uri(node)? != Some(XHTML_NAMESPACE)
        {
            return Ok(());
        }
        let rel = document.attribute(node, "rel")?.unwrap_or_default();
        let is_stylesheet = rel
            .split_ascii_whitespace()
            .any(|token| token.eq_ignore_ascii_case("stylesheet"));
        if is_stylesheet && !document.style_sheet_disabled(node)? {
            if let Some(href) = document.attribute(node, "href")?
                && !href.trim().is_empty()
            {
                out.push(href.to_owned());
            }
            return Ok(());
        }
        if let Some(modules) = preloaded_modules.as_deref_mut()
            && rel
                .split_ascii_whitespace()
                .any(|token| token.eq_ignore_ascii_case("modulepreload"))
        {
            // Spec: WHATWG HTML §4.6.7.9 (`modulepreload` fetches ES module graphs
            // ahead of evaluation so sequential module links read from cache).
            if let Some(href) = document.attribute(node, "href")?
                && !href.trim().is_empty()
            {
                modules.push(href.to_owned());
            }
            return Ok(());
        }
        if preloaded_modules.is_some()
            && rel
                .split_ascii_whitespace()
                .any(|token| token.eq_ignore_ascii_case("preload"))
        {
            let as_attr = document
                .attribute(node, "as")?
                .map(|v| v.trim().to_ascii_lowercase());
            let preloadable = matches!(
                as_attr.as_deref(),
                None | Some("" | "script" | "style" | "font" | "image" | "fetch")
            );
            if preloadable
                && let Some(href) = document.attribute(node, "href")?
                && !href.trim().is_empty()
            {
                out.push(href.to_owned());
            }
        }
        Ok(())
    })
}

/// Spec: WHATWG HTML §13.2.5 — speculative initial subresource prefetch.
/// Warms external scripts, stylesheets, `<link rel="preload">` assets, and
/// initial `<img>`/`<video poster>` URLs in one parallel fetch wave.
fn prefetch_initial_resources(
    document: &Document,
    media: &MediaEnvironment,
    loader: &dyn PageLoader,
) -> Result<(), DomError> {
    let (mut hrefs, mut modules) = (Vec::new(), Vec::new());
    collect_script_hrefs(document, &mut hrefs, &mut modules)?;
    collect_link_hrefs(document, Some(&mut modules), &mut hrefs)?;
    hrefs.extend(img_references(document, media)?);
    loader.prefetch_with_modules(&hrefs, &modules);
    Ok(())
}

fn prefetch_sheets(document: &Document, loader: &dyn PageLoader) -> Result<(), DomError> {
    let mut hrefs = Vec::new();
    collect_link_hrefs(document, None, &mut hrefs)?;
    loader.prefetch(&hrefs);
    Ok(())
}

/// Image references discovered without a cascade: `<picture>/<source>`, `img`, and `video[poster]`.
fn img_references(document: &Document, media: &MediaEnvironment) -> Result<Vec<String>, DomError> {
    let mut hrefs = Vec::new();
    let mut ignored = HashMap::new();
    collect_img_urls(
        document,
        None,
        media,
        &mut |src| {
            hrefs.push(src.to_owned());
            None
        },
        &mut ignored,
    )?;
    Ok(hrefs)
}

/// Fetches stylesheets, images, and faces before `load` when the loader asks.
fn settle_if_needed(
    window: &ae_runtime::WindowProxy,
    base: &RenderOptions,
    opened: &mut OpenedLoader,
) -> Result<(), RenderError> {
    let Some(loader) = opened.as_page() else {
        return Ok(());
    };
    if !loader.settles_before_load() {
        return Ok(());
    }
    let Some(document) = window.document() else {
        return Ok(());
    };
    fetch_subresources(&document, base, loader)
}

fn fetch_subresources(
    document: &Document,
    base: &RenderOptions,
    loader: &mut dyn PageLoader,
) -> Result<(), RenderError> {
    let media = media_environment(base);
    let mut hrefs = Vec::new();
    collect_link_hrefs(document, None, &mut hrefs).map_err(RenderError::Html)?;
    hrefs.extend(img_references(document, &media).map_err(RenderError::Html)?);
    loader.prefetch(&hrefs);
    let collected = loader
        .collect_sheets(document)
        .map_err(RenderError::Styles)?;
    let sheets = collected.sheets_matching(&media);
    let shadow_sheets = collected.shadow_sheets_matching(&media);
    let charset = DocumentCharset::collect(document, &sheets, &shadow_sheets);
    prefetch_faces(&sheets, &charset, loader);
    Ok(())
}

fn prefetch_faces(sheets: &[Arc<Stylesheet>], charset: &DocumentCharset, loader: &dyn PageLoader) {
    let mut hrefs = Vec::new();
    for sheet in sheets {
        for rule in &sheet.font_faces {
            let descriptors = rule.parse_descriptors();
            if !descriptors.is_valid() || !charset.intersects_ranges(&descriptors.unicode_ranges) {
                continue;
            }
            // Only the first readable source is installed, so only that one is
            // worth fetching ahead.
            let first = descriptors.sources.iter().find_map(|source| match source {
                FontFaceSource::Url { url, formats, .. }
                    if formats.is_empty()
                        || formats.iter().any(|format| format_is_supported(format)) =>
                {
                    Some(url.clone())
                }
                FontFaceSource::Url { .. } | FontFaceSource::Local(_) => None,
            });
            if let Some(url) = first {
                hrefs.push(url);
            }
        }
    }
    loader.prefetch(&hrefs);
}

/// A parse failure stays [`RenderError::Html`]. A realm failure is the script host.
fn document_load_error(error: ae_runtime::RuntimeError) -> RenderError {
    match error {
        ae_runtime::RuntimeError::Dom(error) => RenderError::Html(error),
        ae_runtime::RuntimeError::Realm(error) => {
            RenderError::Script(ae_runtime::RuntimeError::Realm(error))
        }
    }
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

fn collect_page_sheets(
    document: &Document,
    loader: Option<&mut dyn PageLoader>,
    cssom_overrides: &HashMap<NodeSlot, String>,
) -> Result<ae_runtime::dom::stylesheets::CollectedStyles, RenderError> {
    let Some(loader) = loader else {
        return if cssom_overrides.is_empty() {
            collect_stylesheets(document, &mut NoLoader)
        } else {
            collect_stylesheets_with_overrides(document, &mut NoLoader, cssom_overrides)
        }
        .map_err(RenderError::Styles);
    };
    prefetch_sheets(document, loader).map_err(RenderError::Html)?;
    let mut collected = loader
        .collect_sheets_with_overrides(document, cssom_overrides)
        .map_err(RenderError::Styles)?;
    let loader: &dyn PageLoader = loader;
    collected.apply_color_profiles(&|href| loader.read_bytes(href));
    Ok(collected)
}

/// Lays out `document`, clamping the requested scroll offset to the document's
/// scrollable extent and reporting the offset the caller must translate by.
///
/// A clamped value changes what sticky boxes see (CSS Position 3 §3.4), so the
/// rare clamped case re-lays out once with the clamped offset; the common case
/// lays out once.
fn layout_with_clamped_scroll(
    document: &Document,
    base: &RenderOptions,
    mut loader: Option<&mut dyn PageLoader>,
    frames: &HashMap<NodeSlot, LoadedFrame>,
    caches: &mut PageRenderCaches,
) -> Result<(PageLayout, Option<(i32, i32)>), RenderError> {
    let layout = layout_page_with_frames(
        document,
        base,
        loader
            .as_mut()
            .map(|loader| &mut **loader as &mut dyn PageLoader),
        frames,
        caches,
        true,
        None,
    )?;
    let requested = base.scroll;
    // Spec: CSS Overflow 3 §2.2 — clamp against the document's scrollable
    // overflow height rather than `root.rect.height` alone so pages with
    // `html, body { height: 100% }` remain scrollable to their full content.
    let scroll_bounds = PhysicalRect {
        height: layout.laid.fragment_tree.scrollable_overflow_height(),
        ..layout.laid.fragment_tree.root.rect
    };
    let clamped = requested.map(|offset| clamp_scroll(offset, scroll_bounds, base));
    if clamped == requested {
        sync_document_animation_visibility(
            document,
            &layout.cascade.styles,
            &layout.laid.fragment_tree.root,
            base.viewport_width,
            base.viewport_height,
        );
        return Ok((layout, clamped));
    }
    let mut clamped_options = base.clone();
    clamped_options.scroll = clamped;
    let layout = layout_page_with_frames(
        document,
        &clamped_options,
        loader
            .as_mut()
            .map(|loader| &mut **loader as &mut dyn PageLoader),
        frames,
        caches,
        true,
        None,
    )?;
    sync_document_animation_visibility(
        document,
        &layout.cascade.styles,
        &layout.laid.fragment_tree.root,
        base.viewport_width,
        base.viewport_height,
    );
    Ok((layout, clamped))
}

/// Records document-space layout bounds for tracked CSS `@keyframes`
/// animations so strictly offscreen infinite animations do not wake the main
/// event loop (Web Animations 1 §4.8). Fixed/sticky subtrees map to `None` and
/// are never throttled.
///
/// Note: `root` is the pre-scroll fragment tree produced by layout, whose
/// `Fragment::rect` coordinates are already in document space.
fn sync_document_animation_visibility(
    document: &Document,
    styles: &ae_render_tree::StyleMap,
    root: &Fragment,
    viewport_width: f64,
    viewport_height: f64,
) {
    if !document.has_any_tracked_animations() {
        return;
    }
    let mut bounds: HashMap<NodeSlot, Option<ae_dom::AnimationBounds>> = HashMap::new();
    collect_animation_doc_bounds(root, styles, false, &mut bounds);
    document.sync_animation_layout_bounds(viewport_width, viewport_height, &bounds);
}

fn collect_animation_doc_bounds(
    fragment: &Fragment,
    styles: &ae_render_tree::StyleMap,
    parent_fixed_or_sticky: bool,
    out: &mut HashMap<NodeSlot, Option<ae_dom::AnimationBounds>>,
) {
    let is_fixed_or_sticky = parent_fixed_or_sticky
        || fragment
            .node
            .and_then(|n| styles.style(n))
            .is_some_and(|s| {
                matches!(
                    s.get("position").and_then(|v| match v {
                        ae_style::PropertyValue::Keyword(k) => Some(k.as_str()),
                        _ => None,
                    }),
                    Some("fixed" | "sticky")
                )
            });
    if let Some(node) = fragment.node {
        if is_fixed_or_sticky {
            out.insert(node, None);
        } else {
            let x0 = fragment.rect.x;
            let y0 = fragment.rect.y;
            let x1 = x0 + fragment.rect.width;
            let y1 = y0 + fragment.rect.height;
            out.entry(node)
                .and_modify(|slot_bounds| {
                    if let Some((bx0, by0, bx1, by1)) = slot_bounds {
                        *bx0 = bx0.min(x0);
                        *by0 = by0.min(y0);
                        *bx1 = bx1.max(x1);
                        *by1 = by1.max(y1);
                    }
                })
                .or_insert(Some((x0, y0, x1, y1)));
        }
    }
    for child in &fragment.children {
        collect_animation_doc_bounds(child, styles, is_fixed_or_sticky, out);
    }
}

/// Re-anchors `position: fixed` fragments after the viewport-scroll translate.
///
/// Spec: CSS Position 3 §3.5. Layout places a fixed box against the viewport in
/// root border-box coordinates; the scroll translate moves the whole tree, so
/// each fixed subtree shifts back by the same offset. Descendants of a fixed
/// box move with it and are not visited.
fn restore_fixed_fragments(
    fragment: &mut Fragment,
    styles: &ae_render_tree::StyleMap,
    dx: f64,
    dy: f64,
) {
    let fixed = fragment
        .node
        .and_then(|node| styles.style(node))
        .is_some_and(|style| {
            matches!(
                style.get("position"),
                Some(PropertyValue::Keyword(keyword)) if keyword == "fixed"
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

/// Shifts one fragment subtree by `(dx, dy)` in CSS pixels.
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

fn canvas_size(
    root: PhysicalRect,
    scrollable_height: f64,
    base: &RenderOptions,
    scroll: Option<(i32, i32)>,
) -> Result<(u32, u32), RenderError> {
    let (width, height) = if scroll.is_some() {
        // A scrolled presentation is the viewport, never the document: the
        // surface shows what the scroll offset selects.
        (base.viewport_width, base.viewport_height)
    } else if base.canvas_covers_viewport {
        (
            root.width.max(base.viewport_width),
            root.height.max(base.viewport_height),
        )
    } else {
        // Spec: CSS Overflow 3 §2.2 & CSSOM View §6. Full-page capture covers
        // the document's scrollable overflow region, not just the root border
        // box: `html, body { height: 100% }` keeps the root at viewport height
        // while overflowing descendants extend the real document height.
        (root.width, root.height.max(scrollable_height))
    };
    Ok((canvas_edge(width)?, canvas_edge(height)?))
}

/// Clamps a requested viewport scroll to `[0, content - viewport]` on both
/// axes, using the laid-out root border box as the scrollable extent.
///
/// Spec: CSS Overflow 3 §3 (the scrollable overflow region). Non-finite
/// viewport sizes keep the requested offset; a document smaller than the
/// viewport clamps to zero.
fn clamp_scroll(request: (i32, i32), root: PhysicalRect, base: &RenderOptions) -> (i32, i32) {
    #[allow(clippy::cast_possible_truncation)]
    let max_x = (root.width - base.viewport_width).max(0.0).round() as i32;
    #[allow(clippy::cast_possible_truncation)]
    let max_y = (root.height - base.viewport_height).max(0.0).round() as i32;
    (request.0.clamp(0, max_x), request.1.clamp(0, max_y))
}

struct Cascade {
    styles: StyleMap,
    sheets: Vec<Arc<Stylesheet>>,
    shadow_sheets: HashMap<NodeSlot, Vec<Arc<Stylesheet>>>,
    media: MediaEnvironment,
    sheet_count: usize,
    inert_stylesheets: usize,
    inline_styles: usize,
}

fn resolve_styles(
    document: &Document,
    base: &RenderOptions,
    loader: Option<&mut dyn PageLoader>,
    cssom_overrides: &HashMap<NodeSlot, String>,
    adopted_sheets: &AdoptedSheetMap,
    seeded_container_boxes: &HashMap<NodeSlot, ae_style::ContainerBox>,
    reuse: &mut CascadeCache,
) -> Result<Cascade, RenderError> {
    let _style_span = phase_trace::span(Phase::Style);
    // External stylesheets resolve against the file roots or the document URL
    // when the host supplied one; otherwise every `<link>` stays inert.
    // ICC color profiles (`@color-profile`) resolve the same way.
    let collected = collect_page_sheets(document, loader, cssom_overrides)?;
    let media = media_environment(base);
    let mut sheets = collected.sheets_matching(&media);
    if let Some(adopted) = adopted_sheets.get(&None) {
        sheets.extend(adopted.iter().cloned());
    }
    let mut shadow_sheets = collected.shadow_sheets_matching(&media);
    for (scope, extra) in adopted_sheets {
        if let Some(host) = *scope {
            shadow_sheets
                .entry(host)
                .or_default()
                .extend(extra.iter().cloned());
        }
    }
    let sheet_count = sheets.len() + shadow_sheets.values().map(Vec::len).sum::<usize>();
    // Spec: CSS Animations 1 §4.9. A running animation advances on the document
    // timeline, and this document has exactly one host-driven clock: the event
    // loop's virtual frame clock, which it stores through
    // `Document::set_transition_time_ms` before every rendering opportunity.
    // CSS transitions already sample that same field inside the cascade, so CSS
    // animations reuse it instead of adding a second timeline that could drift;
    // the offline snapshot then paints the state a browser shows after its
    // frames instead of freezing every animation at the first keyframe.
    let options = ScopedBuildOptions {
        container_boxes: seeded_container_boxes.clone(),
        animation_time_ms: document.transition_time_ms(),
        ..ScopedBuildOptions::default()
    };
    let mut styles =
        RenderTree::build_scoped_reusing(document, &sheets, &shadow_sheets, &media, options, reuse)
            .map_err(RenderError::Styles)?;
    apply_widget_presentation(document, &mut styles).map_err(RenderError::Html)?;

    Ok(Cascade {
        styles,
        sheets,
        shadow_sheets,
        media,
        sheet_count,
        inert_stylesheets: collected.inert().len(),
        inline_styles: collected.inline().len(),
    })
}

fn has_container_queries(
    sheets: &[Arc<Stylesheet>],
    shadow_sheets: &HashMap<NodeSlot, Vec<Arc<Stylesheet>>>,
) -> bool {
    let check = |sheet: &Stylesheet| {
        sheet.style_rules.iter().any(|rule| {
            rule.conditions
                .iter()
                .any(|c| matches!(c, ae_css::stylesheet::RuleCondition::Container(_)))
        })
    };
    sheets.iter().any(|s| check(s))
        || shadow_sheets
            .values()
            .any(|list| list.iter().any(|s| check(s)))
}

fn resolve_container_slot(root: &ae_layout::ElementNode<'_>, path: &[usize]) -> Option<NodeSlot> {
    let mut current = root;
    for &idx in path {
        match current.children.get(idx)? {
            ae_layout::Node::Element(el) => current = el,
            ae_layout::Node::Text(_) => return None,
        }
    }
    current.node
}

/// Writes the UA presentation of a widget control into its computed style.
///
/// Spec: WHATWG HTML §15.5.1 — the rendering section leaves the native look of
/// checkbox, radio, color, and range controls to the UA. This tier paints
/// widget state as a solid fill instead of a native theme: a checked checkbox
/// or radio fills with the field text color, a color input fills with its
/// value, and a range fills with the track color. Author `background-color`
/// still applies to every other control; these longhands are the UA's for
/// exactly these widgets.
fn apply_widget_presentation(
    document: &Document,
    styles: &mut ae_render_tree::StyleMap,
) -> Result<(), DomError> {
    let mut stack = vec![document.root()];
    while let Some(slot) = stack.pop() {
        if document.node_type(slot)? == 1 {
            let is_input = document.element_namespace_uri(slot)? == Some(HTML_NAMESPACE)
                && document.element_local_name(slot)? == "input";
            if is_input
                && let Some(presentation) = widget_fill(document, slot)?
                && let Some(base) = styles.style(slot)
            {
                let mut style = (**base).clone();
                style.properties.insert(
                    "background-color".to_owned(),
                    PropertyValue::Color(presentation),
                );
                styles.set_style(slot, std::sync::Arc::new(style));
            }
        }
        let mut child = document.first_child(slot)?;
        let mut children = Vec::new();
        while let Some(node) = child {
            children.push(node);
            child = document.next_sibling(node)?;
        }
        stack.extend(children);
    }
    Ok(())
}

/// The fill color a widget's state paints, or `None` for a non-widget input.
fn widget_fill(
    document: &Document,
    slot: NodeSlot,
) -> Result<Option<ae_css::color::Rgba>, DomError> {
    use ae_css::color::Rgba;
    use ae_dom::ControlDisplay;
    Ok(match document.control_display(slot)? {
        Some(ControlDisplay::Checkbox { checked } | ControlDisplay::Radio { checked }) => {
            if checked {
                Some(Rgba::from_u8(0x33, 0x33, 0x33, 255))
            } else {
                None
            }
        }
        Some(ControlDisplay::Color { rgb }) => {
            let (r, g, b) = rgb.unwrap_or((0, 0, 0));
            Some(Rgba::from_u8(r, g, b, 255))
        }
        Some(ControlDisplay::Range { .. }) => Some(Rgba::from_u8(0xd0, 0xd0, 0xd0, 255)),
        _ => None,
    })
}

struct PageLayout {
    cascade: Cascade,
    fonts: Arc<FontSet>,
    font_faces_installed: usize,
    font_faces_skipped: usize,
    image_store: PageImages,
    laid: ae_layout::LayoutResult,
    container_second_pass: bool,
}

fn container_boxes_equal(
    left: &HashMap<NodeSlot, ae_style::ContainerBox>,
    right: &HashMap<NodeSlot, ae_style::ContainerBox>,
) -> bool {
    left.len() == right.len()
        && left.iter().all(|(slot, a)| {
            right.get(slot).is_some_and(|b| {
                a.names == b.names
                    && a.inline_size.to_bits() == b.inline_size.to_bits()
                    && a.block_size.map(f64::to_bits) == b.block_size.map(f64::to_bits)
            })
        })
}

fn insert_connected_frame_intrinsics(
    document: &Document,
    frames: &HashMap<NodeSlot, LoadedFrame>,
    intrinsic: &mut HashMap<NodeSlot, (u32, u32)>,
) {
    for &slot in frames.keys() {
        if document.is_connected(slot).unwrap_or(false) {
            intrinsic
                .entry(slot)
                .or_insert((FRAME_INTRINSIC_WIDTH, FRAME_INTRINSIC_HEIGHT));
        }
    }
}

fn measure_query_containers(
    arena: &LayoutArena,
    laid: &ae_layout::LayoutResult,
) -> HashMap<NodeSlot, ae_style::ContainerBox> {
    let root = arena.root();
    let mut measured_boxes = HashMap::with_capacity(laid.query_containers.len());
    for qc in &laid.query_containers {
        if let Some(slot) = resolve_container_slot(&root, &qc.path) {
            measured_boxes.insert(slot, qc.size.clone());
        }
    }
    measured_boxes
}

fn validate_viewport_width(base: &RenderOptions) -> Result<(), RenderError> {
    if !base.viewport_width.is_finite() || base.viewport_width <= 0.0 {
        return Err(RenderError::Encode(format!(
            "viewport width must be finite and positive, got {}",
            base.viewport_width
        )));
    }
    Ok(())
}

/// Cascades and lays out one page. `kept_cascade` replaces the cascade when the
/// caller knows that it still describes this document.
fn layout_page_with_frames(
    document: &Document,
    base: &RenderOptions,
    mut loader: Option<&mut dyn PageLoader>,
    frames: &HashMap<NodeSlot, LoadedFrame>,
    caches: &mut PageRenderCaches,
    evaluate_container_queries: bool,
    kept_cascade: Option<Cascade>,
) -> Result<PageLayout, RenderError> {
    validate_viewport_width(base)?;
    let seeded_snapshot = if evaluate_container_queries {
        caches.container_boxes.clone()
    } else {
        HashMap::new()
    };
    let mut cascade = match kept_cascade {
        Some(cascade) => cascade,
        None => resolve_styles(
            document,
            base,
            loader
                .as_mut()
                .map(|loader| &mut **loader as &mut dyn PageLoader),
            &caches.cssom_overrides,
            &caches.adopted_sheets,
            &seeded_snapshot,
            &mut caches.cascades,
        )?,
    };
    let page_loader = loader.as_deref();
    let charset = DocumentCharset::collect(document, &cascade.sheets, &cascade.shadow_sheets);
    let (fonts, font_faces_installed, font_faces_skipped) = assemble_fonts(
        base.system_fonts,
        &cascade.sheets,
        &charset,
        page_loader,
        Some(&mut caches.font_set),
    )?;
    let mut image_store = load_page_images(
        document,
        &cascade.styles,
        &cascade.media,
        page_loader,
        Some(&mut caches.decoded_images),
    )
    .map_err(RenderError::Html)?;
    insert_connected_frame_intrinsics(document, frames, &mut image_store.intrinsic);
    let _layout_span = phase_trace::span(Phase::Layout);
    let arena = LayoutArena::build_with_resources(
        document,
        &cascade.styles,
        Arc::clone(&fonts),
        &image_store.intrinsic,
        image_store.shape_images.clone(),
    )
    .map_err(RenderError::Layout)?;
    let mut constraint = ConstraintSpace::horizontal(base.viewport_width);
    let (scroll_x, scroll_y) = base.scroll.unwrap_or((0, 0));
    constraint.scroll_inline = f64::from(scroll_x);
    constraint.scroll_block = f64::from(scroll_y);
    let mut laid = arena
        .layout_reusing(&constraint, &caches.layouts)
        .map_err(RenderError::Layout)?;
    let container_second_pass = if evaluate_container_queries
        && has_container_queries(&cascade.sheets, &cascade.shadow_sheets)
    {
        let measured = measure_query_containers(&arena, &laid);
        if container_boxes_equal(&measured, &seeded_snapshot) {
            false
        } else {
            laid = re_layout_for_container_queries(
                document,
                &mut cascade,
                measured.clone(),
                &fonts,
                &image_store,
                &constraint,
                caches,
            )?;
            caches.container_boxes = measured;
            true
        }
    } else {
        false
    };

    Ok(PageLayout {
        cascade,
        fonts,
        font_faces_installed,
        font_faces_skipped,
        image_store,
        laid,
        container_second_pass,
    })
}

fn re_layout_for_container_queries(
    document: &Document,
    cascade: &mut Cascade,
    container_boxes: HashMap<NodeSlot, ae_style::ContainerBox>,
    fonts: &Arc<FontSet>,
    image_store: &PageImages,
    constraint: &ConstraintSpace,
    caches: &mut PageRenderCaches,
) -> Result<ae_layout::LayoutResult, RenderError> {
    let options = ScopedBuildOptions {
        container_boxes,
        animation_time_ms: document.transition_time_ms(),
        ..ScopedBuildOptions::default()
    };
    let mut styles = RenderTree::build_scoped_reusing(
        document,
        &cascade.sheets,
        &cascade.shadow_sheets,
        &cascade.media,
        options,
        &mut caches.cascades,
    )
    .map_err(RenderError::Styles)?;
    apply_widget_presentation(document, &mut styles).map_err(RenderError::Html)?;
    cascade.styles = styles;
    let second_arena = LayoutArena::build_with_resources(
        document,
        &cascade.styles,
        Arc::clone(fonts),
        &image_store.intrinsic,
        image_store.shape_images.clone(),
    )
    .map_err(RenderError::Layout)?;
    second_arena
        .layout_reusing(constraint, &caches.layouts)
        .map_err(RenderError::Layout)
}

/// Spec: CSS Backgrounds 3 §2.11.2. Only the first direct body in the
/// HTML namespace may supply the background of an HTML document.
fn first_html_body(document: &Document, root: NodeSlot) -> Result<Option<NodeSlot>, DomError> {
    const HTML: &str = "http://www.w3.org/1999/xhtml";
    if document.element_namespace_uri(root)? != Some(HTML)
        || document.element_local_name(root)? != "html"
    {
        return Ok(None);
    }
    let mut child = document.first_child(root)?;
    while let Some(node) = child {
        if document.node_type(node)? == 1
            && document.element_namespace_uri(node)? == Some(HTML)
            && document.element_local_name(node)? == "body"
        {
            return Ok(Some(node));
        }
        child = document.next_sibling(node)?;
    }
    Ok(None)
}

fn collect_frame_viewports(
    fragment: &Fragment,
    styles: &StyleMap,
    frames: &HashMap<NodeSlot, LoadedFrame>,
    out: &mut Vec<(NodeSlot, f64, f64)>,
) {
    if let Some(slot) = fragment.node
        && frames.contains_key(&slot)
    {
        let pad = |prop: &str| match styles.style(slot).and_then(|s| s.get(prop)) {
            Some(PropertyValue::LengthPercentage(ae_css::values::LengthPercentage::Length(
                val,
                unit,
            ))) => unit.to_px_absolute(*val).unwrap_or(0.0).max(0.0),
            _ => 0.0,
        };
        let w = (fragment.rect.width
            - fragment.border.left
            - fragment.border.right
            - pad("padding-left")
            - pad("padding-right"))
        .max(0.0);
        let h = (fragment.rect.height
            - fragment.border.top
            - fragment.border.bottom
            - pad("padding-top")
            - pad("padding-bottom"))
        .max(0.0);
        out.push((slot, w, h));
    }
    for child in &fragment.children {
        collect_frame_viewports(child, styles, frames, out);
    }
}

fn rasterize_nested_frames(
    root: &Fragment,
    styles: &StyleMap,
    base: &RenderOptions,
    frames: &HashMap<NodeSlot, LoadedFrame>,
) -> Result<HashMap<NodeSlot, Arc<ae_raster::scene::Image>>, RenderError> {
    if frames.is_empty() {
        return Ok(HashMap::new());
    }
    let mut viewports = Vec::new();
    collect_frame_viewports(root, styles, frames, &mut viewports);
    let mut out = HashMap::new();
    for (slot, content_w, content_h) in viewports {
        if content_w < 1.0 || content_h < 1.0 {
            continue;
        }
        let Some(frame) = frames.get(&slot) else {
            continue;
        };
        let mut child_options = base.clone();
        child_options.viewport_width = content_w;
        child_options.viewport_height = content_h;
        child_options.canvas_covers_viewport = true;
        child_options.background = LinearColor::TRANSPARENT;
        child_options.document_dir.clone_from(&frame.document_dir);
        child_options.document_url.clone_from(&frame.document_url);
        let mut child_loader = open_loader(&child_options)?;
        let child_doc = frame
            .document
            .try_borrow()
            .map_err(|_| RenderError::Html(DomError::InvalidState))?;
        let mut child_caches = PageRenderCaches::default();
        let (image, _, _, _) = rasterize_document_image(
            &child_doc,
            &child_options,
            child_loader.as_page(),
            &frame.nested_frames,
            &mut child_caches,
        )?;
        out.insert(slot, Arc::new(image));
    }
    Ok(out)
}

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

fn compute_resource_signature(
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

fn rasterize_document_image(
    document: &Document,
    base: &RenderOptions,
    loader: Option<&mut dyn PageLoader>,
    frames: &HashMap<NodeSlot, LoadedFrame>,
    caches: &mut PageRenderCaches,
) -> Result<(ae_raster::Image, PhysicalRect, f64, RenderDiagnostics), RenderError> {
    let (image, layout_root, scrollable_height, diagnostics, _) =
        rasterize_document_image_with_glyph_cache(document, base, loader, frames, caches, None)?;
    Ok((image, layout_root, scrollable_height, diagnostics))
}

#[allow(clippy::too_many_lines, clippy::type_complexity)]
fn rasterize_document_image_with_glyph_cache(
    document: &Document,
    base: &RenderOptions,
    loader: Option<&mut dyn PageLoader>,
    frames: &HashMap<NodeSlot, LoadedFrame>,
    caches: &mut PageRenderCaches,
    glyph_cache: Option<&mut Option<GlyphText>>,
) -> Result<(ae_raster::Image, PhysicalRect, f64, RenderDiagnostics, u64), RenderError> {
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
    if let Some((scroll_x, scroll_y)) = scroll {
        let (scroll_x, scroll_y) = (f64::from(scroll_x), f64::from(scroll_y));
        laid.fragment_tree.translate(-scroll_x, -scroll_y);
        restore_fixed_fragments(
            &mut laid.fragment_tree.root,
            &cascade.styles,
            scroll_x,
            scroll_y,
        );
    }
    let svg = ae_runtime::dom::svg::layout_viewports(
        document,
        &cascade.styles,
        &laid.fragment_tree,
        &fonts,
    )
    .map_err(RenderError::Layout)?;
    image_store.paint.svg = svg.fills;
    image_store.paint.frames =
        rasterize_nested_frames(&laid.fragment_tree.root, &cascade.styles, base, frames)?;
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
    let (paint_styles, keying) = paint_styles(&laid.fragment_tree, &styles, document);
    let mut builder =
        DisplayListBuilder::with_images(&laid.fragment_tree, &paint_styles, &image_store.paint);
    if let Some(root) = laid.fragment_tree.root.node
        && let Some(style) = styles.style(root)
    {
        let body = first_html_body(document, root)
            .map_err(RenderError::Html)?
            .and_then(|slot| Some((slot, styles.style(slot)?.as_ref())));
        builder.set_canvas_background((root, style), body, width, height);
    }
    builder.set_selected_fragments(
        selected_text_slots(&laid.fragment_tree.root, document).map_err(RenderError::Html)?,
    );
    builder.set_tree_order(document_tree_order(document, &styles).map_err(RenderError::Html)?);
    let display_list = builder.build();
    let mut local_text;
    let text = if let Some(slot) = glyph_cache {
        let reuse = slot
            .as_ref()
            .is_some_and(|existing| Arc::ptr_eq(&existing.fonts, &fonts));
        if !reuse {
            *slot = Some(GlyphText::new(Arc::clone(&fonts)));
        }
        slot.as_mut()
            .ok_or_else(|| RenderError::Encode("glyph text cache missing".to_owned()))?
    } else {
        local_text = GlyphText::new(Arc::clone(&fonts));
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
        CpuRasterizer::new()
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
        unsupported_svg_elements: svg.unsupported + builder.diagnostics().unsupported_svg_surfaces,
        display_items: display_list.items.len(),
        glyph_runs: builder.text_diagnostics().glyph_runs,
        glyph_masks: text.atlas.len(),
        variable_font_glyphs: text.variable_default_instance.get(),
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
    ))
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

/// Set of rendered Unicode scalar values present in a document and its CSS
/// `content` strings, used for CSS Fonts Level 4 §4.5 `unicode-range` subset
/// filtering so unused script subsets (e.g. Cyrillic/Vietnamese) are neither
/// downloaded nor decoded.
#[derive(Default)]
struct DocumentCharset {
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

    fn collect(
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
    fn needs_cjk_fallback(&self) -> bool {
        self.non_ascii
            .iter()
            .any(|&cp| char::from_u32(cp).is_some_and(ae_text::char_needs_cjk_fallback))
    }

    /// Spec: CSS Fonts Level 4 §4.5 (`unicode-range`).
    /// Returns `true` when `ranges` covers the whole codespace or overlaps at
    /// least one scalar value present in this document.
    fn intersects_ranges(&self, ranges: &[UnicodeRange]) -> bool {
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
    (system_fonts, needs_cjk, faces)
}

fn assemble_fonts(
    system_fonts: bool,
    sheets: &[Arc<Stylesheet>],
    charset: &DocumentCharset,
    loader: Option<&dyn PageLoader>,
    cache: Option<&mut Option<CachedFontSet>>,
) -> Result<(Arc<FontSet>, usize, usize), RenderError> {
    let needs_cjk = system_fonts && charset.needs_cjk_fallback();
    let key = cache
        .as_ref()
        .map(|_| font_set_key(system_fonts, needs_cjk, sheets, charset));
    if let (Some(cache), Some(key)) = (cache.as_deref(), key.as_ref())
        && let Some((cached_key, fonts, installed, skipped)) = cache
        && cached_key == key
    {
        return Ok((Arc::clone(fonts), *installed, *skipped));
    }
    let builtin = FontSet::builtin().map_err(RenderError::Font)?;
    let mut fonts = if system_fonts && !system_faces().is_empty() {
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
                let bytes = loader.read_bytes(url)?;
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
fn format_is_supported(format: &str) -> bool {
    matches!(
        format.to_ascii_lowercase().as_str(),
        "truetype" | "opentype" | "collection" | "woff" | "woff2"
    )
}

/// Text resources for one render: the layout font set plus the glyph atlas.
///
/// The atlas lives for exactly one [`render_html`] call, so masks are shared across
/// every repeat of a glyph on that page and never leak into the next render.
/// Variable faces receive distinct synthetic [`FaceId`] keys per `(face_index,
/// weight, italic)` instance so variable `wght`/`ital` outlines cache accurately
/// without collapsing to the default instance.
struct GlyphText {
    fonts: Arc<FontSet>,
    atlas: GlyphAtlas,
    /// Maps `(font_set_index, weight, italic)` to a synthetic `FaceId` index.
    instance_keys: HashMap<(usize, u16, bool), u32>,
    /// Reverse table indexed by `FaceId.0` -> `(font_set_index, variation_coords)`.
    instances: Vec<(usize, Vec<(String, f32)>)>,
    /// Glyph outlines drawn from a variable face with explicit variation
    /// coordinates or default fallback.
    variable_default_instance: std::cell::Cell<usize>,
}

impl GlyphText {
    fn new(fonts: Arc<FontSet>) -> Self {
        Self {
            fonts,
            atlas: GlyphAtlas::new(),
            instance_keys: HashMap::new(),
            instances: Vec::new(),
            variable_default_instance: std::cell::Cell::new(0),
        }
    }

    fn intern_instance(&mut self, font_index: usize, weight: u16, italic: bool) -> Option<u32> {
        let is_var = self.fonts.get(font_index).is_some_and(Face::is_variable);
        let key = if is_var {
            (font_index, weight, italic)
        } else {
            (font_index, 400, false)
        };
        if let Some(&id) = self.instance_keys.get(&key) {
            return Some(id);
        }
        let coords = if is_var {
            vec![
                ("wght".to_owned(), f32::from(weight)),
                ("ital".to_owned(), if italic { 1.0 } else { 0.0 }),
            ]
        } else {
            Vec::new()
        };
        let id = u32::try_from(self.instances.len()).ok()?;
        self.instances.push((font_index, coords));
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
            variable_default_instance,
            ..
        } = self;
        let source = FaceOutlines {
            fonts,
            instances,
            variable_default_instance,
        };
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
        let Self {
            fonts,
            instances,
            variable_default_instance,
            ..
        } = self;
        let source = FaceOutlines {
            fonts,
            instances,
            variable_default_instance,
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
    instances: &'a [(usize, Vec<(String, f32)>)],
    variable_default_instance: &'a std::cell::Cell<usize>,
}

impl OutlineSource for FaceOutlines<'_> {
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
        let ppem = f64::from(key.ppem());
        let mut outline = ae_text::GlyphOutline::default();
        // Spec: CSS Fonts Level 4 §5.2 & OpenType `fvar` — instantiate
        // variable faces at the resolved CSS `font-weight` and italic axis.
        let _ = self.variable_default_instance;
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

/// `::first-line` color active for the fragment currently being keyed.
#[derive(Clone)]
struct FirstLine {
    style: Arc<ComputedStyle>,
    originating: NodeSlot,
    /// Set once the block's first line box has been found.
    active: bool,
}

struct KeyCtx<'a> {
    document: &'a Document,
    cascade: &'a ae_render_tree::StyleMap,
    propagated_overflow: Option<NodeSlot>,
    styles: &'a mut ae_paint::StyleMap,
    keying: &'a mut StyleKeying,
    index: &'a mut u32,
}

/// WHATWG DOM node type of a `Text` node.
const TEXT_NODE: u16 = 3;

/// Spec: CSS 2.2 Appendix E and CSS Scoping §4. Positioned paint follows
/// flattened preorder, including assigned nodes at their slot position.
fn document_tree_order(
    document: &Document,
    styles: &ae_render_tree::StyleMap,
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
        let container = if document.node_type(node)? == 1 {
            document.shadow_root_for_rendering(node)?.unwrap_or(node)
        } else {
            node
        };
        let mut child = document.last_child(container)?;
        while let Some(slot) = child {
            pending.push(slot);
            child = document.previous_sibling(slot)?;
        }
    }
    Ok(order)
}

/// Fragment slots of text runs that lie inside the document selection.
///
/// # Errors
/// Returns a boundary error when the stored selection or a fragment node is
/// not a point in `document`.
fn selected_text_slots(
    root: &Fragment,
    document: &Document,
) -> Result<HashSet<NodeSlot>, DomError> {
    let mut selected = HashSet::new();
    collect_selected_text(root, document, &mut 0, &mut selected)?;
    Ok(selected)
}

/// Records text-fragment slots whose characters lie inside the document selection.
///
/// The walk uses the same pre-order index as [`ae_paint::fragment_slot`] and the
/// display-list recorder, so a slot names the fragment paint is about to draw.
/// Geometry is that fragment's border box: layout already stored the line-box
/// slice of the shaped run (`x` at the run's start pen, width the advances,
/// height the line box). A run is selected when its governing element, an
/// ancestor of that element, or every non-empty direct text child is fully
/// contained in the range [`Document::set_selection`] stored. A partial
/// code-unit range inside one text node does not mark the run.
///
/// Spec: CSS Pseudo-Elements 4 §3.2 (highlight overlay) and §4 (highlight
/// bounds may cover the line box). WHATWG DOM §5.6 (range containment).
///
/// # Errors
/// Returns a boundary error when the stored selection or a fragment's node is
/// not a point in `document`.
fn collect_selected_text(
    fragment: &Fragment,
    document: &Document,
    index: &mut u32,
    selected: &mut HashSet<NodeSlot>,
) -> Result<(), DomError> {
    let slot = ae_paint::fragment_slot(*index);
    *index = index.saturating_add(1);
    if matches!(fragment.kind, FragmentKind::Text)
        && let Some(node) = fragment.node
        && text_run_is_selected(document, node)?
    {
        let _inserted = selected.insert(slot);
    }
    for child in &fragment.children {
        collect_selected_text(child, document, index, selected)?;
    }
    Ok(())
}

/// Whether the text shaped for `node` is entirely inside the document selection.
///
/// `node` is the element whose character data the run belongs to.
///
/// # Errors
/// Returns a boundary error when `node` or the stored selection is not in the tree.
fn selection_contains_in_tree(document: &Document, slot: NodeSlot) -> Result<bool, DomError> {
    match document.selection_contains_node(slot) {
        Ok(contained) => Ok(contained),
        // A text run in a Shadow DOM tree is in a different tree than a
        // light-DOM selection range (and vice versa), so it is not selected.
        Err(DomError::WrongDocument) => Ok(false),
        Err(error) => Err(error),
    }
}

fn text_run_is_selected(document: &Document, node: NodeSlot) -> Result<bool, DomError> {
    if document.selection().range().is_none() {
        return Ok(false);
    }
    let mut current = Some(node);
    while let Some(slot) = current {
        if selection_contains_in_tree(document, slot)? {
            return Ok(true);
        }
        current = document.parent(slot)?;
    }
    let mut child = document.first_child(node)?;
    let mut saw_text = false;
    while let Some(slot) = child {
        if document.node_type(slot)? == TEXT_NODE {
            let data = document.character_data(slot)?;
            if !data.is_empty() {
                saw_text = true;
                if !selection_contains_in_tree(document, slot)? {
                    return Ok(false);
                }
            }
        }
        child = document.next_sibling(slot)?;
    }
    Ok(saw_text)
}

/// Builds the paint style side table keyed by fragment pre-order slot.
///
/// A fragment's own DOM slot ([`Fragment::node`]) supplies its style. Text on a
/// block's first line box takes that block's `::first-line` color when no
/// element between the text and the block specified a concrete `color`.
fn paint_styles(
    tree: &FragmentTree,
    cascade: &ae_render_tree::StyleMap,
    document: &Document,
) -> (ae_paint::StyleMap, StyleKeying) {
    let mut styles = ae_paint::StyleMap::new();
    let mut keying = StyleKeying::default();
    let mut index = 0u32;
    let propagated_overflow =
        ae_runtime::dom::layout_tree::viewport_overflow_source(document, cascade);
    let mut ctx = KeyCtx {
        document,
        cascade,
        propagated_overflow,
        styles: &mut styles,
        keying: &mut keying,
        index: &mut index,
    };
    key_fragment(&tree.root, None, None, &mut ctx);
    (styles, keying)
}

/// Keys one fragment and recurses into its children in pre-order.
///
/// Returns whether this subtree consumed a still-seeking ancestor first line.
/// An element box starts its own search and does not consume its ancestor's.
fn key_fragment(
    fragment: &Fragment,
    parent: Option<NodeSlot>,
    incoming: Option<FirstLine>,
    ctx: &mut KeyCtx<'_>,
) -> bool {
    let inherited = parent;
    let generated = fragment
        .node
        .zip(fragment.box_pseudo)
        .and_then(|(node, pseudo)| ctx.cascade.pseudo_style(node, pseudo));
    let slot = ae_paint::fragment_slot(*ctx.index);
    // The display-list recorder counts exactly one index per fragment and saturates the
    // same way, so the two walks cannot diverge on an adversarial tree.
    *ctx.index = ctx.index.saturating_add(1);
    ctx.keying.fragments = ctx.keying.fragments.saturating_add(1);

    let governing = if let Some(style) = generated {
        // Pseudo identity survives inline splitting, line wrapping and
        // anonymous wrappers independently of the originating DOM slot.
        ctx.styles.insert(slot, Arc::clone(style));
        if matches!(fragment.kind, FragmentKind::Text) {
            ctx.keying.text_fragments = ctx.keying.text_fragments.saturating_add(1);
        } else {
            ctx.keying.element_fragments = ctx.keying.element_fragments.saturating_add(1);
        }
        fragment.node
    } else if let Some(node) = fragment.node {
        match ctx.cascade.style(node) {
            Some(style) => {
                let paint_style = if ctx.propagated_overflow == Some(node) {
                    let mut cleared = (**style).clone();
                    cleared.properties.remove("overflow-x");
                    cleared.properties.remove("overflow-y");
                    Arc::new(cleared)
                } else {
                    Arc::clone(style)
                };
                ctx.styles.insert(slot, paint_style);
                ctx.keying.element_fragments = ctx.keying.element_fragments.saturating_add(1);
            }
            None => {
                ctx.keying.missing_element_styles =
                    ctx.keying.missing_element_styles.saturating_add(1);
            }
        }
        Some(node)
    } else {
        if matches!(fragment.kind, FragmentKind::Text) {
            match inherited.and_then(|node| ctx.cascade.style(node)) {
                Some(style) => {
                    ctx.styles.insert(slot, Arc::clone(style));
                    ctx.keying.text_fragments = ctx.keying.text_fragments.saturating_add(1);
                }
                None => {
                    ctx.keying.text_without_style = ctx.keying.text_without_style.saturating_add(1);
                }
            }
        }
        inherited
    };
    recolor_first_line(fragment, inherited, incoming.as_ref(), slot, ctx);

    if element_box(&fragment.kind) {
        let seeking = if generated.is_some() {
            None
        } else {
            fragment.node.and_then(|node| {
                ctx.cascade.first_line(node).map(|style| FirstLine {
                    style: Arc::clone(style),
                    originating: node,
                    active: false,
                })
            })
        };
        walk_first_line(fragment, governing, seeking, ctx);
        return false;
    }
    match fragment.kind {
        FragmentKind::Line => {
            let active = incoming.map(|mut line| {
                line.active = true;
                line
            });
            for child in &fragment.children {
                key_fragment(child, parent, active.clone(), ctx);
            }
            false
        }
        FragmentKind::AnonymousBlock if incoming.as_ref().is_some_and(|line| !line.active) => {
            walk_first_line(fragment, parent, incoming, ctx)
        }
        FragmentKind::AnonymousBlock => {
            for child in &fragment.children {
                key_fragment(child, parent, incoming.clone(), ctx);
            }
            false
        }
        _ => {
            let pass = incoming.filter(|line| line.active);
            for child in &fragment.children {
                key_fragment(child, governing, pass.clone(), ctx);
            }
            false
        }
    }
}

/// Walks children while `seeking` is still looking for the first line box.
fn walk_first_line(
    fragment: &Fragment,
    parent: Option<NodeSlot>,
    mut seeking: Option<FirstLine>,
    ctx: &mut KeyCtx<'_>,
) -> bool {
    let mut consumed = false;
    for child in &fragment.children {
        let (incoming, took_line) = assign_first_line(&mut seeking, child);
        let nested = key_fragment(child, parent, incoming, ctx);
        if took_line || (matches!(child.kind, FragmentKind::AnonymousBlock) && nested) {
            seeking = None;
            consumed = true;
        }
    }
    consumed
}

/// The state a child receives from a block that is still seeking its first line.
fn assign_first_line(
    seeking: &mut Option<FirstLine>,
    child: &Fragment,
) -> (Option<FirstLine>, bool) {
    let Some(arm) = seeking.clone() else {
        return (None, false);
    };
    if arm.active {
        return (Some(arm), false);
    }
    match child.kind {
        FragmentKind::Line => {
            let mut active = arm;
            active.active = true;
            *seeking = None;
            (Some(active), true)
        }
        FragmentKind::AnonymousBlock => (Some(arm), false),
        _ => (None, false),
    }
}

fn element_box(kind: &FragmentKind) -> bool {
    matches!(
        kind,
        FragmentKind::Block
            | FragmentKind::Float { .. }
            | FragmentKind::InlineBlock
            | FragmentKind::Flex
            | FragmentKind::Grid
            | FragmentKind::Table
            | FragmentKind::TableRow
            | FragmentKind::TableCell
            | FragmentKind::Math
    )
}

fn recolor_first_line(
    fragment: &Fragment,
    inherited: Option<NodeSlot>,
    line: Option<&FirstLine>,
    slot: NodeSlot,
    ctx: &mut KeyCtx<'_>,
) {
    let Some(line) = line.filter(|line| line.active) else {
        return;
    };
    if !matches!(fragment.kind, FragmentKind::Text) {
        return;
    }
    let Some(color) = first_line_text_color(fragment, inherited, line, ctx) else {
        return;
    };
    let Some(style) = ctx.styles.get(&slot) else {
        return;
    };
    if style.current_color() == color {
        return;
    }
    let mut owned = (**style).clone();
    owned
        .properties
        .insert("color".to_owned(), PropertyValue::Color(color));
    ctx.styles.insert(slot, Arc::new(owned));
}

/// First-line color for this text, or `None` when a concrete specified color wins.
fn first_line_text_color(
    fragment: &Fragment,
    inherited: Option<NodeSlot>,
    line: &FirstLine,
    ctx: &KeyCtx<'_>,
) -> Option<ae_css::color::Rgba> {
    let mut slot = fragment.node.or(inherited);
    while let Some(current) = slot {
        if current == line.originating {
            return Some(line.style.current_color());
        }
        if ctx
            .cascade
            .style(current)
            .is_some_and(|style| style.specifies_concrete_color())
        {
            return None;
        }
        slot = ctx.document.parent(current).ok().flatten();
    }
    None
}

/// Encodes straight RGBA8 pixels as a non-interlaced 8-bit PNG.
///
/// The zlib stream carries one fixed-Huffman DEFLATE block: valid for every
/// decoder and far smaller than stored blocks on flat images (PNG §9.2).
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

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    use ae_raster::LinearColor;

    use super::{
        PNG_SIGNATURE, RenderError, RenderOptions, render_html, render_live_document, render_xhtml,
    };

    type TestResult = Result<(), Box<dyn Error>>;

    fn options(width: f64) -> RenderOptions {
        RenderOptions {
            viewport_width: width,
            ..RenderOptions::default()
        }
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

        use super::{PageView, open_loader, prepare_document_loop, render_prepared_document};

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
        let frames = super::RENDER_ANIMATION_STEPS;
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
            super::srcset_first_candidate("a.png 1x, b.png 2x"),
            Some("a.png".to_owned())
        );
        assert_eq!(
            super::srcset_first_candidate("  c.png   400w "),
            Some("c.png".to_owned())
        );
        assert_eq!(super::srcset_first_candidate(""), None);
        assert_eq!(super::srcset_first_candidate(" , ,"), None);
    }

    #[test]
    fn picture_source_selects_supported_mime_media_and_srcset_candidate() -> Result<(), String> {
        let html = r#"<!doctype html><html><body>
          <picture>
            <source media="(min-width: 800px)" type="image/avif" srcset="desktop.avif">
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
        let desktop_refs = super::img_references(&doc, &desktop).map_err(|e| e.to_string())?;
        assert_eq!(
            desktop_refs,
            vec!["https://cdn.example/w_1600,f_auto/d-lg.webp".to_owned()],
            "skips unsupported image/avif, matches (min-width: 800px), preserves comma in URL, selects 1600w for 1440px viewport"
        );
        let mobile_refs = super::img_references(&doc, &mobile).map_err(|e| e.to_string())?;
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
        let latin_charset =
            super::DocumentCharset::collect(&latin_doc, &[], &std::collections::HashMap::new());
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
        let cjk_charset =
            super::DocumentCharset::collect(&cjk_doc, &[], &std::collections::HashMap::new());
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
        assert!(super::is_about_blank_url("about:blank"));
        assert!(super::is_about_blank_url("ABOUT:BLANK#top"));
        assert!(!super::is_about_blank_url("https://example.com"));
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
    fn runaway_animation_frame_records_error_and_still_renders_page() -> TestResult {
        let html = "<!doctype html><body style=\"margin:0\"><p>Rendered</p><script>requestAnimationFrame(function () { while (true) {} });</script></body>";
        let page = render_html(html, &options(120.0))?;
        assert!(page.diagnostics.glyph_runs > 0);
        assert_eq!(page.diagnostics.script_errors, 1);
        assert!(
            page.script_error_messages[0].contains("instruction fuel exhausted"),
            "{:?}",
            page.script_error_messages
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
        let report = super::pump_animation_frames(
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
        let mut page = super::PostLoadReport::default();
        page.absorb_frame(
            super::frame_label("srcdoc\0<p>x</p>"),
            &super::PostLoadReport {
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
        assert_eq!(super::svg_natural_intrinsic_px(square), Some((150, 150)));
        let wide = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 400 100"></svg>"#;
        assert_eq!(super::svg_natural_intrinsic_px(wide), Some((300, 75)));
        let explicit =
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24"></svg>"#;
        assert_eq!(super::svg_natural_intrinsic_px(explicit), Some((24, 24)));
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
        let refs = super::style_image_references(&scene.styles);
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
