//! Interactive headed browser session over [`ae_embed::sdk`], [`ae_kernel`],
//! [`ae_compositor`], [`ae_a11y`], and [`ae_dom`].

mod a11y;
mod broker;
mod geometry;
mod input_edit;
mod replay;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::ViewportRenderer;
use ae_base::{FrameId, NodeSlot, ProcessId, StoragePartitionId};
use ae_compositor::{
    CompositorError, ContentRect, FRAME_CENTER_RGBA, FrameSchedule, TILE_EDGE_PX, TileGrid,
    pixel_offset, present_one_frame,
};
use ae_dom::{Document, DomError};
use ae_embed::sdk::{
    Engine, EngineConfig, HostSurface, NavigationDecision, NavigationEvent, PartitionSpec,
    StoragePartition, ViewDelegate, WebView,
};
use ae_embed::{DocumentView, EmbedError};
use ae_js_vm::{DomHostError, HostMouseEvent};
use ae_kernel::{
    BfcachePolicy, ChildFrame, DocumentSnapshot, FocusTarget, FrameBox, HistoryError, HistoryEvent,
    HistoryOutcome, IsolatedSession, IsolationMode, KernelError, NavigateDisposition,
    SessionHistory, StaleReason,
};
use ae_net::Headers;
use ae_net::NetworkPartitionKey;
use ae_net::cache::{CacheDecision, CacheEntry};
use ae_net::cookies::{CookieRequest, parse_set_cookie};
use ae_shell_headless::net_loader::SharedSubresourceCache;
use ae_shell_headless::render::{
    LiveRenderCache, RenderOptions, layout_live_document, resolve_live_document_styles,
};
use ae_url::Url;

pub use geometry::{
    A11yBounds, ClickNavigation, ClickOutcome, DomHit, FrameRaster, FrameRenderReceipt,
    StitchedA11yNode,
};
pub use input_edit::CaretMove;
pub use replay::{
    A11yLandmarkSummary, CHILD_OOPIF_HTML, CHILD_OOPIF_RECOVERED_HTML, CHILD_OOPIF_URL,
    HitTargetSummary, InteractionDigest, InteractionStep, InteractionTelemetry, InteractionTrace,
    IsolationVerdicts, MemorySnapshot, ROOT_PAGE_HTML, ROOT_PAGE_URL, SECOND_SITE_HTML,
    SECOND_SITE_URL, replay_canonical_journey,
};

const TARGET_REFRESH_HZ: u32 = 120;
const DEFAULT_VIEWPORT_W: u32 = 1024;
const DEFAULT_VIEWPORT_H: u32 = 768;
/// Device scale the child renders at until a window states its own.
const DEFAULT_DEVICE_SCALE: f64 = 1.0;

/// Device extent for a CSS viewport at `scale`, saturating on overflow.
fn kernel_extent(viewport: (u32, u32), scale: f64) -> ae_kernel::Extent {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        DEFAULT_DEVICE_SCALE
    };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let milli = (scale * 1000.0).round() as u32;
    ae_kernel::Extent::new(
        device_axis(viewport.0, scale),
        device_axis(viewport.1, scale),
        milli.max(1),
    )
}

/// One device axis: `points * scale`, saturating instead of wrapping.
fn device_axis(points: u32, scale: f64) -> u32 {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let scaled = (f64::from(points) * scale)
        .round()
        .clamp(1.0, f64::from(u32::MAX)) as u32;
    scaled.max(1)
}

/// Opens the kernel trace: at `AUX_TRACE_JSONL` with the host trace when the
/// caller asked for one, otherwise in the temp directory, one file per session.
fn open_kernel_trace() -> ae_kernel::Trace {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let ordinal = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // Two writers sharing one file interleave partial lines, so the kernel
    // stream gets a sibling file when the host trace is redirected.
    let path = match std::env::var_os("AUX_TRACE_JSONL") {
        Some(path) => PathBuf::from(path).with_extension("kernel.jsonl"),
        None => std::env::temp_dir().join(format!(
            "ae-shell-kernel-{}-{ordinal}.jsonl",
            std::process::id()
        )),
    };
    ae_kernel::Trace::create(&path, "shell", "window").unwrap_or_else(|_| unreachable_trace())
}

/// Fallback trace when the file cannot be opened.
fn unreachable_trace() -> ae_kernel::Trace {
    ae_kernel::Trace::create(
        &std::env::temp_dir().join("ae-shell-kernel-unopenable.jsonl"),
        "shell",
        "window",
    )
    .unwrap_or_else(|_| {
        ae_kernel::Trace::create(
            &std::env::temp_dir().join("ae-shell-kernel.jsonl"),
            "shell",
            "window",
        )
        .unwrap_or_else(|_| unreachable!("temp dir must be writable"))
    })
}

/// Outcome of one scheduled browser tick (`InteractiveBrowser::tick_scheduled`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TickOutcome {
    /// Whether any JavaScript timer or `requestAnimationFrame` callback executed.
    pub callbacks_ran: bool,
    /// Whether observable DOM, inline style, focus, selection, scroll, or
    /// `<canvas>` state changed as a result of the tick.
    pub dom_mutated: bool,
    /// Whether any frame still has active DOM-tracked transitions or
    /// unfinished CSS animations.
    pub has_active_dom_animations: bool,
}

/// How the interactive session launches isolated renderer endpoints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessLauncher {
    /// Spawns real OS-sandboxed `ae-renderer` child processes via [`ae_sandbox`].
    SandboxedRenderer(PathBuf),
}

impl ProcessLauncher {
    /// Canonical receipt label recorded in [`InteractionTrace`].
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::SandboxedRenderer(_) => "sandboxed-renderer",
        }
    }
}

/// Errors produced by an [`InteractiveBrowser`] session.
#[derive(Debug)]
pub enum InteractionError {
    /// Kernel process, frame tree, or storage partition failure.
    Kernel(KernelError),
    /// Session history or `BFCache` failure.
    History(HistoryError),
    /// Embedder realm or CDP evaluation failure.
    Embed(EmbedError),
    /// DOM tree, focus, form, or selection failure.
    Dom(DomError),
    /// Compositor tile or schedule failure.
    Compositor(CompositorError),
    /// Layout, paint, or rasterization failure.
    Render(String),
    /// Network fetch, URL, or local file failure during navigation.
    Network(String),
    /// Invariant or lookup failure during an interactive action.
    InvalidState(String),
}

impl fmt::Display for InteractionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Kernel(err) => write!(f, "kernel error: {err}"),
            Self::History(err) => write!(f, "history error: {err:?}"),
            Self::Embed(err) => write!(f, "embed error: {err}"),
            Self::Dom(err) => write!(f, "dom error: {err}"),
            Self::Compositor(err) => write!(f, "compositor error: {err}"),
            Self::Render(msg) => write!(f, "render error: {msg}"),
            Self::Network(msg) => write!(f, "network error: {msg}"),
            Self::InvalidState(msg) => write!(f, "interaction state error: {msg}"),
        }
    }
}

impl std::error::Error for InteractionError {}

impl From<KernelError> for InteractionError {
    fn from(err: KernelError) -> Self {
        Self::Kernel(err)
    }
}

impl From<HistoryError> for InteractionError {
    fn from(err: HistoryError) -> Self {
        Self::History(err)
    }
}

impl From<EmbedError> for InteractionError {
    fn from(err: EmbedError) -> Self {
        Self::Embed(err)
    }
}

impl From<DomError> for InteractionError {
    fn from(err: DomError) -> Self {
        Self::Dom(err)
    }
}

impl From<CompositorError> for InteractionError {
    fn from(err: CompositorError) -> Self {
        Self::Compositor(err)
    }
}

/// Result of a pointer-down event inside the page viewport.
#[derive(Debug, Clone, PartialEq)]
pub struct PointerDownOutcome {
    /// Element hit under the pointer.
    pub hit: DomHit,
    /// Whether `mousedown` was not cancelled by `preventDefault()`.
    pub default_allowed: bool,
    /// Whether text selection or focus visually changed.
    pub selection_changed: bool,
}

/// Result of moving or dragging the pointer across the page viewport.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HoverOutcome {
    /// Whether the child reported an observable change.
    pub applied: bool,
    /// Whether the CSS `:hover` element changed.
    pub hover_changed: bool,
    /// Resolved link URL currently under the pointer, if any.
    pub hovered_link: Option<String>,
    /// Whether drag text selection changed.
    pub selection_changed: bool,
}

/// Result of a clipboard copy or cut attempt in the active document.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ClipboardCopyOutcome {
    /// Extracted text safe to place on the clipboard (empty when blocked).
    pub text: String,
    /// Whether copying/cutting was blocked because the target is a secure field.
    pub blocked_secure: bool,
}

#[derive(Debug, Clone)]
struct PointerDownState {
    frame_id: FrameId,
    element: Option<NodeSlot>,
    text_anchor: Option<(NodeSlot, u32)>,
    root_x: f32,
    root_y: f32,
    dragged: bool,
    before_loc: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct HistoryEntryViewState {
    scroll_x: i32,
    scroll_y: i32,
    focused_id: Option<String>,
    focused_stop_index: Option<usize>,
}

/// Result of selecting and copying text inside a frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionOutcome {
    /// Frame where selection occurred.
    pub frame_id: FrameId,
    /// Extracted range string (`Document::extract_selection`).
    pub selected_text: String,
    /// Document clipboard payload (`Document::copy_selection`).
    pub copied_text: String,
    /// Highlighted text fragments recorded in the live paint display list.
    pub highlighted_fragments: usize,
}

/// Proof of cross-site cookie jar and HTTP cache isolation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PartitionIsolationReceipt {
    /// Cookies visible to the root top-level site jar.
    pub root_site_cookies: usize,
    /// Root cookies leaked into the cross-site top-level jar (must be `0`).
    pub cross_site_visible_root_cookies: usize,
    /// Whether writing a cross-site network key into the root jar was rejected.
    pub cross_jar_write_rejected: bool,
    /// Whether the root jar served its own cached response while missing for cross-origin subframes.
    pub cache_double_keyed: bool,
}

/// Proof of child renderer crash and in-place recovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrashRecoveryReceipt {
    /// Frame whose renderer crashed.
    pub frame_id: FrameId,
    /// Terminated process id.
    pub crashed_pid: ProcessId,
    /// Fresh replacement process id (`replacement_pid != crashed_pid`).
    pub replacement_pid: ProcessId,
    /// Surviving root process id (`surviving_root_pid != replacement_pid`).
    pub surviving_root_pid: ProcessId,
    /// Whether pinging `crashed_pid` failed closed after termination.
    pub crashed_ping_failed: bool,
    /// Whether pinging both `surviving_root_pid` and `replacement_pid` succeeded.
    pub survivors_responsive: bool,
    /// Crash notifications observed by [`ViewDelegate::on_crash`].
    pub delegate_crash_reports: Vec<String>,
}

#[derive(Debug, Default)]
struct RecordingDelegate {
    navigations: Arc<Mutex<Vec<String>>>,
    crashes: Arc<Mutex<Vec<String>>>,
}

impl RecordingDelegate {
    fn shared(navigations: &Arc<Mutex<Vec<String>>>, crashes: &Arc<Mutex<Vec<String>>>) -> Self {
        Self {
            navigations: Arc::clone(navigations),
            crashes: Arc::clone(crashes),
        }
    }
}

impl ViewDelegate for RecordingDelegate {
    fn on_navigation(&self, event: &NavigationEvent) -> NavigationDecision {
        if let Ok(mut guard) = self.navigations.lock() {
            guard.push(event.url.clone());
        }
        NavigationDecision::Allow
    }

    fn on_crash(&self, info: &str) {
        if let Ok(mut guard) = self.crashes.lock() {
            guard.push(info.to_owned());
        }
    }
}

const MAX_SCRIPT_CACHE_ENTRIES: usize = 96;
const MAX_SCRIPT_CACHE_BYTES: usize = 16 * 1024 * 1024;
const MAX_SCRIPT_PREFETCH_WORKERS: usize = 8;

/// Bounded per-tab external script cache keyed by resolved HTTP(S) URL.
///
/// Scoped to a single [`InteractiveBrowser`] (and its [`StoragePartition`]) so
/// cached script bodies never cross storage partitions while avoiding redundant
/// TLS round-trips across same-site navigations.
#[derive(Debug, Default, Clone)]
struct ScriptCache {
    inner: Arc<Mutex<ScriptCacheInner>>,
}

#[derive(Debug, Clone)]
enum CachedScript {
    Hit(String),
    Refused,
}

#[derive(Debug, Default)]
struct ScriptCacheInner {
    entries: HashMap<String, CachedScript>,
    total_bytes: usize,
}

impl ScriptCache {
    fn get(&self, url: &str) -> Option<CachedScript> {
        self.inner.lock().ok()?.entries.get(url).cloned()
    }

    fn insert(&self, url: String, body: Option<String>) {
        let Ok(mut guard) = self.inner.lock() else {
            return;
        };
        if guard.entries.contains_key(&url) {
            return;
        }
        let body_bytes = body.as_ref().map_or(0, String::len);
        if body_bytes > MAX_SCRIPT_CACHE_BYTES / 2 {
            return;
        }
        if guard.entries.len() >= MAX_SCRIPT_CACHE_ENTRIES
            || guard.total_bytes.saturating_add(body_bytes) > MAX_SCRIPT_CACHE_BYTES
        {
            guard.entries.clear();
            guard.total_bytes = 0;
        }
        guard.total_bytes = guard.total_bytes.saturating_add(body_bytes);
        let entry = body.map_or(CachedScript::Refused, CachedScript::Hit);
        guard.entries.insert(url, entry);
    }
}

struct CachedLayout {
    viewport: (u32, u32),
    laid: Arc<geometry::LaidDocument>,
}

impl fmt::Debug for CachedLayout {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CachedLayout")
            .field("viewport", &self.viewport)
            .finish_non_exhaustive()
    }
}

/// Where the pixels of a presented frame came from.
///
/// The reference host is mid-extraction: presentation runs on the isolated path
/// (`ChildFrame`), while the questions M1 has not moved over IPC — evaluation,
/// hit testing, geometry probes, find-in-page, focusables, visible text — still
/// answer from the in-process `WebView`, which is therefore a `ShadowRaster`
/// source for pixels only when a child frame does not exist yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagnosticsSource {
    /// Pixels produced by the sandboxed child renderer.
    ChildFrame,
    /// Pixels rasterized in the host from the shadow document.
    ShadowRaster,
}

impl DiagnosticsSource {
    /// The label the trace and receipt print.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::ChildFrame => "child",
            Self::ShadowRaster => "shadow",
        }
    }
}

/// What a pending child request asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingKind {
    /// A document load.
    Load,
    /// An expression evaluation.
    Eval,
    /// A pointer hit test.
    HitTest,
    /// Focus stops.
    Focusables,
    /// Rendered text.
    VisibleText,
    /// Accessibility tree with bounds.
    A11y,
    /// Pointer input.
    Pointer,
    /// Key input.
    Key,
    /// IME composition.
    Ime,
    /// A scroll.
    Scroll,
}

impl PendingKind {
    /// Label for the trace and counters.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Load => "load",
            Self::Eval => "eval",
            Self::HitTest => "hit_test",
            Self::Focusables => "focusables",
            Self::VisibleText => "visible_text",
            Self::A11y => "accessibility",
            Self::Pointer => "pointer",
            Self::Key => "key",
            Self::Ime => "ime",
            Self::Scroll => "scroll",
        }
    }

    /// Whether a stale refusal is worth re-submitting once.
    const fn retries_when_stale(self) -> bool {
        matches!(
            self,
            Self::HitTest | Self::Focusables | Self::VisibleText | Self::A11y | Self::Eval
        )
    }
}

/// One in-flight child request the host keeps so it can be polled, retried or
/// cancelled. The frame is already known, so fire-and-forget input keeps no id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PendingRequest {
    /// Frame the request was issued for.
    pub frame: FrameId,
    /// What it asked for.
    pub kind: PendingKind,
    /// Document the request was issued for.
    pub document: u64,
    /// Surface generation the request was issued under.
    pub generation: u64,
    /// Times it has already been re-submitted after a stale refusal.
    pub retries: u8,
}

/// What one poll delivered, for the event loop to apply.
#[derive(Debug)]
pub struct PolledOutcome {
    /// Request the answer belongs to.
    pub id: ae_kernel::RequestId,
    /// Frame it was issued for.
    pub frame: FrameId,
    /// What was asked.
    pub kind: PendingKind,
    /// The child's answer, or why it did not answer.
    pub result: Result<ae_kernel::Outcome, String>,
}

/// Pixels one child produced, tied to the document and surface generation they
/// answer, so a frame that outlived its document or binding is not shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildFramePixels {
    /// Owning frame.
    pub frame_id: FrameId,
    /// Host document the frame was produced for.
    pub document: u64,
    /// Host surface generation the frame was produced for (raw value).
    pub generation: u64,
    /// Device pixel width.
    pub width: u32,
    /// Device pixel height.
    pub height: u32,
    /// Tightly packed RGBA8 pixels.
    pub pixels: Vec<u8>,
    /// Pixels differing from white.
    pub non_background_pixels: usize,
    /// Real OS pid of the producing child.
    pub os_process_id: Option<u32>,
    /// Child frame sequence.
    pub sequence: u64,
    /// Scroll offset the child produced this frame at.
    pub scroll: (i32, i32),
}

impl ChildFramePixels {
    /// Whether the pixels still answer `document` on `generation` at `scroll`.
    #[must_use]
    pub fn answers(&self, document: u64, generation: u64, scroll: (i32, i32)) -> bool {
        self.document == document && self.generation == generation && self.scroll == scroll
    }

    /// Monte Carlo-free non-white pixel count over an RGBA buffer.
    #[must_use]
    pub fn count_non_background(pixels: &[u8]) -> usize {
        pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|pixel| pixel[0] != 255 || pixel[1] != 255 || pixel[2] != 255)
            .count()
    }
}

#[derive(Debug)]
struct FrameRuntime {
    url: String,
    /// Serialized document the child re-renders after a crash or resize.
    html: String,
    /// Shadow document: queries, focus, hit testing. Never the shown pixels
    /// while a child frame exists.
    view: WebView,
    viewport_width: u32,
    viewport_height: u32,
    focus_map: Vec<(u32, String)>,
    last_render: Option<FrameRenderReceipt>,
    cached_layout: RefCell<Option<CachedLayout>>,
    /// Latest child-produced pixels for the current document and generation.
    child_frame: Option<ChildFramePixels>,
    /// Real OS pid of the child owning this frame.
    renderer_os_pid: Option<u32>,
    /// Document the dead child last produced, while its frames are still being
    /// refused. Cleared by the next successful load.
    dead_document: Option<u64>,
}

/// Locates the built `ae-renderer` binary next to or above the current executable.
///
/// # Errors
/// Returns [`InteractionError::InvalidState`] when no `ae-renderer` binary is found.
pub fn locate_renderer_binary() -> Result<PathBuf, InteractionError> {
    let exe = std::env::current_exe()
        .map_err(|err| InteractionError::InvalidState(format!("current_exe failed: {err}")))?;
    for ancestor in exe.ancestors().skip(1) {
        let direct = ancestor.join("ae-renderer");
        if direct.is_file() {
            return Ok(direct);
        }
        let debug_candidate = ancestor.join("target/debug/ae-renderer");
        if debug_candidate.is_file() {
            return Ok(debug_candidate);
        }
    }
    Err(InteractionError::InvalidState(
        "ae-renderer binary not found; run `cargo build -p ae-renderer` first".to_owned(),
    ))
}

/// Headed shell interactive browser coordinating site isolation, rendering,
/// input, selection, accessibility bounds, session history, and crash recovery.
#[derive(Debug)]
pub struct InteractiveBrowser {
    _engine: Engine,
    partition: StoragePartition,
    surface: HostSurface,
    launcher: ProcessLauncher,
    viewport: (u32, u32),
    kernel: IsolatedSession,
    history: SessionHistory,
    frames: BTreeMap<FrameId, FrameRuntime>,
    schedule: FrameSchedule,
    clock_ns: u64,
    startup_us: u64,
    spare_assign_us: u64,
    frame_times_us: Vec<u64>,
    navigations_seen: Arc<Mutex<Vec<String>>>,
    crashes_seen: Arc<Mutex<Vec<String>>>,
    /// Directory the initial document came from, for relative subresources.
    base_dir: Option<PathBuf>,
    /// Classic scripts evaluated so far (initial load and every navigation).
    scripts_executed: usize,
    /// Set once a user interaction or host eval may have registered dynamic JS callbacks.
    had_script_interaction: bool,
    /// Script failures so far, in load order.
    script_errors: Vec<String>,
    /// Cached external stylesheets for styled hit-testing and geometry queries.
    stylesheets: geometry::StylesheetCache,
    /// Per-tab bounded cache for prefetched external scripts and ES modules.
    scripts: ScriptCache,
    /// Shared progressive subresource cache backing live `DocumentView` CSS
    /// layout/style queries (`getComputedStyle`, `getBoundingClientRect`, `matchMedia`).
    subresource_cache: Option<SharedSubresourceCache>,
    /// Live root viewport dimensions shared with the active `ShellDocumentView`.
    viewport_cell: Rc<Cell<(f64, f64)>>,
    /// Whether layout queries include host system fonts (matches headed renderer).
    system_fonts: bool,
    /// When `true`, the embedder rasterizes frames directly via
    /// `render_live_document_view` and `composite_frame` skips duplicate CPU
    /// rasterization.
    external_presenter: bool,
    /// Active primary-button press state for pointer-down -> drag -> up lifecycles.
    pointer_down_state: Option<PointerDownState>,
    /// Per-control caret, selection, and IME composition state.
    control_edits: HashMap<(FrameId, NodeSlot), input_edit::ControlEditSession>,
    /// Per-history-entry saved scroll and keyboard focus state for Back/Forward.
    entry_view_states: HashMap<u64, HistoryEntryViewState>,
    /// Last observed JS `history.length` to distinguish `pushState` vs `replaceState`.
    last_js_history_len: usize,
    /// Kernel trace: frame assembly, child exits, copy accounting.
    trace: ae_kernel::Trace,
    /// Device scale the child renders at.
    device_scale: f64,
    /// Identity of the host surface generation frames must answer.
    surface_generation: u64,
    /// Host document frames must answer.
    document: u64,
    /// Where the last presented frame's pixels came from.
    diagnostics: DiagnosticsSource,
    /// Child frames consumed for presentation (diagnostics, per tab).
    child_frames_consumed: u64,
    shadow_presents: u64,
    /// Child loads that failed and fell back to the shadow raster.
    child_frame_failures: u64,
    /// In-flight child requests, by kernel request id.
    pending: std::collections::BTreeMap<ae_kernel::RequestId, PendingRequest>,
    /// Last hit-test point, for a stale retry.
    pending_hit: Option<(f32, f32)>,
    /// Last eval expression, for a stale retry.
    pending_expr: String,
    /// Requests submitted, settled and retried, for the receipt.
    requests_submitted: u64,
    requests_settled: u64,
    requests_retried: u64,
    /// Extent the last child load was issued at, for diagnostics.
    last_child_extent: Option<(u32, u32, u32)>,
    /// Child loads issued (full parses in the child).
    child_loads: u64,
    /// Child scroll round trips issued (repaints in the child).
    child_scrolls: u64,
}

impl InteractiveBrowser {
    /// Launches an interactive browser on `surface`, assigns a site-isolated
    /// root renderer for `initial_url`, loads `initial_html`, and composites
    /// the initial frame.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if engine setup, process assignment, HTML
    /// parsing, or initial rendering fails.
    pub fn open(
        surface: HostSurface,
        launcher: ProcessLauncher,
        initial_url: &str,
        initial_html: &str,
    ) -> Result<Self, InteractionError> {
        Self::open_with_base(surface, launcher, initial_url, initial_html, None)
    }

    /// [`Self::open`] with a document directory for relative subresources and
    /// external classic scripts read from disk.
    ///
    /// # Errors
    /// Returns the same errors as [`Self::open`].
    pub fn open_with_base(
        surface: HostSurface,
        launcher: ProcessLauncher,
        initial_url: &str,
        initial_html: &str,
        base_dir: Option<PathBuf>,
    ) -> Result<Self, InteractionError> {
        let viewport = surface_dimensions(&surface);
        Self::open_configured(
            surface,
            launcher,
            initial_url,
            initial_html,
            base_dir,
            viewport,
            false,
            false,
        )
    }

    /// Opens an interactive browser sized for a headed window whose host
    /// presents Retina frames directly via `render_live_document_view`.
    ///
    /// Enables host system fonts for layout/hit-testing parity with the headed
    /// painter and skips duplicate unstyled CPU rasterization inside
    /// `composite_frame`.
    ///
    /// # Errors
    /// Returns the same errors as [`Self::open`].
    pub fn open_for_window(
        surface: HostSurface,
        launcher: ProcessLauncher,
        initial_url: &str,
        initial_html: &str,
        base_dir: Option<PathBuf>,
        viewport: (u32, u32),
    ) -> Result<Self, InteractionError> {
        Self::open_configured(
            surface,
            launcher,
            initial_url,
            initial_html,
            base_dir,
            (viewport.0.max(1), viewport.1.max(1)),
            true,
            true,
        )
    }

    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    fn open_configured(
        surface: HostSurface,
        launcher: ProcessLauncher,
        initial_url: &str,
        initial_html: &str,
        base_dir: Option<PathBuf>,
        viewport: (u32, u32),
        system_fonts: bool,
        external_presenter: bool,
    ) -> Result<Self, InteractionError> {
        let started = Instant::now();
        let mut engine = Engine::new(EngineConfig::default())?;
        let partition = engine.partition(PartitionSpec::ephemeral("interactive-shell"));
        let partition_id = StoragePartitionId::new(partition.id().saturating_add(1));

        let ProcessLauncher::SandboxedRenderer(bin) = &launcher;
        let mut kernel =
            IsolatedSession::new(bin.clone(), partition_id, initial_url, IsolationMode::Site)?;
        kernel.warm_spare()?;
        kernel.set_extent(kernel_extent(viewport, DEFAULT_DEVICE_SCALE));

        let spare_started = Instant::now();
        kernel.ping_process(kernel.root_process()?, 0xA0E5_0001)?;
        let spare_assign_us = elapsed_us(spare_started);
        let mut trace = open_kernel_trace();

        // Isolated load first: the child parses, scripts, styles, lays out and
        // paints, and its first frame is what the window shows.
        let root_frame = kernel.root_frame();
        let initial_markup =
            broker::broker_document(initial_url, initial_html, base_dir.as_deref(), None);
        let isolated =
            kernel.load_in_frame(root_frame, initial_url, &initial_markup, &mut trace)?;
        kernel.note_presented(&isolated, &mut trace)?;
        let isolated_os_pid = isolated.os_process_id;
        let child_frame = Some(ChildFramePixels {
            frame_id: root_frame,
            document: 0,
            generation: 0,
            width: isolated.width,
            height: isolated.height,
            non_background_pixels: ChildFramePixels::count_non_background(&isolated.pixels),
            pixels: isolated.pixels,
            os_process_id: isolated.os_process_id,
            sequence: isolated.frame_seq.raw(),
            scroll: (0, 0),
        });

        let navigations_seen = Arc::new(Mutex::new(Vec::new()));
        let crashes_seen = Arc::new(Mutex::new(Vec::new()));
        let mut view = partition.create_view(
            surface.clone(),
            Box::new(RecordingDelegate::shared(&navigations_seen, &crashes_seen)),
        )?;
        let decision = view.navigate_html(initial_url, initial_html)?;
        if decision == NavigationDecision::Cancel {
            return Err(InteractionError::InvalidState(
                "initial navigation was cancelled by delegate".to_owned(),
            ));
        }
        let viewport_cell = Rc::new(Cell::new((f64::from(viewport.0), f64::from(viewport.1))));
        view.set_document_view(Rc::new(ShellDocumentView::new(
            Rc::clone(&viewport_cell),
            initial_url,
            base_dir.as_deref(),
            None,
            system_fonts,
        )));
        let scripts = ScriptCache::default();
        let script_report =
            run_view_scripts(&mut view, initial_url, base_dir.as_deref(), &scripts)?;

        let focus_map = child_focusables(&mut kernel, root_frame)?;
        let stop_ids: Vec<u32> = focus_map.iter().map(|(id, _)| *id).collect();
        kernel.set_focusables(root_frame, &stop_ids)?;

        let history = start_root_history(initial_url, snapshot_html(&view)?)?;

        let mut frames = BTreeMap::new();
        frames.insert(
            root_frame,
            FrameRuntime {
                url: initial_url.to_owned(),
                html: initial_html.to_owned(),
                view,
                viewport_width: viewport.0,
                viewport_height: viewport.1,
                focus_map,
                last_render: None,
                cached_layout: RefCell::new(None),
                child_frame,
                renderer_os_pid: isolated_os_pid,
                dead_document: None,
            },
        );

        let mut browser = Self {
            _engine: engine,
            partition,
            surface,
            launcher,
            viewport,
            kernel,
            history,
            frames,
            schedule: FrameSchedule::new(0, TARGET_REFRESH_HZ)?,
            clock_ns: 0,
            startup_us: 0,
            spare_assign_us,
            frame_times_us: Vec::new(),
            navigations_seen,
            crashes_seen,
            base_dir,
            scripts_executed: script_report.executed,
            had_script_interaction: false,
            script_errors: script_report.errors,
            stylesheets: Arc::new(Mutex::new(HashMap::new())),
            scripts,
            subresource_cache: None,
            viewport_cell,
            system_fonts,
            external_presenter,
            pointer_down_state: None,
            control_edits: HashMap::new(),
            entry_view_states: HashMap::new(),
            last_js_history_len: 1,
            trace,
            device_scale: DEFAULT_DEVICE_SCALE,
            surface_generation: 0,
            document: 0,
            diagnostics: DiagnosticsSource::ChildFrame,
            child_frames_consumed: 0,
            shadow_presents: 0,
            child_frame_failures: 0,
            pending: std::collections::BTreeMap::new(),
            pending_hit: None,
            pending_expr: String::new(),
            requests_submitted: 0,
            requests_settled: 0,
            requests_retried: 0,
            last_child_extent: None,
            child_loads: 0,
            child_scrolls: 0,
        };
        let _ = browser.composite_frame(root_frame)?;
        browser.sync_js_history_len();
        browser.startup_us = elapsed_us(started);
        Ok(browser)
    }

