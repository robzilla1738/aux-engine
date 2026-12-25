#![forbid(unsafe_code)]

//! Browser-wide kernel shared across tabs and windows.
//!
//! Owns the canonical `(StoragePartitionId, Site/Origin) -> ProcessId` map,
//! tab/frame ownership records, shared services (partition registry, memory
//! pressure state, telemetry counters), and an asynchronous global spare
//! renderer pool sized by memory pressure so new tabs never block on a
//! synchronous process spawn when a site process or pre-warmed spare exists.

use std::any::{Any, TypeId};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use ae_base::{FrameId, ProcessId, StoragePartitionId, stack};
use ae_ipc_schema::{
    KernelToRenderer, NavId, PROTOCOL_MAX_VERSION, PROTOCOL_MIN_VERSION, RendererToKernel, TaskId,
    ViewId,
};
use ae_storage::IdbLimits;
use ae_url::Url;

use crate::assign::{AgentClusterKey, IsolationMode};
use crate::bulk::{MAX_QUEUED_ANSWER_BYTES, queued_charge};
use crate::idb_broker::DatabaseBroker;
use crate::inbound::InboundFrame;
use crate::partition::PartitionRegistry;
use crate::{KernelError, PoolBackend, RendererHandle, RendererPool};

/// Opaque browser-wide tab identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TabId(u64);

impl TabId {
    /// Raw numeric identifier.
    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// System memory pressure level controlling spare-pool sizing and tab discard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MemoryPressure {
    /// Normal headroom: keep pre-warmed spare renderers ready.
    #[default]
    Normal,
    /// Tight memory: trim idle spares to zero.
    Moderate,
    /// Critical memory: trim idle spares and aggressively discard background tabs.
    Critical,
}

/// Target idle spare counts for each [`MemoryPressure`] level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SparePolicy {
    /// Pre-warmed idle spares retained under [`MemoryPressure::Normal`].
    pub normal_spares: usize,
    /// Pre-warmed idle spares retained under [`MemoryPressure::Moderate`].
    pub moderate_spares: usize,
    /// Pre-warmed idle spares retained under [`MemoryPressure::Critical`].
    pub critical_spares: usize,
}

impl Default for SparePolicy {
    fn default() -> Self {
        Self {
            normal_spares: 1,
            moderate_spares: 0,
            critical_spares: 0,
        }
    }
}

impl SparePolicy {
    /// Desired spare count for `pressure`.
    #[must_use]
    pub const fn target_for(self, pressure: MemoryPressure) -> usize {
        match pressure {
            MemoryPressure::Normal => self.normal_spares,
            MemoryPressure::Moderate => self.moderate_spares,
            MemoryPressure::Critical => self.critical_spares,
        }
    }
}

/// Live snapshot of [`BrowserKernel`] process sharing, spare pool, and discard counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BrowserKernelStats {
    /// Live renderer processes currently owned by the browser kernel.
    pub live_renderers: usize,
    /// Verified idle spares currently parked in the async global spare pool.
    pub idle_spares: usize,
    /// Total registered tabs (including discarded tabs).
    pub tabs: usize,
    /// Currently discarded tabs whose renderer views were released.
    pub discarded_tabs: usize,
    /// Process acquisitions satisfied by reusing an existing `(partition, site)` process.
    pub site_reuses: u64,
    /// Process acquisitions satisfied from the async global spare pool (zero sync spawn).
    pub spare_hits: u64,
    /// Fallback synchronous renderer spawns when neither site reuse nor a spare was ready.
    pub sync_spawns: u64,
    /// Idle spares trimmed due to memory pressure or policy updates.
    pub spares_trimmed: u64,
    /// Total tab discards executed.
    pub discards: u64,
}

/// Metadata retained for one registered tab (survives discard for fast restore).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabInfo {
    /// Tab identifier.
    pub id: TabId,
    /// Storage partition.
    pub partition: StoragePartitionId,
    /// Root frame identifier.
    pub root_frame: FrameId,
    /// Last URL.
    pub url: String,
    /// Saved title while discarded (or last committed title).
    pub title: String,
    /// Whether the tab's renderer view is currently discarded.
    pub discarded: bool,
    /// Pinned tabs are exempt from automatic LRU discard.
    pub pinned: bool,
}

/// Result of registering a new tab inside [`BrowserKernel`].
#[derive(Debug)]
pub struct TabRegistration {
    /// Newly assigned tab id.
    pub tab_id: TabId,
    /// Globally unique root frame id.
    pub root_frame: FrameId,
    /// Globally unique initial view id.
    pub view_id: ViewId,
    /// Process owning `root_frame` (reused or acquired from spare pool).
    pub process_id: ProcessId,
    /// Shared handle for `process_id`.
    pub(crate) handle: Arc<Mutex<SharedRenderer>>,
    /// Site/origin cluster key assigned to `root_frame`.
    pub cluster: AgentClusterKey,
}

/// Shared services owned once by the browser-wide kernel.
#[derive(Debug)]
pub struct KernelServices {
    /// Site-scoped storage partitions and cookie jars.
    pub partitions: PartitionRegistry,
    /// Current memory pressure signal.
    pub memory_pressure: MemoryPressure,
    /// Global spare-pool sizing policy.
    pub spare_policy: SparePolicy,
    /// Process/spare/discard telemetry counters.
    pub stats: BrowserKernelStats,
    next_tab: u64,
    next_frame: u64,
    next_view: u64,
    next_task: u64,
    next_request: u64,
}

impl KernelServices {
    fn new(spare_policy: SparePolicy) -> Self {
        Self {
            partitions: PartitionRegistry::default(),
            memory_pressure: MemoryPressure::Normal,
            spare_policy,
            stats: BrowserKernelStats::default(),
            next_tab: 1,
            next_frame: 1,
            next_view: 1,
            next_task: 1,
            next_request: 1,
        }
    }

    /// Allocates a globally unique frame id.
    pub fn alloc_frame(&mut self) -> FrameId {
        let id = FrameId::new(self.next_frame.max(1));
        self.next_frame = self.next_frame.saturating_add(1);
        id
    }

    /// Allocates a globally unique view id.
    pub fn alloc_view(&mut self) -> Option<ViewId> {
        let raw = self.next_view.max(1);
        self.next_view = self.next_view.saturating_add(1);
        ViewId::new(raw)
    }

