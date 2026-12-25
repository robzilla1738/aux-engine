//! Standalone embedding SDK: [`Engine`], [`StoragePartition`], [`WebView`].
//!
//! This is the canonical standalone embedding API from Aux Engine SPEC §21.
//! An [`Engine`] owns kernel-level configuration, a [`StoragePartition`] is a
//! lightweight cookie/storage/cache/extension partition (persistent or
//! ephemeral), and a [`WebView`] renders one tab or frame tree into any
//! host-owned or offscreen [`HostSurface`]. Every view evaluates JavaScript
//! through the same [`Embed`](super::Embed) session the C ABI, Swift, Kotlin,
//! Python, and TypeScript bindings all share, so headed shells, headless
//! fleets, and every language binding observe identical engine behavior.
//!
//! Spec: Aux Engine SPEC §21 (`ae-embed` Rust API; `HostSurface` accepts
//! macOS `CALayer`/`IOSurface`, Windows `HWND`/`DirectComposition`, Linux
//! Wayland surfaces, Android surfaces, and headless GPU/CPU offscreen
//! targets, all alpha-capable for translucent shells).

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;

pub use ae_agent::{
    AgentSessionRunner, AtomicSnapshot, NodeBounds, NodeProvenance, NodeRef, ReadOptions,
    ResourceBudget, SemanticNode, SessionRecording, SnapshotCaptureError, StructuredPage,
    StyleProbe, TrustTier, ViewportRect, WebMcpError, WebMcpRegistry,
};

use super::{Embed, EmbedError, GcHeapStats, ScriptRunReport};

/// A host-owned or offscreen surface a [`WebView`] renders into.
///
/// The Linux variant names the Wayland compositor socket; X11 has no variant
/// on purpose (see [`ae_sandbox::DisplayServer`]: the shell must refuse X11
/// loudly instead of mispainting). Every variant is alpha-capable for
/// translucent shells.
///
/// Spec: Aux Engine SPEC §21 (`HostSurface`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostSurface {
    /// Headless CPU/GPU offscreen target at `width` by `height` CSS pixels.
    Headless {
        /// Viewport width in CSS pixels.
        width: u32,
        /// Viewport height in CSS pixels.
        height: u32,
    },
    /// Linux Wayland surface.
    Wayland {
        /// Value of `WAYLAND_DISPLAY`, or `None` for the compositor default.
        display: Option<String>,
        /// Host compositor surface identifier.
        surface_id: u64,
    },
    /// macOS `CALayer`/`IOSurface` host surface.
    MacOS {
        /// Host layer identifier.
        layer_id: u64,
    },
    /// Windows `HWND`/`DirectComposition` host surface.
    Windows {
        /// Host window identifier.
        window_id: u64,
    },
    /// Android host surface.
    Android {
        /// Host surface identifier.
        surface_id: u64,
    },
    /// Headless GPU offscreen target at `width` by `height` device pixels.
    OffscreenGpu {
        /// Target width in device pixels.
        width: u32,
        /// Target height in device pixels.
        height: u32,
    },
}

impl HostSurface {
    /// Reports whether this surface needs no display server.
    #[must_use]
    pub const fn is_headless(&self) -> bool {
        match self {
            Self::Headless { .. } | Self::OffscreenGpu { .. } => true,
            Self::Wayland { .. }
            | Self::MacOS { .. }
            | Self::Windows { .. }
            | Self::Android { .. } => false,
        }
    }

    /// Picks the headed surface for this session, or a headless fallback.
    ///
    /// On Linux this returns [`HostSurface::Wayland`] when `WAYLAND_DISPLAY`
    /// (or `WAYLAND_SOCKET`) is set and a headless surface otherwise; on
    /// macOS it returns [`HostSurface::MacOS`] with layer `0` (the embedder
    /// replaces the placeholder with its real layer). X11 is never picked:
    /// it reports headless so the shell falls back to offscreen rendering
    /// instead of painting into an unsupported protocol.
    #[must_use]
    pub fn detect_or_headless(width: u32, height: u32) -> Self {
        match ae_sandbox::display_server() {
            ae_sandbox::DisplayServer::Wayland { socket } => Self::Wayland {
                display: socket,
                surface_id: 0,
            },
            ae_sandbox::DisplayServer::MacOS => Self::MacOS { layer_id: 0 },
            ae_sandbox::DisplayServer::X11 | ae_sandbox::DisplayServer::Headless => {
                Self::Headless { width, height }
            }
        }
    }
}

/// Engine-wide configuration shared by every partition and view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineConfig {
    /// Renderer worker threads pooled across views.
    pub worker_threads: usize,
    /// Pre-warmed spare renderers kept for sub-5 ms site launch.
    pub spare_renderers: usize,
}

impl EngineConfig {
    /// Creates a configuration with explicit pool sizes.
    #[must_use]
    pub const fn new(worker_threads: usize, spare_renderers: usize) -> Self {
        Self {
            worker_threads,
            spare_renderers,
        }
    }
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            worker_threads: 4,
            spare_renderers: 1,
        }
    }
}

/// One host process's engine: owns configuration and mints partitions.
///
/// Spec: Aux Engine SPEC §21 (`Engine`; one per host process, owns kernel,
/// process pool, spare renderers).
#[derive(Debug)]
pub struct Engine {
    config: EngineConfig,
    next_partition: u64,
}

impl Engine {
    /// Creates an engine from `config`.
    ///
    /// # Errors
    /// Rejects a configuration with zero worker threads.
    pub fn new(config: EngineConfig) -> Result<Self, EmbedError> {
        if config.worker_threads == 0 {
            return Err(EmbedError::Response(
                "engine needs at least one worker thread".to_owned(),
            ));
        }
        Ok(Self {
            config,
            next_partition: 0,
        })
    }

    /// Returns the configuration this engine was created with.
    #[must_use]
    pub const fn config(&self) -> &EngineConfig {
        &self.config
    }

    /// Mints a [`StoragePartition`] from `spec`.
    ///
    /// Callers configuring an on-disk `profile_dir` should use
    /// [`Self::open_partition`] so storage open errors are returned cleanly.
    pub fn partition(&mut self, spec: PartitionSpec) -> StoragePartition {
        let id = self.next_partition;
        self.next_partition = self.next_partition.saturating_add(1);
        let quota = spec
            .quota_bytes
            .unwrap_or(ae_runtime::DEFAULT_STORAGE_QUOTA);
        StoragePartition {
            spec,
            id,
            appearance: RefCell::new(AppearanceConfig::default()),
            storage: ae_runtime::WebStorageRuntime::in_memory(
                ae_base::StoragePartitionId::new(id),
                quota,
                ae_runtime::WEB_STORAGE_BOTTLE_QUOTA,
            ),
        }
    }