    /// Surface this browser renders into.
    #[must_use]
    pub const fn surface(&self) -> &HostSurface {
        &self.surface
    }

    /// Launcher mode backing the browser's kernel processes.
    #[must_use]
    pub const fn launcher(&self) -> &ProcessLauncher {
        &self.launcher
    }

    /// Root frame identifier.
    #[must_use]
    pub const fn root_frame(&self) -> FrameId {
        self.kernel.root_frame()
    }

    /// The root frame's current URL (including same-document SPA `history.pushState`
    /// updates synchronized via [`Self::sync_root_spa_url`]).
    #[must_use]
    pub fn current_url(&self) -> String {
        self.frames
            .get(&self.root_frame())
            .map_or_else(|| self.history.current().url, |frame| frame.url.clone())
    }

    /// Process id currently owning `frame_id`.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when `frame_id` is not in the frame tree.
    pub fn frame_process(&self, frame_id: FrameId) -> Result<ProcessId, InteractionError> {
        Ok(self.kernel.frame_process(frame_id)?)
    }

    /// Current traversable session history state.
    #[must_use]
    pub const fn history(&self) -> &SessionHistory {
        &self.history
    }

    /// Current keyboard focus stop across the OOPIF tree.
    #[must_use]
    pub const fn focused_target(&self) -> FocusTarget {
        self.kernel.focused()
    }

    /// Evaluates `expression` inside `frame_id`'s isolated JavaScript realm.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if `frame_id` is unknown or JS evaluation throws.
    pub fn evaluate_in_frame(
        &mut self,
        frame_id: FrameId,
        expression: &str,
    ) -> Result<String, InteractionError> {
        // Spec: Moonshot 03 "Input over the boundary" — evaluation runs in the
        // child and answers with its value; a mutating eval presents its frame.
        let id = self.submit_eval(frame_id, expression)?;
        match self.await_request(id)? {
            ae_kernel::Outcome::Eval(eval) => {
                if let Some(frame) = eval.frame.as_ref() {
                    let (document, generation) = (self.document, self.surface_generation);
                    self.accept_presented(frame, document, generation);
                }
                Ok(eval.value)
            }
            other => Err(InteractionError::InvalidState(format!(
                "unexpected eval outcome {other:?}"
            ))),
        }
    }

    fn frame_layout(
        &self,
        frame_id: FrameId,
    ) -> Result<Arc<geometry::LaidDocument>, InteractionError> {
        let frame = self.frame_ref(frame_id)?;
        let viewport = (frame.viewport_width, frame.viewport_height);
        if let Some(cached) = frame.cached_layout.borrow().as_ref()
            && cached.viewport == viewport
        {
            return Ok(Arc::clone(&cached.laid));
        }
        let document =
            frame.view.embed().document().ok_or_else(|| {
                InteractionError::InvalidState("frame has no live document".into())
            })?;
        let laid = Arc::new(geometry::layout_live_document(
            &document,
            f64::from(frame.viewport_width),
            f64::from(frame.viewport_height),
            &self.layout_context(&frame.url),
        )?);
        *frame.cached_layout.borrow_mut() = Some(CachedLayout {
            viewport,
            laid: Arc::clone(&laid),
        });
        Ok(laid)
    }

    fn invalidate_all_layouts(&self) {
        for frame in self.frames.values() {
            frame.cached_layout.borrow_mut().take();
        }
    }

    /// Attaches a child `<iframe>` at `rect` in `parent`, assigning a separate
    /// renderer process when `url` crosses sites, and composites the child frame.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if site assignment, document load, or paint fails.
    pub fn attach_child_frame(
        &mut self,
        parent: FrameId,
        url: &str,
        html: &str,
        rect: FrameBox,
    ) -> Result<(ChildFrame, FrameRenderReceipt), InteractionError> {
        self.kernel.warm_spare()?;
        let spare_started = Instant::now();
        let child = self
            .kernel
            .open_child(parent, url, IsolationMode::Site, rect)?;
        self.spare_assign_us = elapsed_us(spare_started);

        let mut view = self.partition.create_view(
            self.surface.clone(),
            Box::new(RecordingDelegate::shared(
                &self.navigations_seen,
                &self.crashes_seen,
            )),
        )?;
        let _ = view.navigate_html(url, html)?;

        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let width = rect.width().ceil().max(1.0) as u32;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let height = rect.height().ceil().max(1.0) as u32;

        let child_frame = self.load_child_pixels(child.frame_id, url, html, (0, 0))?;
        let focus_map = child_focusables(&mut self.kernel, child.frame_id)?;
        let stops: Vec<u32> = focus_map.iter().map(|(id, _)| *id).collect();
        self.kernel.set_focusables(child.frame_id, &stops)?;
        self.frames.insert(
            child.frame_id,
            FrameRuntime {
                url: url.to_owned(),
                html: html.to_owned(),
                view,
                viewport_width: width,
                viewport_height: height,
                focus_map,
                last_render: None,
                cached_layout: RefCell::new(None),
                renderer_os_pid: child_frame.as_ref().and_then(|frame| frame.os_process_id),
                dead_document: None,
                child_frame,
            },
        );
        let receipt = self.composite_frame(child.frame_id)?;
        Ok((child, receipt))
    }

    /// Loads `url`/`html` through the frame's sandboxed child and returns the
    /// pixels it produced, stamped with the host document and surface
    /// generation they answer.
    ///
    /// A failure is not fatal: the shadow document still rasterizes, so the
    /// caller keeps a frame and the receipt says where the pixels came from.
    fn load_child_pixels(
        &mut self,
        frame_id: FrameId,
        url: &str,
        html: &str,
        scroll: (i32, i32),
    ) -> Result<Option<ChildFramePixels>, InteractionError> {
        // The child owns the document for queries on every surface; only a
        // window presents its pixels, a headless session just keeps its state.
        let extent = self.kernel.extent();
        self.last_child_extent = Some((extent.width, extent.height, extent.scale_milli));
        self.child_loads = self.child_loads.saturating_add(1);
        let markup = self.child_document(url, html);
        let outcome = match self
            .kernel
            .load_in_frame(frame_id, url, &markup, &mut self.trace)
        {
            Ok(outcome) => outcome,
            Err(_error) => {
                self.child_frame_failures = self.child_frame_failures.saturating_add(1);
                return Ok(None);
            }
        };
        // A load starts the child at the document origin; the shadow may be
        // scrolled, so ask the child for that offset too.
        let outcome = if scroll == (0, 0) {
            outcome
        } else {
            match self
                .kernel
                .scroll_frame(frame_id, scroll.0, scroll.1, &mut self.trace)
            {
                Ok(scrolled) => scrolled,
                Err(_) => outcome,
            }
        };
        self.kernel.note_presented(&outcome, &mut self.trace)?;
        if let Some(frame) = self.frames.get_mut(&frame_id) {
            frame.dead_document = None;
        }
        let nb = ChildFramePixels::count_non_background(&outcome.pixels);
        let px = outcome.pixels.clone();
        Ok(Some(ChildFramePixels {
            frame_id,
            document: self.document,
            generation: self.surface_generation,
            width: outcome.width,
            height: outcome.height,
            non_background_pixels: nb,
            pixels: px,
            os_process_id: outcome.os_process_id,
            sequence: outcome.frame_seq.raw(),
            scroll,
        }))
    }

    /// Presentation document/generation the browser currently stamps frames with.
    #[must_use]
    pub const fn presentation_target(&self) -> (u64, u64) {
        (self.document, self.surface_generation)
    }

    /// A frame's CSS viewport, when the frame is known.
    #[must_use]
    pub fn frame_viewport(&self, frame_id: FrameId) -> Option<(u32, u32)> {
        self.frames
            .get(&frame_id)
            .map(|frame| (frame.viewport_width, frame.viewport_height))
    }

    /// Child loads and scroll round trips issued so far.
    #[must_use]
    pub const fn child_round_trips(&self) -> (u64, u64) {
        (self.child_loads, self.child_scrolls)
    }

    /// Extent the last child load was issued at.
    #[must_use]
    pub const fn last_child_extent(&self) -> Option<(u32, u32, u32)> {
        self.last_child_extent
    }

    /// Device extent new child views are created at: `(width, height, milli)`.
    #[must_use]
    pub const fn child_extent(&self) -> (u32, u32, u32) {
        let extent = self.kernel.extent();
        (extent.width, extent.height, extent.scale_milli)
    }

    /// Device scale the child renders at, so its frames are device-resolution.
    pub fn set_device_scale(&mut self, scale: f64) {
        if !scale.is_finite() || scale <= 0.0 {
            return;
        }
        self.device_scale = scale;
        self.kernel
            .set_extent(kernel_extent(self.viewport, self.child_scale()));
    }

    /// Scale the child rasterizes at.
    ///
    /// One: a child frame is CSS-pixel sized and the host upscales it on
    /// composite, so a child paint costs a quarter of a Retina paint. The
    /// chrome band is still drawn at device scale. Damage-region child rasters
    /// are what makes device-resolution child paint worth its cost.
    #[must_use]
    pub fn child_scale(&self) -> f64 {
        self.device_scale
    }

    /// Device scale the child rasterizes at.
    #[must_use]
    pub const fn device_scale(&self) -> f64 {
        self.device_scale
    }

    /// Records the host document and surface generation the next child frame
    /// must answer. A frame produced for an older binding is not shown.
    pub fn set_presentation_target(&mut self, document: u64, generation: u64) {
        self.document = document;
        self.surface_generation = generation;
    }

    /// Child-produced pixels for `frame_id` that still answer `document` on
    /// `generation`, if any.
    #[must_use]
    pub fn child_frame(
        &self,
        frame_id: FrameId,
        document: u64,
        generation: u64,
        scroll: (i32, i32),
    ) -> Option<&ChildFramePixels> {
        let frame = self.frames.get(&frame_id)?;
        if frame.dead_document == Some(document) {
            return None;
        }
        frame.child_frame.as_ref().filter(|slot| {
            // The document counter advances on every composite, so holding
            // out for an exact match would refuse a new frame forever. The
            // slot is replaced by the next accepted load; a dead document
            // was already screened above.
            let _ = document;
            slot.answers(document, generation, scroll)
                || (slot.generation == generation && slot.scroll == scroll)
        })
    }

    /// Asks the child for a frame of the committed document on the current
    /// binding and stores it. Returns whether a frame came back.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the frame has no shadow document to
    /// re-render.
    pub fn request_child_frame(&mut self, frame_id: FrameId) -> Result<bool, InteractionError> {
        // One request per frame is enough: a second would be superseded.
        if self.pending_on_frame(frame_id) > 0 {
            return Ok(false);
        }
        let scroll = self.frame_scroll(frame_id).unwrap_or((0, 0));
        let same_document = self
            .frame_ref(frame_id)?
            .child_frame
            .as_ref()
            .is_some_and(|slot| {
                slot.document == self.document && slot.generation == self.surface_generation
            });
        if same_document {
            // Only the scroll moved: ask for a scrolled frame instead of a
            // whole re-load.
            self.child_scrolls = self.child_scrolls.saturating_add(1);
            if self.external_presenter {
                self.submit_scroll(frame_id, scroll)?;
                return Ok(false);
            }
            if let Ok(outcome) =
                self.kernel
                    .scroll_frame(frame_id, scroll.0, scroll.1, &mut self.trace)
            {
                self.kernel.note_presented(&outcome, &mut self.trace)?;
                let slot = self.child_frame_slot(&outcome, frame_id, scroll);
                self.frame_mut(frame_id)?.child_frame = Some(slot);
                return Ok(true);
            }
        }
        let (url, html) = {
            let frame = self.frame_ref(frame_id)?;
            (frame.url.clone(), frame.html.clone())
        };
        if self.external_presenter {
            // A window never waits for the child: the submission is polled on
            // the next tick and the shadow raster covers the gap.
            let id = self.submit_load(frame_id, &url, &self.child_document(&url, &html))?;
            let _ = id;
            return Ok(false);
        }
        let slot = self.load_child_pixels(frame_id, &url, &html, scroll)?;
        let produced = slot.is_some();
        {
            let frame = self.frame_mut(frame_id)?;
            if let Some(pid) = slot.as_ref().and_then(|frame| frame.os_process_id) {
                frame.renderer_os_pid = Some(pid);
            }
            frame.child_frame = slot;
        }
        Ok(produced)
    }

    /// Pending requests for `frame_id`.
    #[must_use]
    pub fn pending_on_frame(&self, frame_id: FrameId) -> usize {
        self.pending
            .values()
            .filter(|request| request.frame == frame_id)
            .count()
    }

    /// Submits a scroll for `frame_id` without waiting.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the kernel refuses the submission.
    pub fn submit_scroll(
        &mut self,
        frame_id: FrameId,
        scroll: (i32, i32),
    ) -> Result<ae_kernel::RequestId, InteractionError> {
        let now = Instant::now();
        let id = self
            .kernel
            .submit_scroll(frame_id, scroll.0, scroll.1, &mut self.trace, now)?;
        self.note_submitted(frame_id, PendingKind::Scroll, id);
        Ok(id)
    }

    /// Builds a cache slot from an accepted outcome.
    fn child_frame_slot(
        &self,
        outcome: &ae_kernel::NavigationOutcome,
        frame_id: FrameId,
        scroll: (i32, i32),
    ) -> ChildFramePixels {
        ChildFramePixels {
            frame_id,
            document: self.document,
            generation: self.surface_generation,
            width: outcome.width,
            height: outcome.height,
            non_background_pixels: ChildFramePixels::count_non_background(&outcome.pixels),
            pixels: outcome.pixels.clone(),
            os_process_id: outcome.os_process_id,
            sequence: outcome.frame_seq.raw(),
            scroll,
        }
    }

    /// Polls the kernel for dead children and marks their frames dead.
    ///
    /// Returns the OS pids of the children that died. A frame keeps the
    /// document it was last stamped for, so the host can refuse the cached
    /// pixels (and say why) instead of showing them over a dead child.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the kernel poll fails.
    pub fn poll_child_deaths(&mut self) -> Result<Vec<u32>, InteractionError> {
        let exits = self.kernel.poll_exits(&mut self.trace)?;
        let mut pids = Vec::with_capacity(exits.len());
        for death in exits {
            let document = self.document;
            if let Some(frame) = self.frames.get_mut(&death.frame_id) {
                frame.child_frame = None;
                frame.dead_document = Some(document);
            }
            if let Some(pid) = death.os_process_id {
                pids.push(pid);
            }
        }
        Ok(pids)
    }