    /// Allocates a globally unique navigation id.
    pub fn alloc_nav(&mut self) -> NavId {
        let raw = self.next_view.max(1);
        self.next_view = self.next_view.saturating_add(1);
        NavId::new(raw)
    }

    /// Allocates a globally unique task id.
    pub fn alloc_task(&mut self) -> Option<TaskId> {
        let raw = self.next_task.max(1);
        self.next_task = self.next_task.saturating_add(1);
        TaskId::new(raw)
    }

    /// Allocates a globally unique request id.
    pub fn alloc_request(&mut self) -> u64 {
        let raw = self.next_request.max(1);
        self.next_request = self.next_request.saturating_add(1);
        raw
    }
}

/// Demultiplexed handle to a renderer process shared by multiple tabs/frames.
#[derive(Debug)]
pub(crate) struct SharedRenderer {
    handle: RendererHandle,
    /// Messages read for a tab other than the reader, each with its charge.
    inbox: HashMap<ViewId, VecDeque<(RendererToKernel, usize)>>,
    /// Bytes charged for `inbox`.
    queued_bytes: usize,
    /// Bytes `inbox` may hold before the renderer is terminated.
    queued_budget: usize,
    /// Views that exist; nothing is kept for any other.
    views: HashSet<ViewId>,
    request_views: HashMap<u64, ViewId>,
    task_views: HashMap<TaskId, ViewId>,
    ref_count: usize,
}

impl SharedRenderer {
    pub(crate) fn new(handle: RendererHandle) -> Self {
        Self {
            handle,
            inbox: HashMap::new(),
            queued_bytes: 0,
            queued_budget: MAX_QUEUED_ANSWER_BYTES,
            views: HashSet::new(),
            request_views: HashMap::new(),
            task_views: HashMap::new(),
            ref_count: 0,
        }
    }

    pub(crate) fn os_process_id(&self) -> Option<u32> {
        self.handle.os_process_id()
    }

    /// Bytes charged for messages waiting to be read.
    #[cfg(test)]
    pub(crate) const fn queued_bytes(&self) -> usize {
        self.queued_bytes
    }

    /// Messages waiting to be read.
    #[cfg(test)]
    pub(crate) fn queued_messages(&self) -> usize {
        self.inbox.values().map(VecDeque::len).sum()
    }

    /// Sets how many bytes `inbox` may hold.
    #[cfg(test)]
    pub(crate) fn set_queued_budget(&mut self, bytes: usize) {
        self.queued_budget = bytes;
    }

    pub(crate) fn send(&mut self, msg: &KernelToRenderer) -> Result<(), KernelError> {
        self.record_route(msg);
        self.handle.send(msg)
    }

    /// See [`RendererHandle::bind_document`].
    pub(crate) fn bind_document(&self, view: ViewId, url: &str, top_url: &str) {
        self.handle.bind_document(view, url, top_url);
    }

    /// Delivers a host-brokered `AEFB` font bundle over read-only sealed SHM (`R03`).
    pub(crate) fn attach_loader(
        &mut self,
        view: ViewId,
        loader: &crate::DocumentLoader,
    ) -> Result<(), KernelError> {
        self.handle.attach_loader(view, loader)
    }

    pub(crate) fn attach_font_bundle(&mut self, bundle: &[u8]) -> Result<(), KernelError> {
        self.handle.attach_font_bundle(bundle)
    }

