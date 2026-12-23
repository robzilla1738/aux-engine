#![forbid(unsafe_code)]
//! Multi-process browser runtime implementing [`contract::BrowserDriver`].
//!
//! `ae-browser` is the trusted browser-level broker: it owns one shared
//! [`ae_kernel::BrowserKernel`] and one shared [`ae_net::NetworkService`]. It
//! fetches documents without parsing untrusted HTML, dispatches them into
//! OS-sandboxed `ae-renderer` children (one process per `(partition, site)`),
//! gives each document a loader endpoint for its subresources, and streams
//! child-rasterized CPU frames through [`contract::FrameSink`].
//!
//! Every view runs on a thread of its own and never blocks on its page, so one
//! slow or looping page holds up nobody. Frames are delivered on that thread: a
//! [`contract::FrameSink`] must not wait for an answer from its own view. A
//! delegate may (see `callbacks`).
//!
//! Spec: Aux Engine SPEC §4.4 and §21 (`HOST-11b`).

mod callbacks;
pub mod contract;
mod endpoint;
mod network;
mod view;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::thread::JoinHandle;

use ae_agent::ReadOptions;
use ae_base::{ProcessId, StoragePartitionId};
use ae_kernel::{BrowserKernel, Extent, SparePolicy};
use ae_net::service::NetworkService;
use ae_net::ua::UserAgent;

use crate::callbacks::Callbacks;
use crate::contract::{
    ActionResult, AgentAction, AppearanceConfig, AsyncViewDelegate, BrowserDriver, DataKinds,
    DevToolsEndpoint, EmbedError, EngineStats, ExtractedPage, FrameAtomicSnapshot, FrameSink,
    HostSurface, InputReply, JsValue, NavigationId, NavigationRequest, PageSnapshotBlob,
    PartitionSpec, PendingResult, ResultSender, ScriptWorld, SemanticTree, SnapshotOptions,
    Timestamp, TreeOptions, ViewInput,
};
use crate::endpoint::RendererBudget;
use crate::network::AddressSpaces;
use crate::view::{View, ViewCommand, ViewHost};

const DEFAULT_SCALE_MILLI: u32 = 1000;

/// Configuration for [`BrowserRuntime`].
#[derive(Clone)]
pub struct BrowserRuntimeConfig {
    /// Path to the sandboxed `ae-renderer` executable.
    pub renderer_binary: PathBuf,
    /// Pre-warmed spare renderer policy on the shared [`BrowserKernel`].
    pub spare_policy: SparePolicy,
    /// Optional explicit `rustls` client configuration (defaults to platform trust store).
    pub tls_config: Option<Arc<rustls::ClientConfig>>,
    /// Whether pages get the system's fonts as well as the built-in ones.
    pub system_fonts: bool,
}

impl std::fmt::Debug for BrowserRuntimeConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrowserRuntimeConfig")
            .field("renderer_binary", &self.renderer_binary)
            .field("spare_policy", &self.spare_policy)
            .field("custom_tls", &self.tls_config.is_some())
            .field("system_fonts", &self.system_fonts)
            .finish()
    }
}

impl BrowserRuntimeConfig {
    /// Uses platform-verified TLS, default spare pooling and built-in fonts.
    #[must_use]
    pub fn new(renderer_binary: PathBuf) -> Self {
        Self {
            renderer_binary,
            spare_policy: SparePolicy::default(),
            tls_config: None,
            system_fonts: false,
        }
    }
}

