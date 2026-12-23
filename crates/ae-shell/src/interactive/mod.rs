//! Interactive headed browser session over [`ae_embed::sdk`], [`ae_kernel`],
//! [`ae_compositor`], [`ae_a11y`], and [`ae_dom`].

mod a11y;
mod broker;
mod geometry;
mod input;
mod input_edit;
mod navigation;
mod query;
mod replay;
mod scripts;
mod self_check;
mod tab;
#[cfg(test)]
mod tests;
use self::navigation::{elapsed_us, resolve_click_navigation, start_root_history};
use self::query::{
    CHILD_SERIALIZE_HTML, child_focusables, dom_hit_from, maybe_present_gpu_frame,
    surface_dimensions,
};
#[cfg(test)]
use self::scripts::{PRELOADED_FALLBACK_BUDGET, is_same_site_url, resolve_module_specifier};
use self::scripts::{
    ShellDocumentView, confined_local_path, run_view_scripts, run_view_scripts_with_mode,
};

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
use ae_js_vm::DomHostError;
use ae_kernel::{
    ActivationResult, ActivationTarget, BfcachePolicy, ChildFrame, DocumentSnapshot, DomOp,
    DomResult, FocusAction, FocusStop, FocusTarget, FrameBox, GeometryQuery, HistoryError,
    HistoryEvent, HistoryOutcome, IsolatedSession, IsolationMode, KernelError, NavigateDisposition,
    PendingNavigation, SelectionOp, SessionHistory, StaleReason,
};
use ae_net::Headers;
use ae_net::NetworkPartitionKey;
use ae_net::cache::{CacheDecision, CacheEntry};
use ae_net::cookies::{CookieRequest, parse_set_cookie};
use ae_shell_headless::net_loader::{NetworkProfile, SharedSubresourceCache};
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

/// Marks a host-side [`NodeSlot`] token that names a child element handle.
///
/// Shadow document slots use small allocator generations, so reserving the top
/// generation bit keeps child-owned handles and legacy shadow slots disjoint in
/// the same `NodeSlot` token space.
const CHILD_TOKEN_MARKER: u32 = 0x8000_0000;

/// Reinterprets a child-owned 64-bit element handle as the host's opaque
/// [`NodeSlot`] token. The value is never used against the host shadow document.
fn slot_from_handle(handle: u64) -> Option<NodeSlot> {
    if handle == 0 {
        return None;
    }
    Some(NodeSlot::new(
        u32::try_from(handle & u64::from(u32::MAX)).unwrap_or_default(),
        u32::try_from((handle >> 32) & u64::from(u32::MAX)).unwrap_or_default()
            | CHILD_TOKEN_MARKER,
    ))
}