    /// Sends `LoadDocument` inline or over read-only sealed SHM (`R03`),
    /// recording the request and task routes like [`Self::send`] does.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn send_load_document(
        &mut self,
        view: ViewId,
        nav: NavId,
        task: TaskId,
        request: u64,
        url: &str,
        html: &str,
        scroll_x: i32,
        scroll_y: i32,
        first_frame: u64,
    ) -> Result<(), KernelError> {
        self.views.insert(view);
        self.request_views.insert(request, view);
        self.task_views.insert(task, view);
        self.handle.send_load_document(
            view,
            nav,
            task,
            request,
            url,
            html,
            scroll_x,
            scroll_y,
            first_frame,
        )
    }

    fn record_route(&mut self, msg: &KernelToRenderer) {
        if let Some(view) = msg.view() {
            self.views.insert(view);
        }
        if let Some((request, view)) = msg.request_route() {
            self.request_views.insert(request, view);
            if let Some(task) = msg.task() {
                self.task_views.insert(task, view);
            }
        }
    }

    /// Takes the oldest message already queued for `view`.
    fn pop_queued(&mut self, view: ViewId) -> Option<RendererToKernel> {
        let (msg, charge) = self.inbox.get_mut(&view)?.pop_front()?;
        self.queued_bytes = self.queued_bytes.saturating_sub(charge);
        Some(msg)
    }

    /// Queues a message for another tab, within this renderer's budget. A
    /// message for a view that does not exist is dropped.
    ///
    /// # Errors
    /// Returns [`KernelError::ProtocolViolation`] after terminating a renderer
    /// whose unread messages exceed the budget.
    fn queue_for(
        &mut self,
        view: ViewId,
        msg: RendererToKernel,
        wire_bytes: usize,
    ) -> Result<(), KernelError> {
        if !self.views.contains(&view) {
            return Ok(());
        }
        let charge = queued_charge(&msg, wire_bytes);
        self.queued_bytes = self.queued_bytes.saturating_add(charge);
        if self.queued_bytes > self.queued_budget {
            self.handle.kill_and_reap();
            self.inbox.clear();
            self.queued_bytes = 0;
            return Err(KernelError::ProtocolViolation(
                "renderer queued too many unread answers",
            ));
        }
        self.inbox.entry(view).or_default().push_back((msg, charge));
        Ok(())
    }

    fn route_reply(&mut self, msg: &RendererToKernel) -> Option<ViewId> {
        use RendererToKernel as M;
        match msg {
            M::DocLoaded { view, .. }
            | M::FrameHeader { view, .. }
            | M::FrameChunk { view, .. }
            | M::TickDone { view, .. }
            | M::EvalDone { view, .. }
            | M::AccessibilityDone { view, .. }
            | M::HitTestDone { view, .. }
            | M::FocusablesDone { view, .. }
            | M::VisibleTextDone { view, .. }
            | M::RingAttached { view, .. }
            | M::RingFailed { view, .. }
            | M::FrameReady { view, .. }
            | M::InputDone { view, .. }
            | M::DomDone { view, .. } => Some(*view),
            M::Cancelled { task, request } => self
                .request_views
                .remove(request)
                .or_else(|| self.task_views.remove(task)),
            M::Error { request, .. } if *request != 0 => self.request_views.remove(request),
            _ => None,
        }
    }

    fn cleanup_terminal(&mut self, msg: &RendererToKernel) {
        if let Some(request) = msg.answered_request() {
            self.request_views.remove(&request);
        }
        if let RendererToKernel::Cancelled { task, .. }
        | RendererToKernel::TickDone { task, .. }
        | RendererToKernel::EvalDone { task, .. } = msg
        {
            self.task_views.remove(task);
        }
    }

    pub(crate) fn try_take_for_view(
        &mut self,
        view: ViewId,
    ) -> Result<Option<RendererToKernel>, KernelError> {
        if let Some(msg) = self.pop_queued(view) {
            return Ok(Some(msg));
        }
        loop {
            let Some((msg, wire_bytes)) = self.handle.try_take_sized()? else {
                return Ok(None);
            };
            let owner = self.route_reply(&msg);
            self.cleanup_terminal(&msg);
            match owner {
                Some(target) if target != view => {
                    self.queue_for(target, msg, wire_bytes)?;
                }
                _ => return Ok(Some(msg)),
            }
        }
    }

    pub(crate) fn take_within_for_view(
        &mut self,
        view: ViewId,
        deadline: Duration,
    ) -> Result<Option<RendererToKernel>, KernelError> {
        if let Some(msg) = self.pop_queued(view) {
            return Ok(Some(msg));
        }
        let started = Instant::now();
        loop {
            let remaining = deadline.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                return Ok(None);
            }
            let Some((msg, wire_bytes)) = self.handle.take_within(remaining)? else {
                return Ok(None);
            };
            let owner = self.route_reply(&msg);
            self.cleanup_terminal(&msg);
            match owner {
                Some(target) if target != view => {
                    self.queue_for(target, msg, wire_bytes)?;
                }
                _ => return Ok(Some(msg)),
            }
        }
    }

    pub(crate) fn read_following_frame(
        &mut self,
        view: ViewId,
        nav: NavId,
        deadline: Duration,
    ) -> Result<InboundFrame, KernelError> {
        let Some(start) = self.take_within_for_view(view, deadline)? else {
            return Err(KernelError::Timeout);
        };
        self.complete_frame(view, nav, &start, deadline)
    }

    pub(crate) fn complete_frame(
        &mut self,
        view: ViewId,
        nav: NavId,
        start: &RendererToKernel,
        deadline: Duration,
    ) -> Result<InboundFrame, KernelError> {
        match start {
            RendererToKernel::FrameHeader { frame, .. } => {
                let assembly = self.handle.open_assembly(view, nav, *frame, start)?;
                let expect = crate::Expect::view(view, nav);
                RendererHandle::finish_assembly_with(assembly, deadline, &expect, |remaining| {
                    self.take_within_for_view(view, remaining)?
                        .ok_or(KernelError::Timeout)
                })
            }
            _ => self.handle.complete_frame(view, nav, start, deadline),
        }
    }

    pub(crate) fn attach_ring(
        &mut self,
        view: ViewId,
        width: u32,
        height: u32,
        deadline: Duration,
    ) -> Result<bool, KernelError> {
        self.handle.attach_ring(view, width, height, deadline)
    }

    pub(crate) fn destroy_view(&mut self, view: ViewId) -> Result<(), KernelError> {
        self.forget_view(view);
        self.handle.destroy_view(view)
    }

    /// Destroys a view for good, with its frame ring.
    pub(crate) fn close_view(&mut self, view: ViewId) -> Result<(), KernelError> {
        self.forget_view(view);
        self.handle.close_view(view)
    }

    fn forget_view(&mut self, view: ViewId) {
        while self.pop_queued(view).is_some() {}
        self.inbox.remove(&view);
        self.views.remove(&view);
        self.request_views.retain(|_, v| *v != view);
        self.task_views.retain(|_, v| *v != view);
    }

    pub(crate) fn cancel(&mut self, task: TaskId) -> Result<(), KernelError> {
        self.handle.cancel(task)
    }

    pub(crate) fn ping(&mut self, nonce: u64) -> Result<(), KernelError> {
        self.handle.ping(nonce)
    }

    pub(crate) fn try_exit_status(
        &mut self,
    ) -> Result<Option<std::process::ExitStatus>, KernelError> {
        self.handle.try_exit_status()
    }
}

struct SpareState {
    spares: VecDeque<RendererHandle>,
    to_shutdown: Vec<RendererHandle>,
    target: usize,
    spawning: usize,
    stopping: bool,
    trimmed: u64,
}

/// Asynchronous global spare pool warmed off the UI thread.
struct AsyncSparePool {
    state: Arc<(Mutex<SpareState>, Condvar)>,
    backend: PoolBackend,
    offer: (u16, u16),
    next_process_id: u64,
    next_capability_seed: u64,
    worker: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for AsyncSparePool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self.state.0.lock().map_or(0, |s| s.spares.len());
        f.debug_struct("AsyncSparePool")
            .field("idle_spares", &count)
            .finish_non_exhaustive()
    }
}

impl AsyncSparePool {
    fn start(backend: PoolBackend, target: usize) -> Self {
        let offer = (PROTOCOL_MIN_VERSION, PROTOCOL_MAX_VERSION);
        let state = Arc::new((
            Mutex::new(SpareState {
                spares: VecDeque::new(),
                to_shutdown: Vec::new(),
                target,
                spawning: 0,
                stopping: false,
                trimmed: 0,
            }),
            Condvar::new(),
        ));
        let worker_state = Arc::clone(&state);
        let worker_backend = backend.clone();
        let worker = thread::Builder::new()
            .name("ae-kernel-spare-pool".to_owned())
            .stack_size(stack::PAGE_THREAD_BYTES)
            .spawn(move || {
                stack::declare_thread(stack::PAGE_THREAD_BYTES);
                spare_worker_loop(&worker_state, worker_backend, offer);
            })
            .ok();
        Self {
            state,
            backend,
            offer,
            next_process_id: 100_000,
            next_capability_seed: 0x2000_0001,
            worker,
        }
    }

    fn take_spare(&mut self) -> Option<RendererHandle> {
        let Ok(mut guard) = self.state.0.lock() else {
            return None;
        };
        let spare = guard.spares.pop_front();
        self.state.1.notify_one();
        spare
    }