    /// Why the cached child frame for `frame_id` may no longer be shown.
    ///
    /// `Some("child-died")` while the child that produced the current document
    /// is dead and the document has not been reloaded since; the host refuses
    /// the frame and records the reason.
    #[must_use]
    pub fn stale_child_frame(&self, frame_id: FrameId) -> Option<&'static str> {
        let frame = self.frames.get(&frame_id)?;
        (frame.dead_document == Some(self.document)).then_some("child-died")
    }

    /// Whether the child owning `frame_id` is known dead.
    #[must_use]
    pub fn frame_child_is_dead(&self, frame_id: FrameId) -> bool {
        self.frames
            .get(&frame_id)
            .is_some_and(|frame| frame.dead_document.is_some())
    }

    /// Real OS pid of the child owning `frame_id`, whatever its liveness.
    #[must_use]
    pub fn frame_os_pid(&self, frame_id: FrameId) -> Option<u32> {
        self.frames
            .get(&frame_id)
            .and_then(|frame| frame.renderer_os_pid)
    }

    /// Live pending requests, and the totals since open.
    #[must_use]
    pub fn pending_requests(&self) -> usize {
        self.pending.len()
    }

    /// `(submitted, settled, retried)` request totals for the receipt.
    #[must_use]
    pub const fn request_totals(&self) -> (u64, u64, u64) {
        (
            self.requests_submitted,
            self.requests_settled,
            self.requests_retried,
        )
    }

    /// Records a submission and reports whether it was accepted.
    fn note_submitted(&mut self, frame: FrameId, kind: PendingKind, id: ae_kernel::RequestId) {
        self.pending.insert(
            id,
            PendingRequest {
                frame,
                kind,
                document: self.document,
                generation: self.surface_generation,
                retries: 0,
            },
        );
        self.requests_submitted = self.requests_submitted.saturating_add(1);
    }

    /// Submits a load without waiting for it.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the kernel refuses the submission.
    pub fn submit_load(
        &mut self,
        frame_id: FrameId,
        url: &str,
        html: &str,
    ) -> Result<ae_kernel::RequestId, InteractionError> {
        let now = Instant::now();
        let id = self
            .kernel
            .submit_load(frame_id, url, html, &mut self.trace, now)?;
        self.note_submitted(frame_id, PendingKind::Load, id);
        Ok(id)
    }

    /// Submits an expression for `frame_id` without waiting.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the kernel refuses the submission.
    pub fn submit_eval(
        &mut self,
        frame_id: FrameId,
        expr: &str,
    ) -> Result<ae_kernel::RequestId, InteractionError> {
        let now = Instant::now();
        self.pending_expr.clear();
        self.pending_expr.push_str(expr);
        let id = self
            .kernel
            .submit_eval(frame_id, expr, &mut self.trace, now)?;
        self.note_submitted(frame_id, PendingKind::Eval, id);
        Ok(id)
    }

    /// Submits one hit test without waiting.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the kernel refuses the submission.
    pub fn submit_hit_test(
        &mut self,
        frame_id: FrameId,
        x: f32,
        y: f32,
    ) -> Result<ae_kernel::RequestId, InteractionError> {
        let now = Instant::now();
        self.pending_hit = Some((x, y));
        let id = self
            .kernel
            .submit_hit_test(frame_id, x, y, &mut self.trace, now)?;
        self.note_submitted(frame_id, PendingKind::HitTest, id);
        Ok(id)
    }

    /// Submits a focusables query without waiting.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the kernel refuses the submission.
    pub fn submit_focusables(
        &mut self,
        frame_id: FrameId,
    ) -> Result<ae_kernel::RequestId, InteractionError> {
        let now = Instant::now();
        let id = self
            .kernel
            .submit_focusables(frame_id, &mut self.trace, now)?;
        self.note_submitted(frame_id, PendingKind::Focusables, id);
        Ok(id)
    }

    /// Submits a rendered-text query without waiting.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the kernel refuses the submission.
    pub fn submit_visible_text(
        &mut self,
        frame_id: FrameId,
    ) -> Result<ae_kernel::RequestId, InteractionError> {
        let now = Instant::now();
        let id = self
            .kernel
            .submit_visible_text(frame_id, &mut self.trace, now)?;
        self.note_submitted(frame_id, PendingKind::VisibleText, id);
        Ok(id)
    }

    /// Submits an accessibility tree query without waiting.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the kernel refuses the submission.
    pub fn submit_accessibility(
        &mut self,
        frame_id: FrameId,
    ) -> Result<ae_kernel::RequestId, InteractionError> {
        let now = Instant::now();
        let id = self
            .kernel
            .submit_accessibility(frame_id, &mut self.trace, now)?;
        self.note_submitted(frame_id, PendingKind::A11y, id);
        Ok(id)
    }

    /// Submits one pointer step without waiting.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the kernel refuses the submission.
    #[allow(clippy::too_many_arguments)]
    pub fn submit_pointer(
        &mut self,
        frame_id: FrameId,
        pointer: ae_kernel::PointerKind,
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
        button: u8,
        click_count: u8,
        modifiers: u8,
    ) -> Result<ae_kernel::RequestId, InteractionError> {
        let now = Instant::now();
        let id = self.kernel.submit_pointer(
            frame_id,
            pointer,
            x,
            y,
            dx,
            dy,
            button,
            click_count,
            modifiers,
            &mut self.trace,
            now,
        )?;
        self.note_submitted(frame_id, PendingKind::Pointer, id);
        Ok(id)
    }

    /// Submits a key transition without waiting.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the kernel refuses the submission.
    #[allow(clippy::too_many_arguments)]
    pub fn submit_key(
        &mut self,
        frame_id: FrameId,
        key: ae_kernel::KeyKind,
        name: &str,
        code: &str,
        text: &str,
        modifiers: u8,
        repeat: bool,
    ) -> Result<ae_kernel::RequestId, InteractionError> {
        let now = Instant::now();
        let id = self.kernel.submit_key(
            frame_id,
            key,
            name,
            code,
            text,
            modifiers,
            repeat,
            &mut self.trace,
            now,
        )?;
        self.note_submitted(frame_id, PendingKind::Key, id);
        Ok(id)
    }

    /// Submits an IME step without waiting.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the kernel refuses the submission.
    pub fn submit_ime(
        &mut self,
        frame_id: FrameId,
        ime: ae_kernel::ImeKind,
        text: &str,
    ) -> Result<ae_kernel::RequestId, InteractionError> {
        let now = Instant::now();
        let id = self
            .kernel
            .submit_ime(frame_id, ime, text, &mut self.trace, now)?;
        self.note_submitted(frame_id, PendingKind::Ime, id);
        Ok(id)
    }

    /// Polls every in-flight request without blocking and applies the answers.
    ///
    /// Requests whose deadline expired are settled here too. A stale refusal on
    /// a query is re-submitted once; any other failure is reported to the
    /// caller, which owns the user-visible consequence.
    pub fn poll_requests(&mut self, now: Instant) -> Vec<PolledOutcome> {
        let mut out = Vec::new();
        for settled in self.kernel.poll_deadline(now, &mut self.trace) {
            self.settle(settled, &mut out);
        }
        match self.kernel.try_poll(&mut self.trace) {
            Ok(settled) => {
                for settled in settled {
                    self.settle(settled, &mut out);
                }
            }
            Err(error) => out.push(PolledOutcome {
                id: ae_kernel::RequestId::default(),
                frame: self.root_frame(),
                kind: PendingKind::Load,
                result: Err(error.to_string()),
            }),
        }
        out
    }

    /// Waits for one request and returns its outcome.
    ///
    /// This is the synchronous shim the event loop still uses where a caller
    /// needs the answer immediately; loads stay fire-and-forget.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the request fails or its deadline
    /// passes.
    fn await_request(
        &mut self,
        id: ae_kernel::RequestId,
    ) -> Result<ae_kernel::Outcome, InteractionError> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            for outcome in self.poll_requests(Instant::now()) {
                if outcome.id == id {
                    return outcome.result.map_err(InteractionError::InvalidState);
                }
            }
            if Instant::now() >= deadline {
                return Err(InteractionError::InvalidState(
                    "child request deadline passed".to_owned(),
                ));
            }
            std::thread::sleep(Duration::from_micros(200));
        }
    }

    /// Folds one settled request into `out`, retrying a stale query once.
    fn settle(&mut self, settled: ae_kernel::Settled, out: &mut Vec<PolledOutcome>) {
        let Some(pending) = self.pending.remove(&settled.id) else {
            return;
        };
        self.requests_settled = self.requests_settled.saturating_add(1);
        match settled.result {
            Ok(outcome) => {
                if let ae_kernel::Outcome::Load(ref load) | ae_kernel::Outcome::Scroll(ref load) =
                    outcome
                {
                    self.accept_presented(load, pending.document, pending.generation);
                }
                if let ae_kernel::Outcome::Eval(ref eval) = outcome
                    && let Some(frame) = eval.frame.as_ref()
                {
                    self.accept_presented(frame, pending.document, pending.generation);
                }
                if let ae_kernel::Outcome::Input(ref input) = outcome
                    && let Some(frame) = input.frame.as_ref()
                {
                    self.accept_presented(frame, pending.document, pending.generation);
                }
                out.push(PolledOutcome {
                    id: settled.id,
                    frame: pending.frame,
                    kind: pending.kind,
                    result: Ok(outcome),
                });
            }
            Err(KernelError::Stale(StaleReason::SupersededView | StaleReason::OlderNavigation))
                if pending.kind.retries_when_stale() =>
            {
                self.requests_retried = self.requests_retried.saturating_add(1);
                if let Err(superseded) = self.resubmit(pending) {
                    out.push(PolledOutcome {
                        id: settled.id,
                        frame: pending.frame,
                        kind: pending.kind,
                        result: Err(superseded.to_string()),
                    });
                }
            }
            Err(error) => out.push(PolledOutcome {
                id: settled.id,
                frame: pending.frame,
                kind: pending.kind,
                result: Err(error.to_string()),
            }),
        }
    }

    /// Re-issues `pending` once after a stale refusal.
    fn resubmit(&mut self, pending: PendingRequest) -> Result<(), InteractionError> {
        let retries = pending.retries.saturating_add(1);
        let id = match pending.kind {
            PendingKind::HitTest => {
                let (x, y) = self.pending_hit.unwrap_or((0.0, 0.0));
                self.submit_hit_test(pending.frame, x, y)?
            }
            PendingKind::Focusables => self.submit_focusables(pending.frame)?,
            PendingKind::VisibleText => self.submit_visible_text(pending.frame)?,
            PendingKind::A11y => self.submit_accessibility(pending.frame)?,
            PendingKind::Eval => {
                let expr = std::mem::take(&mut self.pending_expr);
                self.submit_eval(pending.frame, &expr)?
            }
            other => {
                // Input has no replayable payload; record it as settled.
                self.requests_settled = self.requests_settled.saturating_add(1);
                let _ = other;
                return Ok(());
            }
        };
        if let Some(slot) = self.pending.get_mut(&id) {
            slot.retries = retries;
        }
        Ok(())
    }

    /// Notes the accepted frame a settled command produced.
    ///
    /// `document`/`generation` are the target the request was issued under, not
    /// whatever the host has advanced to since; a late reply must not claim a
    /// newer binding than the one it was made for.
    fn accept_presented(
        &mut self,
        outcome: &ae_kernel::NavigationOutcome,
        document: u64,
        generation: u64,
    ) {
        let frame_id = outcome.frame_id;
        let scroll = self.frame_scroll(frame_id).unwrap_or((0, 0));
        let slot = self.child_frame_slot(outcome, frame_id, scroll);
        if let Some(frame) = self.frames.get_mut(&frame_id) {
            frame.dead_document = None;
            if let Some(pid) = slot.os_process_id {
                frame.renderer_os_pid = Some(pid);
            }
            let slot = ChildFramePixels {
                document,
                generation,
                ..slot
            };
            frame.child_frame = Some(slot);
        }
    }

    /// Settles every in-flight request as cancelled (tab teardown, stop).
    ///
    /// Returns how many were settled.
    pub fn cancel_requests(&mut self) -> usize {
        let ids: Vec<ae_kernel::RequestId> = self.pending.keys().copied().collect();
        let mut cancelled = 0_usize;
        for id in ids {
            if self.kernel.cancel_request(id).is_some() {
                self.pending.remove(&id);
                self.requests_settled = self.requests_settled.saturating_add(1);
                cancelled = cancelled.saturating_add(1);
            }
        }
        cancelled
    }

    /// Counts one present that showed child pixels.
    pub fn note_child_frame_consumed(&mut self) {
        self.child_frames_consumed = self.child_frames_consumed.saturating_add(1);
        self.diagnostics = DiagnosticsSource::ChildFrame;
    }

    /// Records that a present fell back to the shadow raster.
    pub fn note_shadow_present(&mut self) {
        self.shadow_presents = self.shadow_presents.saturating_add(1);
        self.diagnostics = DiagnosticsSource::ShadowRaster;
    }

    /// Presents that fell back to the shadow raster.
    #[must_use]
    pub const fn shadow_presents(&self) -> u64 {
        self.shadow_presents
    }

    /// Where the most recent present's pixels came from.
    #[must_use]
    pub const fn diagnostics_source(&self) -> DiagnosticsSource {
        self.diagnostics
    }

    /// Child frames consumed for presentation so far.
    #[must_use]
    pub const fn child_frames_consumed(&self) -> u64 {
        self.child_frames_consumed
    }

    /// Real OS pid of the child owning `frame_id`, when it is a process.
    #[must_use]
    pub fn renderer_os_pid(&self, frame_id: FrameId) -> Option<u32> {
        self.frames
            .get(&frame_id)
            .and_then(|frame| frame.renderer_os_pid)
    }

    /// Child frame load failures so far (the shadow raster covered them).
    #[must_use]
    pub const fn child_frame_failures(&self) -> u64 {
        self.child_frame_failures
    }

    /// Hit-tests `(root_x, root_y)` across OOPIF boundaries down to the deepest
    /// frame and DOM element border box.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if coordinates are non-finite or layout fails.
    pub fn hit_test_point(&mut self, root_x: f32, root_y: f32) -> Result<DomHit, InteractionError> {
        if !root_x.is_finite() || !root_y.is_finite() {
            return Err(InteractionError::InvalidState(
                "hit-test coordinates are not finite".to_owned(),
            ));
        }
        // The frame tree resolves which document owns the point; the child then
        // answers with its own element, so no host layout is involved.
        let target = self.kernel.hit_test(root_x, root_y)?;
        let frame_id = target.frame_id;
        let request = self.submit_hit_test(frame_id, target.viewport_x, target.viewport_y)?;
        let ae_kernel::Outcome::Hit(info) = self.await_request(request)? else {
            return Err(InteractionError::InvalidState(
                "unexpected hit-test outcome".to_owned(),
            ));
        };
        let dom_id = info
            .found
            .then(|| info.dom_id.clone())
            .filter(|id| !id.is_empty());
        // The host layout is authoritative for *which* element is under the
        // point (it already applies transforms, clipping and z-order); the
        // child's answer names it, and is the fallback when the host has no
        // layout for the frame yet.
        let host_element = self
            .shadow_geometry_element(frame_id, target.content_x, target.content_y)
            .ok()
            .flatten();
        // The child owns layout, so its element identity wins over a host
        // shadow re-layout that can differ slightly in font metrics; resolve
        // the child's id/link first and keep host geometry only as fallback.
        let element = self
            .shadow_element(frame_id, dom_id.as_deref())
            .or_else(|| self.shadow_link_element(frame_id, info.href.as_str()))
            .or(host_element);
        let mut tag_name = info
            .found
            .then(|| info.tag.clone())
            .filter(|tag| !tag.is_empty());
        let mut href = (!info.href.is_empty()).then(|| info.href.clone());
        if let Some(slot) = element
            && host_element == Some(slot)
            && let Ok(frame) = self.frame_ref(frame_id)
            && let Some(document) = frame.view.embed().document()
        {
            tag_name = document.element_local_name(slot).ok().map(str::to_owned);
            href = link_target_at(&document, slot)
                .ok()
                .flatten()
                .map(|(raw, _)| raw);
        }
        let origin = self.kernel.viewport_to_root(frame_id, 0.0, 0.0)?;
        let mut hit = dom_hit_from(
            frame_id,
            target.process_id,
            (target.content_x, target.content_y),
            (origin.x, origin.y),
            element,
            &info,
        );
        if hit.dom_id.is_none()
            && let Some(slot) = element
            && let Ok(frame) = self.frame_ref(frame_id)
            && let Some(document) = frame.view.embed().document()
        {
            hit.dom_id = document
                .attribute(slot, "id")
                .ok()
                .flatten()
                .map(str::to_owned);
            hit.element_id.clone_from(&hit.dom_id);
        }
        if let Some(tag) = tag_name {
            hit.tag_name = Some(tag);
        }
        hit.href = href;
        Ok(hit)
    }

    /// Markup handed to a child: load-time subresources inlined so the child
    /// needs no filesystem or network of its own.
    fn child_document(&self, url: &str, html: &str) -> String {
        if std::env::var_os("AE_NO_BROKER").is_some() {
            return html.to_owned();
        }
        let brokered =
            broker::broker_document(url, html, self.base_dir.as_deref(), Some(&self.scripts));
        // The message carries at most `MAX_HTML_BYTES` of markup; a page whose
        // inlined resources exceed it keeps the original document instead.
        if brokered.len() > 250_000 {
            html.to_owned()
        } else {
            brokered
        }
    }

    /// Host-layout hit test used when the child names no element.
    fn shadow_geometry_element(
        &self,
        frame_id: FrameId,
        x: f32,
        y: f32,
    ) -> Result<Option<NodeSlot>, InteractionError> {
        let frame = self.frame_ref(frame_id)?;
        let Some(document) = frame.view.embed().document() else {
            return Ok(None);
        };
        let laid = self.frame_layout(frame_id)?;
        geometry::hit_test_element(&laid, &document, f64::from(x), f64::from(y))
    }

    /// Resolves a hit's link `href` to the anchor slot, for links with no `id`.
    ///
    /// The shadow copy exists for the activation/cancel model; a link without
    /// an `id` still needs its slot so `target` and `preventDefault()` work.
    fn shadow_link_element(&self, frame_id: FrameId, href: &str) -> Option<NodeSlot> {
        if href.is_empty() {
            return None;
        }
        let frame = self.frame_ref(frame_id).ok()?;
        let frame_url = frame.url.clone();
        let document = frame.view.embed().document()?;
        let mut stack = vec![document.root()];
        let mut steps = 0_usize;
        while let Some(slot) = stack.pop() {
            steps = steps.saturating_add(1);
            if steps > 20_000 {
                return None;
            }
            if document.node_type(slot).ok()? == 1 {
                let name = document.element_local_name(slot).ok()?;
                if matches!(name, "a" | "area")
                    && document
                        .attribute(slot, "href")
                        .ok()
                        .flatten()
                        .is_some_and(|value| {
                            match resolve_click_navigation(&frame_url, value, None) {
                                Some(
                                    ClickNavigation::Load(url)
                                    | ClickNavigation::Fragment(url)
                                    | ClickNavigation::NewTab(url)
                                    | ClickNavigation::Post { url, .. },
                                ) => url == href,
                                None => false,
                            }
                        })
                {
                    return Some(slot);
                }
            }
            let mut child = document.first_child(slot).ok()?;
            while let Some(node) = child {
                stack.push(node);
                child = document.next_sibling(node).ok()?;
            }
        }
        None
    }

    /// Resolves a child-reported `id` to a slot in the shadow document.
    ///
    /// The child owns the DOM; the host keeps a shadow copy only for the
    /// selection model that has no message yet, so a hit can still name a
    /// shadow slot for that work.
    fn shadow_element(&self, frame_id: FrameId, dom_id: Option<&str>) -> Option<NodeSlot> {
        let id = dom_id?;
        let frame = self.frame_ref(frame_id).ok()?;
        let document = frame.view.embed().document()?;
        find_element_by_id(&document, id).ok().flatten()
    }

    /// Hit-tests `(root_x, root_y)`.
    ///
    /// Kept for callers that already hold a painted [`ViewportRenderer`]: the
    /// child answers the query, so the renderer's cached scene is no longer
    /// consulted here.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if coordinates are non-finite or hit-testing fails.
    pub fn hit_test_point_with_renderer(
        &mut self,
        _renderer: &ViewportRenderer,
        root_x: f32,
        root_y: f32,
    ) -> Result<DomHit, InteractionError> {
        self.hit_test_point(root_x, root_y)
    }

    /// Returns the resolved link URL at `(root_x, root_y)`.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if hit-testing fails.
    pub fn link_at_point_with_renderer(
        &mut self,
        renderer: &ViewportRenderer,
        root_x: f32,
        root_y: f32,
    ) -> Result<Option<String>, InteractionError> {
        let hit = self.hit_test_point_with_renderer(renderer, root_x, root_y)?;
        self.link_for_dom_hit(&hit)
    }

    /// Resolves the hit's nearest link into a click navigation.
    fn resolved_hit_navigation(
        &self,
        hit: &DomHit,
    ) -> Result<Option<ClickNavigation>, InteractionError> {
        let Some(href) = hit.href.as_deref() else {
            return Ok(None);
        };
        let frame_url = self.frame_ref(hit.frame_id)?.url.clone();
        Ok(resolve_click_navigation(&frame_url, href, None))
    }

    /// Resolves the hit's nearest link against its frame URL.
    fn link_for_dom_hit(&self, hit: &DomHit) -> Result<Option<String>, InteractionError> {
        let Some(href) = hit.href.as_deref() else {
            return Ok(None);
        };
        let frame_url = self.frame_ref(hit.frame_id)?.url.clone();
        Ok(match resolve_click_navigation(&frame_url, href, None) {
            Some(
                ClickNavigation::Load(url)
                | ClickNavigation::Fragment(url)
                | ClickNavigation::NewTab(url)
                | ClickNavigation::Post { url, .. },
            ) => Some(url),
            None => None,
        })
    }

    /// Returns the resolved link URL at `(root_x, root_y)` if the hit element
    /// is inside an `<a>` or `<area>` with a navigable `href` (for context menu
    /// actions such as "Open Link in New Tab" and "Copy Link Address").
    ///
    /// # Errors
    /// Returns [`InteractionError`] if hit-testing fails.
    pub fn link_at_point(
        &mut self,
        root_x: f32,
        root_y: f32,
    ) -> Result<Option<String>, InteractionError> {
        let hit = self.hit_test_point(root_x, root_y)?;
        self.link_for_dom_hit(&hit)
    }

    /// Handles a genuine pointer-down event reusing a painted
    /// [`ViewportRenderer`]'s cached `HitTestScene` (zero duplicate layout).
    ///
    /// # Errors
    /// Returns [`InteractionError`] if hit-testing, DOM focus, or event dispatch fails.
    pub fn pointer_down_with_renderer(
        &mut self,
        renderer: &ViewportRenderer,
        root_x: f32,
        root_y: f32,
        click_count: usize,
    ) -> Result<PointerDownOutcome, InteractionError> {
        let hit = self.hit_test_point_with_renderer(renderer, root_x, root_y)?;
        self.finish_pointer_down(hit, root_x, root_y, click_count)
    }

    /// Handles a genuine pointer-down event at `(root_x, root_y)` in viewport
    /// CSS coordinates: fires `mousedown`, focuses the hit element on default
    /// action, updates double/triple-click selection, and records the drag
    /// anchor for subsequent [`Self::pointer_move`] / [`Self::pointer_up`].
    ///
    /// Spec: UI Events §5.3 (`mousedown`), WHATWG HTML §6.6.3 (focusing).
    ///
    /// # Errors
    /// Returns [`InteractionError`] if hit-testing, DOM focus, or event dispatch fails.
    pub fn pointer_down(
        &mut self,
        root_x: f32,
        root_y: f32,
        click_count: usize,
    ) -> Result<PointerDownOutcome, InteractionError> {
        let hit = self.hit_test_point(root_x, root_y)?;
        self.finish_pointer_down(hit, root_x, root_y, click_count)
    }

    /// Dispatches one pointer step into the hit's child frame.
    ///
    /// Returns whether the child reported an observable state change; a
    /// `false` answer means the page ignored the input and must not be counted
    /// as a successful interaction.
    #[allow(clippy::too_many_arguments)]
    fn child_pointer(
        &mut self,
        hit: &DomHit,
        pointer: ae_kernel::PointerKind,
        dx: f32,
        dy: f32,
        button: u8,
        click_count: u8,
        modifiers: u8,
    ) -> Result<bool, InteractionError> {
        let (scroll_x, scroll_y) = self.frame_scroll(hit.frame_id)?;
        #[allow(clippy::cast_precision_loss)]
        let x = hit.frame_content_x - scroll_x as f32;
        #[allow(clippy::cast_precision_loss)]
        let y = hit.frame_content_y - scroll_y as f32;
        let request = self.submit_pointer(
            hit.frame_id,
            pointer,
            x,
            y,
            dx,
            dy,
            button,
            click_count,
            modifiers,
        )?;
        match self.await_request(request)? {
            ae_kernel::Outcome::Input(input) => {
                if let Some(frame) = input.frame.as_ref() {
                    let (document, generation) = (self.document, self.surface_generation);
                    self.accept_presented(frame, document, generation);
                }
                Ok(input.changed)
            }
            _ => Err(InteractionError::InvalidState(
                "unexpected pointer outcome".to_owned(),
            )),
        }
    }

    fn finish_pointer_down(
        &mut self,
        hit: DomHit,
        root_x: f32,
        root_y: f32,
        click_count: usize,
    ) -> Result<PointerDownOutcome, InteractionError> {
        let frame_id = hit.frame_id;
        #[allow(clippy::cast_possible_truncation)]
        let applied = self.child_pointer(
            &hit,
            ae_kernel::PointerKind::Down,
            0.0,
            0.0,
            0,
            click_count.min(255) as u8,
            0,
        )?;
        let before_loc = self.frame_location_href(frame_id);
        let Some(element) = hit.element else {
            self.pointer_down_state = Some(PointerDownState {
                frame_id,
                element: None,
                text_anchor: None,
                root_x,
                root_y,
                dragged: false,
                before_loc,
            });
            return Ok(PointerDownOutcome {
                hit,
                default_allowed: applied,
                selection_changed: false,
            });
        };
        let (client_x, client_y) =
            self.client_coords(frame_id, hit.frame_content_x, hit.frame_content_y)?;
        let down_allowed =
            self.fire_mouse_event(frame_id, element, HostMouseEvent::Down, client_x, client_y)?;
        let mut selection_changed = false;
        let mut text_anchor = None;
        if down_allowed {
            let _ = self.refresh_frame_focusables(frame_id);
            if let Some(target_stop) = self.stop_id_for_slot(frame_id, element) {
                self.advance_focus_until(frame_id, target_stop)?;
            } else {
                self.apply_dom_focus(frame_id, Some(element))?;
            }
            self.set_focus_visible(false)?;
            selection_changed =
                self.apply_pointer_down_selection(frame_id, element, click_count)?;
            text_anchor = self.first_text_anchor(frame_id, element)?;
        }
        self.pointer_down_state = Some(PointerDownState {
            frame_id,
            element: Some(element),
            text_anchor,
            root_x,
            root_y,
            dragged: false,
            before_loc,
        });
        Ok(PointerDownOutcome {
            hit,
            default_allowed: down_allowed || applied,
            selection_changed,
        })
    }

    /// Updates CSS `:hover` state, link-hover preview, and drag text selection
    /// reusing a painted [`ViewportRenderer`]'s cached `HitTestScene`.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if hit-testing or DOM updates fail.
    pub fn pointer_move_with_renderer(
        &mut self,
        renderer: &ViewportRenderer,
        root_x: f32,
        root_y: f32,
        dragging: bool,
    ) -> Result<HoverOutcome, InteractionError> {
        let hit = self.hit_test_point_with_renderer(renderer, root_x, root_y)?;
        self.finish_pointer_move(&hit, root_x, root_y, dragging)
    }

    /// Updates CSS `:hover` state, link-hover preview, and (when `dragging`)
    /// live text selection from the pointer-down anchor to `(root_x, root_y)`.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if hit-testing or DOM updates fail.
    pub fn pointer_move(
        &mut self,
        root_x: f32,
        root_y: f32,
        dragging: bool,
    ) -> Result<HoverOutcome, InteractionError> {
        let hit = self.hit_test_point(root_x, root_y)?;
        self.finish_pointer_move(&hit, root_x, root_y, dragging)
    }

    fn finish_pointer_move(
        &mut self,
        hit: &DomHit,
        root_x: f32,
        root_y: f32,
        dragging: bool,
    ) -> Result<HoverOutcome, InteractionError> {
        let frame_id = hit.frame_id;
        let (dx, dy) = self
            .pointer_down_state
            .as_ref()
            .filter(|down| down.frame_id == frame_id)
            .map_or((0.0, 0.0), |down| {
                (root_x - down.root_x, root_y - down.root_y)
            });
        let applied = self.child_pointer(hit, ae_kernel::PointerKind::Move, dx, dy, 0, 0, 0)?;
        let mut outcome = HoverOutcome {
            applied,
            ..HoverOutcome::default()
        };
        let hover_changed = {
            let frame = self.frame_mut(frame_id)?;
            let current_hover = frame
                .view
                .embed()
                .document()
                .and_then(|doc| doc.hovered_element());
            if current_hover == hit.element {
                false
            } else {
                frame.view.embed_mut().with_document_mut(|document| {
                    document.set_hovered_element(hit.element);
                    Ok(())
                })?;
                frame.cached_layout.borrow_mut().take();
                true
            }
        };
        outcome.hover_changed = hover_changed;
        if let Some(element) = hit.element {
            let frame = self.frame_ref(frame_id)?;
            if let Some(document) = frame.view.embed().document()
                && let Ok(Some((href, _))) = link_target_at(&document, element)
            {
                outcome.hovered_link = match resolve_click_navigation(&frame.url, &href, None) {
                    Some(
                        ClickNavigation::Load(url)
                        | ClickNavigation::Fragment(url)
                        | ClickNavigation::NewTab(url)
                        | ClickNavigation::Post { url, .. },
                    ) => Some(url),
                    None => None,
                };
            }
        }
        if dragging
            && let Some(mut down) = self.pointer_down_state.clone()
            && down.frame_id == frame_id
        {
            let dx = root_x - down.root_x;
            let dy = root_y - down.root_y;
            if dx * dx + dy * dy >= 16.0 {
                down.dragged = true;
                if let (Some((anchor_node, anchor_off)), Some(target_el)) =
                    (down.text_anchor, hit.element)
                    && let Some((end_node, end_len)) = self.last_text_anchor(frame_id, target_el)?
                {
                    let frame = self.frame_mut(frame_id)?;
                    let _ = frame.view.embed_mut().with_document_mut(|document| {
                        document.set_selection(anchor_node, anchor_off, end_node, end_len)
                    });
                    outcome.selection_changed = true;
                }
            }
            self.pointer_down_state = Some(down);
        }
        Ok(outcome)
    }

    /// Completes a genuine pointer press reusing a painted
    /// [`ViewportRenderer`]'s cached `HitTestScene`.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if hit-testing, DOM dispatch, or activation fails.
    pub fn pointer_up_with_renderer(
        &mut self,
        renderer: &ViewportRenderer,
        root_x: f32,
        root_y: f32,
    ) -> Result<ClickOutcome, InteractionError> {
        let hit = self.hit_test_point_with_renderer(renderer, root_x, root_y)?;
        self.finish_pointer_up(hit)
    }

    /// Completes a genuine pointer press at `(root_x, root_y)`: fires `mouseup`,
    /// and when the gesture was not a text-selection drag, fires `click` and
    /// runs link/control activation unless canceled by `preventDefault()`.
    ///
    /// Spec: UI Events §5.3 (`mouseup`, `click`), WHATWG HTML §6.5.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if hit-testing, DOM dispatch, or activation fails.
    pub fn pointer_up(
        &mut self,
        root_x: f32,
        root_y: f32,
    ) -> Result<ClickOutcome, InteractionError> {
        let hit = self.hit_test_point(root_x, root_y)?;
        self.finish_pointer_up(hit)
    }

    fn finish_pointer_up(&mut self, hit: DomHit) -> Result<ClickOutcome, InteractionError> {
        let down = self.pointer_down_state.take();
        let dragging = down.as_ref().is_some_and(|d| d.dragged);
        // The child completes the gesture (mouseup, and click unless a text
        // drag was in progress) even when the host cannot name a shadow slot.
        let applied = self.child_pointer(
            &hit,
            ae_kernel::PointerKind::Up,
            0.0,
            0.0,
            0,
            u8::from(!dragging),
            0,
        )?;
        let target_element = hit
            .element
            .or_else(|| down.as_ref().and_then(|d| d.element));
        let Some(element) = target_element else {
            return Ok(ClickOutcome {
                navigation: self.resolved_hit_navigation(&hit)?,
                hit,
                activated: applied,
                applied,
            });
        };
        let frame_id = hit.frame_id;
        let (client_x, client_y) =
            self.client_coords(frame_id, hit.frame_content_x, hit.frame_content_y)?;
        self.fire_mouse_event(frame_id, element, HostMouseEvent::Up, client_x, client_y)?;

        let has_drag_selection = down.as_ref().is_some_and(|d| d.dragged)
            && self
                .frame_ref(frame_id)
                .ok()
                .and_then(|f| f.view.embed().document())
                .and_then(|doc| doc.extract_selection().ok())
                .is_some_and(|sel| !sel.is_empty());
        if has_drag_selection {
            return Ok(ClickOutcome {
                hit,
                navigation: None,
                activated: false,
                applied,
            });
        }

        let before_loc = down
            .and_then(|d| d.before_loc)
            .or_else(|| self.frame_location_href(frame_id));
        let activated =
            self.fire_mouse_event(frame_id, element, HostMouseEvent::Click, client_x, client_y)?;
        let mut navigation = if activated {
            self.activation_target(frame_id, element)?
        } else {
            None
        };
        if navigation.is_none() {
            navigation = self.take_pending_location_navigation(frame_id);
        }
        if navigation.is_none() {
            navigation = self.script_location_navigation(frame_id, before_loc.as_deref())?;
        }
        Ok(ClickOutcome {
            hit,
            navigation,
            activated,
            applied,
        })
    }

    fn client_coords(
        &self,
        frame_id: FrameId,
        frame_content_x: f32,
        frame_content_y: f32,
    ) -> Result<(f64, f64), InteractionError> {
        let (scroll_x, scroll_y) = self.frame_scroll(frame_id)?;
        #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
        let sx = scroll_x as f32;
        #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
        let sy = scroll_y as f32;
        Ok((
            f64::from(frame_content_x - sx),
            f64::from(frame_content_y - sy),
        ))
    }

    fn apply_pointer_down_selection(
        &mut self,
        frame_id: FrameId,
        element: NodeSlot,
        click_count: usize,
    ) -> Result<bool, InteractionError> {
        let is_control = {
            let frame = self.frame_ref(frame_id)?;
            frame
                .view
                .embed()
                .document()
                .is_some_and(|doc| is_text_entry_control(&doc, element).unwrap_or(false))
        };
        if is_control {
            let dom_val = self
                .frame_mut(frame_id)?
                .view
                .embed_mut()
                .with_document_mut(|doc| doc.control_value(element))
                .unwrap_or_default();
            let edit = self.control_edits.entry((frame_id, element)).or_default();
            edit.sync_with_dom(&dom_val);
            if click_count >= 2 {
                edit.select_all();
                return Ok(true);
            }
            return Ok(edit.clear_selection());
        }
        if click_count >= 2
            && let Some((node, end)) = self.last_text_anchor(frame_id, element)?
        {
            let frame = self.frame_mut(frame_id)?;
            let _ = frame
                .view
                .embed_mut()
                .with_document_mut(|doc| doc.set_selection(node, 0, node, end));
            return Ok(true);
        }
        let frame = self.frame_mut(frame_id)?;
        let had = frame
            .view
            .embed()
            .document()
            .is_some_and(|doc| doc.selection().range().is_some());
        if had {
            let _ = frame.view.embed_mut().with_document_mut(|doc| {
                doc.clear_selection();
                Ok(())
            });
        }
        Ok(had)
    }

    fn first_text_anchor(
        &self,
        frame_id: FrameId,
        element: NodeSlot,
    ) -> Result<Option<(NodeSlot, u32)>, InteractionError> {
        let frame = self.frame_ref(frame_id)?;
        let Some(doc) = frame.view.embed().document() else {
            return Ok(None);
        };
        if let Some(node) = first_descendant_text_node(&doc, element)? {
            return Ok(Some((node, 0)));
        }
        Ok(None)
    }

    fn last_text_anchor(
        &self,
        frame_id: FrameId,
        element: NodeSlot,
    ) -> Result<Option<(NodeSlot, u32)>, InteractionError> {
        let frame = self.frame_ref(frame_id)?;
        let Some(doc) = frame.view.embed().document() else {
            return Ok(None);
        };
        Ok(last_filled_text_node(&doc, element)?)
    }

    /// Clicks at `(root_x, root_y)` in viewport coordinates: dispatches trusted
    /// `mousedown`, `mouseup`, and `click` events at the hit element, focuses
    /// it on the mouse-down default action, and runs the click activation
    /// behavior (following a link, toggling a checkbox or radio) unless a
    /// listener canceled the event.
    ///
    /// Spec: WHATWG HTML §6.5 (activation behavior), UI Events §3.2/§5.3, and
    /// WHATWG DOM §2.9. The returned [`ClickOutcome::navigation`] is the URL a
    /// link activation requests, resolved against the frame's URL; the caller
    /// decides whether to fetch it (see [`Self::navigate_to_url`]). Form
    /// submission, `javascript:` URLs, and same-document fragment scrolling
    /// are not activated here and are reported as no navigation.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if hit-testing, DOM focus, or event
    /// dispatch fails (including a throwing listener).
    pub fn click_at(&mut self, root_x: f32, root_y: f32) -> Result<ClickOutcome, InteractionError> {
        let hit = self.hit_test_point(root_x, root_y)?;
        let _ = self.child_pointer(&hit, ae_kernel::PointerKind::Down, 0.0, 0.0, 0, 1, 0)?;
        let Some(element) = hit.element else {
            let applied =
                self.child_pointer(&hit, ae_kernel::PointerKind::Up, 0.0, 0.0, 0, 1, 0)?;
            return Ok(ClickOutcome {
                hit: hit.clone(),
                navigation: self.resolved_hit_navigation(&hit)?,
                activated: applied,
                applied,
            });
        };
        let frame_id = hit.frame_id;
        // A click point is in viewport coordinates; a DOM event reports client
        // coordinates, which are content coordinates minus the frame's scroll.
        let (scroll_x, scroll_y) = self.frame_scroll(frame_id)?;
        #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
        let scroll_x = scroll_x as f32;
        #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
        let scroll_y = scroll_y as f32;
        let client_x = f64::from(hit.frame_content_x - scroll_x);
        let client_y = f64::from(hit.frame_content_y - scroll_y);

        let before_loc = self.frame_location_href(frame_id);
        let down_allowed =
            self.fire_mouse_event(frame_id, element, HostMouseEvent::Down, client_x, client_y)?;
        if down_allowed {
            // The mouse-down default action focuses the nearest focusable
            // ancestor; `apply_dom_focus` walks the frame's focus map.
            if let Some(target_stop) = self.stop_id_for_slot(frame_id, element) {
                self.advance_focus_until(frame_id, target_stop)?;
            } else {
                self.apply_dom_focus(frame_id, Some(element))?;
            }
            // A pointer click focuses without matching `:focus-visible`.
            self.set_focus_visible(false)?;
        }
        let applied = self.child_pointer(&hit, ae_kernel::PointerKind::Up, 0.0, 0.0, 0, 1, 0)?;
        self.fire_mouse_event(frame_id, element, HostMouseEvent::Up, client_x, client_y)?;
        let activated =
            self.fire_mouse_event(frame_id, element, HostMouseEvent::Click, client_x, client_y)?;
        let mut navigation = if activated {
            self.activation_target(frame_id, element)?
        } else {
            None
        };
        if navigation.is_none() {
            navigation = self.take_pending_location_navigation(frame_id);
        }
        if navigation.is_none() {
            navigation = self.script_location_navigation(frame_id, before_loc.as_deref())?;
        }
        Ok(ClickOutcome {
            hit,
            navigation,
            activated,
            applied,
        })
    }

    /// Reads the frame's current script `location.href` when a JS realm exists.
    fn frame_location_href(&mut self, frame_id: FrameId) -> Option<String> {
        self.evaluate_in_frame(frame_id, "location.href").ok()
    }

    /// Consumes a JS-initiated `location.href = ...` / `location.assign(...)` /
    /// `location.replace(...)` / `location.reload()` request from the root
    /// frame (WHATWG HTML §7.2.4), enforcing cross-scheme isolation so an
    /// `http:`/`https:` page can never navigate to `file:` or `about:` URLs.
    pub fn take_root_pending_navigation(&mut self) -> Option<ClickNavigation> {
        let root = self.root_frame();
        self.take_pending_location_navigation(root)
    }

    fn take_pending_location_navigation(&mut self, frame_id: FrameId) -> Option<ClickNavigation> {
        let (frame_url, pending) = {
            let frame = self.frame_mut(frame_id).ok()?;
            let pending = frame.view.take_pending_navigation()?;
            (frame.url.clone(), pending)
        };
        if pending.reload {
            return resolve_pending_location_navigation(&frame_url, &frame_url);
        }
        resolve_pending_location_navigation(&frame_url, &pending.url)
    }

    /// Synchronizes the root frame's displayed URL with `location.href` when a
    /// same-origin client-side SPA transition (`history.pushState` /
    /// `history.replaceState`, WHATWG HTML §7.2.2.2) updated `location.href`
    /// without requesting a full document reload, and records the corresponding
    /// same-document entry in [`SessionHistory`] so Back/Forward traverses SPA
    /// routes cleanly.
    pub fn sync_root_spa_url(&mut self) -> Option<String> {
        let root = self.root_frame();
        let current = self.frame_ref(root).ok()?.url.clone();
        let after = self.frame_location_href(root)?;
        if after == current || after == "about:blank" {
            return None;
        }
        let same_origin = geometry::url_origin(&current)
            .zip(geometry::url_origin(&after))
            .is_some_and(|(a, b)| a.eq_ignore_ascii_case(&b));
        if !same_origin {
            return None;
        }
        self.save_current_entry_view_state();
        let js_len = self
            .evaluate_in_frame(root, "history.length")
            .ok()
            .and_then(|raw| raw.trim().parse::<usize>().ok())
            .unwrap_or(self.last_js_history_len.saturating_add(1));
        let history_res = if js_len > self.last_js_history_len {
            self.history.push_state(&after, NavigateDisposition::Allow)
        } else {
            self.history
                .replace_state(&after, NavigateDisposition::Allow)
        };
        if history_res.is_ok() {
            self.last_js_history_len = js_len;
        }
        if let Ok(frame) = self.frame_mut(root) {
            frame.url.clone_from(&after);
        }
        Some(after)
    }

    fn sync_js_history_len(&mut self) {
        let root = self.root_frame();
        if let Some(len) = self
            .evaluate_in_frame(root, "history.length")
            .ok()
            .and_then(|raw| raw.trim().parse::<usize>().ok())
        {
            self.last_js_history_len = len;
        }
    }

    /// Detects a programmatic `Location` navigation (`location.href = ...`,
    /// `location.assign(...)`, `location.replace(...)`) initiated by a script
    /// event handler.
    ///
    /// Spec: WHATWG HTML §7.2.4 (`Location` interface). Distinguishes
    /// `Location` navigations (which reset `history.state` to `null`) from
    /// stateful same-document `history.pushState(state, ...)` calls (§7.2.2.2)
    /// so SPA state updates do not trigger redundant full reloads while
    /// programmatic redirects (such as Turbo Drive / click handlers calling
    /// `preventDefault()` followed by `location.href = target`) navigate.
    fn script_location_navigation(
        &mut self,
        frame_id: FrameId,
        before_loc: Option<&str>,
    ) -> Result<Option<ClickNavigation>, InteractionError> {
        let Some(after_loc) = self.frame_location_href(frame_id) else {
            return Ok(None);
        };
        if before_loc == Some(after_loc.as_str()) {
            return Ok(None);
        }
        let state_is_null = self
            .evaluate_in_frame(frame_id, "history.state === null")
            .is_ok_and(|v| v == "true");
        if !state_is_null {
            return Ok(None);
        }
        let frame_url = self.frame_ref(frame_id)?.url.clone();
        Ok(resolve_click_navigation(&frame_url, &after_loc, None))
    }

    /// The frame's stored viewport scroll offset in CSS pixels.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the frame is unknown.
    pub fn frame_scroll(&self, frame_id: FrameId) -> Result<(i32, i32), InteractionError> {
        let frame = self.frame_ref(frame_id)?;
        let Some(document) = frame.view.embed().document() else {
            return Err(InteractionError::InvalidState(
                "frame has no live document".to_owned(),
            ));
        };
        Ok(document.scroll_offset())
    }

    /// Dispatches one host mouse event at `element` inside `frame_id` and
    /// returns whether the default action may proceed.
    ///
    /// Spec: WHATWG DOM §2.9 ("dispatch") — an uncaught exception or watchdog
    /// eval-deadline yield inside a page event listener is recorded in
    /// `script_errors` and must never abort the browser window; default
    /// link/control activation proceeds unless `preventDefault()` ran.
    fn fire_mouse_event(
        &mut self,
        frame_id: FrameId,
        element: NodeSlot,
        kind: HostMouseEvent,
        client_x: f64,
        client_y: f64,
    ) -> Result<bool, InteractionError> {
        self.had_script_interaction = true;
        let result = {
            let frame = self.frame_mut(frame_id)?;
            let res = frame
                .view
                .embed_mut()
                .fire_mouse_event(element, kind, client_x, client_y, 0);
            frame.cached_layout.borrow_mut().take();
            res
        };
        match result {
            Ok(allowed) => Ok(allowed),
            Err(EmbedError::Session(err)) => {
                self.script_errors.push(err.to_string());
                Ok(true)
            }
            Err(other) => Err(InteractionError::Embed(other)),
        }
    }

    /// Runs the activation behavior for a completed click at `element` and
    /// returns the navigation it requests, if any.
    ///
    /// Spec: WHATWG HTML §6.5 (activation behavior), §4.5.1 (`a`/`area` with an
    /// `href`), §4.10.22.2 (`implicit submission`), §4.10.22.3 (the form
    /// submission algorithm), and §4.10.5.1.4 (checkbox/radio checkedness
    /// toggling). A submit button wins over an enclosing link, which is the
    /// order the activation behavior list runs.
    fn activation_target(
        &mut self,
        frame_id: FrameId,
        element: NodeSlot,
    ) -> Result<Option<ClickNavigation>, InteractionError> {
        let frame = self.frame_mut(frame_id)?;
        let frame_url = frame.url.clone();
        let submission = frame.view.embed_mut().with_document_mut(|document| {
            activate_control(document, element)?;
            if document.is_submitter(element)? {
                return document.form_submission(element);
            }
            Ok(None)
        })?;
        frame.cached_layout.borrow_mut().take();
        if let Some(submission) = submission {
            return Ok(Some(submission_navigation(submission)?));
        }
        let link = frame
            .view
            .embed_mut()
            .with_document_mut(|document| link_target_at(document, element))?;
        let Some((href, target)) = link else {
            return Ok(None);
        };
        Ok(resolve_click_navigation(
            &frame_url,
            &href,
            target.as_deref(),
        ))
    }

    /// Activates the currently focused element with `Enter` (`is_enter == true`)
    /// or `Space` (`is_enter == false`):
    /// - `Enter` on `<a href>`, `<button>`, or `<input type="submit|button">`
    ///   dispatches trusted `click` (respecting `preventDefault()`) and follows
    ///   any link/form navigation.
    /// - `Enter` inside `<textarea>` inserts a newline.
    /// - `Enter` inside a form text field runs implicit form submission.
    /// - `Space` on `<button>` or `<input type="checkbox|radio|submit|button">`
    ///   dispatches trusted `click` and runs activation (toggling checkedness).
    ///
    /// Spec: WHATWG HTML §6.5, §4.10.22.2, UI Events §5.6.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if DOM inspection or event dispatch fails.
    pub fn activate_focused_with_key(
        &mut self,
        is_enter: bool,
    ) -> Result<Option<ClickNavigation>, InteractionError> {
        let focused = self.kernel.focused();
        let frame_id = focused.frame_id;
        let info = {
            let frame = self.frame_ref(frame_id)?;
            let Some(doc) = frame.view.embed().document() else {
                return Ok(None);
            };
            let Some(slot) = doc.focused_element() else {
                return Ok(None);
            };
            let tag = doc.element_local_name(slot)?.to_ascii_lowercase();
            let input_type = doc
                .attribute(slot, "type")?
                .map_or_else(|| "text".to_owned(), str::to_ascii_lowercase);
            let has_link = link_target_at(&doc, slot)?.is_some();
            (slot, tag, input_type, has_link)
        };
        let (slot, tag, input_type, has_link) = info;
        if is_enter && tag == "textarea" {
            let _ = self.type_into_focused("\n")?;
            return Ok(None);
        }
        // The child owns the document: press the same key there so its own
        // activation (checkbox toggle, button click) runs, not just the copy.
        let (name, code) = if is_enter {
            ("Enter", "Enter")
        } else {
            (" ", "Space")
        };
        if let Ok(request) =
            self.submit_key(frame_id, ae_kernel::KeyKind::Down, name, code, "", 0, false)
            && let Ok(ae_kernel::Outcome::Input(input)) = self.await_request(request)
            && let Some(frame) = input.frame.as_ref()
        {
            let (document, generation) = (self.document, self.surface_generation);
            self.accept_presented(frame, document, generation);
        }
        let clickable = if is_enter {
            has_link
                || tag == "button"
                || (tag == "input" && matches!(input_type.as_str(), "submit" | "button" | "reset"))
        } else {
            tag == "button"
                || (tag == "input"
                    && matches!(
                        input_type.as_str(),
                        "checkbox" | "radio" | "submit" | "button" | "reset"
                    ))
        };
        if clickable {
            let before_loc = self.frame_location_href(frame_id);
            let activated =
                self.fire_mouse_event(frame_id, slot, HostMouseEvent::Click, 0.0, 0.0)?;
            let mut navigation = if activated {
                self.activation_target(frame_id, slot)?
            } else {
                None
            };
            if navigation.is_none() {
                navigation = self.script_location_navigation(frame_id, before_loc.as_deref())?;
            }
            return Ok(navigation);
        }
        if is_enter {
            return self.submit_focused_form().or(Ok(None));
        }
        Ok(None)
    }

    /// Whether the currently focused DOM element is an `<input type="password">`.
    #[must_use]
    pub fn is_focused_secure_field(&self) -> bool {
        let focused = self.kernel.focused();
        let Ok(frame) = self.frame_ref(focused.frame_id) else {
            return false;
        };
        let Some(doc) = frame.view.embed().document() else {
            return false;
        };
        doc.focused_element()
            .is_some_and(|slot| is_password_input(&doc, slot).unwrap_or(false))
    }

    /// Whether the currently focused DOM element accepts typed text input.
    #[must_use]
    pub fn is_focused_text_entry(&self) -> bool {
        let focused = self.kernel.focused();
        let Ok(frame) = self.frame_ref(focused.frame_id) else {
            return false;
        };
        let Some(doc) = frame.view.embed().document() else {
            return false;
        };
        doc.focused_element().is_some_and(|slot| {
            is_text_entry_control(&doc, slot).unwrap_or(false)
                || doc.is_editable(slot).unwrap_or(false)
        })
    }

    /// Whether the currently focused control has an active marked-text (IME) range.
    #[must_use]
    pub fn has_marked_text(&self) -> bool {
        let focused = self.kernel.focused();
        let Ok(frame) = self.frame_ref(focused.frame_id) else {
            return false;
        };
        let Some(slot) = frame
            .view
            .embed()
            .document()
            .and_then(|doc| doc.focused_element())
        else {
            return false;
        };
        self.control_edits
            .get(&(focused.frame_id, slot))
            .is_some_and(input_edit::ControlEditSession::has_marked_text)
    }

    /// Returns the `id` attribute of the currently focused DOM element, if any.
    ///
    /// Queried from the child that owns the document, so it reflects focus
    /// changes made in the page itself.
    #[must_use]
    pub fn focused_element_id(&mut self) -> Option<String> {
        self.focused_dom_id().ok().flatten()
    }

    /// Runs the implicit submission algorithm for the focused field
    /// (`Enter` in a text control) and returns the navigation it requests.
    ///
    /// Spec: WHATWG HTML §4.10.22.2. The default button is the first submit
    /// button owned by the form; a form without one submits the form itself.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when no control is focused or the DOM read
    /// fails.
    pub fn submit_focused_form(&mut self) -> Result<Option<ClickNavigation>, InteractionError> {
        let focused = self.kernel.focused();
        let frame = self.frame_mut(focused.frame_id)?;
        let submission = frame.view.embed_mut().with_document_mut(|document| {
            let Some(focused) = document.focused_element() else {
                return Err(DomError::InvalidState);
            };
            let Some(form) = document.form_owner(focused)? else {
                return Ok(None);
            };
            let submitter = document.implicit_submission(form)?;
            document.form_submission_for(form, submitter)
        })?;
        submission.map(submission_navigation).transpose()
    }

    /// Performs one [`ClickNavigation`] and returns the navigation receipt.
    ///
    /// # Errors
    /// Returns [`InteractionError`] for an unsupported or unloadable target or
    /// a navigation/history failure.
    pub fn navigate(
        &mut self,
        navigation: ClickNavigation,
    ) -> Result<(ProcessId, FrameRenderReceipt), InteractionError> {
        match navigation {
            ClickNavigation::Load(url) | ClickNavigation::NewTab(url) => self.navigate_to_url(&url),
            ClickNavigation::Fragment(url) => self.navigate_fragment(&url),
            ClickNavigation::Post {
                url,
                body,
                content_type,
            } => {
                let fetched =
                    ae_shell_headless::net_loader::fetch_document_post(&url, &body, &content_type)
                        .map_err(|error| InteractionError::Network(error.to_string()))?;
                self.navigate_root(&fetched.final_url, &fetched.html)
            }
        }
    }

    /// Performs a same-document `#fragment` navigation on the root frame:
    /// updates session history without reloading the document and scrolls the
    /// indicated element into view (WHATWG HTML §7.4.2.2 / §7.4.6.3).
    ///
    /// # Errors
    /// Returns [`InteractionError`] if history update, layout, or compositing fails.
    pub fn navigate_fragment(
        &mut self,
        target_url: &str,
    ) -> Result<(ProcessId, FrameRenderReceipt), InteractionError> {
        let root = self.root_frame();
        if target_url != self.current_url() {
            self.save_current_entry_view_state();
            self.refresh_active_history_snapshot()?;
            let _ = self
                .history
                .navigate(target_url, NavigateDisposition::Allow)?;
        }
        let current = self.history.current().url;
        self.frame_mut(root)?.url.clone_from(&current);
        let _ = self.scroll_to_url_fragment(&current)?;
        let pid = self.kernel.root_process()?;
        let receipt = self.composite_frame(root)?;
        Ok((pid, receipt))
    }

    /// Scrolls the root frame to the `#fragment` target encoded in `url`
    /// (`id` attribute, `<a name="...">`, or top of document for empty/`#top`).
    ///
    /// Spec: WHATWG HTML §7.4.6.3 ("Scrolling to a fragment").
    ///
    /// # Errors
    /// Returns [`InteractionError`] when layout or scrolling fails.
    pub fn scroll_to_url_fragment(&mut self, url: &str) -> Result<bool, InteractionError> {
        let Some((_, raw_fragment)) = url.split_once('#') else {
            self.scroll_to(0, 0)?;
            return Ok(false);
        };
        let decoded = ae_url::percent_decode_str(raw_fragment);
        if decoded.is_empty() || decoded.eq_ignore_ascii_case("top") {
            self.scroll_to(0, 0)?;
            return Ok(true);
        }
        let target_slot = self.with_root_document(|doc| find_fragment_target(doc, &decoded))??;
        let Some(slot) = target_slot else {
            return Ok(false);
        };
        if let Some(bounds) = self.node_bounds_in_root(slot)? {
            #[allow(clippy::cast_possible_truncation)]
            let target_y = bounds.y.max(0.0).round() as i32;
            self.scroll_to(0, target_y)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Navigates the root frame to `url`, fetching `http`/`https` documents
    /// through the network loader and reading `file` documents from disk.
    ///
    /// # Errors
    /// Returns [`InteractionError`] for an unsupported scheme, a fetch failure,
    /// an unreadable file, or a navigation/history failure.
    pub fn navigate_to_url(
        &mut self,
        url: &str,
    ) -> Result<(ProcessId, FrameRenderReceipt), InteractionError> {
        let parsed = Url::parse(url)
            .map_err(|error| InteractionError::Network(format!("invalid URL {url}: {error}")))?;
        match parsed.protocol().as_str() {
            "http:" | "https:" => {
                let fetched = ae_shell_headless::net_loader::fetch_document(&parsed.href())
                    .map_err(|error| InteractionError::Network(error.to_string()))?;
                self.navigate_root(&fetched.final_url, &fetched.html)
            }
            "file:" => {
                let decoded = ae_url::percent_decode_str(parsed.pathname().trim_start_matches('/'));
                let path = format!("/{decoded}");
                let html = std::fs::read_to_string(&path).map_err(|error| {
                    InteractionError::Network(format!("cannot read {path}: {error}"))
                })?;
                self.navigate_root(&parsed.href(), &html)
            }
            scheme => Err(InteractionError::Network(format!(
                "unsupported navigation scheme {scheme}"
            ))),
        }
    }

    /// Advances `Tab` focus to the next stop across root and cross-site child frames.
    ///
    /// Refreshes focusable elements before stepping so dynamically added,
    /// hidden, or disabled elements follow WHATWG HTML §6.6.3 sequential
    /// navigation order. Tab is a keyboard interaction, so the new focus
    /// matches `:focus-visible` (Selectors 4 §8.2).
    ///
    /// # Errors
    /// Returns [`InteractionError`] if focus traversal or DOM focus sync fails.
    pub fn tab_next(&mut self) -> Result<(FocusTarget, Option<String>), InteractionError> {
        self.refresh_all_focusables()?;
        let target = self.kernel.focus_next()?;
        let focused_id = self.sync_dom_focus_to_target(target)?;
        self.set_focus_visible(true)?;
        Ok((target, focused_id))
    }

    /// Records whether the current focus should match `:focus-visible`.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the root frame has no live document.
    pub fn set_focus_visible(&mut self, visible: bool) -> Result<(), InteractionError> {
        // The flag belongs to the document that owns the focused element, which
        // for a cross-process `Tab` stop is the child frame, not the root.
        let focused = self.kernel.focused();
        let frame = self.frame_mut(focused.frame_id)?;
        frame.view.embed_mut().with_document_mut(|document| {
            document.set_focus_visible(visible);
            Ok(())
        })?;
        frame.cached_layout.borrow_mut().take();
        Ok(())
    }

    /// Moves `Shift+Tab` focus to the previous stop across root and child frames.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if focus traversal or DOM focus sync fails.
    pub fn tab_prev(&mut self) -> Result<(FocusTarget, Option<String>), InteractionError> {
        self.refresh_all_focusables()?;
        let target = self.kernel.focus_prev()?;
        let focused_id = self.sync_dom_focus_to_target(target)?;
        self.set_focus_visible(true)?;
        Ok((target, focused_id))
    }

    fn refresh_all_focusables(&mut self) -> Result<(), InteractionError> {
        let frame_ids: Vec<FrameId> = self.frames.keys().copied().collect();
        for frame_id in frame_ids {
            self.refresh_frame_focusables(frame_id)?;
        }
        Ok(())
    }

    fn refresh_frame_focusables(&mut self, frame_id: FrameId) -> Result<(), InteractionError> {
        let request = self.submit_focusables(frame_id)?;
        let ae_kernel::Outcome::Focusables(new_map) = self.await_request(request)? else {
            return Err(InteractionError::InvalidState(
                "unexpected focusables outcome".to_owned(),
            ));
        };
        let changed = self.frame_ref(frame_id)?.focus_map != new_map;
        if !changed {
            return Ok(());
        }
        let stops: Vec<u32> = new_map.iter().map(|(id, _)| *id).collect();
        let current_focused = self
            .frame_ref(frame_id)?
            .view
            .embed()
            .document()
            .and_then(|doc| doc.focused_element());
        self.frame_mut(frame_id)?.focus_map = new_map;
        self.kernel.set_focusables(frame_id, &stops)?;
        if let Some(slot) = current_focused
            && let Some(local_id) = self.stop_id_for_slot(frame_id, slot)
        {
            let _ = self.advance_focus_until(frame_id, local_id);
        }
        Ok(())
    }

    /// Resolves a child focus label (`tag#id`) to a shadow slot.
    fn stop_slot(&self, frame_id: FrameId, label: &str) -> Option<NodeSlot> {
        let (_, id) = label.rsplit_once('#')?;
        if id.is_empty() {
            return None;
        }
        self.shadow_element(frame_id, Some(id))
    }

    /// The local stop id whose element is `slot`.
    fn stop_id_for_slot(&self, frame_id: FrameId, slot: NodeSlot) -> Option<u32> {
        let frame = self.frame_ref(frame_id).ok()?;
        frame
            .focus_map
            .iter()
            .find_map(|(id, label)| (self.stop_slot(frame_id, label) == Some(slot)).then_some(*id))
    }

    /// Types `text` into the currently focused form control (`<input>`/`<textarea>`)
    /// or `contenteditable` element, honoring caret position and active selection,
    /// and re-compositing the owning frame.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if no editable element is focused or paint fails.
    pub fn type_into_focused(&mut self, text: &str) -> Result<String, InteractionError> {
        let focused = self.kernel.focused();
        let frame_id = focused.frame_id;
        let control_info = self.focused_text_control_info(frame_id)?;
        if let Some((slot, dom_value, is_password)) = control_info {
            let next_value = {
                let edit = self.control_edits.entry((frame_id, slot)).or_default();
                edit.sync_with_dom(&dom_value);
                edit.insert_text(text).to_owned()
            };
            self.write_control_value(frame_id, slot, &next_value, is_password)?;
            self.push_control_value(frame_id, &next_value);
            let _ = self.composite_frame(frame_id)?;
            return Ok(next_value);
        }
        let frame = self.frame_mut(frame_id)?;
        let resulting_value = frame.view.embed_mut().with_document_mut(|document| {
            let Some(slot) = document.focused_element() else {
                return Err(DomError::InvalidState);
            };
            if document.is_editable(slot)? {
                let end = document.node_length(slot)?;
                document.set_selection(slot, end, slot, end)?;
                document.set_user_activation(true);
                document.insert_text(text)?;
                return collect_element_text(document, slot);
            }
            Err(DomError::InvalidState)
        })?;
        frame.cached_layout.borrow_mut().take();
        let _ = self.composite_frame(frame_id)?;
        let _ = self.evaluate_in_frame(
            frame_id,
            &format!(
                "(function(){{var e=document.activeElement;\
             if(e){{e.textContent={resulting_value:?};}}}})()"
            ),
        );
        Ok(resulting_value)
    }

    /// Deletes the active selection or one character before the caret in the
    /// focused control and returns the resulting value or element text.
    ///
    /// Spec: WHATWG HTML §4.10.5.5 (`input` value sanitization runs on each
    /// edit) and §6.6.5 (Backspace deletes backward in an editing host).
    ///
    /// # Errors
    /// Returns [`InteractionError`] when no editable element is focused or
    /// paint fails.
    pub fn backspace_in_focused(&mut self) -> Result<String, InteractionError> {
        let focused = self.kernel.focused();
        let frame_id = focused.frame_id;
        if let Some((slot, dom_value, is_password)) = self.focused_text_control_info(frame_id)? {
            let next_value = {
                let edit = self.control_edits.entry((frame_id, slot)).or_default();
                edit.sync_with_dom(&dom_value);
                edit.backspace().to_owned()
            };
            self.write_control_value(frame_id, slot, &next_value, is_password)?;
            self.push_control_value(frame_id, &next_value);
            let _ = self.composite_frame(frame_id)?;
            return Ok(next_value);
        }
        let frame = self.frame_mut(frame_id)?;
        let resulting = frame.view.embed_mut().with_document_mut(|document| {
            let Some(slot) = document.focused_element() else {
                return Err(DomError::InvalidState);
            };
            if document.is_editable(slot)? {
                if let Some((node, length)) = last_filled_text_node(document, slot)?
                    && length > 0
                {
                    document.delete_data(node, length.saturating_sub(1), 1)?;
                }
                return collect_element_text(document, slot);
            }
            Err(DomError::InvalidState)
        })?;
        frame.cached_layout.borrow_mut().take();
        let _ = self.composite_frame(frame_id)?;
        Ok(resulting)
    }

    /// Deletes the active selection or one character after the caret (`ForwardDelete`).
    ///
    /// # Errors
    /// Returns [`InteractionError`] when no editable control is focused.
    pub fn delete_forward_in_focused(&mut self) -> Result<String, InteractionError> {
        let focused = self.kernel.focused();
        let frame_id = focused.frame_id;
        let Some((slot, dom_value, is_password)) = self.focused_text_control_info(frame_id)? else {
            return Err(InteractionError::Dom(DomError::InvalidState));
        };
        let next_value = {
            let edit = self.control_edits.entry((frame_id, slot)).or_default();
            edit.sync_with_dom(&dom_value);
            edit.delete_forward().to_owned()
        };
        self.write_control_value(frame_id, slot, &next_value, is_password)?;
        self.push_control_value(frame_id, &next_value);
        let _ = self.composite_frame(frame_id)?;
        Ok(next_value)
    }

    /// Moves the caret inside the currently focused text control, optionally
    /// extending selection (`Shift`).
    ///
    /// # Errors
    /// Returns [`InteractionError`] when reading the focused control fails.
    pub fn move_caret_in_focused(
        &mut self,
        dir: CaretMove,
        extend: bool,
    ) -> Result<bool, InteractionError> {
        let focused = self.kernel.focused();
        let frame_id = focused.frame_id;
        let Some((slot, dom_value, _)) = self.focused_text_control_info(frame_id)? else {
            return Ok(false);
        };
        let edit = self.control_edits.entry((frame_id, slot)).or_default();
        edit.sync_with_dom(&dom_value);
        edit.move_caret(dir, extend);
        let range = edit.selection_range().unwrap_or_else(|| {
            let end = edit.text().chars().count();
            (end, end)
        });
        self.push_control_selection(frame_id, range.0, range.1);
        Ok(true)
    }

    /// Updates or begins marked-text (IME) composition inside the focused control.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if no text control is focused or DOM write fails.
    pub fn ime_preedit_in_focused(
        &mut self,
        marked: &str,
        selection_utf16: (u32, u32),
    ) -> Result<String, InteractionError> {
        let focused = self.kernel.focused();
        let frame_id = focused.frame_id;
        let Some((slot, dom_value, is_password)) = self.focused_text_control_info(frame_id)? else {
            return Err(InteractionError::Dom(DomError::InvalidState));
        };
        let next_value = {
            let edit = self.control_edits.entry((frame_id, slot)).or_default();
            edit.sync_with_dom(&dom_value);
            edit.set_marked_text(marked, selection_utf16).to_owned()
        };
        self.write_control_value(frame_id, slot, &next_value, is_password)?;
        let _ = self.submit_ime(frame_id, ae_kernel::ImeKind::Preedit, marked);
        self.push_control_value(frame_id, &next_value);
        let _ = self.composite_frame(frame_id)?;
        Ok(next_value)
    }

    /// Commits marked-text (IME) composition inside the focused control.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if no text control is focused or DOM write fails.
    pub fn ime_commit_in_focused(
        &mut self,
        committed: Option<&str>,
    ) -> Result<String, InteractionError> {
        let focused = self.kernel.focused();
        let frame_id = focused.frame_id;
        let Some((slot, dom_value, is_password)) = self.focused_text_control_info(frame_id)? else {
            return Err(InteractionError::Dom(DomError::InvalidState));
        };
        let next_value = {
            let edit = self.control_edits.entry((frame_id, slot)).or_default();
            edit.sync_with_dom(&dom_value);
            edit.commit_marked_text(committed).to_owned()
        };
        self.write_control_value(frame_id, slot, &next_value, is_password)?;
        let _ = self.submit_ime(
            frame_id,
            ae_kernel::ImeKind::Commit,
            committed.unwrap_or(""),
        );
        self.push_control_value(frame_id, &next_value);
        let _ = self.composite_frame(frame_id)?;
        Ok(next_value)
    }

    /// Cancels active marked-text (IME) composition inside the focused control,
    /// removing uncommitted text while preserving focus.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if DOM write fails.
    pub fn ime_cancel_in_focused(&mut self) -> Result<bool, InteractionError> {
        let focused = self.kernel.focused();
        let frame_id = focused.frame_id;
        let Some((slot, dom_value, is_password)) = self.focused_text_control_info(frame_id)? else {
            return Ok(false);
        };
        let cancelled = {
            let edit = self.control_edits.entry((frame_id, slot)).or_default();
            edit.sync_with_dom(&dom_value);
            if !edit.cancel_marked_text() {
                return Ok(false);
            }
            edit.text().to_owned()
        };
        self.write_control_value(frame_id, slot, &cancelled, is_password)?;
        let _ = self.submit_ime(frame_id, ae_kernel::ImeKind::Cancel, "");
        self.push_control_value(frame_id, &cancelled);
        let _ = self.composite_frame(frame_id)?;
        Ok(true)
    }

    /// Selects all text in the focused text control, or selects all visible
    /// text in the root document when no text control is focused (`Cmd+A`).
    ///
    /// # Errors
    /// Returns [`InteractionError`] if DOM selection fails.
    pub fn select_all_in_root(&mut self) -> Result<bool, InteractionError> {
        let focused = self.kernel.focused();
        if let Some((slot, dom_value, _)) = self.focused_text_control_info(focused.frame_id)? {
            let edit = self
                .control_edits
                .entry((focused.frame_id, slot))
                .or_default();
            edit.sync_with_dom(&dom_value);
            edit.select_all();
            let end = edit.text().chars().count();
            self.push_control_selection(focused.frame_id, 0, end);
            return Ok(true);
        }
        let root = self.root_frame();
        let frame = self.frame_mut(root)?;
        let selected = frame.view.embed_mut().with_document_mut(|document| {
            let Some((first_node, last_node, last_len)) = visible_text_endpoints(document)? else {
                return Ok(false);
            };
            document.set_selection(first_node, 0, last_node, last_len)?;
            Ok(true)
        })?;
        Ok(selected)
    }

    /// Clears any active selection in the focused control or root document.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if the document borrow fails.
    pub fn clear_active_selection(&mut self) -> Result<bool, InteractionError> {
        let focused = self.kernel.focused();
        if let Some((slot, _, _)) = self.focused_text_control_info(focused.frame_id)?
            && let Some(edit) = self.control_edits.get_mut(&(focused.frame_id, slot))
            && edit.clear_selection()
        {
            return Ok(true);
        }
        let root = self.root_frame();
        let frame = self.frame_mut(root)?;
        let had = frame
            .view
            .embed()
            .document()
            .is_some_and(|doc| doc.selection().range().is_some());
        if had {
            frame.view.embed_mut().with_document_mut(|doc| {
                doc.clear_selection();
                Ok(())
            })?;
        }
        Ok(had)
    }

    fn focused_text_control_info(
        &mut self,
        frame_id: FrameId,
    ) -> Result<Option<(NodeSlot, String, bool)>, InteractionError> {
        let frame = self.frame_mut(frame_id)?;
        let info = frame.view.embed_mut().with_document_mut(|document| {
            let Some(slot) = document.focused_element() else {
                return Ok(None);
            };
            if !is_text_entry_control(document, slot)? {
                return Ok(None);
            }
            let value = document.control_value(slot)?;
            let is_password = is_password_input(document, slot)?;
            Ok(Some((slot, value, is_password)))
        })?;
        Ok(info)
    }

    fn write_control_value(
        &mut self,
        frame_id: FrameId,
        slot: NodeSlot,
        value: &str,
        is_password: bool,
    ) -> Result<(), InteractionError> {
        let frame = self.frame_mut(frame_id)?;
        frame.view.embed_mut().with_document_mut(|document| {
            document.set_control_value_from_user(slot, value)?;
            // Never reflect password plaintext into the HTML `value` attribute.
            if !is_password {
                document.set_attribute(slot, "value", value)?;
            }
            Ok(())
        })?;
        frame.cached_layout.borrow_mut().take();
        Ok(())
    }

    /// Pushes an authoritative control value into the child's focused input.
    ///
    /// The child owns the document; the host still keeps the edit session that
    /// selection, cut, and IME composition use, so edits are mirrored here
    /// until a selection message exists.
    fn push_control_value(&mut self, frame_id: FrameId, value: &str) {
        let script = format!(
            "(function(){{var e=document.activeElement;if(!e||typeof e.value!=='string')return '';\
             e.value={value:?};if(e.setSelectionRange){{e.setSelectionRange(e.value.length,e.value.length);}}\
             e.dispatchEvent(new Event('input',{{bubbles:true}}));return e.value;}})()"
        );
        let _ = self.evaluate_in_frame(frame_id, &script);
    }

    /// Pushes a caret or selection range into the child's focused control.
    fn push_control_selection(&mut self, frame_id: FrameId, start: usize, end: usize) {
        let script = format!(
            "(function(){{var e=document.activeElement;\
             if(e&&e.setSelectionRange)e.setSelectionRange({start},{end});}})()"
        );
        let _ = self.evaluate_in_frame(frame_id, &script);
    }

    /// Moves focus to the next stop (`Tab`) and returns the focused id.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if focus traversal or DOM focus sync fails.
    pub fn focus_next(&mut self) -> Result<Option<String>, InteractionError> {
        let (_, focused_id) = self.tab_next()?;
        Ok(focused_id)
    }

    /// Selects `[start_utf16, end_utf16)` inside `#element_id`'s text node in
    /// `frame_id`, copies it to the document clipboard, and re-composites so
    /// selection highlight fragments are recorded.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if `#element_id` has no text node or range
    /// bounds are invalid.
    pub fn select_and_copy_text(
        &mut self,
        frame_id: FrameId,
        element_id: &str,
        start_utf16: u32,
        end_utf16: u32,
    ) -> Result<SelectionOutcome, InteractionError> {
        let (selected_text, copied_text) = {
            let frame = self.frame_mut(frame_id)?;
            frame.view.embed_mut().with_document_mut(|document| {
                let Some(element) = find_element_by_id(document, element_id)? else {
                    return Err(DomError::NotFound);
                };
                let Some(text_node) = first_text_child(document, element)? else {
                    return Err(DomError::NotFound);
                };
                document.set_selection(text_node, start_utf16, text_node, end_utf16)?;
                let extracted = document.extract_selection()?;
                document.set_user_activation(true);
                let copied = document.copy_selection()?;
                Ok((extracted, copied))
            })?
        };
        let receipt = self.composite_frame(frame_id)?;
        Ok(SelectionOutcome {
            frame_id,
            selected_text,
            copied_text,
            highlighted_fragments: receipt.selected_fragments,
        })
    }

    /// Scrolls the innermost nested `overflow: auto | scroll` container under
    /// `(root_x, root_y)` (using `renderer`'s cached paint-order `HitTestScene`),
    /// chaining to the root viewport scroll when the container is absent or
    /// already at its scroll boundary (CSS Overflow 3 §3, CSS Overscroll Behavior).
    ///
    /// Returns `Ok(true)` when a nested element or root viewport scroll offset
    /// changed.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if coordinates are non-finite or DOM scroll fails.
    pub fn scroll_at_with_renderer(
        &mut self,
        renderer: &ViewportRenderer,
        root_x: f32,
        root_y: f32,
        dx: f32,
        dy: f32,
    ) -> Result<bool, InteractionError> {
        if let Ok(Some(container)) = renderer.scroll_container_at_viewport_point(root_x, root_y) {
            let root = self.root_frame();
            let consumed = {
                let frame = self.frame_mut(root)?;
                frame.view.embed_mut().with_document_mut(|document| {
                    let (cur_x, cur_y) = document.element_scroll_offset(container.dom_node);
                    let next_x = (cur_x + dx).clamp(0.0, container.max_scroll_x.max(0.0));
                    let next_y = (cur_y + dy).clamp(0.0, container.max_scroll_y.max(0.0));
                    if (next_x - cur_x).abs() > 0.25 || (next_y - cur_y).abs() > 0.25 {
                        document.set_element_scroll_offset(container.dom_node, next_x, next_y);
                        Ok(true)
                    } else {
                        Ok(false)
                    }
                })?
            };
            if consumed {
                if let Ok(frame) = self.frame_mut(root) {
                    frame.cached_layout.borrow_mut().take();
                }
                return Ok(true);
            }
        }
        let _ = self.scroll_at(root_x, root_y, dx, dy)?;
        Ok(true)
    }

    /// Scrolls the frame under `(root_x, root_y)` by `(dx, dy)` CSS pixels.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if the scroll coordinates are non-finite.
    pub fn scroll_at(
        &mut self,
        root_x: f32,
        root_y: f32,
        dx: f32,
        dy: f32,
    ) -> Result<FrameId, InteractionError> {
        let hit = self.kernel.scroll_frame_at(root_x, root_y, dx, dy)?;
        let frame_id = hit.frame_id;
        let (cur_x, cur_y) = self.frame_scroll(frame_id)?;
        #[allow(clippy::cast_possible_truncation)]
        let (delta_x, delta_y) = (dx as i32, dy as i32);
        // A negative offset is outside the scrollable region (CSS Overflow 3
        // §3); the paint clamps the upper bound to the content.
        let next_x = cur_x.saturating_add(delta_x).max(0);
        let next_y = cur_y.saturating_add(delta_y).max(0);
        let request = self.submit_scroll(frame_id, (next_x, next_y))?;
        if let ae_kernel::Outcome::Scroll(outcome) = self.await_request(request)? {
            let (document, generation) = (self.document, self.surface_generation);
            self.accept_presented(&outcome, document, generation);
        }
        // The reported offset and the kernel's copy must match what the child
        // scrolled to, or the next scroll and the receipt drift.
        if let Ok(frame) = self.frame_mut(frame_id) {
            let _ = frame.view.embed_mut().with_document_mut(|document| {
                document.set_scroll_offset(next_x, next_y);
                Ok(())
            });
            frame.cached_layout.borrow_mut().take();
        }
        #[allow(clippy::cast_precision_loss)]
        self.kernel
            .set_scroll(frame_id, next_x as f32, next_y as f32)?;
        Ok(frame_id)
    }

    /// Sets the root frame's viewport scroll offset directly.
    ///
    /// A scrollbar jump is an absolute position, not a wheel delta; negative
    /// values clamp to zero here and the paint clamps the upper bound to the
    /// scrollable extent.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the root frame has no live document
    /// or re-compositing fails.
    pub fn scroll_to(&mut self, x: i32, y: i32) -> Result<(), InteractionError> {
        self.sync_root_scroll(x, y)?;
        let root = self.root_frame();
        let request = self.submit_scroll(root, (x.max(0), y.max(0)))?;
        if let ae_kernel::Outcome::Scroll(outcome) = self.await_request(request)? {
            let (document, generation) = (self.document, self.surface_generation);
            self.accept_presented(&outcome, document, generation);
        }
        let _ = self.composite_frame(root)?;
        Ok(())
    }

    /// Synchronizes the root document and kernel scroll offsets without
    /// triggering a full composite pass (used when clamping to painted extent).
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the root frame is unknown or has no
    /// live document.
    pub fn sync_root_scroll(&mut self, x: i32, y: i32) -> Result<(), InteractionError> {
        let root = self.root_frame();
        let (cx, cy) = (x.max(0), y.max(0));
        {
            let frame = self.frame_mut(root)?;
            frame.view.embed_mut().with_document_mut(|document| {
                document.set_scroll_offset(cx, cy);
                Ok(())
            })?;
        }
        #[allow(clippy::cast_precision_loss)]
        self.kernel.set_scroll(root, cx as f32, cy as f32)?;
        Ok(())
    }

    /// Clears the cached external stylesheets used for styled hit-testing.
    pub fn clear_stylesheet_cache(&self) {
        if let Ok(mut guard) = self.stylesheets.lock() {
            guard.clear();
        }
        self.invalidate_all_layouts();
    }

    /// Computes the CSS-pixel bounding box of `slot` in root-document content
    /// coordinates (before viewport scroll).
    ///
    /// # Errors
    /// Returns [`InteractionError`] if layout fails or the root document is missing.
    pub fn node_bounds_in_root(
        &self,
        slot: NodeSlot,
    ) -> Result<Option<A11yBounds>, InteractionError> {
        let root = self.root_frame();
        let frame = self.frame_ref(root)?;
        let document = frame.view.embed().document().ok_or_else(|| {
            InteractionError::InvalidState("root frame has no live document".into())
        })?;
        let laid = self.frame_layout(root)?;
        geometry::node_bounds_in_frame(&laid.tree.root, &document, slot)
    }

    /// Finds an on-screen clickable viewport point `(vx, vy)` for the first
    /// visible `<a href>` matching `query`, reusing `renderer`'s cached
    /// `HitTestScene` (zero duplicate layout).
    ///
    /// # Errors
    /// Returns [`InteractionError`] if layout or DOM inspection fails.
    pub fn visible_link_center_with_renderer(
        &mut self,
        _renderer: &ViewportRenderer,
        query: &str,
    ) -> Result<Option<(f32, f32, String, String)>, InteractionError> {
        self.visible_link_center(query)
    }

    /// Finds an on-screen clickable viewport point `(vx, vy)` for the first
    /// visible safe same-origin `<a href>`.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if the child query fails.
    pub fn visible_same_origin_link_center_with_renderer(
        &mut self,
        _renderer: &ViewportRenderer,
        allowed_origins: &[String],
    ) -> Result<Option<(f32, f32, String, String)>, InteractionError> {
        self.visible_same_origin_link_center(allowed_origins)
    }

    /// Finds an on-screen clickable viewport point `(vx, vy)` for the first
    /// visible enabled text/search `<input>` or `<textarea>`.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if the child query fails.
    pub fn visible_text_input_center_with_renderer(
        &mut self,
        _renderer: &ViewportRenderer,
    ) -> Result<Option<(f32, f32, String)>, InteractionError> {
        self.visible_text_input_center()
    }

    /// Finds an on-screen clickable viewport point `(vx, vy)` for the first
    /// visible `<a href>` whose text or resolved URL matches `query`
    /// (case-insensitive). Returns `(vx, vy, resolved_href, link_text)`.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if layout or DOM inspection fails.
    pub fn visible_link_center(
        &mut self,
        query: &str,
    ) -> Result<Option<(f32, f32, String, String)>, InteractionError> {
        let root = self.root_frame();
        let listed = self.evaluate_in_frame(root, VISIBLE_LINKS)?;
        let frame_url = self.frame_ref(root)?.url.clone();
        Ok(listed.lines().find_map(|line| {
            let mut fields = line.split('\t');
            let x = fields.next()?.parse::<f32>().ok()?;
            let y = fields.next()?.parse::<f32>().ok()?;
            let href = fields.next()?.to_owned();
            let text = fields.next()?.to_owned();
            let matches = query.is_empty()
                || href.to_lowercase().contains(&query.to_lowercase())
                || text.to_lowercase().contains(&query.to_lowercase());
            if !matches {
                return None;
            }
            let Some(
                ClickNavigation::Load(resolved)
                | ClickNavigation::Fragment(resolved)
                | ClickNavigation::NewTab(resolved)
                | ClickNavigation::Post { url: resolved, .. },
            ) = resolve_click_navigation(&frame_url, &href, None)
            else {
                return None;
            };
            Some((x, y, resolved, text))
        }))
    }

    /// Finds an on-screen clickable viewport point `(vx, vy)` for the first
    /// visible safe `<a href>` navigating to a different URL within
    /// `allowed_origins` (or the current document's origin when empty).
    ///
    /// # Errors
    /// Returns [`InteractionError`] if the child query fails.
    pub fn visible_same_origin_link_center(
        &mut self,
        allowed_origins: &[String],
    ) -> Result<Option<(f32, f32, String, String)>, InteractionError> {
        let root = self.root_frame();
        let listed = self.evaluate_in_frame(root, VISIBLE_LINKS)?;
        let frame_url = self.frame_ref(root)?.url.clone();
        let current_origin = geometry::url_origin(&frame_url);
        let current_no_hash = frame_url.split('#').next().unwrap_or(&frame_url).to_owned();
        let mut new_tab_fallback = None;
        let mut same_path_fallback = None;
        for line in listed.lines() {
            let mut fields = line.split('\t');
            let Some(x) = fields.next().and_then(|v| v.parse::<f32>().ok()) else {
                continue;
            };
            let Some(y) = fields.next().and_then(|v| v.parse::<f32>().ok()) else {
                continue;
            };
            let href = fields.next().unwrap_or_default().to_owned();
            let text = fields.next().unwrap_or_default().to_owned();
            let target = fields.next().unwrap_or_default();
            let rel = fields.next().unwrap_or_default();
            let aria_current = fields.next().unwrap_or_default();
            let Some(navigation) = resolve_click_navigation(&frame_url, &href, None) else {
                continue;
            };
            let resolved = match navigation {
                ClickNavigation::Load(url)
                | ClickNavigation::Fragment(url)
                | ClickNavigation::NewTab(url)
                | ClickNavigation::Post { url, .. } => url,
            };
            if resolved.split('#').next() == Some(current_no_hash.as_str()) {
                continue;
            }
            if geometry::is_unsafe_journey_href(&resolved.to_lowercase()) {
                continue;
            }
            let non_navigational = rel
                .split_ascii_whitespace()
                .any(|token| token.eq_ignore_ascii_case("sponsored"))
                || aria_current.trim().eq_ignore_ascii_case("page");
            if non_navigational {
                continue;
            }
            let Some(origin) = geometry::url_origin(&resolved) else {
                continue;
            };
            let origin_ok = if allowed_origins.is_empty() {
                current_origin.as_deref() == Some(origin.as_str())
            } else {
                allowed_origins
                    .iter()
                    .any(|allowed| allowed.eq_ignore_ascii_case(&origin))
            };
            if !origin_ok {
                continue;
            }
            if target.eq_ignore_ascii_case("_blank") {
                new_tab_fallback.get_or_insert((x, y, resolved, text));
                continue;
            }
            // Prefer a link that leaves the current path; a query-only change
            // on the same path is a weaker candidate.
            let distinct_path = match (
                geometry::normalized_pathname(&resolved),
                geometry::normalized_pathname(&frame_url),
            ) {
                (Some(target), Some(current)) => target != current,
                _ => true,
            };
            if distinct_path {
                return Ok(Some((x, y, resolved, text)));
            }
            same_path_fallback.get_or_insert((x, y, resolved, text));
        }
        Ok(new_tab_fallback.or(same_path_fallback))
    }

    /// Finds an on-screen clickable viewport point `(vx, vy)` for the first
    /// visible enabled text/search `<input>` or `<textarea>` control.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if the child query fails.
    pub fn visible_text_input_center(
        &mut self,
    ) -> Result<Option<(f32, f32, String)>, InteractionError> {
        let root = self.root_frame();
        let listed = self.evaluate_in_frame(root, VISIBLE_TEXT_INPUTS)?;
        Ok(listed.lines().find_map(|line| {
            let mut fields = line.split('\t');
            let x = fields.next()?.parse::<f32>().ok()?;
            let y = fields.next()?.parse::<f32>().ok()?;
            let id = fields.next()?.to_owned();
            Some((x, y, id))
        }))
    }

    /// Returns the currently focused control's value or text in the root document,
    /// or `None` when no element has DOM focus.
    ///
    /// Answered by the child that owns the document, so it reflects edits the
    /// page itself made to the focused control.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if the root frame is unknown or the child
    /// query fails.
    pub fn focused_control_value(&mut self) -> Result<Option<String>, InteractionError> {
        let root = self.root_frame();
        let raw = self.evaluate_in_frame(
            root,
            "(function(){var e=document.activeElement;if(!e)return 'N';\
             var t=e.tagName;\
             var v=(t==='INPUT'||t==='TEXTAREA'||t==='SELECT')&&typeof e.value==='string'\
               ?e.value:(e.innerText||e.textContent||'');\
             return 'F'+v;})()",
        )?;
        Ok(raw.strip_prefix('F').map(str::to_owned))
    }

    /// Collects visible text from the root document, skipping non-rendered
    /// subtrees (`head`, `script`, `style`, `noscript`, `template`, `title`,
    /// and `hidden` elements).
    ///
    /// # Errors
    /// Returns [`InteractionError`] if the root document is missing or unreadable.
    pub fn visible_text(&mut self) -> Result<String, InteractionError> {
        let root = self.root_frame();
        let request = self.submit_visible_text(root)?;
        match self.await_request(request)? {
            ae_kernel::Outcome::Text(text) => Ok(text),
            _ => Err(InteractionError::InvalidState(
                "unexpected visible-text outcome".to_owned(),
            )),
        }
    }

    fn layout_context<'a>(&'a self, frame_url: &'a str) -> geometry::LayoutContext<'a> {
        geometry::LayoutContext {
            document_url: Some(frame_url),
            base_dir: self.base_dir.as_deref(),
            system_fonts: self.system_fonts,
            stylesheets: Some(&self.stylesheets),
        }
    }

    /// Whether any page script executed or a script-capable interaction ran,
    /// indicating that JS timers or `requestAnimationFrame` callbacks may exist.
    #[must_use]
    pub const fn has_script_activity(&self) -> bool {
        self.scripts_executed > 0 || self.had_script_interaction
    }

    /// Whether any frame currently has active DOM-tracked transitions or
    /// pending animation/transition events.
    ///
    /// Time-active CSS `@keyframes` animations are tracked separately via
    /// `LiveFrame::has_active_animations` (which excludes finished, paused,
    /// zero-duration, and scroll-driven animations per Web Animations 1 §§4.8–4.10).
    #[must_use]
    pub fn has_active_dom_animations(&self) -> bool {
        self.frames.values().any(|frame| {
            frame.view.embed().document().is_some_and(|document| {
                document.has_active_transitions()
                    || document.has_pending_transition_or_animation_events()
            })
        })
    }

    /// Earliest host timestamp (in milliseconds relative to navigation start)
    /// at which any frame needs a wakeup for due timers, queued
    /// `requestAnimationFrame` callbacks, or active CSS transitions/animations,
    /// or `None` when completely idle.
    #[must_use]
    pub fn next_wake_deadline_ms(&mut self, now_ms: i64) -> Option<i64> {
        if !self.has_script_activity() && !self.has_active_dom_animations() {
            return None;
        }
        self.frames
            .values_mut()
            .filter_map(|frame| frame.view.next_wake_deadline_ms(now_ms))
            .min()
    }

    /// Advances every frame's document animation timeline to `now_ms` without
    /// entering the JS timer/observer pump. Used for pure visual CSS animation
    /// ticks when `next_wake_deadline_ms` reports no due script or lifecycle
    /// event work.
    ///
    /// Spec: CSS Animations 1 §4.2, CSS Transitions 2 §2.3.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when updating a frame's transition clock fails.
    pub fn advance_animation_clock(&mut self, now_ms: i64) -> Result<(), InteractionError> {
        #[allow(clippy::cast_precision_loss)]
        let now = now_ms as f64;
        for frame in self.frames.values_mut() {
            frame.view.set_transition_time_ms(now)?;
        }
        Ok(())
    }

    /// Advances every frame's timers and animation-frame callbacks to `now_ms`,
    /// separating callback execution from observable DOM/style/canvas mutation
    /// via `WebView::tick_detailed` and avoiding accessibility snapshot rebuilds
    /// on idle ticks via `WebView::set_transition_time_ms`.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when a frame has no live document or the
    /// interpreter fails.
    pub fn tick_scheduled(
        &mut self,
        now_ms: i64,
        advance_animation_clock: bool,
    ) -> Result<TickOutcome, InteractionError> {
        let frame_ids: Vec<FrameId> = self.frames.keys().copied().collect();
        let script_active = self.has_script_activity();
        let mut outcome = TickOutcome::default();
        #[allow(clippy::cast_precision_loss)]
        let now = now_ms as f64;
        for frame_id in frame_ids {
            // The child owns the document, so its timers and animation frames
            // are the ones that mutate what is displayed.
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let child_now = now_ms.max(0) as u64;
            let _ = self.kernel.tick_frame(frame_id, child_now, &mut self.trace);
            let frame = self.frame_mut(frame_id)?;
            let dom_anim = frame.view.embed().document().is_some_and(|document| {
                document.has_active_transitions()
                    || document.has_pending_transition_or_animation_events()
            });
            outcome.has_active_dom_animations |= dom_anim;
            if advance_animation_clock || dom_anim {
                frame.view.set_transition_time_ms(now)?;
            }
            if !script_active {
                continue;
            }
            let tick_res = frame.view.tick_detailed(now_ms);
            match tick_res {
                Ok(report) => {
                    if report.ran_callbacks || report.timer_errors > 0 {
                        outcome.callbacks_ran = true;
                    }
                    if report.dom_or_style_mutated {
                        frame.cached_layout.borrow_mut().take();
                        outcome.dom_mutated = true;
                    }
                }
                Err(EmbedError::Session(err)) => {
                    frame.cached_layout.borrow_mut().take();
                    self.script_errors.push(err.to_string());
                    outcome.callbacks_ran = true;
                }
                Err(other) => return Err(InteractionError::Embed(other)),
            }
        }
        Ok(outcome)
    }

    /// Advances every frame's timers and animation-frame callbacks to
    /// `now_ms` and records the document animation clock, returning whether
    /// any callback ran.
    ///
    /// The headed window calls [`Self::tick_scheduled`] for demand-driven wake
    /// scheduling; `tick` remains for compatibility with replay/conformance
    /// callers and uses a shared document borrow so it never rebuilds the
    /// accessibility snapshot on idle ticks.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when a frame has no live document or the
    /// interpreter fails.
    pub fn tick(&mut self, now_ms: i64) -> Result<bool, InteractionError> {
        let outcome = self.tick_scheduled(now_ms, true)?;
        Ok(outcome.callbacks_ran)
    }

    /// Attaches the tab's shared progressive [`SharedSubresourceCache`] so
    /// in-page CSSOM and layout measurements (`getComputedStyle`,
    /// `getBoundingClientRect`, `offsetWidth`/`offsetHeight`, `matchMedia`)
    /// read already-prefetched external `<link rel="stylesheet">` CSS without
    /// blocking on the network thread.
    pub fn set_subresource_cache(&mut self, cache: SharedSubresourceCache) {
        self.subresource_cache = Some(cache);
        self.invalidate_document_view();
    }

    /// Refreshes the root frame's [`DocumentView`] so cached styles/layout drop
    /// after viewport resize or progressive stylesheet/font arrival.
    pub fn invalidate_document_view(&mut self) {
        let root = self.root_frame();
        let Some(url) = self.frames.get(&root).map(|frame| frame.url.clone()) else {
            return;
        };
        let doc_view = self.build_document_view(&url);
        if let Some(frame) = self.frames.get_mut(&root) {
            frame.view.set_document_view(doc_view);
        }
    }

    fn build_document_view(&self, url: &str) -> Rc<dyn DocumentView> {
        Rc::new(ShellDocumentView::new(
            Rc::clone(&self.viewport_cell),
            url,
            self.base_dir.as_deref(),
            self.subresource_cache.clone(),
            self.system_fonts,
        ))
    }

    /// Resizes the root frame's viewport to `(width, height)` CSS pixels
    /// and re-composites the root frame at the new size.
    ///
    /// Only the root frame's `FrameRuntime` viewport changes (plus the
    /// browser-level viewport cache new frames are sized from); child
    /// frames keep their own viewports. Hit-testing and layout already
    /// read the viewport from the frame, so they pick the new size up
    /// with no further changes.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if either dimension is zero, the root
    /// frame is unknown, or re-compositing fails.
    pub fn resize_root_frame(&mut self, width: u32, height: u32) -> Result<(), InteractionError> {
        if width == 0 || height == 0 {
            return Err(InteractionError::InvalidState(format!(
                "root viewport dimensions must be non-zero, got {width}x{height}"
            )));
        }
        let root = self.root_frame();
        self.viewport = (width, height);
        self.viewport_cell
            .set((f64::from(width), f64::from(height)));
        {
            let frame = self.frame_mut(root)?;
            frame.viewport_width = width;
            frame.viewport_height = height;
            frame.cached_layout.borrow_mut().take();
        }
        self.kernel
            .set_extent(kernel_extent(self.viewport, self.child_scale()));
        // The child's live viewport is fixed when its page is created, so a
        // resize has to reload it at the new extent.
        let (url, html) = {
            let frame = self.frame_ref(root)?;
            (frame.url.clone(), frame.html.clone())
        };
        let scroll = self.frame_scroll(root).unwrap_or((0, 0));
        let _ = self.load_child_pixels(root, &url, &html, scroll);
        self.invalidate_document_view();
        let _ = self.composite_frame(root)?;
        Ok(())
    }

    /// The root frame's current viewport size in CSS pixels.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if the root frame is unknown.
    pub fn root_viewport(&self) -> Result<(u32, u32), InteractionError> {
        let frame = self.frame_ref(self.root_frame())?;
        Ok((frame.viewport_width, frame.viewport_height))
    }

    /// Classic scripts evaluated so far, across the initial load and every
    /// navigation.
    #[must_use]
    pub const fn scripts_executed(&self) -> usize {
        self.scripts_executed
    }

    /// Script failures recorded so far, in load order.
    #[must_use]
    pub fn script_errors(&self) -> &[String] {
        &self.script_errors
    }

    /// Runs `f` against the root frame's live document, e.g. to rasterize
    /// it through a headless render seam after input. No script runs while
    /// the borrow is held, and the document is borrowed immutably for the
    /// duration of the call only.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if the root frame is unknown or has no
    /// live document.
    pub fn with_root_document<R>(
        &self,
        f: impl FnOnce(&Document) -> R,
    ) -> Result<R, InteractionError> {
        let root = self.root_frame();
        let frame = self.frame_ref(root)?;
        let document = frame.view.embed().document().ok_or_else(|| {
            InteractionError::InvalidState("root frame has no live document".into())
        })?;
        Ok(f(&document))
    }

    /// Selects `[start_utf16, end_utf16)` in `slot` inside the root document
    /// (for find-in-page highlighting), or clears the selection when `None`.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if the document or range is invalid.
    pub fn set_root_selection(
        &mut self,
        range: Option<(NodeSlot, u32, u32)>,
    ) -> Result<(), InteractionError> {
        let root = self.root_frame();
        let frame = self.frame_mut(root)?;
        frame.view.embed_mut().with_document_mut(|document| {
            if let Some((slot, start, end)) = range {
                document.set_selection(slot, start, slot, end)?;
            } else {
                document.clear_selection();
            }
            Ok(())
        })?;
        Ok(())
    }

    /// Returns the currently selected text or focused form control value in the
    /// root document for copying to the OS clipboard, blocking secure password
    /// fields from leaking plaintext.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if the document borrow fails.
    pub fn copy_root_selection_or_control(&mut self) -> Result<String, InteractionError> {
        Ok(self.copy_root_selection_or_control_checked()?.text)
    }

    /// Returns clipboard-copy text and whether copying was blocked because the
    /// focused element is a secure `<input type="password">` field.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if the document borrow fails.
    pub fn copy_root_selection_or_control_checked(
        &mut self,
    ) -> Result<ClipboardCopyOutcome, InteractionError> {
        let focused = self.kernel.focused();
        if let Some((slot, dom_value, is_password)) =
            self.focused_text_control_info(focused.frame_id)?
        {
            if is_password {
                return Ok(ClipboardCopyOutcome {
                    text: String::new(),
                    blocked_secure: true,
                });
            }
            let edit = self
                .control_edits
                .entry((focused.frame_id, slot))
                .or_default();
            edit.sync_with_dom(&dom_value);
            let text = edit.selected_text().unwrap_or(dom_value);
            return Ok(ClipboardCopyOutcome {
                text,
                blocked_secure: false,
            });
        }
        let root = self.root_frame();
        let frame = self.frame_mut(root)?;
        let text = frame.view.embed_mut().with_document_mut(|document| {
            if let Ok(sel) = document.extract_selection()
                && !sel.is_empty()
            {
                return Ok(sel);
            }
            Ok(String::new())
        })?;
        Ok(ClipboardCopyOutcome {
            text,
            blocked_secure: false,
        })
    }

    /// Cuts selected text (or full value) from the focused editable control,
    /// blocking secure `<input type="password">` fields from leaking plaintext.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if DOM updates fail.
    pub fn cut_in_focused(&mut self) -> Result<ClipboardCopyOutcome, InteractionError> {
        let focused = self.kernel.focused();
        let frame_id = focused.frame_id;
        let Some((slot, dom_value, is_password)) = self.focused_text_control_info(frame_id)? else {
            return Ok(ClipboardCopyOutcome::default());
        };
        if is_password {
            return Ok(ClipboardCopyOutcome {
                text: String::new(),
                blocked_secure: true,
            });
        }
        let (cut_text, remaining) = {
            let edit = self.control_edits.entry((frame_id, slot)).or_default();
            edit.sync_with_dom(&dom_value);
            let cut = edit.cut_selection_or_all();
            (cut, edit.text().to_owned())
        };
        if !cut_text.is_empty() {
            self.write_control_value(frame_id, slot, &remaining, false)?;
            self.push_control_value(frame_id, &remaining);
            let _ = self.composite_frame(frame_id)?;
        }
        Ok(ClipboardCopyOutcome {
            text: cut_text,
            blocked_secure: false,
        })
    }

    /// Computes the OOPIF-stitched accessibility tree across the root document
    /// and all live child frames, with every node's bounds mapped to root-viewport
    /// CSS pixels.
    ///
    /// Each frame's accessible nodes and layout bounds come from its child
    /// renderer over typed IPC (`Accessibility`), never from the host's shadow
    /// document, so the host reports what the sandboxed document actually
    /// exposes.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if a child query, role decode, or frame
    /// geometry lookup fails.
    pub fn stitched_accessibility_tree(
        &mut self,
    ) -> Result<Vec<StitchedA11yNode>, InteractionError> {
        let frame_ids: Vec<FrameId> = self.frames.keys().copied().collect();
        let mut stitched = Vec::new();
        for frame_id in frame_ids {
            let process_id = self.kernel.frame_process(frame_id)?;
            let origin = self.kernel.viewport_to_root(frame_id, 0.0, 0.0)?;
            let nodes = self.frame_accessibility(frame_id)?;
            for node in nodes {
                let role = a11y::role_from_wire(&node.role, node.level).ok_or_else(|| {
                    InteractionError::InvalidState(format!(
                        "child reported unknown accessibility role {:?}",
                        node.role
                    ))
                })?;
                stitched.push(StitchedA11yNode {
                    frame_id,
                    process_id,
                    node_id: node.id,
                    role,
                    name: node.name,
                    description: node.description,
                    focused: node.focused,
                    bounds_in_root: A11yBounds {
                        x: origin.x + node.x,
                        y: origin.y + node.y,
                        width: node.width,
                        height: node.height,
                    },
                });
            }
        }
        Ok(stitched)
    }

    /// Issues one child accessibility query and waits for its typed answer.
    fn frame_accessibility(
        &mut self,
        frame_id: FrameId,
    ) -> Result<Vec<ae_kernel::A11yNode>, InteractionError> {
        let request = self.submit_accessibility(frame_id)?;
        match self.await_request(request)? {
            ae_kernel::Outcome::A11y(nodes) => Ok(nodes),
            other => Err(InteractionError::InvalidState(format!(
                "unexpected accessibility outcome {other:?}"
            ))),
        }
    }

    /// The focused node's frame-local border box, from the child's own
    /// accessibility answer.
    fn focused_child_bounds(
        &mut self,
        frame_id: FrameId,
    ) -> Result<Option<A11yBounds>, InteractionError> {
        let nodes = self.frame_accessibility(frame_id)?;
        Ok(nodes
            .into_iter()
            .find(|node| node.focused)
            .map(|node| A11yBounds {
                x: node.x,
                y: node.y,
                width: node.width,
                height: node.height,
            }))
    }

    /// The focused frame and the focused element's border box in that frame's
    /// own viewport CSS pixels, if an element holds focus.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the focused frame is unknown or the
    /// child accessibility query fails.
    pub fn focused_local_bounds(
        &mut self,
    ) -> Result<Option<(FrameId, A11yBounds)>, InteractionError> {
        let focused = self.kernel.focused();
        Ok(self
            .focused_child_bounds(focused.frame_id)?
            .map(|bounds| (focused.frame_id, bounds)))
    }

    /// Rasterizes one frame's document as the window shows it: the child's own
    /// pixels when a child frame answers the current document and binding, and
    /// the shadow raster otherwise.
    ///
    /// This is the pixels accessor. [`Self::shadow_raster`] is the CSS-pixel
    /// twin that focus, caret and selection state are measured on until input
    /// moves over IPC.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when `frame_id` is unknown, has no live
    /// document, or paint fails.
    pub fn frame_raster(&mut self, frame_id: FrameId) -> Result<FrameRaster, InteractionError> {
        let scroll_now = self.frame_scroll(frame_id).unwrap_or((0, 0));
        let child = self.child_frame(frame_id, self.document, self.surface_generation, scroll_now);
        if let Some(slot) = child {
            return Ok(FrameRaster {
                width: slot.width,
                height: slot.height,
                non_background_pixels: slot.non_background_pixels,
                selected_fragments: shadow_selection_fragments(
                    self.frame_ref(frame_id)?.view.embed(),
                ),
                pixels: slot.pixels.clone(),
            });
        }
        self.shadow_raster(frame_id)
    }

    /// Rasterizes one frame's shadow document at its own CSS viewport.
    ///
    /// Focus, caret and selection live on the shadow document while input still
    /// runs there, and the raster is CSS-pixel sized, so CSS bounds index it
    /// directly.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when `frame_id` is unknown, has no live
    /// document, or paint fails.
    pub fn shadow_raster(&mut self, frame_id: FrameId) -> Result<FrameRaster, InteractionError> {
        let (width, height) = {
            let frame = self.frame_ref(frame_id)?;
            (frame.viewport_width, frame.viewport_height)
        };
        let document = {
            let frame = self.frame_ref(frame_id)?;
            frame.view.embed().document().ok_or_else(|| {
                InteractionError::InvalidState("frame has no live document".into())
            })?
        };
        let laid = self.frame_layout(frame_id)?;
        let (pixels, metrics) =
            geometry::paint_live_document_raster(&document, &laid, width, height)?;
        Ok(FrameRaster {
            width: metrics.width,
            height: metrics.height,
            non_background_pixels: metrics.non_background_pixels,
            selected_fragments: metrics.selected_fragments,
            pixels,
        })
    }

    /// The DOM `id` of the element that currently holds keyboard focus, if
    /// focus is attached to an element with an `id`.
    ///
    /// Read from the focused frame's own child document, so it reports what
    /// focus actually landed on rather than what a stale host copy held.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the focused frame is unknown or the
    /// child query fails.
    pub fn focused_dom_id(&mut self) -> Result<Option<String>, InteractionError> {
        let focused = self.kernel.focused();
        let _ = self.frame_ref(focused.frame_id)?;
        let value = self.evaluate_in_frame(
            focused.frame_id,
            "(function(){var e=document.activeElement;return (e&&e.id)?e.id:'';})()",
        )?;
        Ok((!value.is_empty()).then_some(value))
    }

    /// The focused frame and the focused element's border box in root-viewport
    /// CSS pixels, if an element holds focus.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the focused frame is unknown or the
    /// child accessibility query fails.
    pub fn focused_element_bounds(
        &mut self,
    ) -> Result<Option<(FrameId, A11yBounds)>, InteractionError> {
        let focused = self.kernel.focused();
        let Some(bounds) = self.focused_child_bounds(focused.frame_id)? else {
            return Ok(None);
        };
        let origin = self.kernel.viewport_to_root(focused.frame_id, 0.0, 0.0)?;
        Ok(Some((focused.frame_id, bounds.offset(origin.x, origin.y))))
    }

    /// The DOM slot and root-viewport bounds of the accessible node named
    /// `name` inside `frame_id`.
    ///
    /// The child owns the accessible tree and layout bounds; the host only
    /// resolves the child-reported element `id` to its shadow slot for callers
    /// that still address a local node. This is an independent second path to
    /// the same geometry the stitched tree produces.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when `frame_id` is unknown or the child
    /// accessibility query fails.
    pub fn slot_a11y_target(
        &mut self,
        frame_id: FrameId,
        name: &str,
    ) -> Result<Option<(NodeSlot, A11yBounds)>, InteractionError> {
        let nodes = self.frame_accessibility(frame_id)?;
        let Some(node) = nodes.into_iter().find(|node| node.name == name) else {
            return Ok(None);
        };
        let slot = self.shadow_element(frame_id, Some(&node.dom_id));
        let Some(slot) = slot else {
            return Ok(None);
        };
        let origin = self.kernel.viewport_to_root(frame_id, 0.0, 0.0)?;
        Ok(Some((
            slot,
            A11yBounds {
                x: origin.x + node.x,
                y: origin.y + node.y,
                width: node.width,
                height: node.height,
            },
        )))
    }

    /// Proves that two frames' JavaScript realms do not share `window` globals:
    /// a marker installed in each realm is `undefined` in the other.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when either frame is unknown or evaluation
    /// throws.
    pub fn verify_realm_isolation(
        &mut self,
        root_frame: FrameId,
        child_frame: FrameId,
    ) -> Result<bool, InteractionError> {
        let _ = self.evaluate_in_frame(root_frame, "window.__rootSecret = 'alpha-only'")?;
        let _ = self.evaluate_in_frame(child_frame, "window.__childSecret = 'partner-only'")?;
        let child_sees_root = self.evaluate_in_frame(child_frame, "typeof window.__rootSecret")?;
        let root_sees_child = self.evaluate_in_frame(root_frame, "typeof window.__childSecret")?;
        Ok(child_sees_root == "undefined" && root_sees_child == "undefined")
    }

    /// Exercises and verifies top-level site cookie jar and double-keyed HTTP
    /// cache isolation between `root_url` and `cross_site_url`.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if URLs cannot form network partition keys.
    pub fn verify_partition_isolation(
        &mut self,
        cross_site_url: &str,
    ) -> Result<PartitionIsolationReceipt, InteractionError> {
        let root_url_str = self.frame_ref(self.root_frame())?.url.clone();
        let root_url =
            Url::parse(&root_url_str).map_err(|err| InteractionError::Kernel(err.into()))?;
        let cross_url =
            Url::parse(cross_site_url).map_err(|err| InteractionError::Kernel(err.into()))?;
        let pid = self.kernel.partition_id();

        let root_net = NetworkPartitionKey::from_urls(pid, &root_url, &root_url)
            .ok_or_else(|| InteractionError::InvalidState("root URL lacks site key".into()))?;
        let embedded_cross_net = NetworkPartitionKey::from_urls(pid, &root_url, &cross_url)
            .ok_or_else(|| InteractionError::InvalidState("child URL lacks site key".into()))?;
        let top_cross_net = NetworkPartitionKey::from_urls(pid, &cross_url, &cross_url)
            .ok_or_else(|| InteractionError::InvalidState("cross URL lacks site key".into()))?;

        let (root_site_cookies, cross_site_visible_root_cookies, cross_jar_write_rejected) =
            self.verify_cookie_jars(&root_url, &cross_url, &root_net, &top_cross_net)?;
        let cache_double_keyed =
            self.verify_double_keyed_cache(&root_url, &root_net, &embedded_cross_net)?;

        Ok(PartitionIsolationReceipt {
            root_site_cookies,
            cross_site_visible_root_cookies,
            cross_jar_write_rejected,
            cache_double_keyed,
        })
    }

    fn verify_cookie_jars(
        &mut self,
        root_url: &Url,
        cross_url: &Url,
        root_net: &NetworkPartitionKey,
        top_cross_net: &NetworkPartitionKey,
    ) -> Result<(usize, usize, bool), InteractionError> {
        let root_host = root_url.hostname();
        let root_host_str = if root_host.is_empty() {
            "example.com"
        } else {
            root_host.as_str()
        };
        let cookie = parse_set_cookie(
            "session=root-secret",
            root_host_str,
            "/",
            true,
            1_700_000_000,
        )
        .map_err(|err| InteractionError::InvalidState(err.to_string()))?;
        self.kernel
            .partitions()
            .partition_mut(root_net)
            .store_cookie(root_net, cookie, 1_700_000_000, true)
            .map_err(KernelError::from)?;

        let foreign_host = cross_url.hostname();
        let foreign_host_str = if foreign_host.is_empty() {
            "other.test"
        } else {
            foreign_host.as_str()
        };
        let foreign_cookie = parse_set_cookie(
            "session=foreign",
            foreign_host_str,
            "/",
            true,
            1_700_000_000,
        )
        .map_err(|err| InteractionError::InvalidState(err.to_string()))?;
        let rejected = self
            .kernel
            .partitions()
            .partition_mut(root_net)
            .store_cookie(top_cross_net, foreign_cookie, 1_700_000_000, true)
            .is_err();

        let req = CookieRequest {
            host: root_host_str,
            path: "/",
            secure_scheme: true,
            same_site_for_cookies: true,
            is_top_level_navigation: true,
            safe_method: true,
            partition: None,
            has_storage_access: false,
            now_unix: 1_700_000_001,
        };
        let root_count = self
            .kernel
            .partitions()
            .partition_mut(root_net)
            .cookies_for(root_net, &req)
            .map_err(KernelError::from)?
            .len();
        let cross_count = self
            .kernel
            .partitions()
            .partition_mut(top_cross_net)
            .cookies_for(top_cross_net, &req)
            .map_err(KernelError::from)?
            .len();
        Ok((root_count, cross_count, rejected))
    }

    fn verify_double_keyed_cache(
        &mut self,
        root_url: &Url,
        root_net: &NetworkPartitionKey,
        embedded_cross_net: &NetworkPartitionKey,
    ) -> Result<bool, InteractionError> {
        let resource_uri = format!("{}shared.js", root_url.href());
        let cache_entry = CacheEntry {
            status: 200,
            headers: Headers::new(),
            body: b"console.log('cached');".to_vec(),
            stored_at_unix: 1_700_000_000,
            freshness_lifetime_secs: 3600,
            method: "GET".to_owned(),
            uri: resource_uri.clone(),
            vary_key: Vec::new(),
            date_unix: Some(1_700_000_000),
            age_secs: 0,
        };
        self.kernel
            .partitions()
            .partition_mut(root_net)
            .store_response(root_net, cache_entry)
            .map_err(KernelError::from)?;

        let headers = Headers::new();
        let (root_hit, _) = self
            .kernel
            .partitions()
            .partition_mut(root_net)
            .lookup(root_net, "GET", &resource_uri, &headers, 1_700_000_001)
            .map_err(KernelError::from)?;
        let (subframe_miss, _) = self
            .kernel
            .partitions()
            .partition_mut(root_net)
            .lookup(
                embedded_cross_net,
                "GET",
                &resource_uri,
                &headers,
                1_700_000_001,
            )
            .map_err(KernelError::from)?;
        Ok(root_hit == CacheDecision::Fresh && subframe_miss == CacheDecision::Miss)
    }

    /// Crashes the renderer process owning `frame_id`, notifies [`ViewDelegate::on_crash`],
    /// spawns a fresh site-locked replacement renderer, reloads `recovery_html` in
    /// `frame_id`, and verifies surviving parent/sibling processes stay responsive.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if `frame_id` is the root frame or recovery fails.
    pub fn crash_and_restart_child_frame(
        &mut self,
        frame_id: FrameId,
        recovery_html: &str,
    ) -> Result<(CrashRecoveryReceipt, FrameRenderReceipt), InteractionError> {
        let root_frame = self.root_frame();
        if frame_id == root_frame {
            return Err(InteractionError::InvalidState(
                "crash_and_restart_child_frame expects a child OOPIF".to_owned(),
            ));
        }
        let surviving_root_pid = self.kernel.root_process()?;
        let crashed_pid = self.kernel.frame_process(frame_id)?;
        let frame_url = self.frame_ref(frame_id)?.url.clone();
        let width = self.frame_ref(frame_id)?.viewport_width;
        let height = self.frame_ref(frame_id)?.viewport_height;

        self.frame_ref(frame_id)?.view.notify_crash(&format!(
            "renderer pid={} crashed for {frame_url}",
            crashed_pid.raw()
        ));

        self.kernel.warm_spare()?;
        let (replacement_pid, affected) = self.kernel.restart_process(crashed_pid, 0xDEAD_BEEF)?;
        if !affected.contains(&frame_id) {
            return Err(InteractionError::InvalidState(
                "restarted process did not rebind target child frame".to_owned(),
            ));
        }
        // Observe the real death the delegate was told about: the kill already
        // happened, so `poll_exits` reaps it here rather than inventing one.
        let observed = self
            .kernel
            .poll_exits(&mut self.trace)?
            .into_iter()
            .any(|death| death.frame_id == frame_id);
        {
            let frame = self.frame_mut(frame_id)?;
            // Every frame the dead child produced is stale now.
            frame.child_frame = None;
            frame.renderer_os_pid = None;
        }
        let crashed_ping_failed = self.kernel.ping_process(crashed_pid, 0x0001).is_err();
        self.kernel.ping_process(surviving_root_pid, 0x0002)?;
        self.kernel.ping_process(replacement_pid, 0x0003)?;

        let mut recovered_view = self.partition.create_view(
            self.surface.clone(),
            Box::new(RecordingDelegate::shared(
                &self.navigations_seen,
                &self.crashes_seen,
            )),
        )?;
        let _ = recovered_view.navigate_html(&frame_url, recovery_html)?;

        let child_frame = self.load_child_pixels(frame_id, &frame_url, recovery_html, (0, 0))?;
        let focus_map = child_focusables(&mut self.kernel, frame_id)?;
        let stops: Vec<u32> = focus_map.iter().map(|(id, _)| *id).collect();
        self.kernel.set_focusables(frame_id, &stops)?;
        self.frames.insert(
            frame_id,
            FrameRuntime {
                url: frame_url,
                html: recovery_html.to_owned(),
                view: recovered_view,
                viewport_width: width,
                viewport_height: height,
                focus_map,
                last_render: None,
                cached_layout: RefCell::new(None),
                renderer_os_pid: child_frame.as_ref().and_then(|frame| frame.os_process_id),
                dead_document: None,
                child_frame,
            },
        );
        let render_receipt = self.composite_frame(frame_id)?;
        let _ = observed;
        let delegate_crash_reports = self
            .crashes_seen
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default();

        Ok((
            CrashRecoveryReceipt {
                frame_id,
                crashed_pid,
                replacement_pid,
                surviving_root_pid,
                crashed_ping_failed,
                survivors_responsive: true,
                delegate_crash_reports,
            },
            render_receipt,
        ))
    }

    /// Seeds the per-tab script cache with externally preloaded classic scripts
    /// and ES modules fetched off the window thread by `ProgressiveNavigation`.
    pub fn seed_preloaded_scripts(&self, preloaded: &HashMap<String, String>) {
        for (url, body) in preloaded {
            self.scripts.insert(url.clone(), Some(body.clone()));
        }
    }

    /// Navigates the root frame to `url` with `html` using preloaded external
    /// scripts/modules and **zero blocking network script fetches** on the
    /// calling thread (WHATWG HTML §4.12.1.1 / Moonshot 02 Node F).
    ///
    /// # Errors
    /// Returns [`InteractionError`] if session history, site assignment, or paint fails.
    pub fn navigate_root_preloaded(
        &mut self,
        url: &str,
        html: &str,
        preloaded_scripts: &HashMap<String, String>,
    ) -> Result<(ProcessId, FrameRenderReceipt), InteractionError> {
        self.seed_preloaded_scripts(preloaded_scripts);
        self.navigate_root_inner(url, html, false)
    }

    /// Navigates the root frame to `url` with `html`, freezing the current root
    /// document into [`SessionHistory`]'s `BFCache` (when eligible), rebinding the
    /// root process for cross-site destinations, detaching old child subframes,
    /// and compositing the new root document.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if session history, site assignment, or paint fails.
    pub fn navigate_root(
        &mut self,
        url: &str,
        html: &str,
    ) -> Result<(ProcessId, FrameRenderReceipt), InteractionError> {
        self.navigate_root_inner(url, html, true)
    }

    fn navigate_root_inner(
        &mut self,
        url: &str,
        html: &str,
        allow_network_scripts: bool,
    ) -> Result<(ProcessId, FrameRenderReceipt), InteractionError> {
        let root = self.root_frame();
        self.save_current_entry_view_state();
        self.refresh_active_history_snapshot()?;
        self.control_edits.clear();
        self.pointer_down_state = None;
        let outcome = self.history.navigate(url, NavigateDisposition::Allow)?;
        match outcome {
            HistoryOutcome::Aborted => Err(InteractionError::InvalidState(
                "root navigation aborted".to_owned(),
            )),
            HistoryOutcome::SameDocument { .. } => {
                let current = self.history.current().url;
                self.frame_mut(root)?.url.clone_from(&current);
                let _ = self.scroll_to_url_fragment(&current)?;
                let pid = self.kernel.root_process()?;
                let receipt = self.composite_frame(root)?;
                Ok((pid, receipt))
            }
            HistoryOutcome::Restored { snapshot, .. } => self.restore_root_snapshot(url, &snapshot),
            HistoryOutcome::Load { .. } => {
                self.kernel.warm_spare()?;
                let (new_pid, detached) = self.kernel.navigate_root(url, IsolationMode::Site)?;
                for child_id in detached {
                    self.frames.remove(&child_id);
                }
                let mut view = self.partition.create_view(
                    self.surface.clone(),
                    Box::new(RecordingDelegate::shared(
                        &self.navigations_seen,
                        &self.crashes_seen,
                    )),
                )?;
                let _ = view.navigate_html(url, html)?;
                view.set_document_view(self.build_document_view(url));
                let script_report = run_view_scripts_with_mode(
                    &mut view,
                    url,
                    self.base_dir.as_deref(),
                    &self.scripts,
                    allow_network_scripts,
                )?;
                self.scripts_executed =
                    self.scripts_executed.saturating_add(script_report.executed);
                self.had_script_interaction = false;
                self.script_errors.extend(script_report.errors);
                self.kernel.set_scroll(root, 0.0, 0.0)?;

                let snapshot = DocumentSnapshot {
                    body: snapshot_html(&view)?,
                    scroll_x: 0,
                    scroll_y: 0,
                };
                self.history.commit_load(
                    snapshot,
                    BfcachePolicy {
                        unload_listener: false,
                        no_store: false,
                    },
                )?;
                let child_frame = self.load_child_pixels(root, url, html, (0, 0))?;
                let focus_map = child_focusables(&mut self.kernel, root)?;
                let stops: Vec<u32> = focus_map.iter().map(|(id, _)| *id).collect();
                self.kernel.set_focusables(root, &stops)?;
                self.frames.insert(
                    root,
                    FrameRuntime {
                        url: url.to_owned(),
                        html: html.to_owned(),
                        view,
                        viewport_width: self.viewport.0,
                        viewport_height: self.viewport.1,
                        focus_map,
                        last_render: None,
                        cached_layout: RefCell::new(None),
                        renderer_os_pid: child_frame.as_ref().and_then(|frame| frame.os_process_id),
                        dead_document: None,
                        child_frame,
                    },
                );
                let receipt = self.composite_frame(root)?;
                self.sync_js_history_len();
                if url.contains('#') {
                    let _ = self.scroll_to_url_fragment(url);
                }
                Ok((new_pid, receipt))
            }
        }
    }

    /// Replaces the tab's session history with a single entry at the root
    /// frame's currently committed document. Used by tabs opened directly to a
    /// target URL (CLI launch or `target="_blank"` new tabs) whose initial
    /// `about:newtab` document was only a temporary loading placeholder, so
    /// Back navigation never returns to a spurious `about:newtab` entry.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if the root frame or snapshot is missing.
    pub fn reset_initial_history_to_current(&mut self) -> Result<(), InteractionError> {
        let root = self.root_frame();
        let url = self.frame_ref(root)?.url.clone();
        let body = self.child_serialized_html(root)?;
        self.history = start_root_history(&url, body)?;
        self.entry_view_states.clear();
        self.sync_js_history_len();
        Ok(())
    }

    /// Traverses back one entry in [`SessionHistory`], restoring from the
    /// back-forward cache when persisted.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if history cannot go back or restore fails.
    pub fn go_back(&mut self) -> Result<(bool, ProcessId, FrameRenderReceipt), InteractionError> {
        self.save_current_entry_view_state();
        self.refresh_active_history_snapshot()?;
        let outcome = self.history.back(NavigateDisposition::Allow)?;
        self.finish_traversal(outcome, -1)
    }

    /// Traverses forward one entry in [`SessionHistory`], restoring from the
    /// back-forward cache when persisted.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if history cannot go forward or restore fails.
    pub fn go_forward(
        &mut self,
    ) -> Result<(bool, ProcessId, FrameRenderReceipt), InteractionError> {
        self.save_current_entry_view_state();
        self.refresh_active_history_snapshot()?;
        let outcome = self.history.forward(NavigateDisposition::Allow)?;
        self.finish_traversal(outcome, 1)
    }

    /// Aggregates GC memory and process telemetry across all active frame views.
    #[must_use]
    pub fn memory_snapshot(&self) -> MemorySnapshot {
        let root_stats = self
            .frames
            .get(&self.root_frame())
            .map(|frame| frame.view.heap_stats());
        let mut total_reserved = 0_usize;
        let mut total_committed = 0_usize;
        let mut minor_collections = 0_u64;
        let mut major_collections = 0_u64;
        let mut pids = std::collections::BTreeSet::new();
        for (&frame_id, frame) in &self.frames {
            let stats = frame.view.heap_stats();
            total_reserved = total_reserved.saturating_add(stats.reserved_bytes);
            total_committed = total_committed.saturating_add(stats.committed_bytes);
            minor_collections = minor_collections.saturating_add(stats.minor_collections);
            major_collections = major_collections.saturating_add(stats.major_collections);
            if let Ok(pid) = self.kernel.frame_process(frame_id) {
                pids.insert(pid);
            }
        }
        MemorySnapshot {
            root_reserved_bytes: root_stats.map_or(0, |s| s.reserved_bytes),
            root_committed_bytes: root_stats.map_or(0, |s| s.committed_bytes),
            total_reserved_bytes: total_reserved,
            total_committed_bytes: total_committed,
            minor_collections,
            major_collections,
            active_processes: pids.len(),
        }
    }

    /// Returns measured startup, spare-pool, compositor frame-time, and memory telemetry.
    #[must_use]
    pub fn telemetry(&self) -> InteractionTelemetry {
        let max_frame_time_us = self.frame_times_us.iter().copied().max().unwrap_or(0);
        InteractionTelemetry {
            startup_us: self.startup_us,
            spare_assign_us: self.spare_assign_us,
            frame_times_us: self.frame_times_us.clone(),
            max_frame_time_us,
            scheduled_refresh_hz: self.schedule.target_hz(),
            missed_deadlines: self.schedule.dropped(),
            memory: self.memory_snapshot(),
        }
    }

    /// Whether a `pageshow` with `persisted == true` has fired on session history.
    #[must_use]
    pub fn saw_bfcache_restore(&self) -> bool {
        self.history.events().iter().any(|event| {
            matches!(
                event,
                HistoryEvent::PageShow {
                    persisted: true,
                    ..
                }
            )
        })
    }

    /// Cleanly shuts down every kernel renderer process spawned by this session.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if any renderer fails the shutdown handshake.
    pub fn shutdown(self) -> Result<(), InteractionError> {
        self.kernel.shutdown()?;
        Ok(())
    }

    fn finish_traversal(
        &mut self,
        outcome: HistoryOutcome,
        delta: i32,
    ) -> Result<(bool, ProcessId, FrameRenderReceipt), InteractionError> {
        let entry = self.history.current();
        let target_url = entry.url;
        let saved_view = self.entry_view_states.get(&entry.id).cloned();
        match outcome {
            HistoryOutcome::Restored { snapshot, .. } => {
                let (pid, receipt) = self.restore_root_snapshot(&target_url, &snapshot)?;
                if let Some(view_state) = saved_view {
                    let _ = self.restore_entry_focus(&view_state);
                }
                Ok((true, pid, receipt))
            }
            HistoryOutcome::SameDocument { .. } => {
                let root = self.root_frame();
                self.frame_mut(root)?.url.clone_from(&target_url);
                // Spec: WHATWG HTML §7.4.6 — synchronize the live realm's
                // `history`/`window.location` and dispatch `popstate` (and
                // `hashchange` if applicable) on same-document SPA traversals.
                self.sync_same_document_js_history(root, delta, &target_url);
                if let Some(view_state) = saved_view {
                    let _ = self.sync_root_scroll(view_state.scroll_x, view_state.scroll_y);
                    let _ = self.restore_entry_focus(&view_state);
                } else {
                    let _ = self.scroll_to_url_fragment(&target_url)?;
                }
                let pid = self.kernel.root_process()?;
                let receipt = self.composite_frame(root)?;
                Ok((false, pid, receipt))
            }
            HistoryOutcome::Load { url, .. } => {
                let (pid, receipt) = self.navigate_to_url(&url)?;
                Ok((false, pid, receipt))
            }
            HistoryOutcome::Aborted => Err(InteractionError::InvalidState(
                "history traversal was aborted".to_owned(),
            )),
        }
    }

    fn sync_same_document_js_history(&mut self, frame_id: FrameId, delta: i32, target_url: &str) {
        let step_expr = match delta.cmp(&0) {
            std::cmp::Ordering::Less => "history.back()",
            std::cmp::Ordering::Greater => "history.forward()",
            std::cmp::Ordering::Equal => return,
        };
        if let Err(InteractionError::Embed(EmbedError::Session(err))) =
            self.evaluate_in_frame(frame_id, step_expr)
        {
            self.script_errors.push(err.to_string());
        }
        // If JS history did not already have an entry (e.g. host-driven anchor
        // fragment jump), align `location.href` cleanly so `sync_root_spa_url`
        // never snaps the tab URL back on the next idle tick.
        if self
            .frame_location_href(frame_id)
            .is_some_and(|href| href != target_url)
            && let Ok(frame) = self.frame_mut(frame_id)
        {
            let _ = frame.view.embed_mut().set_url_base(target_url);
        }
        if let Ok(frame) = self.frame_mut(frame_id) {
            frame.cached_layout.borrow_mut().take();
        }
        self.had_script_interaction = true;
    }

    fn save_current_entry_view_state(&mut self) {
        let entry_id = self.history.current().id;
        let root = self.root_frame();
        let (scroll_x, scroll_y) = self.frame_scroll(root).unwrap_or((0, 0));
        let (focused_id, focused_stop_index) =
            self.frame_ref(root).ok().map_or((None, None), |f| {
                let Some(doc) = f.view.embed().document() else {
                    return (None, None);
                };
                let Some(slot) = doc.focused_element() else {
                    return (None, None);
                };
                let id = doc.attribute(slot, "id").ok().flatten().map(str::to_owned);
                let stop_idx = f.focus_map.iter().position(|(_, label)| {
                    label.rsplit_once('#').is_some_and(|(_, id)| {
                        !id.is_empty() && doc.attribute(slot, "id").ok().flatten() == Some(id)
                    })
                });
                (id, stop_idx)
            });
        self.entry_view_states.insert(
            entry_id,
            HistoryEntryViewState {
                scroll_x,
                scroll_y,
                focused_id,
                focused_stop_index,
            },
        );
    }

    fn restore_entry_focus(
        &mut self,
        state: &HistoryEntryViewState,
    ) -> Result<(), InteractionError> {
        let root = self.root_frame();
        self.refresh_frame_focusables(root)?;
        let target_slot = if let Some(target_id) = state.focused_id.as_deref() {
            self.frame_ref(root)?
                .view
                .embed()
                .document()
                .and_then(|doc| find_element_by_id(&doc, target_id).ok().flatten())
        } else {
            None
        }
        .or_else(|| {
            let idx = state.focused_stop_index?;
            self.stop_slot(root, &self.frame_ref(root).ok()?.focus_map.get(idx)?.1)
        });
        let Some(slot) = target_slot else {
            return Ok(());
        };
        if let Some(local_id) = self.stop_id_for_slot(root, slot) {
            self.advance_focus_until(root, local_id)?;
        } else {
            let _ = self.apply_dom_focus(root, Some(slot))?;
        }
        Ok(())
    }

    fn restore_root_snapshot(
        &mut self,
        url: &str,
        snapshot: &DocumentSnapshot,
    ) -> Result<(ProcessId, FrameRenderReceipt), InteractionError> {
        let root = self.root_frame();
        let (pid, detached) = self.kernel.navigate_root(url, IsolationMode::Site)?;
        for child_id in detached {
            self.frames.remove(&child_id);
        }
        let mut view = self.partition.create_view(
            self.surface.clone(),
            Box::new(RecordingDelegate::shared(
                &self.navigations_seen,
                &self.crashes_seen,
            )),
        )?;
        let _ = view.navigate_html(url, &snapshot.body)?;
        view.set_document_view(self.build_document_view(url));
        view.embed_mut().with_document_mut(|document| {
            document.set_scroll_offset(snapshot.scroll_x, snapshot.scroll_y);
            Ok(())
        })?;
        #[allow(clippy::cast_precision_loss)]
        self.kernel
            .set_scroll(root, snapshot.scroll_x as f32, snapshot.scroll_y as f32)?;

        let body = snapshot.body.clone();
        let child_frame =
            self.load_child_pixels(root, url, &body, (snapshot.scroll_x, snapshot.scroll_y))?;
        let focus_map = child_focusables(&mut self.kernel, root)?;
        let stops: Vec<u32> = focus_map.iter().map(|(id, _)| *id).collect();
        self.kernel.set_focusables(root, &stops)?;
        self.frames.insert(
            root,
            FrameRuntime {
                url: url.to_owned(),
                html: body,
                view,
                viewport_width: self.viewport.0,
                viewport_height: self.viewport.1,
                focus_map,
                last_render: None,
                cached_layout: RefCell::new(None),
                renderer_os_pid: child_frame.as_ref().and_then(|frame| frame.os_process_id),
                dead_document: None,
                child_frame,
            },
        );
        let receipt = self.composite_frame(root)?;
        Ok((pid, receipt))
    }

    fn refresh_active_history_snapshot(&mut self) -> Result<(), InteractionError> {
        let root = self.root_frame();
        let body = self.child_serialized_html(root)?;
        let (scroll_x, scroll_y) = {
            let frame = self.frame_ref(root)?;
            frame
                .view
                .embed()
                .document()
                .map_or((0, 0), |document| document.scroll_offset())
        };
        self.history.update_active_snapshot(DocumentSnapshot {
            body,
            scroll_x,
            scroll_y,
        });
        Ok(())
    }

    /// Serializes the live document held by the assigned child, reflecting
    /// current form-control state (`input.value`/`checked` are properties, not
    /// attributes, so a bare `outerHTML` would lose typed edits).
    fn child_serialized_html(&mut self, frame_id: FrameId) -> Result<String, InteractionError> {
        self.evaluate_in_frame(frame_id, CHILD_SERIALIZE_HTML)
    }

    /// Serializes the current root DOM document HTML for inspection.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if serialization fails.
    pub fn checkpoint_root_document(&mut self) -> Result<String, InteractionError> {
        let root = self.root_frame();
        self.child_serialized_html(root)
    }

    fn composite_frame(
        &mut self,
        frame_id: FrameId,
    ) -> Result<FrameRenderReceipt, InteractionError> {
        let started = Instant::now();
        let process_id = self.kernel.frame_process(frame_id)?;
        if self.external_presenter {
            let scroll_now = self.frame_scroll(frame_id).unwrap_or((0, 0));
            let child = self
                .frame_ref(frame_id)?
                .child_frame
                .as_ref()
                .filter(|slot| slot.answers(self.document, self.surface_generation, scroll_now));
            let (width, height, painted) = if let Some(slot) = child {
                (slot.width, slot.height, slot.non_background_pixels)
            } else {
                let frame = self.frame_ref(frame_id)?;
                (frame.viewport_width, frame.viewport_height, 0)
            };
            if child.is_some() {
                self.note_child_frame_consumed();
            } else {
                self.note_shadow_present();
            }
            let _ticket = self.schedule.begin_frame(self.clock_ns)?;
            self.clock_ns = self.clock_ns.saturating_add(8_333_333);
            let render_us = elapsed_us(started);
            self.frame_times_us.push(render_us);
            let receipt = FrameRenderReceipt {
                frame_id,
                process_id,
                width,
                height,
                png_bytes: 0,
                non_background_pixels: painted,
                display_items: 0,
                selected_fragments: 0,
                ready_tiles: 1,
                gpu_presented: false,
                render_us,
            };
            if let Some(frame) = self.frames.get_mut(&frame_id) {
                frame.last_render = Some(receipt.clone());
            }
            return Ok(receipt);
        }
        let (width, height, paint) = {
            let frame = self.frame_ref(frame_id)?;
            let document = frame.view.embed().document().ok_or_else(|| {
                InteractionError::InvalidState("frame has no live document".into())
            })?;
            let laid = self.frame_layout(frame_id)?;
            let metrics = geometry::paint_live_document(
                &document,
                &laid,
                frame.viewport_width,
                frame.viewport_height,
            )?;
            (frame.viewport_width, frame.viewport_height, metrics)
        };

        let mut grid = TileGrid::new(paint.width.max(width), paint.height.max(height))?;
        let visible = grid.tiles_covering(ContentRect {
            x: 0,
            y: 0,
            width: width.max(1),
            height: height.max(1),
        })?;
        for &coord in &visible {
            grid.mark_ready(coord)?;
        }

        let _ticket = self.schedule.begin_frame(self.clock_ns)?;
        self.clock_ns = self.clock_ns.saturating_add(8_333_333);
        let gpu_presented = maybe_present_gpu_frame(&self.surface)?;
        let render_us = elapsed_us(started);
        self.frame_times_us.push(render_us);

        let receipt = FrameRenderReceipt {
            frame_id,
            process_id,
            width: paint.width,
            height: paint.height,
            png_bytes: paint.png_bytes,
            non_background_pixels: paint.non_background_pixels,
            display_items: paint.display_items,
            selected_fragments: paint.selected_fragments,
            ready_tiles: visible.len(),
            gpu_presented,
            render_us,
        };
        if let Some(frame) = self.frames.get_mut(&frame_id) {
            frame.last_render = Some(receipt.clone());
        }
        Ok(receipt)
    }

    fn advance_focus_until(
        &mut self,
        frame_id: FrameId,
        local_id: u32,
    ) -> Result<(), InteractionError> {
        let max_steps = self
            .frames
            .values()
            .map(|f| f.focus_map.len().max(1))
            .sum::<usize>()
            .saturating_add(2);
        for _ in 0..max_steps {
            let next = self.kernel.focus_next()?;
            if next.frame_id == frame_id && next.local_id == local_id {
                let _ = self.sync_dom_focus_to_target(next)?;
                return Ok(());
            }
        }
        Err(InteractionError::InvalidState(
            "focus target not reachable in frame tree".to_owned(),
        ))
    }

    fn sync_dom_focus_to_target(
        &mut self,
        target: FocusTarget,
    ) -> Result<Option<String>, InteractionError> {
        let label = self
            .frame_ref(target.frame_id)?
            .focus_map
            .iter()
            .find_map(|(id, label)| (*id == target.local_id).then_some(label.clone()));
        let slot = label
            .as_deref()
            .and_then(|label| self.stop_slot(target.frame_id, label));
        self.apply_dom_focus(target.frame_id, slot)
    }

    fn apply_dom_focus(
        &mut self,
        focused_frame: FrameId,
        slot: Option<NodeSlot>,
    ) -> Result<Option<String>, InteractionError> {
        let frame_ids: Vec<FrameId> = self.frames.keys().copied().collect();
        let mut focused_id = None;
        for id in frame_ids {
            let frame = self.frame_mut(id)?;
            if id == focused_frame {
                focused_id = frame.view.embed_mut().with_document_mut(|document| {
                    if let Some(target_slot) = slot {
                        document.focus_element(target_slot)?;
                        Ok(document
                            .focused_element()
                            .and_then(|s| document.attribute(s, "id").ok().flatten())
                            .map(str::to_owned))
                    } else {
                        document.set_focused_element(None);
                        Ok(None)
                    }
                })?;
            } else {
                frame.view.embed_mut().with_document_mut(|document| {
                    document.set_focused_element(None);
                    Ok(())
                })?;
            }
            frame.cached_layout.borrow_mut().take();
        }
        // The child owns focus too: move it there so keys, caret pushes, and
        // IME steps address the same element the shadow just focused.
        let focused_id_for_child = focused_id.clone();
        let others: Vec<FrameId> = self
            .frames
            .keys()
            .copied()
            .filter(|id| *id != focused_frame)
            .collect();
        for id in others {
            let _ = self.evaluate_in_frame(
                id,
                "if(document.activeElement)document.activeElement.blur()",
            );
        }
        if let Some(dom_id) = focused_id_for_child {
            let script = format!(
                "(function(){{var e=document.getElementById({dom_id:?});if(e)e.focus();}})()"
            );
            let _ = self.evaluate_in_frame(focused_frame, &script);
        } else {
            let _ = self.evaluate_in_frame(
                focused_frame,
                "if(document.activeElement)document.activeElement.blur()",
            );
        }
        Ok(focused_id)
    }

    fn frame_ref(&self, frame_id: FrameId) -> Result<&FrameRuntime, InteractionError> {
        self.frames.get(&frame_id).ok_or_else(|| {
            InteractionError::InvalidState(format!("unknown frame {}", frame_id.raw()))
        })
    }

    fn frame_mut(&mut self, frame_id: FrameId) -> Result<&mut FrameRuntime, InteractionError> {
        self.frames.get_mut(&frame_id).ok_or_else(|| {
            InteractionError::InvalidState(format!("unknown frame {}", frame_id.raw()))
        })
    }
}

/// `1` when the shadow document holds a selection, else `0`, for the receipt's
/// "a highlight exists" check without laying the document out.
fn shadow_selection_fragments(embed: &ae_embed::Embed) -> usize {
    embed
        .document()
        .map_or(0, |doc| usize::from(doc.selection().range().is_some()))
}

/// Filters raw key-down text down to the printable characters that may be
/// appended through [`InteractiveBrowser::type_into_focused`].
///
/// Every control character is refused — C0 controls (`< ' '`, including
/// backspace and tab/enter), DEL (`\u{7f}`), and C1 controls — because the
/// interactive path has no caret, no backspace/delete, and no IME: refused
/// characters are never inserted (callers count them). All other
/// characters, including non-ASCII printable text, pass through unchanged.
/// Empty input yields empty output.
#[must_use]
pub fn printable_key_text(text: &str) -> String {
    text.chars().filter(|ch| !ch.is_control()).collect()
}

fn surface_dimensions(surface: &HostSurface) -> (u32, u32) {
    match *surface {
        HostSurface::Headless { width, height } | HostSurface::OffscreenGpu { width, height } => {
            (width.max(1), height.max(1))
        }
        HostSurface::Wayland { .. }
        | HostSurface::MacOS { .. }
        | HostSurface::Windows { .. }
        | HostSurface::Android { .. } => (DEFAULT_VIEWPORT_W, DEFAULT_VIEWPORT_H),
    }
}

// The signature stays uniform across platforms: the macOS-aarch64 body below
// can fail with `InteractionError` (present/pixel checks), while every other
// platform deliberately returns `Ok(false)`. The sole caller consumes the
// `Result` uniformly with `?`, so splitting the signature per-platform would
// only spread `cfg` noise to that caller without changing any behavior.
#[cfg_attr(
    not(all(target_os = "macos", target_arch = "aarch64")),
    allow(clippy::unnecessary_wraps)
)]
fn maybe_present_gpu_frame(surface: &HostSurface) -> Result<bool, InteractionError> {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    if matches!(
        surface,
        HostSurface::MacOS { .. } | HostSurface::OffscreenGpu { .. }
    ) {
        let edge = TILE_EDGE_PX.min(64);
        return match present_one_frame(edge, edge) {
            Ok(presented) => {
                let center = pixel_offset(&presented, edge / 2, edge / 2)
                    .and_then(|off| presented.pixels.get(off..off + 4))
                    .ok_or_else(|| InteractionError::Render("missing GPU center pixel".into()))?;
                if center != FRAME_CENTER_RGBA {
                    return Err(InteractionError::Render(
                        "Metal offscreen pixel mismatch".into(),
                    ));
                }
                Ok(true)
            }
            Err(CompositorError::Metal(_)) => Ok(false),
            Err(other) => Err(InteractionError::Compositor(other)),
        };
    }
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    {
        let _ = (
            surface,
            TILE_EDGE_PX,
            FRAME_CENTER_RGBA,
            pixel_offset,
            present_one_frame,
        );
    }
    Ok(false)
}