/// What the runtime knows about its renderer processes without asking them.
#[derive(Debug, Default)]
pub(crate) struct Telemetry {
    /// Process of each view's live document.
    renderers: Mutex<BTreeMap<u64, u32>>,
    /// Processes that have the system fonts, by the kernel's own identifiers,
    /// which are not reused the way the OS's are.
    fonted: Mutex<BTreeSet<ProcessId>>,
    /// What each process's loader endpoints count against, together.
    loading: Mutex<BTreeMap<ProcessId, Weak<RendererBudget>>>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Telemetry {
    pub(crate) fn set_renderer(&self, view: u64, process: Option<u32>) {
        let mut renderers = locked(&self.renderers);
        match process {
            Some(process) => renderers.insert(view, process),
            None => renderers.remove(&view),
        };
    }

    /// Whether `process` still has to be given the fonts.
    pub(crate) fn needs_fonts(&self, process: ProcessId) -> bool {
        locked(&self.fonted).insert(process)
    }

    /// The budget the endpoints of `process` share.
    pub(crate) fn budget_of(&self, process: ProcessId) -> Arc<RendererBudget> {
        let mut loading = locked(&self.loading);
        loading.retain(|_, budget| budget.strong_count() > 0);
        if let Some(budget) = loading.get(&process).and_then(Weak::upgrade) {
            return budget;
        }
        let budget = Arc::default();
        loading.insert(process, Arc::downgrade(&budget));
        budget
    }
}

struct ViewLink {
    commands: Sender<ViewCommand>,
    thread: JoinHandle<()>,
}

impl ViewLink {
    /// Closes the view and waits for its thread, unless this is that thread:
    /// a frame sink may close its own view.
    fn close(self) {
        let (done, closed) = channel();
        if self.commands.send(ViewCommand::Close(Some(done))).is_err()
            || self.thread.thread().id() == std::thread::current().id()
        {
            return;
        }
        let _ = closed.recv();
        let _ = self.thread.join();
    }
}

struct Running {
    kernel: Arc<Mutex<BrowserKernel>>,
    network: Arc<NetworkService>,
    /// What the browser knows of where each origin is served from.
    address_spaces: Arc<AddressSpaces>,
    partitions: BTreeSet<u64>,
    views: BTreeMap<u64, ViewLink>,
}

/// Real multi-process [`BrowserDriver`] over `BrowserKernel` + `NetworkService`.
pub struct BrowserRuntime {
    /// `None` after shutdown.
    state: Arc<Mutex<Option<Running>>>,
    telemetry: Arc<Telemetry>,
    system_fonts: bool,
    next_partition: AtomicU64,
    next_view: Arc<AtomicU64>,
    next_navigation: Arc<AtomicU64>,
}

impl std::fmt::Debug for BrowserRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrowserRuntime")
            .field("stats", &self.stats())
            .finish_non_exhaustive()
    }
}

fn shut_down() -> EmbedError {
    EmbedError::Response("browser runtime shut down".into())
}

fn unknown_view() -> EmbedError {
    EmbedError::Response("unknown view".into())
}

/// Device pixels of a surface. Only offscreen CPU frames are delivered.
fn surface_extent(surface: &HostSurface) -> Result<(u32, u32), EmbedError> {
    let missing = match surface {
        HostSurface::Headless { width, height } => {
            return Ok(((*width).max(1), (*height).max(1)));
        }
        HostSurface::OffscreenGpu { .. } => "GPU frames arrive with HOST-09b",
        _ => "native window surfaces arrive with HOST-09a",
    };
    Err(EmbedError::Response(format!(
        "only headless CPU surfaces are supported; {missing}"
    )))
}

fn extent_of(width: u32, height: u32, scale: f64) -> Extent {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let milli = (scale * 1000.0).round().clamp(1.0, f64::from(u32::MAX)) as u32;
    Extent::new(width.max(1), height.max(1), milli)
}

/// Creating a view needs only what the runtime shares, so a fork can do it from
/// a thread of its own.
struct ViewFactory {
    state: Arc<Mutex<Option<Running>>>,
    telemetry: Arc<Telemetry>,
    system_fonts: bool,
    next_view: Arc<AtomicU64>,
    next_navigation: Arc<AtomicU64>,
}