    fn spawn_sync(&mut self) -> Result<RendererHandle, KernelError> {
        let mut pool = RendererPool::from_backend(self.backend.clone(), self.offer);
        pool.set_counters(self.next_process_id, self.next_capability_seed);
        let handle = pool.spawn_verified_renderer()?;
        self.next_process_id = pool.next_process_id();
        self.next_capability_seed = pool.next_capability_seed();
        Ok(handle)
    }

    fn mint_capability_token(&mut self) -> ae_base::CapabilityToken {
        let mut pool = RendererPool::from_backend(self.backend.clone(), self.offer);
        pool.set_counters(self.next_process_id, self.next_capability_seed);
        let token = pool.mint_capability_token();
        self.next_capability_seed = pool.next_capability_seed();
        token
    }

    fn set_target(&self, target: usize) -> usize {
        let Ok(mut guard) = self.state.0.lock() else {
            return 0;
        };
        guard.target = target;
        let mut trimmed = 0_usize;
        while guard.spares.len() > target {
            if let Some(excess) = guard.spares.pop_back() {
                guard.to_shutdown.push(excess);
                trimmed = trimmed.saturating_add(1);
                guard.trimmed = guard.trimmed.saturating_add(1);
            }
        }
        self.state.1.notify_one();
        trimmed
    }

    fn idle_len(&self) -> usize {
        self.state.0.lock().map_or(0, |s| s.spares.len())
    }

    fn wait_for_spare(&self, timeout: Duration) -> bool {
        let started = Instant::now();
        let Ok(mut guard) = self.state.0.lock() else {
            return false;
        };
        while guard.spares.is_empty() && !guard.stopping {
            let Some(remaining) = timeout.checked_sub(started.elapsed()) else {
                return false;
            };
            if remaining.is_zero() {
                return false;
            }
            let Ok((next, _)) = self.state.1.wait_timeout(guard, remaining) else {
                return false;
            };
            guard = next;
        }
        !guard.spares.is_empty()
    }
}

impl Drop for AsyncSparePool {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.state.0.lock() {
            guard.stopping = true;
            let remaining: Vec<RendererHandle> = guard.spares.drain(..).collect();
            guard.to_shutdown.extend(remaining);
            self.state.1.notify_all();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn spare_worker_loop(
    shared: &Arc<(Mutex<SpareState>, Condvar)>,
    backend: PoolBackend,
    offer: (u16, u16),
) {
    let mut pool = RendererPool::from_backend(backend, offer);
    loop {
        let (pending_shutdown, should_spawn, stopping) = {
            let Ok(mut guard) = shared.0.lock() else {
                return;
            };
            loop {
                if !guard.to_shutdown.is_empty() {
                    let batch = std::mem::take(&mut guard.to_shutdown);
                    break (batch, false, guard.stopping);
                }
                if guard.stopping {
                    break (Vec::new(), false, true);
                }
                if guard.spares.len().saturating_add(guard.spawning) < guard.target {
                    guard.spawning = guard.spawning.saturating_add(1);
                    break (Vec::new(), true, false);
                }
                let Ok(next) = shared.1.wait(guard) else {
                    return;
                };
                guard = next;
            }
        };
        for handle in pending_shutdown {
            let _ = handle.shutdown();
        }
        if stopping && !should_spawn {
            return;
        }
        if should_spawn {
            let spawned = pool.spawn_verified_renderer();
            let Ok(mut guard) = shared.0.lock() else {
                if let Ok(handle) = spawned {
                    let _ = handle.shutdown();
                }
                return;
            };
            guard.spawning = guard.spawning.saturating_sub(1);
            match spawned {
                Ok(handle) if !guard.stopping && guard.spares.len() < guard.target => {
                    guard.spares.push_back(handle);
                }
                Ok(handle) => {
                    guard.to_shutdown.push(handle);
                }
                Err(_) => {
                    // Back off briefly if spawning fails transiently.
                    drop(guard);
                    thread::sleep(Duration::from_millis(25));
                }
            }
            shared.1.notify_all();
        }
    }
}

#[derive(Debug)]
struct KernelFrameEntry {
    tab: TabId,
    process: ProcessId,
    view: Option<ViewId>,
    #[allow(dead_code)]
    cluster: AgentClusterKey,
}

#[derive(Debug)]
struct KernelTabEntry {
    id: TabId,
    partition: StoragePartitionId,
    root_frame: FrameId,
    url: String,
    title: String,
    saved_html: Option<String>,
    last_active: Instant,
    discarded: bool,
    pinned: bool,
    frames: Vec<FrameId>,
}

/// One browser-wide kernel shared across all tabs and windows.
#[derive(Debug)]
pub struct BrowserKernel {
    process_map: HashMap<AgentClusterKey, ProcessId>,
    frame_tree: HashMap<FrameId, KernelFrameEntry>,
    tabs: HashMap<TabId, KernelTabEntry>,
    handles: HashMap<ProcessId, Arc<Mutex<SharedRenderer>>>,
    services: KernelServices,
    spare_pool: AsyncSparePool,
    /// The profile's `IndexedDB` server, shared by every renderer.
    databases: Arc<DatabaseBroker>,
    /// What the embedder keeps once per storage partition, by type.
    partition_services: HashMap<(StoragePartitionId, TypeId), Arc<dyn Any + Send + Sync>>,
}

impl Drop for BrowserKernel {
    fn drop(&mut self) {
        // The profile is free for the next browser as soon as this one is gone.
        self.databases.close();
    }
}

impl BrowserKernel {
    /// Creates a browser-wide kernel spawning OS-sandboxed `renderer_binary` children.
    #[must_use]
    pub fn new(renderer_binary: PathBuf) -> Self {
        Self::from_backend(
            PoolBackend::SandboxedBinary(renderer_binary),
            SparePolicy::default(),
        )
    }

    /// Creates a browser-wide kernel backed by in-process Unix-socket IPC workers.
    #[must_use]
    pub fn in_process_ipc() -> Self {
        Self::from_backend(PoolBackend::SocketWorker, SparePolicy::default())
    }