/// Serializes the root document as the child holds it, carrying current form
/// control values into the markup so a restored document keeps typed edits.
const CHILD_SERIALIZE_HTML: &str = "(function(){var c=document.documentElement.cloneNode(true);\
     var a=document.querySelectorAll('input,textarea'),b=c.querySelectorAll('input,textarea');\
     for(var i=0;i<a.length&&i<b.length;i++){var t=String(a[i].type||'').toLowerCase();\
     if(t==='password'){continue;}\
     if(t==='checkbox'||t==='radio'){if(a[i].checked){b[i].setAttribute('checked','');}else{b[i].removeAttribute('checked');}}\
     else if('value' in a[i]){b[i].setAttribute('value',a[i].value);}}\
     return c.outerHTML;})()";

fn snapshot_html(view: &WebView) -> Result<String, InteractionError> {
    let document = view
        .embed()
        .document()
        .ok_or_else(|| InteractionError::InvalidState("view has no live document".into()))?;
    Ok(geometry::serialize_live_html(&document)?)
}

/// Child query for visible links: `x`, `y`, `href`, and trimmed text per line.
const VISIBLE_LINKS: &str = "(function(){var out=[];var as=document.querySelectorAll('a[href],area[href]');\
     for(var i=0;i<as.length;i++){var a=as[i];var r=a.getBoundingClientRect();\
     if(!(r.width>0&&r.height>0&&r.bottom>0&&r.right>0&&r.top<innerHeight&&r.left<innerWidth))continue;\
     var cx=r.left+2,cy=(r.top+r.bottom)/2;\
     out.push([cx,cy,a.href,(a.innerText||a.textContent||'').trim().slice(0,120),\
     a.target||'',a.rel||'',a.getAttribute('aria-current')||''].join('\\t'));}\
     return out.join('\\n');})()";