    /// Mints a [`StoragePartition`] from `spec`, opening `spec.profile_dir`
    /// when `spec.persistent` is `true` and a directory is configured.
    ///
    /// # Errors
    /// Returns [`EmbedError::Response`] when the persistent profile directory
    /// cannot be opened.
    pub fn open_partition(&mut self, spec: PartitionSpec) -> Result<StoragePartition, EmbedError> {
        let id = self.next_partition;
        self.next_partition = self.next_partition.saturating_add(1);
        let quota = spec
            .quota_bytes
            .unwrap_or(ae_runtime::DEFAULT_STORAGE_QUOTA);
        let storage = match (spec.persistent, spec.profile_dir.as_deref()) {
            // Each profile directory is owned by a dedicated sandboxed `ae-storage-proc`
            // process; keep its internal bucket partition id fixed so reopening directories
            // in a different order never hides persisted localStorage.
            (true, Some(dir)) => super::storage_client::open_remote_runtime(
                dir,
                quota,
                ae_runtime::WEB_STORAGE_BOTTLE_QUOTA,
            )?,
            _ => ae_runtime::WebStorageRuntime::in_memory(
                ae_base::StoragePartitionId::new(id),
                quota,
                ae_runtime::WEB_STORAGE_BOTTLE_QUOTA,
            ),
        };
        Ok(StoragePartition {
            spec,
            id,
            appearance: RefCell::new(AppearanceConfig::default()),
            storage,
        })
    }
}

/// Theme, accent, and translucency configuration for a partition's views.
///
/// Spec: Aux Engine SPEC §21 (`StoragePartition::set_appearance`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppearanceConfig {
    /// Dark theme active.
    pub dark: bool,
    /// Accent colour as an `#rrggbb` string.
    pub accent: String,
    /// Translucent materials enabled.
    pub translucent: bool,
    /// Automatic darkening enabled.
    pub auto_dark: bool,
}

impl Default for AppearanceConfig {
    fn default() -> Self {
        Self {
            dark: false,
            accent: "#2563eb".to_owned(),
            translucent: false,
            auto_dark: false,
        }
    }
}

/// Describes one cookie/storage/cache/extension partition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartitionSpec {
    /// Human-readable partition name (for example a profile name).
    pub name: String,
    /// Whether the partition persists to disk.
    pub persistent: bool,
    /// Optional profile directory used by [`Engine::open_partition`].
    pub profile_dir: Option<PathBuf>,
    /// Optional shared storage quota in bytes across all buckets.
    pub quota_bytes: Option<u64>,
}

impl PartitionSpec {
    /// Creates an ephemeral (in-memory) partition spec.
    #[must_use]
    pub fn ephemeral(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            persistent: false,
            profile_dir: None,
            quota_bytes: None,
        }
    }

    /// Creates a persistent (on-disk) partition spec.
    #[must_use]
    pub fn persistent(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            persistent: true,
            profile_dir: None,
            quota_bytes: None,
        }
    }

    /// Creates a persistent partition spec rooted at `profile_dir`.
    #[must_use]
    pub fn persistent_at(name: &str, profile_dir: impl Into<PathBuf>) -> Self {
        Self {
            name: name.to_owned(),
            persistent: true,
            profile_dir: Some(profile_dir.into()),
            quota_bytes: None,
        }
    }

    /// Overrides the shared storage quota (in bytes) for this partition.
    #[must_use]
    pub const fn with_quota(mut self, quota_bytes: u64) -> Self {
        self.quota_bytes = Some(quota_bytes);
        self
    }
}

/// A lightweight storage partition minted by an [`Engine`].
///
/// Spec: Aux Engine SPEC §21 (`StoragePartition`; persistent or ephemeral).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoragePartition {
    spec: PartitionSpec,
    id: u64,
    appearance: RefCell<AppearanceConfig>,
    storage: ae_runtime::WebStorageRuntime,
}

impl StoragePartition {
    /// Returns the spec this partition was minted from.
    #[must_use]
    pub const fn spec(&self) -> &PartitionSpec {
        &self.spec
    }

    /// Returns the engine-unique partition identifier.
    #[must_use]
    pub const fn id(&self) -> u64 {
        self.id
    }

    /// Returns the shared Web Storage runtime backing views in this partition.
    #[must_use]
    pub const fn storage_runtime(&self) -> &ae_runtime::WebStorageRuntime {
        &self.storage
    }

    /// Returns the live sandboxed `ae-storage-proc` PID for persistent partitions.
    #[must_use]
    pub fn storage_process_pid(&self) -> Option<u32> {
        self.storage.local_process_info().map(|(pid, _)| pid)
    }

    /// Returns the number of times `ae-storage-proc` has restarted for this partition.
    #[must_use]
    pub fn storage_process_restarts(&self) -> Option<u64> {
        self.storage.local_process_info().map(|(_, count)| count)
    }

    /// Flushes open durable storage buckets in this partition to disk.
    ///
    /// # Errors
    /// Returns [`EmbedError::Response`] when flushing fails.
    pub fn sync_storage(&self) -> Result<(), EmbedError> {
        self.storage
            .sync()
            .map_err(|err| EmbedError::Response(format!("sync storage partition: {err}")))
    }

    /// Sets the theme accent, auto-dark, and translucency for views minted
    /// from this partition (SPEC §21).
    pub fn set_appearance(&self, config: AppearanceConfig) {
        *self.appearance.borrow_mut() = config;
    }

    /// Current appearance configuration.
    #[must_use]
    pub fn appearance(&self) -> AppearanceConfig {
        self.appearance.borrow().clone()
    }

    /// Creates a [`WebView`] rendering into `surface` with `delegate`.
    ///
    /// # Errors
    /// The backing JavaScript realm or runtime document could not be built.
    pub fn create_view(
        &self,
        surface: HostSurface,
        delegate: Box<dyn ViewDelegate>,
    ) -> Result<WebView, EmbedError> {
        let mut embed = Embed::empty()?;
        embed.set_storage_runtime(self.storage.clone());
        Ok(WebView {
            embed,
            surface,
            delegate,
            url: String::new(),
        })
    }
}

/// Whether a navigation proceeds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavigationDecision {
    /// Load the requested document.
    Allow,
    /// Stay on the current document.
    Cancel,
}

/// Whether a permission request is granted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionDecision {
    /// Grant the requested capability.
    Granted,
    /// Deny the requested capability.
    Denied,
}

/// A navigation event delivered to the embedder before loading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavigationEvent {
    /// The requested URL.
    pub url: String,
}

/// Optional Safe Browsing-style URL reputation check (SPEC §21).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReputationCheck {
    /// URL the view is about to load.
    pub url: String,
}

/// Reputation verdict returned by [`ViewDelegate::on_url_reputation`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReputationDecision {
    /// URL is allowed.
    Allow,
    /// URL is blocked before any request is sent.
    Block,
}

/// One permission request with origin and capability (SPEC §21).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionRequest {
    /// Capability name such as `"geolocation"` or `"camera"`.
    pub capability: String,
    /// Origin requesting the capability.
    pub origin: String,
}

/// HTTP authentication challenge (SPEC §21).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthChallenge {
    /// Origin presenting the challenge.
    pub origin: String,
    /// Authentication realm.
    pub realm: String,
}