    fn from_backend(backend: PoolBackend, spare_policy: SparePolicy) -> Self {
        let target = spare_policy.target_for(MemoryPressure::Normal);
        Self {
            process_map: HashMap::new(),
            frame_tree: HashMap::new(),
            tabs: HashMap::new(),
            handles: HashMap::new(),
            services: KernelServices::new(spare_policy),
            spare_pool: AsyncSparePool::start(backend, target),
            databases: DatabaseBroker::in_memory(),
            partition_services: HashMap::new(),
        }
    }

    /// Bounds what one renderer's pages can make the database server hold, for
    /// the databases this process keeps in memory. A profile's storage process
    /// applies the defaults.
    pub fn limit_databases(&mut self, limits: IdbLimits) {
        self.databases.limit(limits);
    }

    /// Keeps the databases of every renderer assigned from now on under
    /// `profile_dir`, in a sandboxed storage process. Call it before the first
    /// tab opens.
    ///
    /// # Errors
    /// Returns [`KernelError`] when the storage process cannot start.
    pub fn use_profile(
        &mut self,
        storage_binary: &Path,
        profile_dir: &Path,
        total_quota: u64,
        bottle_quota: u64,
    ) -> Result<(), KernelError> {
        self.databases =
            DatabaseBroker::persistent(storage_binary, profile_dir, total_quota, bottle_quota)?;
        Ok(())
    }

    /// The embedder's `T` for `partition`, made by `create` the first time it is
    /// asked for and kept as long as this kernel. Every tab of the partition
    /// shares it, as the tabs of a profile share a network stack.
    ///
    /// # Errors
    /// Returns what `create` returns.
    pub fn partition_service<T: Any + Send + Sync, E>(
        &mut self,
        partition: StoragePartitionId,
        create: impl FnOnce() -> Result<T, E>,
    ) -> Result<Arc<T>, E> {
        let key = (partition, TypeId::of::<T>());
        let kept = self.partition_services.get(&key).cloned();
        if let Some(service) = kept.and_then(|service| service.downcast::<T>().ok()) {
            return Ok(service);
        }
        let service = Arc::new(create()?);
        self.partition_services.insert(key, service.clone());
        Ok(service)
    }

    /// Applies a new spare-pool sizing policy and trims excess idle spares off-thread.
    pub fn set_spare_policy(&mut self, policy: SparePolicy) -> usize {
        self.services.spare_policy = policy;
        let target = policy.target_for(self.services.memory_pressure);
        let trimmed = self.spare_pool.set_target(target);
        self.services.stats.spares_trimmed = self
            .services
            .stats
            .spares_trimmed
            .saturating_add(trimmed as u64);
        trimmed
    }

    /// Updates the memory pressure level, trimming spares immediately when pressured.
    pub fn set_memory_pressure(&mut self, pressure: MemoryPressure) -> usize {
        self.services.memory_pressure = pressure;
        let target = self.services.spare_policy.target_for(pressure);
        let trimmed = self.spare_pool.set_target(target);
        self.services.stats.spares_trimmed = self
            .services
            .stats
            .spares_trimmed
            .saturating_add(trimmed as u64);
        trimmed
    }

    /// Waits up to `timeout` for the async spare pool to finish warming one spare.
    #[must_use]
    pub fn wait_for_spare(&self, timeout: Duration) -> bool {
        self.spare_pool.wait_for_spare(timeout)
    }

    /// Snapshot of live renderer count, spare pool, reuse, and discard stats.
    #[must_use]
    pub fn stats(&self) -> BrowserKernelStats {
        let mut stats = self.services.stats;
        stats.live_renderers = self.handles.len();
        stats.idle_spares = self.spare_pool.idle_len();
        stats.tabs = self.tabs.len();
        stats.discarded_tabs = self.tabs.values().filter(|t| t.discarded).count();
        stats
    }

    /// Shared services reference (partitions, counters, policy).
    #[must_use]
    pub const fn services(&self) -> &KernelServices {
        &self.services
    }

    /// Mutable shared services reference.
    #[must_use]
    pub const fn services_mut(&mut self) -> &mut KernelServices {
        &mut self.services
    }

    /// Allocates a globally unique view id across all tabs sharing this kernel.
    pub fn alloc_view(&mut self) -> Option<ViewId> {
        self.services.alloc_view()
    }

    /// Allocates a globally unique navigation id across all tabs sharing this kernel.
    pub fn alloc_nav(&mut self) -> NavId {
        self.services.alloc_nav()
    }

    /// Allocates a globally unique task id across all tabs sharing this kernel.
    pub fn alloc_task(&mut self) -> Option<TaskId> {
        self.services.alloc_task()
    }

    /// Acquires the renderer for `key`, reusing an existing process or taking a
    /// pre-warmed spare without blocking on a spawn whenever possible.
    ///
    /// # Errors
    /// Returns [`KernelError`] if site assignment or fallback spawning fails.
    pub(crate) fn acquire_for_cluster(
        &mut self,
        key: &AgentClusterKey,
    ) -> Result<(ProcessId, Arc<Mutex<SharedRenderer>>), KernelError> {
        if let Some(&pid) = self.process_map.get(key)
            && let Some(shared) = self.handles.get(&pid)
            // A process that has exited serves nobody, whoever still holds it.
            && !shared
                .lock()
                .is_ok_and(|mut shared| matches!(shared.try_exit_status(), Ok(Some(_))))
        {
            self.services.stats.site_reuses = self.services.stats.site_reuses.saturating_add(1);
            return Ok((pid, Arc::clone(shared)));
        }
        let site = key.lock_site()?;
        let partition = key.partition();
        let mut handle = if let Some(spare) = self.spare_pool.take_spare() {
            self.services.stats.spare_hits = self.services.stats.spare_hits.saturating_add(1);
            spare
        } else {
            self.services.stats.sync_spawns = self.services.stats.sync_spawns.saturating_add(1);
            self.spare_pool.spawn_sync()?
        };
        let token = self.spare_pool.mint_capability_token();
        handle.assign_site_with_databases(partition, site, token, &self.databases)?;
        let pid = handle.process_id();
        let shared = Arc::new(Mutex::new(SharedRenderer::new(handle)));
        self.handles.insert(pid, Arc::clone(&shared));
        self.process_map.insert(key.clone(), pid);
        Ok((pid, shared))
    }