/// Child query for visible text entry controls: `x`, `y`, and `id` per line.
const VISIBLE_TEXT_INPUTS: &str = "(function(){var out=[];var in2=['text','search','email','url','tel','password'];\
     var els=document.querySelectorAll('input,textarea');\
     for(var i=0;i<els.length;i++){var e=els[i];\
     if(e.tagName==='INPUT'&&in2.indexOf((e.type||'text').toLowerCase())<0)continue;\
     if(e.disabled||e.readOnly)continue;var r=e.getBoundingClientRect();\
     if(!(r.width>0&&r.height>0&&r.bottom>0&&r.right>0&&r.top<innerHeight&&r.left<innerWidth))continue;\
     var cx=(r.left+r.right)/2,cy=(r.top+r.bottom)/2;out.push([cx,cy,e.id||e.tagName.toLowerCase()].join('\\t'));}\
     return out.join('\\n');})()";

/// Builds the host-side [`DomHit`] from a child answer.
///
/// `bounds` arrives in the frame's viewport, so `origin` (the frame's
/// viewport-to-root offset) converts it to root coordinates.
fn dom_hit_from(
    frame_id: FrameId,
    process_id: ProcessId,
    content: (f32, f32),
    origin: (f32, f32),
    element: Option<NodeSlot>,
    info: &ae_kernel::HitTargetInfo,
) -> DomHit {
    let dom_id = info
        .found
        .then(|| info.dom_id.clone())
        .filter(|id| !id.is_empty());
    let tag_name = info
        .found
        .then(|| info.tag.clone())
        .filter(|tag| !tag.is_empty());
    let href = (!info.href.is_empty()).then(|| info.href.clone());
    let bounds_in_root = info.found.then_some(A11yBounds {
        x: origin.0 + info.bounds.0,
        y: origin.1 + info.bounds.1,
        width: info.bounds.2,
        height: info.bounds.3,
    });
    DomHit {
        frame_id,
        process_id,
        element,
        dom_id: dom_id.clone(),
        href,
        tag_name,
        element_id: dom_id,
        bounds_in_root,
        frame_content_x: content.0,
        frame_content_y: content.1,
    }
}