impl ViewFactory {
    fn create(
        &self,
        partition_id: u64,
        surface: &HostSurface,
        delegate: Arc<dyn AsyncViewDelegate>,
        sink: Arc<dyn FrameSink>,
    ) -> Result<u64, EmbedError> {
        let (width, height) = surface_extent(surface)?;
        let mut state = locked(&self.state);
        let running = state.as_mut().ok_or_else(shut_down)?;
        if !running.partitions.contains(&partition_id) {
            return Err(EmbedError::Response("unknown partition".into()));
        }
        let view_id = self.next_view.fetch_add(1, Ordering::Relaxed);
        let (commands, received) = channel();
        let spawn = |err: std::io::Error| EmbedError::Response(format!("start the view: {err}"));
        let callbacks = Callbacks::start(delegate).map_err(spawn)?;
        let host = ViewHost {
            kernel: Arc::clone(&running.kernel),
            network: Arc::clone(&running.network),
            storage_partition: StoragePartitionId::new(partition_id),
            telemetry: Arc::clone(&self.telemetry),
            address_spaces: Arc::clone(&running.address_spaces),
            next_navigation: Arc::clone(&self.next_navigation),
            system_fonts: self.system_fonts,
        };
        let view = View::new(
            view_id,
            host,
            Extent::new(width, height, DEFAULT_SCALE_MILLI),
            callbacks,
            sink,
            commands.clone(),
        );
        let thread = std::thread::Builder::new()
            .name(format!("ae-browser-view-{view_id}"))
            .spawn(move || view.run(&received))
            .map_err(spawn)?;
        running.views.insert(view_id, ViewLink { commands, thread });
        Ok(view_id)
    }

    fn send(&self, view_id: u64, command: ViewCommand) -> Result<(), EmbedError> {
        let state = locked(&self.state);
        let running = state.as_ref().ok_or_else(shut_down)?;
        let link = running.views.get(&view_id).ok_or_else(unknown_view)?;
        link.commands.send(command).map_err(|_| unknown_view())
    }
}

/// Copies the document of `source` into a new ephemeral view.
fn fork(
    factory: &ViewFactory,
    source: u64,
    partition_id: u64,
    delegate: Arc<dyn AsyncViewDelegate>,
    sink: Arc<dyn FrameSink>,
) -> Result<(u64, u64), EmbedError> {
    let (snapshot, tx) = PendingResult::pair();
    let (extent_tx, extent) = channel();
    factory.send(source, ViewCommand::Geometry(extent_tx))?;
    factory.send(source, ViewCommand::Serialize(tx))?;
    let blob = snapshot.wait()?;
    let extent: Extent = extent.recv().map_err(|_| unknown_view())?;
    if let Some(running) = locked(&factory.state).as_mut() {
        running.partitions.insert(partition_id);
    }
    let surface = HostSurface::Headless {
        width: extent.width,
        height: extent.height,
    };
    let view_id = factory.create(partition_id, &surface, delegate, sink)?;
    factory.send(view_id, ViewCommand::Resize(extent))?;
    let (restored, tx) = PendingResult::pair();
    factory.send(view_id, ViewCommand::Restore { blob, tx })?;
    restored.wait()?;
    Ok((partition_id, view_id))
}

impl BrowserRuntime {
    /// Launches the shared `BrowserKernel` and `NetworkService`.
    ///
    /// # Errors
    /// Returns [`EmbedError::Response`] if TLS or the network thread cannot start.
    pub fn start(config: BrowserRuntimeConfig) -> Result<Arc<Self>, EmbedError> {
        let mut kernel = BrowserKernel::new(config.renderer_binary);
        let _ = kernel.set_spare_policy(config.spare_policy);
        let platform = if cfg!(target_os = "macos") {
            ae_net::ua::Platform::MacOs
        } else if cfg!(target_os = "windows") {
            ae_net::ua::Platform::Windows
        } else {
            ae_net::ua::Platform::Linux
        };
        let ua = UserAgent::chromium_compatible(platform, 140);
        let network = match config.tls_config {
            Some(tls) => NetworkService::new(ua, tls),
            None => NetworkService::with_platform_tls(ua),
        }
        .map_err(|err| EmbedError::Response(format!("start network service: {err}")))?;
        let running = Running {
            kernel: Arc::new(Mutex::new(kernel)),
            network: Arc::new(network),
            address_spaces: Arc::default(),
            partitions: BTreeSet::new(),
            views: BTreeMap::new(),
        };
        Ok(Arc::new(Self {
            state: Arc::new(Mutex::new(Some(running))),
            telemetry: Arc::default(),
            system_fonts: config.system_fonts,
            next_partition: AtomicU64::new(1),
            next_view: Arc::new(AtomicU64::new(1)),
            next_navigation: Arc::new(AtomicU64::new(1)),
        }))
    }