/// Packs a child-owned element handle token back into its wire value.
fn handle_from_slot(slot: NodeSlot) -> u64 {
    let generation = slot.generation() & !CHILD_TOKEN_MARKER;
    u64::from(slot.raw_index()) | (u64::from(generation) << 32)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PointerStep {
    changed: bool,
    allowed: bool,
    hover_changed: bool,
}

/// Converts a child activation form answer into a click navigation.
fn activation_form_navigation(
    action: String,
    method: u8,
    encoding: u8,
    body: Option<Vec<u8>>,
) -> Result<ClickNavigation, InteractionError> {
    match method {
        0 => Ok(ClickNavigation::Load(action)),
        1 => {
            let content_type = match encoding {
                0 => "application/x-www-form-urlencoded",
                1 => "text/plain",
                2 => {
                    return Err(InteractionError::InvalidState(
                        "multipart/form-data submission is not implemented".to_owned(),
                    ));
                }
                _ => {
                    return Err(InteractionError::InvalidState(
                        "child reported an unknown form encoding".to_owned(),
                    ));
                }
            };
            let body = body.ok_or_else(|| {
                InteractionError::InvalidState("post submission has no encoded body".to_owned())
            })?;
            Ok(ClickNavigation::Post {
                url: action,
                body,
                content_type: content_type.to_owned(),
            })
        }
        _ => Err(InteractionError::InvalidState(
            "child reported an unknown form method".to_owned(),
        )),
    }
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
    /// A tick or animation clock advance.
    Tick,
    /// A typed child DOM operation.
    Dom,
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
            Self::Tick => "tick",
            Self::Dom => "dom",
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
    focus_map: Vec<FocusStop>,
    last_render: Option<FrameRenderReceipt>,
    /// Last scroll offset the child reported or was sent, for stamping frames.
    known_scroll: (i32, i32),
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
    /// Profile-scoped handle to the single shared `NetworkService` reactor.
    network_profile: NetworkProfile,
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
    /// The frame holding an open IME composition.
    composing: Option<FrameId>,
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
    /// Child scroll requests that fell back to an unscrolled frame or full reload.
    child_scroll_fallbacks: u64,
    /// In-flight child requests, by kernel request id.
    pending: std::collections::BTreeMap<ae_kernel::RequestId, PendingRequest>,
    /// Last reported document state per frame, used to avoid blocking UI wake
    /// queries while a child request is in flight or unresponsive.
    cached_states: BTreeMap<FrameId, ae_kernel::DocumentState>,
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
    /// Child element handles this session has handed out, so legacy shadow-slot
    /// callers can be distinguished from child-handle callers.
    child_handles: HashSet<(FrameId, NodeSlot)>,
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
            None,
        )
    }

    /// Opens an interactive browser attached to a shared browser-wide [`ae_kernel::BrowserKernel`],
    /// reusing any live `(partition, site)` renderer and taking spares asynchronously.
    ///
    /// # Errors
    /// Returns the same errors as [`Self::open`].
    pub fn open_with_kernel(
        surface: HostSurface,
        launcher: ProcessLauncher,
        kernel: Arc<Mutex<ae_kernel::BrowserKernel>>,
        partition_id: StoragePartitionId,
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
            Some((kernel, partition_id)),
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
            None,
        )
    }

    /// [`Self::open_for_window`] attached to a shared browser-wide [`ae_kernel::BrowserKernel`].
    ///
    /// # Errors
    /// Returns the same errors as [`Self::open`].
    #[allow(clippy::too_many_arguments)]
    pub fn open_for_window_with_kernel(
        surface: HostSurface,
        launcher: ProcessLauncher,
        kernel: Arc<Mutex<ae_kernel::BrowserKernel>>,
        partition_id: StoragePartitionId,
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
            Some((kernel, partition_id)),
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
        shared_kernel: Option<(Arc<Mutex<ae_kernel::BrowserKernel>>, StoragePartitionId)>,
    ) -> Result<Self, InteractionError> {
        let started = Instant::now();
        let mut engine = Engine::new(EngineConfig::default())?;
        let partition = engine.partition(PartitionSpec::ephemeral("interactive-shell"));

        let ProcessLauncher::SandboxedRenderer(bin) = &launcher;
        let mut kernel = if let Some((browser_kernel, partition_id)) = shared_kernel {
            IsolatedSession::with_browser_kernel(
                browser_kernel,
                partition_id,
                initial_url,
                IsolationMode::Site,
            )?
        } else {
            let partition_id = StoragePartitionId::new(partition.id().saturating_add(1));
            let mut isolated =
                IsolatedSession::new(bin.clone(), partition_id, initial_url, IsolationMode::Site)?;
            isolated.warm_spare()?;
            isolated
        };
        kernel.set_extent(kernel_extent(viewport, DEFAULT_DEVICE_SCALE));

        let spare_started = Instant::now();
        kernel.ping_process(kernel.root_process()?, 0xA0E5_0001)?;
        let spare_assign_us = elapsed_us(spare_started);
        let mut trace = open_kernel_trace();

        if system_fonts {
            static HOST_FONT_BUNDLE: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
            let bundle = HOST_FONT_BUNDLE.get_or_init(|| {
                ae_text::discover_system_fonts()
                    .map(|fonts| ae_text::pack_font_bundle(&fonts))
                    .unwrap_or_default()
            });
            if !bundle.is_empty() {
                kernel.attach_font_bundle(kernel.root_process()?, bundle)?;
            }
        }

        // Isolated load first: the child parses, scripts, styles, lays out and
        // paints, and its first frame is what the window shows.
        let root_frame = kernel.root_frame();
        let network_profile =
            NetworkProfile::new().map_err(|error| InteractionError::Network(error.to_string()))?;
        let initial_markup = broker::broker_document_with_profile(
            initial_url,
            initial_html,
            base_dir.as_deref(),
            None,
            None,
            Some(&network_profile),
        );
        let isolated =
            kernel.load_in_frame(root_frame, initial_url, &initial_markup, &mut trace)?;
        kernel.note_presented(&isolated, &mut trace)?;
        let isolated_os_pid = isolated.os_process_id;
        let isolated_view = isolated.view;
        let isolated_nav = isolated.nav;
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
        let script_report = run_view_scripts(
            &mut view,
            initial_url,
            initial_html,
            base_dir.as_deref(),
            &scripts,
            &network_profile,
        )?;

        let focus_map = child_focusables(&mut kernel, root_frame)?;
        let stop_ids: Vec<u32> = focus_map.iter().map(|stop| stop.id).collect();
        kernel.set_focusables(root_frame, &stop_ids)?;

        // The history snapshot is the child's live serialization, not the
        // host shadow copy.
        let history_body = kernel.eval_in_frame(
            root_frame,
            isolated_view,
            isolated_nav,
            CHILD_SERIALIZE_HTML,
            &mut trace,
        );
        // A document too large to serialize over the wire keeps the markup it
        // was loaded from.
        let history_body = match history_body {
            Ok(outcome) => outcome.value,
            Err(error) if is_too_large(&error) => initial_html.to_owned(),
            Err(error) => return Err(error.into()),
        };
        let history = start_root_history(initial_url, history_body)?;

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
                known_scroll: (0, 0),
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
            network_profile,
            scripts,
            subresource_cache: None,
            viewport_cell,
            system_fonts,
            external_presenter,
            pointer_down_state: None,
            composing: None,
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
            child_scroll_fallbacks: 0,
            pending: std::collections::BTreeMap::new(),
            pending_hit: None,
            pending_expr: String::new(),
            requests_submitted: 0,
            requests_settled: 0,
            requests_retried: 0,
            last_child_extent: None,
            child_loads: 0,
            child_scrolls: 0,
            child_handles: HashSet::new(),
            cached_states: BTreeMap::new(),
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

    /// Tab identifier inside the shared [`ae_kernel::BrowserKernel`], if attached.
    #[must_use]
    pub fn browser_tab_id(&self) -> Option<ae_kernel::TabId> {
        self.kernel.browser_tab_id()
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
        self.had_script_interaction = true;
        self.evaluate_child(frame_id, expression)
    }

    /// Runs an internal child evaluation without marking the page script-active.
    fn evaluate_child(
        &mut self,
        frame_id: FrameId,
        expression: &str,
    ) -> Result<String, InteractionError> {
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

    /// Returns the profile-scoped [`NetworkProfile`] shared by navigations,
    /// scripts, `fetch()`, iframes, and brokered subresources in this browser.
    #[must_use]
    pub const fn network_profile(&self) -> &NetworkProfile {
        &self.network_profile
    }

    /// Replaces this browser's [`NetworkProfile`] (for example, to attach a
    /// profile backed by a custom TLS config or pool limits in tests).
    pub fn set_network_profile(&mut self, profile: NetworkProfile) {
        self.network_profile = profile;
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

/// Whether the renderer refused an answer as larger than one message.
fn is_too_large(error: &KernelError) -> bool {
    matches!(
        error,
        KernelError::Renderer {
            code: ae_kernel::RendererErrorCode::PayloadTooLarge,
            ..
        }
    )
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