    /// Registers a new tab and binds its root frame to `(partition, site)` -> `ProcessId`.
    ///
    /// # Errors
    /// Returns [`KernelError`] if `url` is invalid or process assignment fails.
    pub fn open_tab(
        &mut self,
        partition: StoragePartitionId,
        url: &str,
        mode: IsolationMode,
        now: Instant,
    ) -> Result<TabRegistration, KernelError> {
        let parsed = Url::parse(url)?;
        let cluster = AgentClusterKey::from_url(partition, &parsed, mode)?;
        let (process_id, handle) = self.acquire_for_cluster(&cluster)?;
        let tab_id = TabId(self.services.next_tab.max(1));
        self.services.next_tab = self.services.next_tab.saturating_add(1);
        let root_frame = self.services.alloc_frame();
        let view_id = self.services.alloc_view().ok_or(KernelError::MissingView)?;
        if let Ok(mut guard) = handle.lock() {
            guard.ref_count = guard.ref_count.saturating_add(1);
        }
        self.frame_tree.insert(
            root_frame,
            KernelFrameEntry {
                tab: tab_id,
                process: process_id,
                view: Some(view_id),
                cluster: cluster.clone(),
            },
        );
        self.tabs.insert(
            tab_id,
            KernelTabEntry {
                id: tab_id,
                partition,
                root_frame,
                url: url.to_owned(),
                title: String::new(),
                saved_html: None,
                last_active: now,
                discarded: false,
                pinned: false,
                frames: vec![root_frame],
            },
        );
        Ok(TabRegistration {
            tab_id,
            root_frame,
            view_id,
            process_id,
            handle,
            cluster,
        })
    }

    /// Replaces a crashed shared renderer using the kernel's own pool and updates
    /// `process_map` and `handles` so subsequent operations route to the replacement.
    ///
    /// # Errors
    /// Returns [`KernelError`] when the replacement fails to spawn or answer ping.
    pub(crate) fn restart_process(
        &mut self,
        crashed_pid: ProcessId,
        primary: &AgentClusterKey,
        ping_nonce: u64,
    ) -> Result<(ProcessId, Arc<Mutex<SharedRenderer>>), KernelError> {
        let site = primary.lock_site()?;
        let partition = primary.partition();
        let keys: Vec<AgentClusterKey> = self
            .process_map
            .iter()
            .filter(|&(_, &pid)| pid == crashed_pid)
            .map(|(k, _)| k.clone())
            .collect();
        let old = self.handles.remove(&crashed_pid);
        drop(old);
        let mut handle = if let Some(spare) = self.spare_pool.take_spare() {
            self.services.stats.spare_hits = self.services.stats.spare_hits.saturating_add(1);
            spare
        } else {
            self.services.stats.sync_spawns = self.services.stats.sync_spawns.saturating_add(1);
            self.spare_pool.spawn_sync()?
        };
        let token = self.spare_pool.mint_capability_token();
        handle.assign_site_with_databases(partition, site, token, &self.databases)?;
        let new_pid = handle.process_id();
        if new_pid == crashed_pid {
            let _ = handle.shutdown();
            return Err(KernelError::ProtocolViolation(
                "restarted renderer reused crashed process id",
            ));
        }
        handle.ping(ping_nonce)?;
        let shared = Arc::new(Mutex::new(SharedRenderer::new(handle)));
        for key in keys {
            self.process_map.insert(key, new_pid);
        }
        if !self.process_map.contains_key(primary) {
            self.process_map.insert(primary.clone(), new_pid);
        }
        self.handles.insert(new_pid, Arc::clone(&shared));
        for entry in self.frame_tree.values_mut() {
            if entry.process == crashed_pid {
                entry.process = new_pid;
                if let Ok(mut guard) = shared.lock() {
                    guard.ref_count = guard.ref_count.saturating_add(1);
                }
            }
        }
        Ok((new_pid, shared))
    }

    /// Updates the latest active `ViewId` tracked for `frame` so closing the tab
    /// destroys the live document view rather than an older superseded one.
    pub(crate) fn set_frame_view(&mut self, frame: FrameId, view: Option<ViewId>) {
        if let Some(entry) = self.frame_tree.get_mut(&frame) {
            entry.view = view;
        }
    }

    /// Tracks an additional frame inside `tab` sharing `process_id`.
    pub(crate) fn attach_frame(
        &mut self,
        tab: TabId,
        frame: FrameId,
        view: Option<ViewId>,
        process_id: ProcessId,
        cluster: AgentClusterKey,
    ) {
        if let Some(shared) = self.handles.get(&process_id)
            && let Ok(mut guard) = shared.lock()
        {
            guard.ref_count = guard.ref_count.saturating_add(1);
        }
        self.frame_tree.insert(
            frame,
            KernelFrameEntry {
                tab,
                process: process_id,
                view,
                cluster,
            },
        );
        if let Some(entry) = self.tabs.get_mut(&tab)
            && !entry.frames.contains(&frame)
        {
            entry.frames.push(frame);
        }
    }

    /// Releases one frame, shutting down its renderer only when zero frames still reference it.
    pub(crate) fn release_frame(&mut self, frame: FrameId) {
        let Some(entry) = self.frame_tree.remove(&frame) else {
            return;
        };
        if let Some(tab) = self.tabs.get_mut(&entry.tab) {
            tab.frames.retain(|f| *f != frame);
        }
        let should_shutdown = if let Some(shared) = self.handles.get(&entry.process)
            && let Ok(mut guard) = shared.lock()
        {
            if let Some(view) = entry.view {
                let _ = guard.close_view(view);
            }
            guard.ref_count = guard.ref_count.saturating_sub(1);
            guard.ref_count == 0
        } else {
            false
        };
        if should_shutdown {
            self.process_map.retain(|_, pid| *pid != entry.process);
            if let Some(shared) = self.handles.remove(&entry.process)
                && let Ok(shared) = Arc::try_unwrap(shared)
                && let Ok(renderer) = shared.into_inner()
            {
                let _ = renderer.handle.shutdown();
            }
        }
    }

    /// Closes `tab`, releasing all of its views and any idle renderer processes.
    pub fn close_tab(&mut self, tab: TabId) {
        let Some(entry) = self.tabs.remove(&tab) else {
            return;
        };
        for frame in entry.frames {
            self.release_frame(frame);
        }
    }

    /// Updates `tab`'s last-active timestamp.
    pub fn mark_tab_active(&mut self, tab: TabId, now: Instant) {
        if let Some(entry) = self.tabs.get_mut(&tab) {
            entry.last_active = now;
        }
    }