    fn factory(&self) -> ViewFactory {
        ViewFactory {
            state: Arc::clone(&self.state),
            telemetry: Arc::clone(&self.telemetry),
            system_fonts: self.system_fonts,
            next_view: Arc::clone(&self.next_view),
            next_navigation: Arc::clone(&self.next_navigation),
        }
    }

    /// Gives `command` to its view. A command that cannot be delivered is
    /// dropped, which settles whatever result it carries with an error.
    fn command(&self, view_id: u64, command: ViewCommand) {
        let _ = self.factory().send(view_id, command);
    }

    fn navigation(&self) -> NavigationId {
        NavigationId(self.next_navigation.fetch_add(1, Ordering::Relaxed))
    }
}

impl BrowserDriver for BrowserRuntime {
    fn create_partition(&self, spec: &PartitionSpec) -> Result<u64, EmbedError> {
        if spec.persistent {
            return Err(EmbedError::Response(
                "persistent partitions arrive with UI-03; nothing is written to disk yet".into(),
            ));
        }
        let mut state = locked(&self.state);
        let running = state.as_mut().ok_or_else(shut_down)?;
        let id = self.next_partition.fetch_add(1, Ordering::Relaxed);
        running.partitions.insert(id);
        Ok(id)
    }

    fn set_appearance(
        &self,
        _partition_id: u64,
        config: AppearanceConfig,
    ) -> Result<(), EmbedError> {
        if config == AppearanceConfig::default() {
            return Ok(());
        }
        Err(EmbedError::Response(
            "pages cannot be given an appearance yet (R28)".into(),
        ))
    }

    fn clear_data(
        &self,
        partition_id: u64,
        what: DataKinds,
        since: Timestamp,
    ) -> Result<(), EmbedError> {
        if since != Timestamp::epoch() {
            return Err(EmbedError::Response(
                "clearing a time range arrives with UI-03".into(),
            ));
        }
        let network = {
            let state = locked(&self.state);
            let running = state.as_ref().ok_or_else(shut_down)?;
            if !running.partitions.contains(&partition_id) {
                return Err(EmbedError::Response("unknown partition".into()));
            }
            Arc::clone(&running.network)
        };
        let cookies = what.contains(DataKinds::COOKIES);
        let cache = what.contains(DataKinds::CACHE);
        if cookies || cache {
            network
                .clear_storage_partition(StoragePartitionId::new(partition_id), cookies, cache)
                .map_err(|err| EmbedError::Response(format!("clear network data: {err}")))?;
        }
        if what.contains(DataKinds::STORAGE) || what.contains(DataKinds::INDEXED_DB) {
            return Err(EmbedError::Response(
                "page storage lives in the page's process and cannot be cleared yet (UI-03); \
                 cookies and cache, where asked for, were cleared"
                    .into(),
            ));
        }
        Ok(())
    }

    fn create_view(
        &self,
        partition_id: u64,
        surface: HostSurface,
        delegate: Arc<dyn AsyncViewDelegate>,
        sink: Arc<dyn FrameSink>,
    ) -> Result<u64, EmbedError> {
        self.factory()
            .create(partition_id, &surface, delegate, sink)
    }

    fn navigate(&self, view_id: u64, req: NavigationRequest, tx: ResultSender<NavigationId>) {
        let id = self.navigation();
        self.command(
            view_id,
            ViewCommand::Navigate {
                id,
                req,
                tx: Some(tx),
            },
        );
    }

    fn traverse(&self, view_id: u64, delta: i32, tx: ResultSender<NavigationId>) {
        let id = self.navigation();
        self.command(view_id, ViewCommand::Traverse { id, delta, tx });
    }

    fn stop(&self, view_id: u64) {
        self.command(view_id, ViewCommand::Stop);
    }

    fn send_input(&self, view_id: u64, input: ViewInput, tx: ResultSender<InputReply>) {
        self.command(view_id, ViewCommand::Input { input, tx });
    }

    fn set_visible(&self, view_id: u64, visible: bool) {
        self.command(view_id, ViewCommand::SetVisible(visible));
    }

