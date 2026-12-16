//! Interactive headed browser session over [`ae_embed::sdk`], [`ae_kernel`],
//! [`ae_compositor`], [`ae_a11y`], and [`ae_dom`].

mod geometry;
mod replay;

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use ae_base::{FrameId, NodeSlot, ProcessId, StoragePartitionId};
use ae_compositor::{
    CompositorError, ContentRect, FRAME_CENTER_RGBA, FrameSchedule, TILE_EDGE_PX, TileGrid,
    pixel_offset, present_one_frame,
};
use ae_dom::{Document, DomError};
use ae_embed::EmbedError;
use ae_embed::sdk::{
    Engine, EngineConfig, HostSurface, NavigationDecision, NavigationEvent, PartitionSpec,
    StoragePartition, ViewDelegate, WebView,
};
use ae_js_vm::HostMouseEvent;
use ae_kernel::{
    BfcachePolicy, ChildFrame, DocumentSnapshot, FocusTarget, FrameBox, HistoryError, HistoryEvent,
    HistoryOutcome, IsolatedSession, IsolationMode, KernelError, NavigateDisposition,
    SessionHistory,
};
use ae_net::Headers;
use ae_net::NetworkPartitionKey;
use ae_net::cache::{CacheDecision, CacheEntry};
use ae_net::cookies::{CookieRequest, parse_set_cookie};
use ae_url::Url;

pub use geometry::{
    A11yBounds, ClickNavigation, ClickOutcome, DomHit, FrameRenderReceipt, StitchedA11yNode,
};
pub use replay::{
    A11yLandmarkSummary, HitTargetSummary, InteractionDigest, InteractionStep,
    InteractionTelemetry, InteractionTrace, IsolationVerdicts, MemorySnapshot,
    replay_canonical_journey,
};

const TARGET_REFRESH_HZ: u32 = 120;
const DEFAULT_VIEWPORT_W: u32 = 1024;
const DEFAULT_VIEWPORT_H: u32 = 768;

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
    /// Spawns dedicated Unix-socket IPC workers speaking [`ae_ipc_schema`].
    UnixSocketWorker,
}

impl ProcessLauncher {
    /// Canonical receipt label recorded in [`InteractionTrace`].
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::SandboxedRenderer(_) => "sandboxed-renderer",
            Self::UnixSocketWorker => "unix-socket-worker",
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

#[derive(Debug)]
struct FrameRuntime {
    url: String,
    view: WebView,
    viewport_width: u32,
    viewport_height: u32,
    focus_map: Vec<(u32, NodeSlot)>,
    last_render: Option<FrameRenderReceipt>,
    cached_layout: RefCell<Option<CachedLayout>>,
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
    /// Whether layout queries include host system fonts (matches headed renderer).
    system_fonts: bool,
    /// When `true`, the embedder rasterizes frames directly via
    /// `render_live_document_view` and `composite_frame` skips duplicate CPU
    /// rasterization.
    external_presenter: bool,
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

    #[allow(clippy::too_many_arguments)]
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

        let mut kernel = match &launcher {
            ProcessLauncher::SandboxedRenderer(bin) => {
                IsolatedSession::new(bin.clone(), partition_id, initial_url, IsolationMode::Site)?
            }
            ProcessLauncher::UnixSocketWorker => {
                IsolatedSession::in_process_ipc(partition_id, initial_url, IsolationMode::Site)?
            }
        };
        kernel.warm_spare()?;

        let spare_started = Instant::now();
        kernel.ping_process(kernel.root_process()?, 0xA0E5_0001)?;
        let spare_assign_us = elapsed_us(spare_started);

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
        let scripts = ScriptCache::default();
        let script_report =
            run_view_scripts(&mut view, initial_url, base_dir.as_deref(), &scripts)?;

        let root_frame = kernel.root_frame();
        let focus_map = collect_focusables(&view)?;
        let stop_ids: Vec<u32> = focus_map.iter().map(|(id, _)| *id).collect();
        kernel.set_focusables(root_frame, &stop_ids)?;