    /// Marks `tab` pinned or unpinned (pinned tabs are skipped by automatic discard).
    pub fn set_tab_pinned(&mut self, tab: TabId, pinned: bool) {
        if let Some(entry) = self.tabs.get_mut(&tab) {
            entry.pinned = pinned;
        }
    }

    /// Discards `tab`'s live renderer view(s) while retaining URL, title, and HTML
    /// snapshot for fast restoration on switch-back.
    ///
    /// # Errors
    /// Returns [`KernelError::MissingView`] when `tab` is unknown.
    pub fn discard_tab(
        &mut self,
        tab: TabId,
        saved_title: String,
        saved_html: Option<String>,
    ) -> Result<bool, KernelError> {
        let Some(entry) = self.tabs.get_mut(&tab) else {
            return Err(KernelError::MissingView);
        };
        if entry.discarded {
            return Ok(false);
        }
        entry.title = saved_title;
        entry.saved_html = saved_html;
        entry.discarded = true;
        let frames = std::mem::take(&mut entry.frames);
        for frame in frames {
            self.release_frame(frame);
        }
        self.services.stats.discards = self.services.stats.discards.saturating_add(1);
        Ok(true)
    }

    /// Discards up to `max_discard` least-recently-used non-active, non-pinned tabs
    /// idle for at least `min_idle`.
    pub fn discard_lru_tabs(
        &mut self,
        active_tab: TabId,
        max_discard: usize,
        min_idle: Duration,
        now: Instant,
    ) -> Vec<TabId> {
        let mut candidates: Vec<(Instant, TabId)> = self
            .tabs
            .values()
            .filter(|tab| {
                tab.id != active_tab
                    && !tab.pinned
                    && !tab.discarded
                    && now.saturating_duration_since(tab.last_active) >= min_idle
            })
            .map(|tab| (tab.last_active, tab.id))
            .collect();
        candidates.sort_by_key(|(last_active, _)| *last_active);
        let mut discarded = Vec::new();
        for (_, tab_id) in candidates.into_iter().take(max_discard) {
            let title = self
                .tabs
                .get(&tab_id)
                .map_or_else(String::new, |t| t.title.clone());
            let html = self.tabs.get(&tab_id).and_then(|t| t.saved_html.clone());
            if matches!(self.discard_tab(tab_id, title, html), Ok(true)) {
                discarded.push(tab_id);
            }
        }
        discarded
    }

    /// Restores a previously discarded tab onto its `(partition, site)` process.
    ///
    /// # Errors
    /// Returns [`KernelError`] if the tab is unknown or process acquisition fails.
    pub fn restore_tab(
        &mut self,
        tab: TabId,
        mode: IsolationMode,
        now: Instant,
    ) -> Result<ProcessId, KernelError> {
        let Some((partition, url, root_frame)) = self
            .tabs
            .get(&tab)
            .map(|entry| (entry.partition, entry.url.clone(), entry.root_frame))
        else {
            return Err(KernelError::MissingView);
        };
        let parsed = Url::parse(&url)?;
        let cluster = AgentClusterKey::from_url(partition, &parsed, mode)?;
        let (process_id, _handle) = self.acquire_for_cluster(&cluster)?;
        let view_id = self.services.alloc_view();
        self.attach_frame(tab, root_frame, view_id, process_id, cluster);
        if let Some(entry) = self.tabs.get_mut(&tab) {
            entry.discarded = false;
            entry.last_active = now;
        }
        Ok(process_id)
    }

    /// Metadata snapshot for `tab`.
    #[must_use]
    pub fn tab_info(&self, tab: TabId) -> Option<TabInfo> {
        self.tabs.get(&tab).map(|entry| TabInfo {
            id: entry.id,
            partition: entry.partition,
            root_frame: entry.root_frame,
            url: entry.url.clone(),
            title: entry.title.clone(),
            discarded: entry.discarded,
            pinned: entry.pinned,
        })
    }

    /// Process currently mapped to `key`, if live.
    #[must_use]
    pub fn process_for_cluster(&self, key: &AgentClusterKey) -> Option<ProcessId> {
        self.process_map.get(key).copied()
    }

    /// Shuts down all live renderers and stops the async spare pool.
    pub fn shutdown(mut self) {
        self.tabs.clear();
        self.frame_tree.clear();
        self.process_map.clear();
        for (_, shared) in self.handles.drain() {
            if let Ok(shared) = Arc::try_unwrap(shared)
                && let Ok(renderer) = shared.into_inner()
            {
                let _ = renderer.handle.shutdown();
            }
        }
    }

    #[cfg(test)]
    fn with_spare_policy_test(mut self, policy: SparePolicy) -> Self {
        let _ = self.set_spare_policy(policy);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::IsolatedSession;
    use crate::trace::Trace;

    #[test]
    fn twenty_tabs_on_five_sites_share_five_renderers_and_reuse_without_sync_spawn()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut kernel = BrowserKernel::in_process_ipc().with_spare_policy_test(SparePolicy {
            normal_spares: 1,
            moderate_spares: 0,
            critical_spares: 0,
        });
        assert!(kernel.wait_for_spare(Duration::from_secs(5)));

        let partition = StoragePartitionId::new(1);
        let sites = [
            "https://alpha.example/",
            "https://beta.example/",
            "https://gamma.example/",
            "https://delta.example/",
            "https://epsilon.example/",
        ];
        let mut opened = Vec::new();
        let now = Instant::now();
        for idx in 0..20_usize {
            let url = format!("{}page-{idx}", sites[idx % sites.len()]);
            if idx < sites.len() {
                let _ = kernel.wait_for_spare(Duration::from_secs(5));
            }
            let reg = kernel.open_tab(partition, &url, IsolationMode::Site, now)?;
            opened.push(reg.tab_id);
        }

        let stats = kernel.stats();
        assert_eq!(stats.tabs, 20);
        assert_eq!(
            stats.live_renderers, 5,
            "20 tabs on 5 sites must share exactly 5 renderer processes"
        );
        assert!(stats.idle_spares <= 1);
        assert_eq!(stats.site_reuses, 15);
        assert_eq!(
            stats.sync_spawns, 0,
            "pre-warmed spare pool + site reuse must perform zero synchronous spawns"
        );

        // Memory pressure trims spares immediately.
        assert!(kernel.wait_for_spare(Duration::from_secs(5)));
        let trimmed = kernel.set_memory_pressure(MemoryPressure::Moderate);
        assert_eq!(trimmed, 1);
        assert_eq!(kernel.stats().idle_spares, 0);

        // LRU discard skips active & pinned tabs and frees idle site renderers.
        kernel.set_tab_pinned(opened[0], true);
        let active = opened[1];
        let discarded =
            kernel.discard_lru_tabs(active, 10, Duration::ZERO, now + Duration::from_secs(1));
        assert!(!discarded.contains(&opened[0]));
        assert!(!discarded.contains(&active));
        assert_eq!(discarded.len(), 10);
        assert_eq!(kernel.stats().discarded_tabs, 10);

        // Closing one tab sharing a site leaves the remaining tab's renderer alive.
        let pid_before = kernel.stats().live_renderers;
        kernel.close_tab(opened[0]);
        assert!(kernel.stats().live_renderers <= pid_before);

        // Restoring a discarded tab reattaches cleanly to its site process.
        let restore_target = discarded[0];
        let _ = kernel.restore_tab(
            restore_target,
            IsolationMode::Site,
            now + Duration::from_secs(2),
        )?;
        assert!(
            !kernel
                .tab_info(restore_target)
                .ok_or("missing tab")?
                .discarded
        );

        kernel.shutdown();
        Ok(())
    }