/// Credentials or cancellation for an [`AuthChallenge`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthDecision {
    /// Cancel the request without credentials.
    Cancel,
    /// Provide a username and password.
    Provide {
        /// Username.
        username: String,
        /// Password.
        password: String,
    },
}

/// One download request (SPEC §21).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadRequest {
    /// Source URL.
    pub url: String,
    /// Suggested file name, if any.
    pub suggested_name: Option<String>,
}

/// Whether a download is accepted (SPEC §21).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadDecision {
    /// Accept the download.
    Accept,
    /// Discard the download.
    Discard,
}

/// A page request to open a new window or tab (SPEC §21).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewWindowRequest {
    /// Requested URL.
    pub url: String,
}

/// A context-menu request from the page (SPEC §21).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextMenuRequest {
    /// Target node or element identifier.
    pub target: String,
    /// Click coordinates in CSS pixels.
    pub x: i32,
    /// Click coordinates in CSS pixels.
    pub y: i32,
}

/// Result of `window.find()` / find-in-page (SPEC §21).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindResult {
    /// Number of matches found.
    pub matches: u32,
    /// Index of the active match.
    pub active_match: Option<u32>,
}

/// Crash information delivered to [`ViewDelegate::on_crash`] (SPEC §21).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrashInfo {
    /// URLs or frame description associated with the crash.
    pub url: String,
    /// Human-readable crash detail.
    pub detail: String,
}

/// Embedder callbacks for one [`WebView`].
///
/// Every method has a permissive default so an embedder implements only what
/// it gates. The reference shells log through these hooks.
///
/// Spec: Aux Engine SPEC §21 (`ViewDelegate`).
pub trait ViewDelegate: std::fmt::Debug {
    /// Decides whether `event.url` loads.
    fn on_navigation(&self, event: &NavigationEvent) -> NavigationDecision {
        let _ = event;
        NavigationDecision::Allow
    }

    /// Decides whether `capability` (for example `"camera"`) is granted.
    fn on_permission(&self, capability: &str) -> PermissionDecision {
        let _ = capability;
        PermissionDecision::Denied
    }

    /// Optional URL reputation hook; blocks before loading when `Block`.
    fn on_url_reputation(&self, req: &ReputationCheck) -> ReputationDecision {
        let _ = req;
        ReputationDecision::Allow
    }

    /// Structured permission request with origin (the legacy
    /// [`Self::on_permission`] callback remains for capability-only delegates).
    fn on_permission_request(&self, req: &PermissionRequest) -> PermissionDecision {
        self.on_permission(&req.capability)
    }

    /// Decides an HTTP authentication challenge.
    fn on_auth_challenge(&self, req: &AuthChallenge) -> AuthDecision {
        let _ = req;
        AuthDecision::Cancel
    }

    /// Decides whether a download is accepted.
    fn on_download(&self, req: &DownloadRequest) -> DownloadDecision {
        let _ = req;
        DownloadDecision::Accept
    }

    /// Decides whether a page-requested new window is admitted and which view
    /// hosts it. Returning `None` cancels the popup.
    fn on_new_window(&self, req: &NewWindowRequest) -> Option<WebView> {
        let _ = req;
        None
    }

    /// Observes a page context-menu request.
    fn on_context_menu(&self, req: &ContextMenuRequest) {
        let _ = req;
    }

    /// Observes the result of an in-page find.
    fn on_find_result(&self, result: &FindResult) {
        let _ = result;
    }

    /// Reports a page crash; the view keeps its last document.
    fn on_crash(&self, info: &str) {
        let _ = info;
    }
}

/// A [`ViewDelegate`] that allows navigation and denies capabilities.
#[derive(Debug, Clone, Copy, Default)]
pub struct AllowAllDelegate;

impl ViewDelegate for AllowAllDelegate {}

/// One tab or frame tree rendering into a host-owned or offscreen surface.
///
/// JavaScript state and the document survive across [`WebView::evaluate`]
/// calls; [`WebView::navigate_html`] replaces the document after asking the
/// delegate.
///
/// Spec: Aux Engine SPEC §21 (`WebView`).
#[derive(Debug)]
pub struct WebView {
    embed: Embed,
    surface: HostSurface,
    delegate: Box<dyn ViewDelegate>,
    url: String,
}

impl WebView {
    /// Creates a fresh empty view on `surface` with `delegate`.
    ///
    /// Useful to delegates implementing [`ViewDelegate::on_new_window`].
    ///
    /// # Errors
    /// The backing JavaScript realm could not be constructed.
    pub fn new(surface: HostSurface, delegate: Box<dyn ViewDelegate>) -> Result<Self, EmbedError> {
        Ok(Self {
            embed: Embed::empty()?,
            surface,
            delegate,
            url: String::new(),
        })
    }

    /// Navigates to `url` by parsing `html`, after asking the delegate.
    ///
    /// A [`NavigationDecision::Cancel`] leaves the current document in place
    /// and reports the decision; [`NavigationDecision::Allow`] replaces the
    /// document and records `url`.
    ///
    /// # Errors
    /// The HTML document could not be installed in the live tree.
    pub fn navigate_html(
        &mut self,
        url: &str,
        html: &str,
    ) -> Result<NavigationDecision, EmbedError> {
        if self.delegate.on_url_reputation(&ReputationCheck {
            url: url.to_owned(),
        }) == ReputationDecision::Block
        {
            return Ok(NavigationDecision::Cancel);
        }
        let decision = self.delegate.on_navigation(&NavigationEvent {
            url: url.to_owned(),
        });
        if decision == NavigationDecision::Cancel {
            return Ok(decision);
        }
        self.embed.load_html(html)?;
        // The document URL is the base for relative form actions, URL
        // resolution, `window.location`/`document.location`, and import maps
        // (WHATWG HTML §2.1.3 & §8.1.6.5), so a view that navigates by URL
        // installs it on both the document and the script realm.
        if let Ok(parsed) = ae_url::Url::parse(url) {
            self.embed.with_document_mut(|document| {
                document.set_document_url(parsed);
                Ok(())
            })?;
            let _ = self.embed.set_url_base(url);
        }
        url.clone_into(&mut self.url);
        Ok(decision)
    }

    /// Installs the module source loader used for `<script type="module">` and
    /// dynamic `import()` inside this view (WHATWG HTML §8.1.6).
    pub fn set_module_loader(&mut self, loader: impl Fn(&str) -> Result<String, String> + 'static) {
        self.embed.set_module_loader(loader);
    }

    /// Installs the `fetch()` / `XMLHttpRequest` transport on this view's realm
    /// (WHATWG Fetch §5.6).
    pub fn set_fetch_handler<F>(&mut self, handler: F)
    where
        F: FnMut(&crate::HostFetchRequest) -> Result<crate::HostFetchResponse, String> + 'static,
    {
        self.embed.set_fetch_handler(handler);
    }

    /// Installs a persistent external script loader for dynamic `<script src>`
    /// elements inserted after initial load (e.g. SPA route chunks).
    pub fn set_script_loader(&mut self, loader: impl FnMut(&str) -> Option<String> + 'static) {
        self.embed.set_script_loader(loader);
    }