        let snapshot = DocumentSnapshot {
            body: snapshot_html(&view)?,
            scroll_x: 0,
            scroll_y: 0,
        };
        let history = SessionHistory::start(
            initial_url,
            snapshot,
            BfcachePolicy {
                unload_listener: false,
                no_store: false,
            },
        )?;

        let mut frames = BTreeMap::new();
        frames.insert(
            root_frame,
            FrameRuntime {
                url: initial_url.to_owned(),
                view,
                viewport_width: viewport.0,
                viewport_height: viewport.1,
                focus_map,
                last_render: None,
                cached_layout: RefCell::new(None),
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
            system_fonts,
            external_presenter,
        };
        let _ = browser.composite_frame(root_frame)?;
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
        let frame = self.frame_mut(frame_id)?;
        let out = frame.view.evaluate(expression)?;
        frame.cached_layout.borrow_mut().take();
        Ok(out)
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
        let focus_map = collect_focusables(&view)?;
        let stops: Vec<u32> = focus_map.iter().map(|(id, _)| *id).collect();
        self.kernel.set_focusables(child.frame_id, &stops)?;

        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let width = rect.width().ceil().max(1.0) as u32;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let height = rect.height().ceil().max(1.0) as u32;

        self.frames.insert(
            child.frame_id,
            FrameRuntime {
                url: url.to_owned(),
                view,
                viewport_width: width,
                viewport_height: height,
                focus_map,
                last_render: None,
                cached_layout: RefCell::new(None),
            },
        );
        let receipt = self.composite_frame(child.frame_id)?;
        Ok((child, receipt))
    }

    /// Hit-tests `(root_x, root_y)` across OOPIF boundaries down to the deepest
    /// frame and DOM element border box.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if coordinates are non-finite or layout fails.
    pub fn hit_test_point(&self, root_x: f32, root_y: f32) -> Result<DomHit, InteractionError> {
        let hit = self.kernel.hit_test(root_x, root_y)?;
        let frame = self.frame_ref(hit.frame_id)?;
        let document =
            frame.view.embed().document().ok_or_else(|| {
                InteractionError::InvalidState("frame has no live document".into())
            })?;
        let laid = self.frame_layout(hit.frame_id)?;
        let element = geometry::hit_test_element(
            &laid,
            &document,
            f64::from(hit.content_x),
            f64::from(hit.content_y),
        )?;
        let tag_name = element
            .map(|slot| document.element_local_name(slot).map(str::to_owned))
            .transpose()?;
        let element_id = match element {
            Some(slot) => document.attribute(slot, "id")?.map(str::to_owned),
            None => None,
        };
        let origin = self.kernel.viewport_to_root(hit.frame_id, 0.0, 0.0)?;
        let bounds_in_root = match element {
            Some(slot) => geometry::node_bounds_in_frame(&laid.tree.root, &document, slot)?
                .map(|bounds| bounds.offset(origin.x, origin.y)),
            None => None,
        };
        Ok(DomHit {
            frame_id: hit.frame_id,
            process_id: hit.process_id,
            element,
            tag_name,
            element_id,
            bounds_in_root,
            frame_content_x: hit.content_x,
            frame_content_y: hit.content_y,
        })
    }