/// Asks `frame` for its focus stops (child labels, `tag#id`).
fn child_focusables(
    kernel: &mut IsolatedSession,
    frame: FrameId,
) -> Result<Vec<(u32, String)>, InteractionError> {
    let mut trace = ae_kernel::Trace::sink();
    let (view, nav) = kernel
        .frame_view(frame)
        .ok_or_else(|| InteractionError::InvalidState("frame has no view".to_owned()))?;
    Ok(kernel.focusables_in_frame(frame, view, nav, &mut trace)?)
}

const PRELOADED_FALLBACK_BUDGET: std::time::Duration = std::time::Duration::from_secs(20);

/// Collects unique external HTTP(S) `<script src="...">` URLs from `document`
/// in document order, partitioning non-`async` critical/deferred/module scripts
/// from `<script async>` URLs (WHATWG HTML §4.12.1.1).
fn collect_document_script_urls(
    document: &Document,
    document_url: &str,
) -> (Vec<String>, HashSet<String>) {
    let Ok(base) = Url::parse(document_url) else {
        return (Vec::new(), HashSet::new());
    };
    let mut critical_urls = Vec::new();
    let mut seen_critical = HashSet::new();
    let mut async_urls = HashSet::new();
    let mut stack = vec![document.root()];
    while let Some(slot) = stack.pop() {
        let is_elem = document.node_type(slot).ok() == Some(1);
        if is_elem
            && document
                .element_local_name(slot)
                .is_ok_and(|name| name.eq_ignore_ascii_case("script"))
        {
            let has_nomodule = document
                .attribute(slot, "nomodule")
                .ok()
                .flatten()
                .is_some();
            let has_async = document.attribute(slot, "async").ok().flatten().is_some();
            let script_type = document.attribute(slot, "type").ok().flatten().map(|raw| {
                raw.split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase()
            });
            let executable = match script_type.as_deref() {
                Some("module") => true,
                None
                | Some(
                    ""
                    | "text/javascript"
                    | "application/javascript"
                    | "application/ecmascript"
                    | "text/ecmascript",
                ) => !has_nomodule,
                Some(_) => false,
            };
            if executable
                && let Some(src) = document.attribute(slot, "src").ok().flatten()
                && let Ok(resolved) = base.join(src)
                && matches!(resolved.protocol().as_str(), "http:" | "https:")
            {
                let href = resolved.href();
                let is_module = script_type.as_deref() == Some("module");
                let same_site = is_same_site_url(&base, &resolved);
                // Align with `ae-shell-headless::progressive`: same-site
                // `<script async>` bundles (e.g. Next.js App Router chunks on
                // origin or first-party `static.<site>` CDN subdomains) and
                // `<script type="module">` CDN bundles stay eligible for
                // commit, while third-party classic `<script async>` trackers
                // never block initial progressive paint (WHATWG HTML §4.12.1.1).
                if has_async && !is_module && !same_site {
                    async_urls.insert(href);
                } else if seen_critical.insert(href.clone()) {
                    critical_urls.push(href);
                }
            }
            continue;
        }
        let mut children = Vec::new();
        let mut child = document.first_child(slot).ok().flatten();
        while let Some(node) = child {
            children.push(node);
            child = document.next_sibling(node).ok().flatten();
        }
        for node in children.into_iter().rev() {
            stack.push(node);
        }
    }
    async_urls.retain(|url| !seen_critical.contains(url));
    (critical_urls, async_urls)
}