    /// Replaces the [`crate::DocumentView`] used for CSSOM, layout, and media
    /// queries inside this view's script realm (CSSOM View §4 & §5).
    pub fn set_document_view(&mut self, view: std::rc::Rc<dyn crate::DocumentView>) {
        self.embed.set_document_view(view);
    }

    /// Traverses the view's same-document `window.history` stack by `delta` and
    /// dispatches `popstate` (WHATWG HTML §7.4.6).
    ///
    /// # Errors
    /// Returns [`EmbedError`] when the realm cannot evaluate the traversal.
    pub fn history_go(&mut self, delta: i32) -> Result<bool, EmbedError> {
        self.embed.history_go(delta)
    }

    /// Executes any newly connected `<script>` elements using the installed
    /// script loader (WHATWG HTML §4.12.1).
    ///
    /// # Errors
    /// Returns [`EmbedError`] when the document cannot be inspected.
    pub fn drain_dynamic_scripts(&mut self) -> Result<ScriptRunReport, EmbedError> {
        self.embed.drain_dynamic_scripts()
    }

    /// Takes the latest JS-initiated non-fragment `Location` navigation
    /// (`window.location.href = ...`, `location.assign`, `location.replace`,
    /// or `location.reload()`), if any (WHATWG HTML §7.2.4).
    #[must_use]
    pub fn take_pending_navigation(&mut self) -> Option<crate::PendingLocationNavigation> {
        self.embed.take_pending_navigation()
    }

    /// Runs the live document's classic scripts and fires `load`.
    ///
    /// `resolve_external` maps a script `src` to source text; returning `None`
    /// records an error and keeps later scripts running. See
    /// [`Embed::run_document_scripts`] for the exact rules.
    ///
    /// # Errors
    /// The session has no document or the document is borrowed elsewhere.
    pub fn run_page_scripts(
        &mut self,
        resolve_external: &mut dyn FnMut(&str) -> Option<String>,
    ) -> Result<ScriptRunReport, EmbedError> {
        self.embed.run_document_scripts(resolve_external)
    }

    /// Runs due timers and animation-frame callbacks at `now_ms`, returning
    /// whether any callback ran.
    ///
    /// # Errors
    /// Returns the realm error when the interpreter fails.
    pub fn tick(&mut self, now_ms: i64) -> Result<bool, EmbedError> {
        self.embed.tick(now_ms)
    }

    /// Runs due timers and animation-frame callbacks at `now_ms`, returning a
    /// detailed [`crate::TickReport`] separating callback execution from real
    /// DOM/style/scroll/canvas mutations.
    ///
    /// # Errors
    /// Returns the realm error when the interpreter fails.
    pub fn tick_detailed(&mut self, now_ms: i64) -> Result<crate::TickReport, EmbedError> {
        self.embed.tick_detailed(now_ms)
    }

    /// Earliest host timestamp (in milliseconds) at which this view next needs
    /// a wakeup for animations, `requestAnimationFrame`, or timers, or `None`
    /// when completely idle.
    pub fn next_wake_deadline_ms(&mut self, now_ms: i64) -> Option<i64> {
        self.embed.next_wake_deadline_ms(now_ms)
    }

    /// Updates the document's CSS animation/transition clock without rebuilding
    /// the accessibility snapshot.
    ///
    /// # Errors
    /// Returns [`EmbedError`] when no document is attached or it is busy.
    pub fn set_transition_time_ms(&self, now_ms: f64) -> Result<(), EmbedError> {
        self.embed.set_transition_time_ms(now_ms)
    }

    /// Evaluates `expression` in the view's realm and returns the value.
    ///
    /// # Errors
    /// The request was rejected, the expression threw, or the response was
    /// not a successful evaluation.
    pub fn evaluate(&mut self, expression: &str) -> Result<String, EmbedError> {
        self.embed.eval_js(expression)
    }

    /// Drains queued cross-tab `storage` events for this view.
    #[must_use]
    pub fn take_storage_events(&self) -> Vec<ae_runtime::WebStorageEvent> {
        self.embed.take_storage_events()
    }

    /// Dispatches queued cross-tab `storage` events to `window` listeners.
    ///
    /// # Errors
    /// Returns [`EmbedError`] if the realm rejects event dispatch.
    pub fn pump_storage_events(&mut self) -> Result<usize, EmbedError> {
        self.embed.pump_storage_events()
    }

    /// Answers one CDP JSON-RPC message from this view's session.
    #[must_use]
    pub fn cdp(&mut self, message: &str) -> String {
        self.embed.cdp(message)
    }

    /// Accessible names of the live document, in tree order.
    #[must_use]
    pub fn accessible_names(&self) -> Vec<String> {
        self.embed.accessible_names()
    }

    /// Agent semantic accessibility tree of the live document (`SPEC.md §21–§22`).
    #[must_use]
    pub fn semantic_tree(&self) -> Vec<SemanticNode> {
        ae_agent::semantic_tree(self.embed.snapshot())
    }

    /// Clean structured page extraction (`SPEC.md §21–§22`).
    #[must_use]
    pub fn read_page(
        &self,
        probes: &BTreeMap<u32, StyleProbe>,
        options: ReadOptions,
    ) -> StructuredPage {
        ae_agent::read_page(self.embed.snapshot(), probes, options)
    }

    /// Audits node-level content provenance and hidden-text mechanisms (`SPEC.md §22.6`).
    #[must_use]
    pub fn audit_provenance(
        &self,
        viewport: ViewportRect,
        probes: &BTreeMap<u32, StyleProbe>,
    ) -> Vec<NodeProvenance> {
        ae_agent::audit_provenance(self.embed.snapshot(), viewport, probes)
    }

    /// Discovers W3C `WebMCP` tools declared on the current document (`SPEC.md §22.7`).
    ///
    /// # Errors
    /// Propagates [`WebMcpError`] on malformed manifests or duplicate tool names.
    pub fn discover_webmcp(
        &self,
        probes: &BTreeMap<u32, StyleProbe>,
    ) -> Result<WebMcpRegistry, WebMcpError> {
        WebMcpRegistry::discover(self.embed.snapshot(), probes)
    }

    /// Captures an [`AtomicSnapshot`] pairing semantic tree, Set-of-Mark directory,
    /// provenance audit, and RGBA8 framebuffer (`SPEC.md §21–§22.4`).
    ///
    /// # Errors
    /// Propagates [`SnapshotCaptureError`] when `base_rgba` does not match `width * height * 4`.
    pub fn atomic_snapshot(
        &self,
        frame_revision: u64,
        base_rgba: &[u8],
        width: u32,
        height: u32,
        probes: &BTreeMap<u32, StyleProbe>,
        draw_overlay: bool,
    ) -> Result<AtomicSnapshot, SnapshotCaptureError> {
        ae_agent::capture_atomic_snapshot(
            frame_revision,
            self.embed.snapshot(),
            base_rgba,
            width,
            height,
            probes,
            draw_overlay,
        )
    }