    #[test]
    fn shared_sessions_demux_replies_and_closing_one_keeps_peer_alive()
    -> Result<(), Box<dyn std::error::Error>> {
        let kernel = Arc::new(Mutex::new(BrowserKernel::in_process_ipc()));
        assert!(
            kernel
                .lock()
                .map_err(|_| "poisoned")?
                .wait_for_spare(Duration::from_secs(5))
        );
        let partition = StoragePartitionId::new(1);
        let mut tab_a = IsolatedSession::with_browser_kernel(
            Arc::clone(&kernel),
            partition,
            "https://shared.example/a",
            IsolationMode::Site,
        )?;
        let mut tab_b = IsolatedSession::with_browser_kernel(
            Arc::clone(&kernel),
            partition,
            "https://shared.example/b",
            IsolationMode::Site,
        )?;
        let pid_a = tab_a.root_process()?;
        let pid_b = tab_b.root_process()?;
        assert_eq!(
            pid_a, pid_b,
            "same (partition, site) tabs must share one renderer"
        );
        assert_ne!(tab_a.root_frame(), tab_b.root_frame());
        assert_ne!(tab_a.browser_tab_id(), tab_b.browser_tab_id());

        let mut trace = Trace::sink();
        let out_a = tab_a.load_in_frame(
            tab_a.root_frame(),
            "https://shared.example/a",
            "<!doctype html><p>alpha</p>",
            &mut trace,
        )?;
        let out_b = tab_b.load_in_frame(
            tab_b.root_frame(),
            "https://shared.example/b",
            "<!doctype html><p>beta</p>",
            &mut trace,
        )?;
        assert_ne!(out_a.view, out_b.view);

        // Submit overlapping loads and verify each tab receives its own view's reply.
        let req_a = tab_a.submit_load(
            tab_a.root_frame(),
            "https://shared.example/a2",
            "<!doctype html><p>alpha-2</p>",
            &mut trace,
            Instant::now(),
        )?;
        let req_b = tab_b.submit_load(
            tab_b.root_frame(),
            "https://shared.example/b2",
            "<!doctype html><p>beta-2</p>",
            &mut trace,
            Instant::now(),
        )?;
        // Poll B first so A's reply is demuxed into A's inbox (and vice versa).
        let outcome_b = tab_b.wait_for(req_b, &mut trace)?;
        let outcome_a = tab_a.wait_for(req_a, &mut trace)?;
        match (outcome_a, outcome_b) {
            (crate::session::Outcome::Load(a), crate::session::Outcome::Load(b)) => {
                assert_ne!(a.view, b.view);
                assert_ne!(a.nav, b.nav);
            }
            _ => return Err("unexpected load outcomes".into()),
        }

        // Closing tab A must leave tab B alive on the shared process.
        tab_a.shutdown()?;
        let stats_mid = kernel.lock().map_err(|_| "poisoned")?.stats();
        assert_eq!(stats_mid.tabs, 1);
        assert_eq!(stats_mid.live_renderers, 1);
        tab_b.ping_process(pid_b, 42)?;

        // Closing tab B drops the final reference and shuts down the renderer.
        tab_b.shutdown()?;
        let stats_end = kernel.lock().map_err(|_| "poisoned")?.stats();
        assert_eq!(stats_end.tabs, 0);
        assert_eq!(stats_end.live_renderers, 0);
        Ok(())
    }

    #[test]
    fn an_exited_renderer_is_not_reused_for_a_same_site_tab()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut kernel = BrowserKernel::in_process_ipc().with_spare_policy_test(SparePolicy {
            normal_spares: 0,
            moderate_spares: 0,
            critical_spares: 0,
        });
        let partition = StoragePartitionId::new(1);
        let now = Instant::now();
        let first = kernel.open_tab(
            partition,
            "https://exited.example/",
            IsolationMode::Site,
            now,
        )?;
        let first_pid = first.process_id;
        {
            let mut shared = first.handle.lock().map_err(|_| "poisoned")?;
            shared.send(&KernelToRenderer::Shutdown {
                reason: ae_ipc_schema::ShutdownReason::Clean,
            })?;
        }
        let started = Instant::now();
        loop {
            let finished = {
                let shared = first.handle.lock().map_err(|_| "poisoned")?;
                matches!(
                    &shared.handle.endpoint,
                    crate::RendererEndpoint::SocketWorker(Some(join)) if join.is_finished()
                )
            };
            if finished {
                break;
            }
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "the renderer worker did not exit"
            );
            std::thread::sleep(Duration::from_millis(5));
        }

        let second = kernel.open_tab(
            partition,
            "https://exited.example/",
            IsolationMode::Site,
            now,
        )?;
        assert_ne!(
            second.process_id, first_pid,
            "an exited renderer was reused for the same site"
        );
        assert_eq!(
            kernel.stats().site_reuses,
            0,
            "a reuse was counted for an exited renderer"
        );
        let second_alive = {
            let mut shared = second.handle.lock().map_err(|_| "poisoned")?;
            matches!(shared.try_exit_status(), Ok(None))
        };
        assert!(second_alive, "the replacement renderer had already exited");
        drop(second);
        drop(first);
        kernel.shutdown();
        Ok(())
    }
}