fn host_tail2(host: &str) -> Option<(&str, &str)> {
    let mut parts = host.rsplit('.');
    let tld = parts.next()?;
    let sld = parts.next()?;
    Some((sld, tld))
}

/// Returns `true` when `resolved` shares the same scheme, port, and first-party
/// site (exact host or shared registrable parent domain, e.g. `linear.app` and
/// `static.linear.app`) as `base`. Distinct localhost ports remain cross-site.
fn is_same_site_url(base: &Url, resolved: &Url) -> bool {
    if resolved.protocol() != base.protocol() || resolved.port() != base.port() {
        return false;
    }
    let a = base.hostname().to_ascii_lowercase();
    let b = resolved.hostname().to_ascii_lowercase();
    if a == b {
        return true;
    }
    let is_ip_or_local = |h: &str| {
        h == "localhost"
            || h.parse::<std::net::IpAddr>().is_ok()
            || (h.starts_with('[') && h.ends_with(']'))
    };
    if is_ip_or_local(&a) || is_ip_or_local(&b) {
        return false;
    }
    matches!((host_tail2(&a), host_tail2(&b)), (Some(ta), Some(tb)) if ta == tb)
}

/// Prefetches uncached external HTTP(S) scripts in parallel with bounded
/// concurrency into `cache` so sequential script execution avoids serial TLS
/// round-trips. When `deadline` is provided, stops pulling new URLs once
/// expired so fallback fetches remain bounded.
fn prefetch_external_scripts(urls: &[String], cache: &ScriptCache, deadline: Option<Instant>) {
    let missing: Vec<&str> = urls
        .iter()
        .map(String::as_str)
        .filter(|url| cache.get(url).is_none())
        .collect();
    if missing.len() <= 1 {
        return;
    }
    let workers = missing.len().min(MAX_SCRIPT_PREFETCH_WORKERS);
    let queue = Mutex::new(missing.into_iter());
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let queue_ref = &queue;
            scope.spawn(move || {
                loop {
                    if deadline.is_some_and(|limit| Instant::now() >= limit) {
                        break;
                    }
                    let next = queue_ref.lock().ok().and_then(|mut iter| iter.next());
                    let Some(url) = next else {
                        break;
                    };
                    let body = ae_shell_headless::net_loader::fetch_script(url).ok();
                    cache.insert(url.to_owned(), body);
                }
            });
        }
    });
}