    fn evaluate(
        &self,
        view_id: u64,
        world: ScriptWorld,
        source: String,
        tx: ResultSender<JsValue>,
    ) {
        self.command(view_id, ViewCommand::Evaluate { world, source, tx });
    }

    fn fork_ephemeral(
        &self,
        view_id: u64,
        delegate: Arc<dyn AsyncViewDelegate>,
        sink: Arc<dyn FrameSink>,
        tx: ResultSender<(u64, u64)>,
    ) {
        let factory = self.factory();
        let partition = self.next_partition.fetch_add(1, Ordering::Relaxed);
        // It waits on both views, so it has a thread of its own. If that cannot
        // start, `tx` is dropped and settles with an error.
        let _ = std::thread::Builder::new()
            .name("ae-browser-fork".to_owned())
            .spawn(move || tx.send(fork(&factory, view_id, partition, delegate, sink)));
    }

    fn serialize_state(&self, view_id: u64, tx: ResultSender<PageSnapshotBlob>) {
        self.command(view_id, ViewCommand::Serialize(tx));
    }

    fn restore_state(&self, view_id: u64, blob: PageSnapshotBlob, tx: ResultSender<()>) {
        self.command(view_id, ViewCommand::Restore { blob, tx });
    }

    fn semantic_tree(&self, view_id: u64, opts: TreeOptions, tx: ResultSender<SemanticTree>) {
        self.command(view_id, ViewCommand::SemanticTree { opts, tx });
    }

    fn read_page(&self, view_id: u64, _opts: ReadOptions, tx: ResultSender<ExtractedPage>) {
        self.command(view_id, ViewCommand::ReadPage(tx));
    }

    fn perform(&self, view_id: u64, action: AgentAction, tx: ResultSender<ActionResult>) {
        self.command(view_id, ViewCommand::Perform { action, tx });
    }

    fn atomic_snapshot(
        &self,
        view_id: u64,
        opts: SnapshotOptions,
        tx: ResultSender<FrameAtomicSnapshot>,
    ) {
        self.command(view_id, ViewCommand::AtomicSnapshot { opts, tx });
    }

    fn resize(&self, view_id: u64, width: u32, height: u32, scale: f64) -> Result<(), EmbedError> {
        let extent = extent_of(width, height, scale);
        self.factory().send(view_id, ViewCommand::Resize(extent))
    }

    fn renderer_os_pid(&self, view_id: u64) -> Option<u32> {
        locked(&self.telemetry.renderers).get(&view_id).copied()
    }

    fn devtools_endpoint(&self, _view_id: u64) -> Result<DevToolsEndpoint, EmbedError> {
        Err(EmbedError::Response(
            "the runtime serves no DevTools endpoint yet (DEV-01)".into(),
        ))
    }

    fn stats(&self) -> EngineStats {
        let state = locked(&self.state);
        let Some(running) = state.as_ref() else {
            return EngineStats::default();
        };
        let kernel = locked(&running.kernel).stats();
        EngineStats {
            tabs: kernel.tabs,
            live_renderers: kernel.live_renderers,
            idle_spares: kernel.idle_spares,
            spare_hits: kernel.spare_hits,
            sync_spawns: kernel.sync_spawns,
            site_reuses: kernel.site_reuses,
        }
    }

    fn close_view(&self, view_id: u64) -> Result<(), EmbedError> {
        let link = locked(&self.state)
            .as_mut()
            .and_then(|running| running.views.remove(&view_id));
        // Waiting happens without the lock: a sink on that thread may be
        // calling into the runtime right now.
        if let Some(link) = link {
            link.close();
        }
        Ok(())
    }

    fn shutdown(&self) -> Result<(), EmbedError> {
        let Some(running) = locked(&self.state).take() else {
            return Ok(());
        };
        for link in running.views.into_values() {
            link.close();
        }
        // A view closing itself may still hold the kernel; its processes then
        // go when it drops.
        if let Ok(kernel) = Arc::try_unwrap(running.kernel) {
            kernel
                .into_inner()
                .unwrap_or_else(PoisonError::into_inner)
                .shutdown();
        }
        Ok(())
    }
}

impl Drop for BrowserRuntime {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}