    /// Returns the resolved link URL at `(root_x, root_y)` if the hit element
    /// is inside an `<a>` or `<area>` with a navigable `href` (for context menu
    /// actions such as "Open Link in New Tab" and "Copy Link Address").
    ///
    /// # Errors
    /// Returns [`InteractionError`] if hit-testing or DOM inspection fails.
    pub fn link_at_point(
        &self,
        root_x: f32,
        root_y: f32,
    ) -> Result<Option<String>, InteractionError> {
        let hit = self.hit_test_point(root_x, root_y)?;
        let Some(element) = hit.element else {
            return Ok(None);
        };
        let frame = self.frame_ref(hit.frame_id)?;
        let document =
            frame.view.embed().document().ok_or_else(|| {
                InteractionError::InvalidState("frame has no live document".into())
            })?;
        let Some((href, _)) = link_target_at(&document, element)? else {
            return Ok(None);
        };
        let resolved = match resolve_click_navigation(&frame.url, &href, None) {
            Some(
                ClickNavigation::Load(url)
                | ClickNavigation::Fragment(url)
                | ClickNavigation::NewTab(url)
                | ClickNavigation::Post { url, .. },
            ) => Some(url),
            None => None,
        };
        Ok(resolved)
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
        let Some(element) = hit.element else {
            return Ok(ClickOutcome {
                hit,
                navigation: None,
                activated: true,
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
            let local_stop = self
                .frame_ref(frame_id)?
                .focus_map
                .iter()
                .find_map(|(stop_id, candidate)| (*candidate == element).then_some(*stop_id));
            if let Some(target_stop) = local_stop {
                self.advance_focus_until(frame_id, target_stop)?;
            } else {
                self.apply_dom_focus(frame_id, Some(element))?;
            }
            // A pointer click focuses without matching `:focus-visible`.
            self.set_focus_visible(false)?;
        }
        self.fire_mouse_event(frame_id, element, HostMouseEvent::Up, client_x, client_y)?;
        let activated =
            self.fire_mouse_event(frame_id, element, HostMouseEvent::Click, client_x, client_y)?;
        let mut navigation = if activated {
            self.activation_target(frame_id, element)?
        } else {
            None
        };
        if navigation.is_none() {
            navigation = self.script_location_navigation(frame_id, before_loc.as_deref())?;
        }
        Ok(ClickOutcome {
            hit,
            navigation,
            activated,
        })
    }

    /// Reads the frame's current script `location.href` when a JS realm exists.
    fn frame_location_href(&mut self, frame_id: FrameId) -> Option<String> {
        self.evaluate_in_frame(frame_id, "location.href").ok()
    }

    /// Synchronizes the root frame's displayed URL with `location.href` when a
    /// same-origin client-side SPA transition (`history.pushState` /
    /// `history.replaceState`, WHATWG HTML §7.2.2.2) updated `location.href`
    /// without requesting a full document reload.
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
        if let Ok(frame) = self.frame_mut(root) {
            frame.url.clone_from(&after);
        }
        Some(after)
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
    fn fire_mouse_event(
        &mut self,
        frame_id: FrameId,
        element: NodeSlot,
        kind: HostMouseEvent,
        client_x: f64,
        client_y: f64,
    ) -> Result<bool, InteractionError> {
        self.had_script_interaction = true;
        let frame = self.frame_mut(frame_id)?;
        let allowed = frame
            .view
            .embed_mut()
            .fire_mouse_event(element, kind, client_x, client_y, 0)?;
        frame.cached_layout.borrow_mut().take();
        Ok(allowed)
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
    /// Tab is a keyboard interaction, so the new focus matches
    /// `:focus-visible` (Selectors 4 §8.2).
    ///
    /// # Errors
    /// Returns [`InteractionError`] if focus traversal or DOM focus sync fails.
    pub fn tab_next(&mut self) -> Result<(FocusTarget, Option<String>), InteractionError> {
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
        let root = self.root_frame();
        let frame = self.frame_mut(root)?;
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
        let target = self.kernel.focus_prev()?;
        let focused_id = self.sync_dom_focus_to_target(target)?;
        self.set_focus_visible(true)?;
        Ok((target, focused_id))
    }

    /// Types `text` into the currently focused form control (`<input>`/`<textarea>`)
    /// or `contenteditable` element, re-compositing the owning frame.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if no editable element is focused or paint fails.
    pub fn type_into_focused(&mut self, text: &str) -> Result<String, InteractionError> {
        let focused = self.kernel.focused();
        let frame = self.frame_mut(focused.frame_id)?;
        let resulting_value = frame.view.embed_mut().with_document_mut(|document| {
            let Some(slot) = document.focused_element() else {
                return Err(DomError::InvalidState);
            };
            if is_text_entry_control(document, slot)? {
                let mut value = document.control_value(slot)?;
                value.push_str(text);
                document.set_control_value_from_user(slot, &value)?;
                document.set_attribute(slot, "value", &value)?;
                return Ok(value);
            }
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
        let _ = self.composite_frame(focused.frame_id)?;
        Ok(resulting_value)
    }

    /// Deletes one character before the caret in the focused control and
    /// returns the resulting value or element text.
    ///
    /// This interactive tier keeps an end-of-value caret: `<input>` and
    /// `<textarea>` lose their last scalar value, and a `contenteditable` host
    /// loses the last scalar in its last non-empty text node. Mid-text caret
    /// movement and selection-aware deletion are not implemented yet.
    ///
    /// Spec: WHATWG HTML §4.10.5.5 (`input` value sanitization runs on each
    /// edit) and §6.6.5 (Backspace deletes backward in an editing host).
    ///
    /// # Errors
    /// Returns [`InteractionError`] when no editable element is focused or
    /// paint fails.
    pub fn backspace_in_focused(&mut self) -> Result<String, InteractionError> {
        let focused = self.kernel.focused();
        let frame = self.frame_mut(focused.frame_id)?;
        let resulting = frame.view.embed_mut().with_document_mut(|document| {
            let Some(slot) = document.focused_element() else {
                return Err(DomError::InvalidState);
            };
            if is_text_entry_control(document, slot)? {
                let mut value = document.control_value(slot)?;
                if value.pop().is_none() {
                    return Ok(value);
                }
                document.set_control_value_from_user(slot, &value)?;
                document.set_attribute(slot, "value", &value)?;
                return Ok(value);
            }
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
        let _ = self.composite_frame(focused.frame_id)?;
        Ok(resulting)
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
        let (clamped_x, clamped_y) = {
            let frame = self.frame_mut(hit.frame_id)?;
            frame.view.embed_mut().with_document_mut(|document| {
                let (cur_x, cur_y) = document.scroll_offset();
                #[allow(clippy::cast_possible_truncation)]
                let delta_x = dx as i32;
                #[allow(clippy::cast_possible_truncation)]
                let delta_y = dy as i32;
                // A negative offset is outside the scrollable region (CSS Overflow
                // 3 §3): the paint also clamps the upper bound to the content.
                let next_x = cur_x.saturating_add(delta_x).max(0);
                let next_y = cur_y.saturating_add(delta_y).max(0);
                document.set_scroll_offset(next_x, next_y);
                Ok((next_x, next_y))
            })?
        };
        #[allow(clippy::cast_precision_loss)]
        self.kernel
            .set_scroll(hit.frame_id, clamped_x as f32, clamped_y as f32)?;
        Ok(hit.frame_id)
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
    /// visible `<a href>` whose text or resolved URL matches `query`
    /// (case-insensitive). Returns `(vx, vy, resolved_href, link_text)`.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if layout or DOM inspection fails.
    pub fn visible_link_center(
        &self,
        query: &str,
    ) -> Result<Option<(f32, f32, String, String)>, InteractionError> {
        let root = self.root_frame();
        let frame = self.frame_ref(root)?;
        let document = frame.view.embed().document().ok_or_else(|| {
            InteractionError::InvalidState("root frame has no live document".into())
        })?;
        let laid = self.frame_layout(root)?;
        geometry::find_visible_link_point(
            &laid,
            &document,
            &frame.url,
            (frame.viewport_width, frame.viewport_height),
            document.scroll_offset(),
            query,
        )
    }

    /// Finds an on-screen clickable viewport point `(vx, vy)` for the first
    /// visible safe `<a href>` navigating to a different URL within
    /// `allowed_origins` (or the current document's origin when empty).
    ///
    /// # Errors
    /// Returns [`InteractionError`] if layout or DOM inspection fails.
    pub fn visible_same_origin_link_center(
        &self,
        allowed_origins: &[String],
    ) -> Result<Option<(f32, f32, String, String)>, InteractionError> {
        let root = self.root_frame();
        let frame = self.frame_ref(root)?;
        let document = frame.view.embed().document().ok_or_else(|| {
            InteractionError::InvalidState("root frame has no live document".into())
        })?;
        let laid = self.frame_layout(root)?;
        geometry::find_visible_same_origin_link_point(
            &laid,
            &document,
            &frame.url,
            (frame.viewport_width, frame.viewport_height),
            document.scroll_offset(),
            allowed_origins,
        )
    }

    /// Finds an on-screen clickable viewport point `(vx, vy)` for the first
    /// visible enabled text/search `<input>` or `<textarea>` control.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if layout or DOM inspection fails.
    pub fn visible_text_input_center(
        &self,
    ) -> Result<Option<(f32, f32, String)>, InteractionError> {
        let root = self.root_frame();
        let frame = self.frame_ref(root)?;
        let document = frame.view.embed().document().ok_or_else(|| {
            InteractionError::InvalidState("root frame has no live document".into())
        })?;
        let laid = self.frame_layout(root)?;
        geometry::find_visible_text_input_point(
            &laid,
            &document,
            (frame.viewport_width, frame.viewport_height),
            document.scroll_offset(),
        )
    }

    /// Returns the currently focused control's value or text in the root document,
    /// or `None` when no element has DOM focus.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if the root document is missing.
    pub fn focused_control_value(&mut self) -> Result<Option<String>, InteractionError> {
        let root = self.root_frame();
        let frame = self.frame_mut(root)?;
        let value = frame.view.embed_mut().with_document_mut(|document| {
            let Some(slot) = document.focused_element() else {
                return Ok(None);
            };
            if let Ok(val) = document.control_value(slot) {
                return Ok(Some(val));
            }
            Ok(Some(collect_element_text(document, slot)?))
        })?;
        Ok(value)
    }

    /// Collects visible text from the root document, skipping non-rendered
    /// subtrees (`head`, `script`, `style`, `noscript`, `template`, `title`,
    /// and `hidden` elements).
    ///
    /// # Errors
    /// Returns [`InteractionError`] if the root document is missing or unreadable.
    pub fn visible_text(&self) -> Result<String, InteractionError> {
        let root = self.root_frame();
        let frame = self.frame_ref(root)?;
        let document = frame.view.embed().document().ok_or_else(|| {
            InteractionError::InvalidState("root frame has no live document".into())
        })?;
        Ok(geometry::collect_visible_text(&document, None)?)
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

    /// Whether any frame currently has active DOM-tracked transitions,
    /// unfinished CSS animations, or pending animation events.
    #[must_use]
    pub fn has_active_dom_animations(&self) -> bool {
        self.frames.values().any(|frame| {
            frame.view.embed().document().is_some_and(|document| {
                document.has_active_transitions()
                    || document.has_active_css_animations()
                    || document.has_pending_transition_or_animation_events()
            })
        })
    }

    /// Advances every frame's timers and animation-frame callbacks to `now_ms`,
    /// separating callback execution from observable DOM mutation and avoiding
    /// accessibility snapshot rebuilds on idle ticks.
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
            let frame = self.frame_mut(frame_id)?;
            if let Some(document) = frame.view.embed().document() {
                let dom_anim = document.has_active_transitions()
                    || document.has_active_css_animations()
                    || document.has_pending_transition_or_animation_events();
                outcome.has_active_dom_animations |= dom_anim;
                if advance_animation_clock || dom_anim {
                    document.set_transition_time_ms(now);
                }
            }
            if !script_active {
                continue;
            }
            let before = frame
                .view
                .embed()
                .document()
                .and_then(|document| document_mutation_fingerprint(&document).ok());
            if frame.view.embed_mut().tick(now_ms)? {
                outcome.callbacks_ran = true;
                let after = frame
                    .view
                    .embed()
                    .document()
                    .and_then(|document| document_mutation_fingerprint(&document).ok());
                let mutated = match (before, after) {
                    (Some((bh, bc)), Some((ah, ac))) => bh != ah || bc || ac,
                    _ => true,
                };
                if mutated {
                    frame.cached_layout.borrow_mut().take();
                    outcome.dom_mutated = true;
                }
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
        {
            let frame = self.frame_mut(root)?;
            frame.viewport_width = width;
            frame.viewport_height = height;
            frame.cached_layout.borrow_mut().take();
        }
        self.viewport = (width, height);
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
    /// root document for copying to the OS clipboard.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if the document borrow fails.
    pub fn copy_root_selection_or_control(&mut self) -> Result<String, InteractionError> {
        let root = self.root_frame();
        let frame = self.frame_mut(root)?;
        let text = frame.view.embed_mut().with_document_mut(|document| {
            if let Ok(sel) = document.extract_selection()
                && !sel.is_empty()
            {
                return Ok(sel);
            }
            if let Some(slot) = document.focused_element()
                && let Ok(val) = document.control_value(slot)
            {
                return Ok(val);
            }
            Ok(String::new())
        })?;
        Ok(text)
    }

    /// Computes the OOPIF-stitched accessibility tree across the root document
    /// and all live child frames, with every node's bounds mapped to root-viewport
    /// CSS pixels.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if layout or snapshot construction fails.
    pub fn stitched_accessibility_tree(&self) -> Result<Vec<StitchedA11yNode>, InteractionError> {
        let mut stitched = Vec::new();
        for (&frame_id, frame) in &self.frames {
            let process_id = self.kernel.frame_process(frame_id)?;
            let origin = self.kernel.viewport_to_root(frame_id, 0.0, 0.0)?;
            let (roots, slots) = frame.view.embed().accessibility_tree_with_slots()?;
            let document = frame.view.embed().document().ok_or_else(|| {
                InteractionError::InvalidState("frame has no live document".into())
            })?;
            let laid = self.frame_layout(frame_id)?;
            let mut frame_nodes = geometry::flatten_frame_a11y(
                frame_id,
                process_id,
                &roots,
                &slots,
                &laid,
                &document,
                (origin.x, origin.y),
            )?;
            stitched.append(&mut frame_nodes);
        }
        Ok(stitched)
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
        let focus_map = collect_focusables(&recovered_view)?;
        let stops: Vec<u32> = focus_map.iter().map(|(id, _)| *id).collect();
        self.kernel.set_focusables(frame_id, &stops)?;

        self.frames.insert(
            frame_id,
            FrameRuntime {
                url: frame_url,
                view: recovered_view,
                viewport_width: width,
                viewport_height: height,
                focus_map,
                last_render: None,
                cached_layout: RefCell::new(None),
            },
        );
        let render_receipt = self.composite_frame(frame_id)?;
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
        let root = self.root_frame();
        self.refresh_active_history_snapshot()?;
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
                let script_report =
                    run_view_scripts(&mut view, url, self.base_dir.as_deref(), &self.scripts)?;
                self.scripts_executed =
                    self.scripts_executed.saturating_add(script_report.executed);
                self.had_script_interaction = false;
                self.script_errors.extend(script_report.errors);
                let focus_map = collect_focusables(&view)?;
                let stops: Vec<u32> = focus_map.iter().map(|(id, _)| *id).collect();
                self.kernel.set_focusables(root, &stops)?;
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
                self.frames.insert(
                    root,
                    FrameRuntime {
                        url: url.to_owned(),
                        view,
                        viewport_width: self.viewport.0,
                        viewport_height: self.viewport.1,
                        focus_map,
                        last_render: None,
                        cached_layout: RefCell::new(None),
                    },
                );
                let receipt = self.composite_frame(root)?;
                if url.contains('#') {
                    let _ = self.scroll_to_url_fragment(url);
                }
                Ok((new_pid, receipt))
            }
        }
    }

    /// Traverses back one entry in [`SessionHistory`], restoring from the
    /// back-forward cache when persisted.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if history cannot go back or restore fails.
    pub fn go_back(&mut self) -> Result<(bool, ProcessId, FrameRenderReceipt), InteractionError> {
        self.refresh_active_history_snapshot()?;
        let outcome = self.history.back(NavigateDisposition::Allow)?;
        self.finish_traversal(outcome)
    }

    /// Traverses forward one entry in [`SessionHistory`], restoring from the
    /// back-forward cache when persisted.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if history cannot go forward or restore fails.
    pub fn go_forward(
        &mut self,
    ) -> Result<(bool, ProcessId, FrameRenderReceipt), InteractionError> {
        self.refresh_active_history_snapshot()?;
        let outcome = self.history.forward(NavigateDisposition::Allow)?;
        self.finish_traversal(outcome)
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
    ) -> Result<(bool, ProcessId, FrameRenderReceipt), InteractionError> {
        let target_url = self.history.current().url;
        match outcome {
            HistoryOutcome::Restored { snapshot, .. } => {
                let (pid, receipt) = self.restore_root_snapshot(&target_url, &snapshot)?;
                Ok((true, pid, receipt))
            }
            HistoryOutcome::SameDocument { .. } => {
                let root = self.root_frame();
                self.frame_mut(root)?.url.clone_from(&target_url);
                let _ = self.scroll_to_url_fragment(&target_url)?;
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
        view.embed_mut().with_document_mut(|document| {
            document.set_scroll_offset(snapshot.scroll_x, snapshot.scroll_y);
            Ok(())
        })?;
        #[allow(clippy::cast_precision_loss)]
        self.kernel
            .set_scroll(root, snapshot.scroll_x as f32, snapshot.scroll_y as f32)?;

        let focus_map = collect_focusables(&view)?;
        let stops: Vec<u32> = focus_map.iter().map(|(id, _)| *id).collect();
        self.kernel.set_focusables(root, &stops)?;

        self.frames.insert(
            root,
            FrameRuntime {
                url: url.to_owned(),
                view,
                viewport_width: self.viewport.0,
                viewport_height: self.viewport.1,
                focus_map,
                last_render: None,
                cached_layout: RefCell::new(None),
            },
        );
        let receipt = self.composite_frame(root)?;
        Ok((pid, receipt))
    }

    fn refresh_active_history_snapshot(&mut self) -> Result<(), InteractionError> {
        let root = self.root_frame();
        let (body, scroll_x, scroll_y) = {
            let frame = self.frame_ref(root)?;
            let document = frame.view.embed().document().ok_or_else(|| {
                InteractionError::InvalidState("view has no live document".into())
            })?;
            let (scroll_x, scroll_y) = document.scroll_offset();
            (
                geometry::serialize_live_html(&document)?,
                scroll_x,
                scroll_y,
            )
        };
        self.history.update_active_snapshot(DocumentSnapshot {
            body,
            scroll_x,
            scroll_y,
        });
        Ok(())
    }

    /// Serializes the current root DOM document HTML for inspection.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if serialization fails.
    pub fn checkpoint_root_document(&mut self) -> Result<String, InteractionError> {
        let root = self.root_frame();
        let frame = self.frame_ref(root)?;
        snapshot_html(&frame.view)
    }

    fn composite_frame(
        &mut self,
        frame_id: FrameId,
    ) -> Result<FrameRenderReceipt, InteractionError> {
        let started = Instant::now();
        let process_id = self.kernel.frame_process(frame_id)?;
        if self.external_presenter {
            let (width, height) = {
                let frame = self.frame_ref(frame_id)?;
                (frame.viewport_width, frame.viewport_height)
            };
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
                non_background_pixels: 0,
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
        let slot = self
            .frame_ref(target.frame_id)?
            .focus_map
            .iter()
            .find_map(|(id, candidate)| (*id == target.local_id).then_some(*candidate));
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

fn snapshot_html(view: &WebView) -> Result<String, InteractionError> {
    let document = view
        .embed()
        .document()
        .ok_or_else(|| InteractionError::InvalidState("view has no live document".into()))?;
    Ok(geometry::serialize_live_html(&document)?)
}

fn collect_focusables(view: &WebView) -> Result<Vec<(u32, NodeSlot)>, InteractionError> {
    let document = view
        .embed()
        .document()
        .ok_or_else(|| InteractionError::InvalidState("view has no live document".into()))?;
    let mut list = Vec::new();
    let mut stack = vec![document.root()];
    let mut next_id = 1_u32;
    while let Some(slot) = stack.pop() {
        if document.node_type(slot)? == 1 && is_element_tab_focusable(&document, slot)? {
            list.push((next_id, slot));
            next_id = next_id.saturating_add(1);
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
    Ok(list)
}

fn is_element_tab_focusable(document: &Document, element: NodeSlot) -> Result<bool, DomError> {
    if document.attribute(element, "disabled")?.is_some() {
        return Ok(false);
    }
    let name = document.element_local_name(element)?;
    if name == "input"
        && document
            .attribute(element, "type")?
            .is_some_and(|kind| kind.eq_ignore_ascii_case("hidden"))
    {
        return Ok(false);
    }
    if matches!(name, "button" | "input" | "select" | "textarea" | "summary") {
        return Ok(true);
    }
    if matches!(name, "a" | "area") && document.attribute(element, "href")?.is_some() {
        return Ok(true);
    }
    Ok(document.attribute(element, "tabindex")?.is_some())
}

/// Collects unique external HTTP(S) `<script src="...">` URLs from `document`
/// in document order, skipping `nomodule` and non-JavaScript MIME types.
///
/// Spec: WHATWG HTML §4.12.1.1 (preparing classic and module scripts).
fn collect_external_script_urls(document: &Document, document_url: &str) -> Vec<String> {
    let Ok(base) = Url::parse(document_url) else {
        return Vec::new();
    };
    let mut urls = Vec::new();
    let mut seen = HashSet::new();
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
                if seen.insert(href.clone()) {
                    urls.push(href);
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
    urls
}

/// Prefetches uncached external HTTP(S) scripts in parallel with bounded
/// concurrency into `cache` so sequential script execution avoids serial TLS
/// round-trips.
fn prefetch_external_scripts(urls: &[String], cache: &ScriptCache) {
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
    let _ = view.embed_mut().set_url_base(document_url);
    if let Some(document) = view.embed().document() {
        let urls = collect_external_script_urls(&document, document_url);
        prefetch_external_scripts(&urls, cache);
    }
    let doc_url = document_url.to_owned();
    let dir = base_dir.map(std::path::Path::to_path_buf);
    let mod_cache = cache.clone();
    view.embed_mut().set_module_loader(move |spec| {
        load_script_source(spec, &doc_url, dir.as_deref(), &mod_cache)
            .ok_or_else(|| format!("module load refused: {spec}"))
    });
    let mut load = |src: &str| load_script_source(src, document_url, base_dir, cache);
    let report = view.run_page_scripts(&mut load)?;
    Ok(report)
}

/// Reads one external classic script or ES module, consulting `cache` first for
/// HTTP(S) URLs.
///
/// `http`/`https` go through the network loader with the JavaScript MIME gate;
/// `file` (and a relative reference against a non-URL base) is read from disk.
/// A refused load returns `None`, which the script runner reports as an error.
fn load_script_source(
    src: &str,
    document_url: &str,
    base_dir: Option<&std::path::Path>,
    cache: &ScriptCache,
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
            let body = ae_shell_headless::net_loader::fetch_script(&href).ok();
            cache.insert(href, body.clone());
            body
        }
        "file:" => {
            let decoded = ae_url::percent_decode_str(resolved.pathname().trim_start_matches('/'));
            std::fs::read_to_string(format!("/{decoded}")).ok()
        }
        _ => base_dir.and_then(|dir| std::fs::read_to_string(dir.join(src)).ok()),
    }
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

fn document_mutation_fingerprint(document: &Document) -> Result<(u64, bool), DomError> {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let mut has_canvas = false;
    document.focused_element().hash(&mut hasher);
    document.hovered_element().hash(&mut hasher);
    document.scroll_offset().hash(&mut hasher);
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
                if tag.eq_ignore_ascii_case("canvas") {
                    has_canvas = true;
                }
                tag.hash(&mut hasher);
                for name in document.attribute_names(slot)? {
                    name.hash(&mut hasher);
                    document.attribute(slot, &name)?.hash(&mut hasher);
                }
                if let Some(display) = document.control_display(slot)? {
                    format!("{display:?}").hash(&mut hasher);
                }
                if let Some(shadow) = document.shadow_root(slot)? {
                    stack.push(shadow);
                }
            }
            3 | 4 => {
                document.character_data(slot)?.hash(&mut hasher);
            }
            _ => {}
        }
        let mut child = document.last_child(slot)?;
        while let Some(prev) = child {
            stack.push(prev);
            child = document.previous_sibling(prev)?;
        }
    }
    Ok((hasher.finish(), has_canvas))
}

fn elapsed_us(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::printable_key_text;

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