/// Runs one view's classic scripts, import maps, and ES modules, resolving
/// external sources against the document URL (or the shell's document directory
/// for a non-URL base) with parallel prefetch and per-tab script caching.
fn run_view_scripts(
    view: &mut WebView,
    document_url: &str,
    base_dir: Option<&std::path::Path>,
    cache: &ScriptCache,
) -> Result<ae_embed::ScriptRunReport, InteractionError> {
    run_view_scripts_with_mode(view, document_url, base_dir, cache, true)
}

fn run_view_scripts_with_mode(
    view: &mut WebView,
    document_url: &str,
    base_dir: Option<&std::path::Path>,
    cache: &ScriptCache,
    include_async_scripts: bool,
) -> Result<ae_embed::ScriptRunReport, InteractionError> {
    let _ = view.embed_mut().set_url_base(document_url);
    if document_url.starts_with("http://") || document_url.starts_with("https://") {
        let fetch_doc_url = document_url.to_owned();
        view.set_fetch_handler(move |req| {
            ae_shell_headless::net_loader::fetch_for_script_url(&fetch_doc_url, req)
        });
    }
    let fallback_deadline =
        (!include_async_scripts).then(|| Instant::now() + PRELOADED_FALLBACK_BUDGET);
    let skipped_async_urls: Arc<HashSet<String>> = if let Some(document) = view.embed().document() {
        let (mut critical_urls, async_urls) = collect_document_script_urls(&document, document_url);
        if include_async_scripts {
            for url in async_urls {
                critical_urls.push(url);
            }
            prefetch_external_scripts(&critical_urls, cache, None);
            Arc::new(HashSet::new())
        } else {
            // Prefetch any critical/deferred/module scripts that exceeded
            // Phase 1's preload cap under a bounded fallback deadline, while
            // never blocking first paint on `<script async>` trackers
            // (WHATWG HTML §4.12.1.1).
            prefetch_external_scripts(&critical_urls, cache, fallback_deadline);
            Arc::new(async_urls)
        }
    } else {
        Arc::new(HashSet::new())
    };
    let doc_url = document_url.to_owned();
    let dir = base_dir.map(std::path::Path::to_path_buf);
    let mod_cache = cache.clone();
    view.embed_mut().set_module_loader(move |spec| {
        load_script_source_with_budget(
            spec,
            &doc_url,
            dir.as_deref(),
            &mod_cache,
            None,
            fallback_deadline,
        )
        .ok_or_else(|| format!("module load refused: {spec}"))
    });
    let mut load = |src: &str| {
        load_script_source_with_budget(
            src,
            document_url,
            base_dir,
            cache,
            Some(&skipped_async_urls),
            fallback_deadline,
        )
    };
    // Dynamic scripts appended by an inline script during the initial parse
    // (for example a DOMContentLoaded loader) resolve through the persistent
    // network-backed loader, so install it before running the page scripts.
    let dyn_doc_url = document_url.to_owned();
    let dyn_dir = base_dir.map(std::path::Path::to_path_buf);
    let dyn_cache = cache.clone();
    view.set_script_loader(move |src| {
        load_script_source_with_budget(
            src,
            &dyn_doc_url,
            dyn_dir.as_deref(),
            &dyn_cache,
            None,
            None,
        )
    });
    let report = view.run_page_scripts(&mut load)?;
    // Initial `<script async>` trackers stay skipped through `run_page_scripts`;
    // dynamic post-load chunks resolve through the persistent loader above
    // without blocking initial progressive paint.
    if !include_async_scripts {
        let post_doc_url = document_url.to_owned();
        let post_dir = base_dir.map(std::path::Path::to_path_buf);
        let post_cache = cache.clone();
        view.embed_mut().set_module_loader(move |spec| {
            load_script_source_with_budget(
                spec,
                &post_doc_url,
                post_dir.as_deref(),
                &post_cache,
                None,
                None,
            )
            .ok_or_else(|| format!("module load refused: {spec}"))
        });
    }
    Ok(report)
}

/// Reads one external classic script or ES module, consulting `cache` first for
/// HTTP(S) URLs.
///
/// `http`/`https` consult `cache` first, skip URLs in `skip_urls` (such as
/// non-blocking `<script async>` elements during initial progressive commit),
/// and otherwise fetch through the network loader with the JavaScript MIME gate
/// if `deadline` has not expired.
/// `file` is read from disk ONLY when the owning document's own URL scheme is
/// `file:` (never from `http:`/`https:` documents, preventing cross-scheme
/// local file reads). A refused load returns `None`.
fn load_script_source_with_budget(
    src: &str,
    document_url: &str,
    base_dir: Option<&std::path::Path>,
    cache: &ScriptCache,
    skip_urls: Option<&HashSet<String>>,
    deadline: Option<Instant>,
) -> Option<String> {
    let Ok(base) = Url::parse(document_url) else {
        return base_dir.and_then(|dir| std::fs::read_to_string(dir.join(src)).ok());
    };
    let Ok(resolved) = base.join(src) else {
        return None;
    };
    match resolved.protocol().as_str() {
        "http:" | "https:" => {
            let href = resolved.href();
            if let Some(cached) = cache.get(&href) {
                return match cached {
                    CachedScript::Hit(body) => Some(body),
                    CachedScript::Refused => None,
                };
            }
            if skip_urls.is_some_and(|set| set.contains(&href)) {
                return None;
            }
            if deadline.is_some_and(|limit| Instant::now() >= limit) {
                return None;
            }
            let body = ae_shell_headless::net_loader::fetch_script(&href).ok();
            cache.insert(href, body.clone());
            body
        }
        "file:" if base.protocol() == "file:" => {
            let decoded = ae_url::percent_decode_str(resolved.pathname().trim_start_matches('/'));
            std::fs::read_to_string(format!("/{decoded}")).ok()
        }
        _ => None,
    }
}

fn start_root_history(url: &str, body: String) -> Result<SessionHistory, InteractionError> {
    let snapshot = DocumentSnapshot {
        body,
        scroll_x: 0,
        scroll_y: 0,
    };
    Ok(SessionHistory::start(
        url,
        snapshot,
        BfcachePolicy {
            unload_listener: false,
            no_store: false,
        },
    )?)
}

/// Live [`DocumentView`] installed on each headed tab's [`WebView`] so in-page
/// CSSOM and geometry queries (`getComputedStyle`, `getBoundingClientRect`,
/// `offsetWidth`/`offsetHeight`, `matchMedia`, `window.innerWidth`/`innerHeight`)
/// observe the real tab viewport and already-prefetched external stylesheets
/// from [`SharedSubresourceCache`] without blocking on network I/O.
///
/// Spec: CSSOM View §§4–5, WHATWG HTML §4.2.4.11.
struct ShellDocumentView {
    viewport: Rc<Cell<(f64, f64)>>,
    document_url: Option<String>,
    document_dir: Option<PathBuf>,
    subresource_cache: Option<SharedSubresourceCache>,
    system_fonts: bool,
    cache: RefCell<LiveRenderCache>,
}

impl ShellDocumentView {
    fn new(
        viewport: Rc<Cell<(f64, f64)>>,
        url: &str,
        base_dir: Option<&Path>,
        subresource_cache: Option<SharedSubresourceCache>,
        system_fonts: bool,
    ) -> Self {
        let is_http = url.starts_with("http://") || url.starts_with("https://");
        let document_url = is_http.then(|| url.to_owned());
        let document_dir = (!is_http)
            .then(|| base_dir.map(Path::to_path_buf))
            .flatten();
        Self {
            viewport,
            document_url,
            document_dir,
            subresource_cache,
            system_fonts,
            cache: RefCell::new(LiveRenderCache::new()),
        }
    }

    fn render_options(&self) -> RenderOptions {
        let (vw, vh) = self.viewport.get();
        let mut opts = RenderOptions::new(vw.max(1.0));
        opts.viewport_height = vh.max(1.0);
        opts.canvas_covers_viewport = true;
        opts.system_fonts = self.system_fonts;
        opts.document_url.clone_from(&self.document_url);
        opts.document_dir.clone_from(&self.document_dir);
        if self.document_url.is_some() {
            opts.subresource_cache.clone_from(&self.subresource_cache);
            opts.non_blocking_subresources = true;
        }
        opts
    }
}

impl DocumentView for ShellDocumentView {
    fn viewport(&self) -> (f64, f64) {
        self.viewport.get()
    }

    fn styles(&self, document: &Document) -> Result<ae_render_tree::StyleMap, DomHostError> {
        let opts = self.render_options();
        let mut cache = self
            .cache
            .try_borrow_mut()
            .map_err(|err| DomHostError::Host(err.to_string()))?;
        resolve_live_document_styles(document, &opts, &mut cache)
            .map_err(|err| DomHostError::Host(err.to_string()))
    }

    fn layout(
        &self,
        document: &Document,
    ) -> Result<(ae_render_tree::StyleMap, ae_layout::Fragment), DomHostError> {
        let opts = self.render_options();
        let mut cache = self
            .cache
            .try_borrow_mut()
            .map_err(|err| DomHostError::Host(err.to_string()))?;
        layout_live_document(document, &opts, &mut cache)
            .map_err(|err| DomHostError::Host(err.to_string()))
    }

    fn layout_with_cssom_classified(
        &self,
        document: &Document,
        _sheet_overrides: &HashMap<NodeSlot, String>,
        _adopted_sheets: &ae_runtime::dom::AdoptedSheetMap,
    ) -> Result<
        (
            ae_render_tree::StyleMap,
            ae_layout::Fragment,
            ae_runtime::dom::AnimationLayoutImpact,
        ),
        DomHostError,
    > {
        let (styles, fragment) = self.layout(document)?;
        let impact = if styles.has_active_animations() {
            ae_runtime::dom::AnimationLayoutImpact::FullRebuild
        } else {
            ae_runtime::dom::AnimationLayoutImpact::None
        };
        Ok((styles, fragment, impact))
    }
}

/// Validates a JS-initiated `location` navigation (`location.href = ...`,
/// `assign`, `replace`, `reload`) against the owning document's URL scheme:
/// `http:`/`https:` pages may only navigate to `http:`/`https:` URLs (never
/// `file:`, `about:`, `javascript:`, or `data:`).
fn resolve_pending_location_navigation(
    frame_url: &str,
    raw_target: &str,
) -> Option<ClickNavigation> {
    let base = Url::parse(frame_url).ok()?;
    let resolved = base.join(raw_target).ok()?;
    let base_is_http = matches!(base.protocol().as_str(), "http:" | "https:");
    let target_is_http = matches!(resolved.protocol().as_str(), "http:" | "https:");
    if base_is_http && !target_is_http {
        return None;
    }
    if !base_is_http && resolved.protocol() != base.protocol() && !target_is_http {
        return None;
    }
    resolve_click_navigation(frame_url, &resolved.href(), None)
}

/// Converts a form submission into a click navigation.
///
/// A `GET` is a plain load (the query is already in `action`). A `POST` keeps
/// its encoded body; an unsupported encoding is a typed refusal rather than an
/// empty body (WHATWG HTML §4.10.22.3 step 26).
fn submission_navigation(
    submission: ae_dom::FormSubmission,
) -> Result<ClickNavigation, InteractionError> {
    match submission.encoding {
        ae_dom::SubmitEncoding::MultipartUnsupported => Err(InteractionError::InvalidState(
            "multipart/form-data submission is not implemented".to_owned(),
        )),
        encoding => match submission.method {
            ae_dom::SubmitMethod::Get => Ok(ClickNavigation::Load(submission.action)),
            ae_dom::SubmitMethod::Post => {
                let body = submission.body.ok_or_else(|| {
                    InteractionError::InvalidState("post submission has no encoded body".to_owned())
                })?;
                let content_type = match encoding {
                    ae_dom::SubmitEncoding::UrlEncoded => "application/x-www-form-urlencoded",
                    ae_dom::SubmitEncoding::TextPlain => "text/plain",
                    ae_dom::SubmitEncoding::MultipartUnsupported => {
                        return Err(InteractionError::InvalidState(
                            "multipart/form-data submission is not implemented".to_owned(),
                        ));
                    }
                };
                Ok(ClickNavigation::Post {
                    url: submission.action,
                    body,
                    content_type: content_type.to_owned(),
                })
            }
        },
    }
}

/// Resolves a link `href` and optional `target` against the frame URL.
///
/// Spec: WHATWG HTML §4.5.1 (`a`), §7.1.2 (`target="_blank"`), §7.4.2.2
/// (same-document fragment navigation).
///
/// Internal shell surfaces (`about:newtab`, `about:aux`, `about:error`,
/// `about:crash`) may link to built-in `about:newtab`/`about:aux`/`about:reload`
/// routes; untrusted web origins are never allowed to navigate to `about:`.
fn resolve_click_navigation(
    frame_url: &str,
    href: &str,
    target_attr: Option<&str>,
) -> Option<ClickNavigation> {
    let trimmed = href.trim();
    if trimmed.is_empty() {
        return None;
    }
    let open_new_tab = target_attr.is_some_and(|t| t.trim().eq_ignore_ascii_case("_blank"));
    if frame_url.starts_with("about:") {
        let lower = trimmed.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "about:newtab" | "about:aux" | "about:reload"
        ) {
            return Some(if open_new_tab && lower != "about:reload" {
                ClickNavigation::NewTab(lower)
            } else {
                ClickNavigation::Load(lower)
            });
        }
    }
    let base = Url::parse(frame_url).ok()?;
    let target = base.join(trimmed).ok()?;
    if !matches!(target.protocol().as_str(), "http:" | "https:" | "file:") {
        return None;
    }
    let resolved = target.href();
    if open_new_tab {
        return Some(ClickNavigation::NewTab(resolved));
    }
    if resolved.split('#').next() == frame_url.split('#').next()
        && (resolved.contains('#') || trimmed.starts_with('#'))
    {
        return Some(ClickNavigation::Fragment(resolved));
    }
    Some(ClickNavigation::Load(resolved))
}

fn is_password_input(document: &Document, element: NodeSlot) -> Result<bool, DomError> {
    if document.element_local_name(element)? != "input" {
        return Ok(false);
    }
    Ok(document
        .attribute(element, "type")?
        .is_some_and(|kind| kind.eq_ignore_ascii_case("password")))
}

fn is_text_entry_control(document: &Document, element: NodeSlot) -> Result<bool, DomError> {
    let tag = document.element_local_name(element)?;
    if tag == "textarea" {
        return Ok(true);
    }
    if tag != "input" {
        return Ok(false);
    }
    let input_type = document
        .attribute(element, "type")?
        .map_or_else(|| "text".to_owned(), str::to_ascii_lowercase);
    Ok(matches!(
        input_type.as_str(),
        "" | "text" | "search" | "url" | "tel" | "email" | "password" | "number"
    ))
}

/// Runs the click activation behavior for form controls at `element`.
///
/// Spec: WHATWG HTML §4.10.5.1.4 (checkedness toggling for checkbox and
/// radio) and §4.10.5.1.5 (radio button groups). `set_checked` enforces the
/// radio group invariant in the document. Other controls (submit buttons,
/// `<select>`, `<a>`) are not activated here: link following is the caller's
/// job and form submission has no navigation layer in this shell yet.
fn activate_control(document: &mut Document, element: NodeSlot) -> Result<(), DomError> {
    if document.element_local_name(element)? != "input" {
        return Ok(());
    }
    let input_type = document
        .attribute(element, "type")?
        .map_or_else(|| "text".to_owned(), str::to_ascii_lowercase);
    match input_type.as_str() {
        "checkbox" => {
            let checked = document.is_checked(element)?;
            document.set_checked(element, !checked)?;
        }
        // Re-checking an already checked radio keeps the group unchanged.
        "radio" => check_radio(document, element)?,
        _ => {}
    }
    Ok(())
}

/// Checks a radio button unless its group already has it checked.
///
/// Spec: WHATWG HTML §4.10.5.1.15 (checkedness of a radio button group).
fn check_radio(document: &mut Document, element: NodeSlot) -> Result<(), DomError> {
    if !document.is_checked(element)? {
        document.set_checked(element, true)?;
    }
    Ok(())
}

/// The nearest ancestor-or-self `a`/`area` with an `href` attribute and its
/// optional `target` attribute.
///
/// Spec: WHATWG HTML §4.5.1 (`a`), §4.8.14 (`area`). The walk stops at the
/// document root.
fn link_target_at(
    document: &Document,
    element: NodeSlot,
) -> Result<Option<(String, Option<String>)>, DomError> {
    let mut current = Some(element);
    let mut steps = 0_usize;
    while let Some(node) = current {
        steps = steps.saturating_add(1);
        if document.node_type(node)? == 1 {
            let name = document.element_local_name(node)?;
            if matches!(name, "a" | "area")
                && let Some(href) = document.attribute(node, "href")?
            {
                let target = document.attribute(node, "target")?.map(str::to_owned);
                return Ok(Some((href.to_owned(), target)));
            }
        }
        current = document.parent(node)?;
        if steps > 16_384 {
            return Err(DomError::InvalidState);
        }
    }
    Ok(None)
}

/// Finds the indicated element for a `#fragment` per WHATWG HTML §7.4.6.3:
/// first element with `id == decoded`, falling back to first `<a name="decoded">`.
fn find_fragment_target(
    document: &Document,
    decoded_fragment: &str,
) -> Result<Option<NodeSlot>, DomError> {
    if let Some(by_id) = find_element_by_id(document, decoded_fragment)? {
        return Ok(Some(by_id));
    }
    let mut stack = vec![document.root()];
    while let Some(slot) = stack.pop() {
        if document.node_type(slot)? == 1
            && document.element_local_name(slot)? == "a"
            && document.attribute(slot, "name")? == Some(decoded_fragment)
        {
            return Ok(Some(slot));
        }
        let mut child = document.first_child(slot)?;
        let mut children = Vec::new();
        while let Some(node) = child {
            children.push(node);
            child = document.next_sibling(node)?;
        }
        for node in children.into_iter().rev() {
            stack.push(node);
        }
    }
    Ok(None)
}

fn find_element_by_id(document: &Document, target_id: &str) -> Result<Option<NodeSlot>, DomError> {
    let mut stack = vec![document.root()];
    while let Some(slot) = stack.pop() {
        if document.node_type(slot)? == 1 && document.attribute(slot, "id")? == Some(target_id) {
            return Ok(Some(slot));
        }
        let mut child = document.first_child(slot)?;
        let mut children = Vec::new();
        while let Some(node) = child {
            children.push(node);
            child = document.next_sibling(node)?;
        }
        for node in children.into_iter().rev() {
            stack.push(node);
        }
    }
    Ok(None)
}

fn first_descendant_text_node(
    document: &Document,
    root: NodeSlot,
) -> Result<Option<NodeSlot>, DomError> {
    let mut stack = vec![root];
    while let Some(slot) = stack.pop() {
        if document.node_type(slot)? == 3 && document.node_length(slot)? > 0 {
            return Ok(Some(slot));
        }
        let mut child = document.first_child(slot)?;
        let mut children = Vec::new();
        while let Some(node) = child {
            children.push(node);
            child = document.next_sibling(node)?;
        }
        for node in children.into_iter().rev() {
            stack.push(node);
        }
    }
    Ok(None)
}

fn visible_text_endpoints(
    document: &Document,
) -> Result<Option<(NodeSlot, NodeSlot, u32)>, DomError> {
    let mut first: Option<NodeSlot> = None;
    let mut last: Option<(NodeSlot, u32)> = None;
    let mut stack = vec![document.root()];
    while let Some(slot) = stack.pop() {
        if document.node_type(slot)? == 1 {
            if document.attribute(slot, "hidden")?.is_some() {
                continue;
            }
            if matches!(
                document
                    .element_local_name(slot)?
                    .to_ascii_lowercase()
                    .as_str(),
                "head" | "title" | "script" | "style" | "noscript" | "template"
            ) {
                continue;
            }
        }
        if document.node_type(slot)? == 3 {
            let len = document.node_length(slot)?;
            if len > 0 && !document.character_data(slot)?.trim().is_empty() {
                if first.is_none() {
                    first = Some(slot);
                }
                last = Some((slot, len));
            }
            continue;
        }
        let mut child = document.first_child(slot)?;
        let mut children = Vec::new();
        while let Some(node) = child {
            children.push(node);
            child = document.next_sibling(node)?;
        }
        for node in children.into_iter().rev() {
            stack.push(node);
        }
    }
    Ok(first.zip(last).map(|(f, (l, len))| (f, l, len)))
}

fn first_text_child(document: &Document, element: NodeSlot) -> Result<Option<NodeSlot>, DomError> {
    let mut child = document.first_child(element)?;
    while let Some(node) = child {
        if document.node_type(node)? == 3 {
            return Ok(Some(node));
        }
        child = document.next_sibling(node)?;
    }
    Ok(None)
}

/// The last non-empty text node inside `root`, in tree order, with its
/// UTF-16 length.
fn last_filled_text_node(
    document: &Document,
    root: NodeSlot,
) -> Result<Option<(NodeSlot, u32)>, DomError> {
    // Reverse preorder: children are pushed in order and popped from the end,
    // so the first non-empty text node found is the last one in tree order.
    let mut stack = vec![root];
    while let Some(slot) = stack.pop() {
        if document.node_type(slot)? == 3 {
            let length = document.node_length(slot)?;
            if length > 0 {
                return Ok(Some((slot, length)));
            }
            continue;
        }
        let mut child = document.first_child(slot)?;
        let mut children = Vec::new();
        while let Some(node) = child {
            children.push(node);
            child = document.next_sibling(node)?;
        }
        stack.extend(children);
    }
    Ok(None)
}

fn collect_element_text(document: &Document, root: NodeSlot) -> Result<String, DomError> {
    let mut text = String::new();
    let mut stack = vec![root];
    while let Some(slot) = stack.pop() {
        if document.node_type(slot)? == 3 {
            text.push_str(document.character_data(slot)?);
            continue;
        }
        let mut children = Vec::new();
        let mut child = document.first_child(slot)?;
        while let Some(node) = child {
            children.push(node);
            child = document.next_sibling(node)?;
        }
        for node in children.into_iter().rev() {
            stack.push(node);
        }
    }
    Ok(text)
}

fn elapsed_us(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::{
        ChildFramePixels, PendingKind, dom_hit_from, printable_key_text, resolve_click_navigation,
    };
    use ae_base::{FrameId, ProcessId};
    use ae_kernel::HitTargetInfo;

    fn slot(document: u64, generation: u64, scroll: (i32, i32)) -> ChildFramePixels {
        ChildFramePixels {
            frame_id: ae_base::FrameId::new(1),
            document,
            generation,
            width: 1,
            height: 1,
            pixels: vec![0, 0, 0, 255],
            non_background_pixels: 1,
            os_process_id: None,
            sequence: 1,
            scroll,
        }
    }

    #[test]
    fn a_child_frame_only_answers_its_own_document_generation_and_scroll() {
        let frame = slot(7, 3, (0, 0));
        assert!(frame.answers(7, 3, (0, 0)));
        // A new document, a new binding, or a scroll all retire it.
        assert!(!frame.answers(8, 3, (0, 0)));
        assert!(!frame.answers(7, 4, (0, 0)));
        assert!(!frame.answers(7, 3, (0, 16)));
    }

    #[test]
    fn a_found_hit_carries_id_tag_link_and_root_relative_bounds() {
        let info = HitTargetInfo {
            found: true,
            tag: "A".to_owned(),
            dom_id: "go".to_owned(),
            href: "next.html".to_owned(),
            bounds: (10.0, 20.0, 30.0, 40.0),
        };
        let hit = dom_hit_from(
            FrameId::new(2),
            ProcessId::new(3),
            (15.0, 25.0),
            (100.0, 200.0),
            None,
            &info,
        );
        assert_eq!(hit.dom_id.as_deref(), Some("go"));
        assert_eq!(hit.element_id.as_deref(), Some("go"));
        assert_eq!(hit.tag_name.as_deref(), Some("A"));
        assert_eq!(hit.href.as_deref(), Some("next.html"));
        assert!(hit.bounds_in_root.is_some(), "bounds for a found hit");
        let Some(bounds) = hit.bounds_in_root else {
            return;
        };
        assert_eq!(
            (bounds.x, bounds.y, bounds.width, bounds.height),
            (110.0, 220.0, 30.0, 40.0)
        );
        assert_eq!((hit.frame_content_x, hit.frame_content_y), (15.0, 25.0));
    }

    #[test]
    fn a_missing_hit_reports_nothing_and_resolves_no_link() {
        let info = HitTargetInfo {
            found: false,
            tag: String::new(),
            dom_id: String::new(),
            href: String::new(),
            bounds: (0.0, 0.0, 0.0, 0.0),
        };
        let hit = dom_hit_from(
            FrameId::new(1),
            ProcessId::new(1),
            (0.0, 0.0),
            (0.0, 0.0),
            None,
            &info,
        );
        assert!(hit.dom_id.is_none());
        assert!(hit.tag_name.is_none());
        assert!(hit.href.is_none());
        assert!(hit.bounds_in_root.is_none());
        assert_eq!(resolve_click_navigation("https://a.test/", "", None), None);
    }

    #[test]
    fn only_queries_are_retried_after_a_stale_refusal() {
        // Input is not replayable without its payload, so a refusal stands.
        assert!(PendingKind::HitTest.retries_when_stale());
        assert!(PendingKind::Focusables.retries_when_stale());
        assert!(PendingKind::VisibleText.retries_when_stale());
        assert!(PendingKind::Eval.retries_when_stale());
        assert!(!PendingKind::Pointer.retries_when_stale());
        assert!(!PendingKind::Key.retries_when_stale());
        assert!(!PendingKind::Load.retries_when_stale());
    }

    #[test]
    fn non_background_count_skips_white_pixels() {
        let pixels = [
            255, 255, 255, 255, 10, 20, 30, 255, 255, 255, 255, 255, 1, 2, 3, 255,
        ];
        assert_eq!(ChildFramePixels::count_non_background(&pixels), 2);
        assert_eq!(ChildFramePixels::count_non_background(&[]), 0);
    }

    #[test]
    fn printable_key_text_passes_printable_text_through() {
        assert_eq!(printable_key_text("hello"), "hello");
        assert_eq!(printable_key_text("Code_x42!"), "Code_x42!");
        assert_eq!(printable_key_text("café →"), "café →");
        assert_eq!(printable_key_text(""), "");
    }

    #[test]
    fn printable_key_text_refuses_control_characters() {
        // Backspace and DEL are typed refusals, never inserted text.
        assert_eq!(printable_key_text("a\u{8}b"), "ab");
        assert_eq!(printable_key_text("a\u{7f}b"), "ab");
        assert_eq!(printable_key_text("\u{0}\u{1f}"), "");
        assert_eq!(printable_key_text("x\ty\nz\r"), "xyz");
        assert_eq!(printable_key_text("\u{85}"), "");
    }
}