    /// Returns the GC heap metrics of the view's JavaScript realm.
    #[must_use]
    pub fn heap_stats(&self) -> GcHeapStats {
        self.embed.heap_stats()
    }

    /// Immutable reference to the underlying [`Embed`] session.
    #[must_use]
    pub const fn embed(&self) -> &Embed {
        &self.embed
    }

    /// Mutable reference to the underlying [`Embed`] session.
    pub fn embed_mut(&mut self) -> &mut Embed {
        &mut self.embed
    }

    /// Delivers a renderer crash notification to the view's [`ViewDelegate`].
    pub fn notify_crash(&self, info: &str) {
        self.delegate.on_crash(info);
    }

    /// Returns the surface this view renders into.
    #[must_use]
    pub const fn surface(&self) -> &HostSurface {
        &self.surface
    }

    /// Returns the last navigated URL, or empty before the first navigation.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AllowAllDelegate, Engine, EngineConfig, HostSurface, NavigationDecision, PartitionSpec,
        ViewDelegate, WebView,
    };

    #[test]
    fn engine_mints_partitions_with_unique_ids() -> Result<(), String> {
        let mut engine = Engine::new(EngineConfig::default()).map_err(|error| error.to_string())?;
        let first = engine.partition(PartitionSpec::ephemeral("one"));
        let second = engine.partition(PartitionSpec::persistent("two"));
        if first.id() == second.id() {
            return Err("partition ids must be unique".to_owned());
        }
        if first.spec().persistent || !second.spec().persistent {
            return Err("partition specs must round-trip".to_owned());
        }
        Ok(())
    }

    #[test]
    fn engine_rejects_zero_workers() {
        let result = Engine::new(EngineConfig::new(0, 0));
        assert!(result.is_err());
    }

    #[test]
    fn view_navigates_evaluates_and_names() -> Result<(), String> {
        let mut engine = Engine::new(EngineConfig::default()).map_err(|error| error.to_string())?;
        let partition = engine.partition(PartitionSpec::ephemeral("test"));
        let mut view = partition
            .create_view(
                HostSurface::Headless {
                    width: 800,
                    height: 600,
                },
                Box::new(AllowAllDelegate),
            )
            .map_err(|error| error.to_string())?;
        let decision = view
            .navigate_html(
                "about:test",
                "<!doctype html><html><body><button aria-label=\"Save\">Click</button></body></html>",
            )
            .map_err(|error| error.to_string())?;
        assert_eq!(decision, NavigationDecision::Allow);
        assert_eq!(view.url(), "about:test");
        let sum = view.evaluate("1+2").map_err(|error| error.to_string())?;
        assert_eq!(sum, "3");
        assert!(view.accessible_names().contains(&"Save".to_owned()));
        assert!(view.heap_stats().reserved_bytes > 0);
        Ok(())
    }

    #[test]
    fn cancelled_navigation_keeps_the_document() -> Result<(), String> {
        #[derive(Debug)]
        struct CancelAll;
        impl ViewDelegate for CancelAll {
            fn on_navigation(&self, event: &super::NavigationEvent) -> NavigationDecision {
                let _ = event;
                NavigationDecision::Cancel
            }
        }
        let mut engine = Engine::new(EngineConfig::default()).map_err(|error| error.to_string())?;
        let partition = engine.partition(PartitionSpec::ephemeral("test"));
        let mut view = partition
            .create_view(
                HostSurface::Headless {
                    width: 800,
                    height: 600,
                },
                Box::new(CancelAll),
            )
            .map_err(|error| error.to_string())?;
        let decision = view
            .navigate_html("about:blocked", "<!doctype html><html><body></body></html>")
            .map_err(|error| error.to_string())?;
        assert_eq!(decision, NavigationDecision::Cancel);
        assert_eq!(view.url(), "");
        Ok(())
    }

    #[test]
    fn headless_detection_never_picks_x11() {
        let surface = HostSurface::detect_or_headless(800, 600);
        assert!(surface.is_headless() || !matches!(surface, HostSurface::Headless { .. }));
        for headed in [
            HostSurface::Wayland {
                display: None,
                surface_id: 1,
            },
            HostSurface::MacOS { layer_id: 1 },
            HostSurface::Windows { window_id: 1 },
            HostSurface::Android { surface_id: 1 },
        ] {
            assert!(!headed.is_headless(), "{headed:?}");
        }
        assert!(
            HostSurface::Headless {
                width: 1,
                height: 1
            }
            .is_headless()
        );
        assert!(
            HostSurface::OffscreenGpu {
                width: 1,
                height: 1
            }
            .is_headless()
        );
    }

    #[test]
    fn webview_exposes_agent_semantic_tree_read_page_webmcp_and_atomic_snapshot()
    -> Result<(), String> {
        use super::{NodeBounds, ReadOptions, StyleProbe};
        use std::collections::BTreeMap;

        let mut engine = Engine::new(EngineConfig::default()).map_err(|error| error.to_string())?;
        let partition = engine.partition(PartitionSpec::ephemeral("agent"));
        let mut view = partition
            .create_view(
                HostSurface::Headless {
                    width: 64,
                    height: 48,
                },
                Box::new(AllowAllDelegate),
            )
            .map_err(|error| error.to_string())?;
        view.navigate_html(
            "https://travel.example",
            "<!doctype html><html><head><title>Trips</title></head><body>\
             <main><h1>Book Flight</h1><p>Direct nonstop fares.</p>\
             <form data-webmcp-tool=\"lookup_fare\" data-webmcp-description=\"Lookup fare\">\
             <input name=\"origin\" required></form>\
             <button aria-label=\"Search\">Search</button></main></body></html>",
        )
        .map_err(|error| error.to_string())?;

        let probes = BTreeMap::<u32, StyleProbe>::new();
        let page = view.read_page(&probes, ReadOptions::default());
        assert_eq!(page.title, "Trips");
        assert_eq!(page.headings.len(), 1);
        assert_eq!(page.headings[0].text, "Book Flight");
        assert!(page.main_text.contains("Direct nonstop fares."));

        let registry = view.discover_webmcp(&probes).map_err(|e| e.to_string())?;
        assert!(registry.get("lookup_fare").is_some());

        let tree = view.semantic_tree();
        assert_ne!(tree.len(), 0);

        let mut btn_probes = BTreeMap::new();
        for node in view.embed().snapshot().nodes() {
            if node.local_name == "button" {
                btn_probes.insert(
                    node.id,
                    StyleProbe::visible_first_party(
                        "https://travel.example",
                        NodeBounds::new(4, 4, 24, 12),
                    ),
                );
            }
        }
        let fb = vec![255_u8; 64 * 48 * 4];
        let snap = view
            .atomic_snapshot(1, &fb, 64, 48, &btn_probes, true)
            .map_err(|e| e.to_string())?;
        assert_eq!(snap.marks.len(), 1);
        assert_ne!(snap.rgba, fb);
        Ok(())
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn delegate_callbacks_and_partition_appearance_round_trip() -> Result<(), String> {
        use super::{
            AppearanceConfig, AuthChallenge, AuthDecision, ContextMenuRequest, DownloadDecision,
            DownloadRequest, FindResult, NewWindowRequest, ReputationCheck, ReputationDecision,
        };
        #[derive(Debug)]
        struct Delegate;
        impl ViewDelegate for Delegate {
            fn on_url_reputation(&self, req: &ReputationCheck) -> ReputationDecision {
                if req.url.contains("malware") {
                    ReputationDecision::Block
                } else {
                    ReputationDecision::Allow
                }
            }
            fn on_auth_challenge(&self, _req: &AuthChallenge) -> AuthDecision {
                AuthDecision::Provide {
                    username: "u".to_owned(),
                    password: "p".to_owned(),
                }
            }
            fn on_download(&self, _req: &DownloadRequest) -> DownloadDecision {
                DownloadDecision::Discard
            }
            fn on_new_window(&self, req: &NewWindowRequest) -> Option<super::WebView> {
                let mut child = super::WebView::new(
                    HostSurface::Headless {
                        width: 40,
                        height: 30,
                    },
                    Box::new(AllowAllDelegate),
                )
                .ok()?;
                let _ = child.navigate_html(&req.url, "<!doctype html><html><body>x</body></html>");
                Some(child)
            }
            fn on_context_menu(&self, _req: &ContextMenuRequest) {}
            fn on_find_result(&self, _result: &FindResult) {}
        }

        let delegate = Delegate;
        assert_eq!(
            delegate.on_url_reputation(&ReputationCheck {
                url: "https://safe.example".to_owned()
            }),
            ReputationDecision::Allow
        );
        assert_eq!(
            delegate.on_url_reputation(&ReputationCheck {
                url: "https://malware.example".to_owned()
            }),
            ReputationDecision::Block
        );
        assert!(
            delegate
                .on_new_window(&NewWindowRequest {
                    url: "about:popup".to_owned()
                })
                .is_some()
        );
        assert_eq!(
            delegate.on_auth_challenge(&AuthChallenge {
                origin: "https://a.example".to_owned(),
                realm: "r".to_owned()
            }),
            AuthDecision::Provide {
                username: "u".to_owned(),
                password: "p".to_owned()
            }
        );
        assert_eq!(
            delegate.on_download(&DownloadRequest {
                url: "https://a.example/f".to_owned(),
                suggested_name: None
            }),
            DownloadDecision::Discard
        );

        let mut engine = Engine::new(EngineConfig::default()).map_err(|e| e.to_string())?;
        let partition = engine.partition(PartitionSpec::ephemeral("appearance"));
        let config = AppearanceConfig {
            dark: true,
            accent: "#ff0000".to_owned(),
            translucent: true,
            auto_dark: true,
        };
        partition.set_appearance(config.clone());
        assert_eq!(partition.appearance(), config);

        let mut view = partition
            .create_view(
                HostSurface::Headless {
                    width: 64,
                    height: 48,
                },
                Box::new(Delegate),
            )
            .map_err(|e| e.to_string())?;
        let blocked = view
            .navigate_html("https://malware.example/", "<!doctype html><html></html>")
            .map_err(|e| e.to_string())?;
        assert_eq!(blocked, NavigationDecision::Cancel);
        let allowed = view
            .navigate_html(
                "https://safe.example/",
                "<!doctype html><html><body>ok</body></html>",
            )
            .map_err(|e| e.to_string())?;
        assert_eq!(allowed, NavigationDecision::Allow);
        Ok(())
    }

    #[test]
    fn web_view_navigate_html_sets_url_base_and_defers_scripts() -> Result<(), String> {
        let mut engine = Engine::new(EngineConfig::default()).map_err(|e| e.to_string())?;
        let partition = engine.partition(PartitionSpec::ephemeral("nav-base"));
        let mut view = partition
            .create_view(
                HostSurface::Headless {
                    width: 64,
                    height: 48,
                },
                Box::new(AllowAllDelegate),
            )
            .map_err(|e| e.to_string())?;
        view.set_module_loader(|spec| match spec {
            "https://app.example/dep.mjs" => Ok("export const tag = 'ok';".to_owned()),
            other => Err(format!("missing {other}")),
        });
        view.navigate_html(
            "https://app.example/page",
            "<!doctype html><html><head>\
             <script type=\"importmap\">{\"imports\":{\"dep\":\"/dep.mjs\"}}</script>\
             <script defer src=\"/deferred.js\"></script>\
             <script type=\"module\">import { tag } from 'dep'; window.log.push('mod:' + tag);</script>\
             </head><body>\
             <script>window.log = ['inline:' + document.location.href];</script>\
             </body></html>",
        )
        .map_err(|e| e.to_string())?;
        let mut load = |src: &str| {
            if src == "/deferred.js" {
                Some("window.log.push('defer');".to_owned())
            } else {
                None
            }
        };
        let report = view
            .run_page_scripts(&mut load)
            .map_err(|e| e.to_string())?;
        assert!(report.errors.is_empty(), "errors: {:?}", report.errors);
        let log = view
            .evaluate("window.log.join('|')")
            .map_err(|e| e.to_string())?;
        assert_eq!(log, "inline:https://app.example/page|defer|mod:ok");
        Ok(())
    }

    /// Runs both tabs' event loops until `expression` in `tab` is truthy.
    fn run_tabs_until(
        tabs: &mut [&mut WebView],
        tab: usize,
        expression: &str,
    ) -> Result<(), String> {
        let started = std::time::Instant::now();
        while started.elapsed() < std::time::Duration::from_secs(20) {
            let now = i64::try_from(started.elapsed().as_millis()).map_err(|e| e.to_string())?;
            for view in tabs.iter_mut() {
                view.tick(now + 1_000_000).map_err(|e| e.to_string())?;
            }
            let done = tabs[tab]
                .evaluate(&format!("Boolean({expression})"))
                .map_err(|e| e.to_string())?;
            if done == "true" {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let log = tabs[tab]
            .evaluate("String(window.log)")
            .map_err(|e| e.to_string())?;
        Err(format!("timed out waiting for {expression}; log: {log}"))
    }

    #[test]
    fn indexed_db_spans_tabs_upgrades_and_survives_restart() -> Result<(), String> {
        let dir = std::env::temp_dir().join(format!(
            "ae-embed-sto-03-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let surface = HostSurface::Headless {
            width: 64,
            height: 48,
        };
        let doc = "<!doctype html><html><body>ok</body></html>";
        let mut engine = Engine::new(EngineConfig::default()).map_err(|e| e.to_string())?;
        let partition = engine
            .open_partition(PartitionSpec::persistent_at("profile", &dir))
            .map_err(|e| e.to_string())?;
        let mut tab1 = partition
            .create_view(surface.clone(), Box::new(AllowAllDelegate))
            .map_err(|e| e.to_string())?;
        let mut tab2 = partition
            .create_view(surface.clone(), Box::new(AllowAllDelegate))
            .map_err(|e| e.to_string())?;
        for tab in [&mut tab1, &mut tab2] {
            tab.navigate_html("https://app.example/db", doc)
                .map_err(|e| e.to_string())?;
        }

        tab1.evaluate(
            "window.log = []; var r = indexedDB.open('app', 1); \
             r.onupgradeneeded = () => r.result.createObjectStore('s'); \
             r.onsuccess = () => { window.db = r.result; \
               db.onversionchange = e => { log.push('versionchange ' + e.newVersion); db.close(); }; \
               var t = db.transaction('s', 'readwrite', {durability: 'strict'}); \
               t.objectStore('s').put('kept', 'k'); t.oncomplete = () => log.push('complete'); };",
        )
        .map_err(|e| e.to_string())?;
        run_tabs_until(
            &mut [&mut tab1, &mut tab2],
            0,
            "window.log.includes('complete')",
        )?;

        // The second tab sees the first one's commit, and its upgrade waits
        // for the first tab to close.
        tab2.evaluate(
            "window.log = []; var r = indexedDB.open('app', 2); \
             r.onblocked = () => log.push('blocked'); \
             r.onupgradeneeded = () => log.push('upgrade'); \
             r.onsuccess = () => { var g = r.result.transaction('s').objectStore('s').get('k'); \
               g.onsuccess = () => log.push('read ' + g.result); };",
        )
        .map_err(|e| e.to_string())?;
        run_tabs_until(
            &mut [&mut tab1, &mut tab2],
            1,
            "window.log.includes('read kept')",
        )?;
        let log = tab1.evaluate("log.join()").map_err(|e| e.to_string())?;
        assert_eq!(log, "complete,versionchange 2");
        assert_eq!(
            tab2.evaluate("log.join()").map_err(|e| e.to_string())?,
            "upgrade,read kept"
        );

        drop(tab1);
        drop(tab2);
        drop(partition);
        let mut reopened = Engine::new(EngineConfig::default()).map_err(|e| e.to_string())?;
        let partition = reopened
            .open_partition(PartitionSpec::persistent_at("profile", &dir))
            .map_err(|e| e.to_string())?;
        let mut tab = partition
            .create_view(surface, Box::new(AllowAllDelegate))
            .map_err(|e| e.to_string())?;
        tab.navigate_html("https://app.example/later", doc)
            .map_err(|e| e.to_string())?;
        tab.evaluate(
            "window.log = []; var r = indexedDB.open('app'); \
             r.onsuccess = () => { var g = r.result.transaction('s').objectStore('s').get('k'); \
               g.onsuccess = () => log.push(r.result.version + ' ' + g.result); };",
        )
        .map_err(|e| e.to_string())?;
        run_tabs_until(&mut [&mut tab], 0, "window.log.length")?;
        let got = tab.evaluate("log.join()").map_err(|e| e.to_string())?;
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(got, "2 kept");
        Ok(())
    }

    #[test]
    fn local_storage_survives_navigation_tab_close_restart_and_broadcasts() -> Result<(), String> {
        let dir = std::env::temp_dir().join(format!(
            "ae-embed-sto-02-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let surface = HostSurface::Headless {
            width: 64,
            height: 48,
        };
        let doc = "<!doctype html><html><body>ok</body></html>";

        let mut engine = Engine::new(EngineConfig::default()).map_err(|e| e.to_string())?;
        let partition = engine
            .open_partition(PartitionSpec::persistent_at("profile", &dir))
            .map_err(|e| e.to_string())?;

        // Tab 1 writes localStorage and sessionStorage, navigates same-origin,
        // and both survive navigation.
        let mut tab1 = partition
            .create_view(surface.clone(), Box::new(AllowAllDelegate))
            .map_err(|e| e.to_string())?;
        tab1.navigate_html("https://app.example/one", doc)
            .map_err(|e| e.to_string())?;
        tab1.evaluate("localStorage.setItem('theme','dark'); sessionStorage.setItem('tab','1');")
            .map_err(|e| e.to_string())?;
        tab1.navigate_html("https://app.example/two", doc)
            .map_err(|e| e.to_string())?;
        assert_eq!(
            tab1.evaluate("localStorage.getItem('theme') + ':' + sessionStorage.getItem('tab')")
                .map_err(|e| e.to_string())?,
            "dark:1"
        );

        // Tab 2 on the same origin observes tab 1's write and receives a
        // cross-tab `storage` event via both the queue and JS event dispatch.
        let mut tab2 = partition
            .create_view(surface.clone(), Box::new(AllowAllDelegate))
            .map_err(|e| e.to_string())?;
        tab2.navigate_html("https://app.example/side", doc)
            .map_err(|e| e.to_string())?;
        tab2.evaluate(
            "window.seen = []; window.addEventListener('storage', function(e) { \
             window.seen.push(e.key + ':' + e.oldValue + '->' + e.newValue + ':' + (e.storageArea === window.localStorage)); \
             }); localStorage.getItem('theme');",
        )
        .map_err(|e| e.to_string())?;
        tab1.evaluate("localStorage.setItem('theme','light');")
            .map_err(|e| e.to_string())?;
        assert_eq!(tab2.pump_storage_events().map_err(|e| e.to_string())?, 1);
        assert_eq!(
            tab2.evaluate("window.seen.join(',')")
                .map_err(|e| e.to_string())?,
            "theme:dark->light:true"
        );
        assert_eq!(tab1.take_storage_events().len(), 0);

        // Closing tab 1 keeps localStorage visible to tab 2 (sessionStorage stays isolated).
        drop(tab1);
        assert_eq!(
            tab2.evaluate("localStorage.getItem('theme') + ':' + sessionStorage.getItem('tab')")
                .map_err(|e| e.to_string())?,
            "light:null"
        );
        partition.sync_storage().map_err(|e| e.to_string())?;
        drop(tab2);
        drop(partition);
        let _ = engine;

        // Restarting the engine and reopening the profile preserves localStorage.
        let mut engine2 = Engine::new(EngineConfig::default()).map_err(|e| e.to_string())?;
        let partition2 = engine2
            .open_partition(PartitionSpec::persistent_at("profile", &dir))
            .map_err(|e| e.to_string())?;
        let mut tab3 = partition2
            .create_view(surface, Box::new(AllowAllDelegate))
            .map_err(|e| e.to_string())?;
        tab3.navigate_html("https://app.example/restarted", doc)
            .map_err(|e| e.to_string())?;
        let got = tab3
            .evaluate("localStorage.getItem('theme')")
            .map_err(|e| e.to_string())?;
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(got, "light");
        Ok(())
    }

    #[test]
    fn persistent_local_storage_holds_large_values_and_many_keys() -> Result<(), String> {
        let dir = std::env::temp_dir().join(format!(
            "ae-embed-large-values-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let mut engine = Engine::new(EngineConfig::default()).map_err(|e| e.to_string())?;
        let partition = engine
            .open_partition(PartitionSpec::persistent_at("profile", &dir))
            .map_err(|e| e.to_string())?;
        let mut tab = partition
            .create_view(
                HostSurface::Headless {
                    width: 64,
                    height: 48,
                },
                Box::new(AllowAllDelegate),
            )
            .map_err(|e| e.to_string())?;
        tab.navigate_html("https://app.example/large", "<!doctype html><p>ok</p>")
            .map_err(|e| e.to_string())?;
        // Many small entries first, while the store is still small.
        let many = tab.evaluate(
            "for (var i = 0; i < 300; i++) { localStorage.setItem('k' + i, 'n' + i); } \
             localStorage.length + ':' + localStorage.getItem('k299') + ':' + \
             (localStorage.key(299) !== null)",
        );
        // Longer than one message between the engine and its storage process.
        let large = tab.evaluate(
            "localStorage.setItem('large', 'v'.repeat(1 << 20)); \
             var read = localStorage.getItem('large'); \
             read.length + ':' + (read === 'v'.repeat(1 << 20))",
        );
        let over = tab.evaluate(
            "try { localStorage.setItem('over', 'v'.repeat(10 << 20)); 'stored' } \
             catch (e) { e.name }",
        );
        drop(tab);
        drop(partition);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(over.map_err(|e| e.to_string())?, "QuotaExceededError");
        assert_eq!(large.map_err(|e| e.to_string())?, "1048576:true");
        assert_eq!(many.map_err(|e| e.to_string())?, "300:n299:true");
        Ok(())
    }

    #[test]
    fn reopened_profile_directories_keep_local_storage_regardless_of_open_order()
    -> Result<(), String> {
        let dir_a = std::env::temp_dir().join(format!(
            "ae-embed-sto02-order-a-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|e| e.to_string())?
                .as_nanos()
        ));
        let dir_b = std::env::temp_dir().join(format!(
            "ae-embed-sto02-order-b-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|e| e.to_string())?
                .as_nanos()
        ));
        let surface = HostSurface::Headless {
            width: 64,
            height: 48,
        };
        let doc = "<!doctype html><html><body>ok</body></html>";

        let mut engine1 = Engine::new(EngineConfig::default()).map_err(|e| e.to_string())?;
        let part_a = engine1
            .open_partition(PartitionSpec::persistent_at("a", &dir_a))
            .map_err(|e| e.to_string())?;
        let part_b = engine1
            .open_partition(PartitionSpec::persistent_at("b", &dir_b))
            .map_err(|e| e.to_string())?;
        let mut view_b = part_b
            .create_view(surface.clone(), Box::new(AllowAllDelegate))
            .map_err(|e| e.to_string())?;
        view_b
            .navigate_html("https://app.example/start", doc)
            .map_err(|e| e.to_string())?;
        view_b
            .evaluate("localStorage.setItem('token','persisted-value');")
            .map_err(|e| e.to_string())?;
        part_b.sync_storage().map_err(|e| e.to_string())?;
        part_a.sync_storage().map_err(|e| e.to_string())?;
        drop(view_b);
        drop(part_b);
        drop(part_a);
        let _ = engine1;

        // Reopen dir_b first (with a different ephemeral Engine partition counter).
        let mut engine2 = Engine::new(EngineConfig::default()).map_err(|e| e.to_string())?;
        let part_b2 = engine2
            .open_partition(PartitionSpec::persistent_at("b-reopened", &dir_b))
            .map_err(|e| e.to_string())?;
        let mut view_b2 = part_b2
            .create_view(surface, Box::new(AllowAllDelegate))
            .map_err(|e| e.to_string())?;
        view_b2
            .navigate_html("https://app.example/reopen", doc)
            .map_err(|e| e.to_string())?;
        let got = view_b2
            .evaluate("localStorage.getItem('token')")
            .map_err(|e| e.to_string())?;
        let _ = std::fs::remove_dir_all(&dir_a);
        let _ = std::fs::remove_dir_all(&dir_b);
        assert_eq!(got, "persisted-value");
        Ok(())
    }

    #[test]
    fn tab_local_storage_survives_storage_process_sigkill_without_losing_tab() -> Result<(), String>
    {
        let dir = std::env::temp_dir().join(format!(
            "ae-embed-sto05-kill-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|e| e.to_string())?
                .as_nanos()
        ));
        let surface = HostSurface::Headless {
            width: 64,
            height: 48,
        };
        let doc = "<!doctype html><html><body>ok</body></html>";

        let mut engine = Engine::new(EngineConfig::default()).map_err(|e| e.to_string())?;
        let partition = engine
            .open_partition(PartitionSpec::persistent_at("profile", &dir))
            .map_err(|e| e.to_string())?;
        let initial_pid = partition
            .storage_process_pid()
            .ok_or_else(|| "persistent partition must run ae-storage-proc".to_owned())?;
        assert_eq!(partition.storage_process_restarts(), Some(0));

        let mut tab = partition
            .create_view(surface.clone(), Box::new(AllowAllDelegate))
            .map_err(|e| e.to_string())?;
        tab.navigate_html("https://app.example/one", doc)
            .map_err(|e| e.to_string())?;
        tab.evaluate(
            "localStorage.setItem('session','keep-me'); \
             localStorage.setItem('counter','42'); \
             sessionStorage.setItem('ephemeral','tab-alive');",
        )
        .map_err(|e| e.to_string())?;

        // Force-kill the sandboxed storage child with SIGKILL.
        let status = std::process::Command::new("kill")
            .args(["-9", &initial_pid.to_string()])
            .status()
            .map_err(|e| e.to_string())?;
        assert!(status.success(), "kill -9 failed");

        // The same live tab keeps running without reload and observes every committed write.
        // `kill` returns before the worker is gone (on Linux it dies through its PID
        // namespace supervisor), so read until the restart is seen: each read must be right.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let after_kill = tab
                .evaluate(
                    "localStorage.getItem('session') + ':' + \
                     localStorage.getItem('counter') + ':' + \
                     sessionStorage.getItem('ephemeral')",
                )
                .map_err(|e| e.to_string())?;
            assert_eq!(after_kill, "keep-me:42:tab-alive");
            if partition.storage_process_restarts() != Some(0) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "storage process was not restarted after SIGKILL"
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(partition.storage_process_restarts(), Some(1));
        assert_ne!(partition.storage_process_pid(), Some(initial_pid));

        tab.evaluate("localStorage.setItem('after','ok');")
            .map_err(|e| e.to_string())?;
        partition.sync_storage().map_err(|e| e.to_string())?;
        drop(tab);
        drop(partition);
        let _ = engine;

        let mut engine2 = Engine::new(EngineConfig::default()).map_err(|e| e.to_string())?;
        let partition2 = engine2
            .open_partition(PartitionSpec::persistent_at("profile", &dir))
            .map_err(|e| e.to_string())?;
        let mut tab2 = partition2
            .create_view(surface, Box::new(AllowAllDelegate))
            .map_err(|e| e.to_string())?;
        tab2.navigate_html("https://app.example/reopen", doc)
            .map_err(|e| e.to_string())?;
        let reopened = tab2
            .evaluate(
                "localStorage.getItem('session') + ':' + \
                 localStorage.getItem('counter') + ':' + \
                 localStorage.getItem('after')",
            )
            .map_err(|e| e.to_string())?;
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(reopened, "keep-me:42:ok");
        Ok(())
    }
}
