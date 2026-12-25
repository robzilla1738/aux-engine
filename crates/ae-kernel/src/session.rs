//! Live site processes, OOPIF frames, and storage jars.
//!
//! A cross-site navigation mints a different sandboxed renderer than its parent.
//! The same site key reuses the renderer. Origin isolation never joins the
//! site-wide process.
//!
//! The session is also the only place that knows which child owns which frame,
//! so it is where stale frames and child deaths are turned into typed outcomes.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ae_base::{FrameId, ProcessId, StoragePartitionId};
use ae_ipc_schema::{
    DomOp, DomResult, ErrorCode, FocusStop, ImeKind, KernelToRenderer, KeyKind, NavId, PointerKind,
    TaskId, ViewId,
};
use ae_url::Url;

use crate::assign::{AgentClusterKey, IsolationError, IsolationMode};
use crate::browser::{BrowserKernel, SharedRenderer, TabId};
use crate::frame::{FocusTarget, FrameBox, FrameError, FramePoint, FrameTree, HitTarget};
use crate::inbound::InboundFrame;
use crate::partition::PartitionRegistry;
use crate::trace::{CounterKind, Trace, Val, redact_url};
use crate::view::{StaleReason, ViewBook};
use crate::{DEFAULT_REQUEST_TIMEOUT, Extent, KernelError, RendererHandle, RendererPool};

/// Result of attaching an out-of-process child frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChildFrame {
    /// New frame id.
    pub frame_id: FrameId,
    /// Process that owns the child. Different from the parent when the sites differ.
    pub process_id: ProcessId,
}

/// One frame the kernel accepted and handed to a host for presentation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavigationOutcome {
    /// Frame that produced the pixels.
    pub frame_id: FrameId,
    /// Generation the pixels belong to.
    pub view: ViewId,
    /// Navigation the pixels answer.
    pub nav: NavId,
    /// Frame sequence within `(view, nav)`.
    pub frame_seq: ae_ipc_schema::FrameSeq,
    /// Producing child.
    pub process_id: ProcessId,
    /// Real OS pid of the producing child, when the endpoint is a process.
    pub os_process_id: Option<u32>,
    /// Device pixel width.
    pub width: u32,
    /// Device pixel height.
    pub height: u32,
    /// Damage the child reported.
    pub damage: ae_ipc_schema::DamageRect,
    /// Pixel bytes handed to the host; the kernel held one copy.
    pub copies: u64,
    /// DOM mutations the page's own scripts performed in the child.
    pub dom_mutations: u32,
    /// Script failures the child recorded.
    pub script_errors: u16,
    /// Load-through-first-frame microseconds, measured in the child.
    pub child_elapsed_us: u64,
    /// Pixels.
    pub pixels: Vec<u8>,
}

/// Opaque handle for one submitted request; never reused.
///
/// `Default` is the never-issued id `0`, used where an outcome is not tied to a
/// request (a poll transport failure).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RequestId(u64);

impl RequestId {
    /// Raw value.
    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// What one document needs to load subresources.
#[derive(Debug)]
pub struct DocumentLoader {
    /// Renderer end of an endpoint the caller already bound to the document's
    /// origin and partition.
    pub endpoint: std::os::fd::OwnedFd,
    /// The document's `Content-Security-Policy` response headers, joined with
    /// commas.
    pub policy: String,
}

/// What a request was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Load,
    Scroll,
    Resize,
    Tick,
    Eval,
    HitTest,
    Focusables,
    Text,
    Accessibility,
    Dom,
    Pointer,
    Key,
    Ime,
}

impl Kind {
    const fn paints(self) -> bool {
        matches!(
            self,
            Self::Load
                | Self::Scroll
                | Self::Resize
                | Self::Tick
                | Self::Eval
                | Self::Pointer
                | Self::Key
                | Self::Ime
        )
    }
}

/// One request in flight.
#[derive(Debug)]
struct Pending {
    id: RequestId,
    frame: FrameId,
    view: ViewId,
    nav: NavId,
    kind: Kind,
    task: Option<TaskId>,
    since: Instant,
}

/// Default age after which an unanswered request marks its frame unresponsive.
pub const DEFAULT_HANG_THRESHOLD: Duration = Duration::from_secs(2);

/// Default deadline for pointer, key, and IME input acknowledgements.
pub const DEFAULT_INPUT_ACK_TIMEOUT: Duration = Duration::from_secs(2);

/// A request whose outcome is known.
#[derive(Debug)]
pub struct Settled {
    /// Id of the request.
    pub id: RequestId,
    /// Frame it was issued for.
    pub frame: FrameId,
    /// Its outcome, or why it did not produce one.
    pub result: Result<Outcome, KernelError>,
}

/// What a request produced.
#[derive(Debug)]
pub enum Outcome {
    /// A document finished loading.
    Load(NavigationOutcome),
    /// A tick ran; the frame, if any.
    Tick(TickOutcome),
    /// A scroll or resize frame.
    Scroll(NavigationOutcome),
    /// An expression evaluated.
    Eval(EvalOutcome),
    /// A hit test answered.
    Hit(HitTargetInfo),
    /// Focus stops.
    Focusables(Vec<FocusStop>),
    /// Rendered text.
    Text(String),
    /// Flattened accessible nodes with bounds.
    A11y(Vec<ae_ipc_schema::A11yNode>),
    /// A typed child document operation answered.
    Dom(DomResult),
    /// An input was handled.
    Input(InputOutcome),
    /// The host cancelled it.
    Cancelled,
}

/// One hit-test answer from a child.
#[derive(Debug, Clone, PartialEq)]
pub struct HitTargetInfo {
    /// Whether anything was under the point.
    pub found: bool,
    /// Element tag name, empty when `found` is false.
    pub tag: String,
    /// Element id, when it has one.
    pub dom_id: String,
    /// Child-owned element handle, zero when no element was resolved.
    pub handle: u64,
    /// Nearest `href`, when the hit is inside a link.
    pub href: String,
    /// Border box in CSS pixels: left, top, width, height.
    pub bounds: (f32, f32, f32, f32),
}

/// Result of a child tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TickOutcome {
    /// DOM mutations the tick's callbacks performed.
    pub dom_mutations: u32,
    /// Frame produced because the document changed, if any.
    pub frame: Option<NavigationOutcome>,
    /// Whether any JavaScript timer or animation-frame callback ran.
    pub callbacks_ran: bool,
    /// Whether DOM-tracked transitions or pending animation events remain.
    pub active_dom_animations: bool,
}

/// Result of an expression evaluated inside a child.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvalOutcome {
    /// The expression's string value.
    pub value: String,
    /// DOM mutations the evaluation performed.
    pub dom_mutations: u32,
    /// Frame the child produced because the document changed.
    pub frame: Option<NavigationOutcome>,
}

/// Result of an input dispatched into a child.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputOutcome {
    /// Whether observable document state changed.
    pub changed: bool,
    /// Whether the event's default action may proceed.
    pub allowed: bool,
    /// Whether the hovered element changed.
    pub hover_changed: bool,
    /// Frame the child produced because the document changed.
    pub frame: Option<NavigationOutcome>,
}

/// A child death observed by the kernel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChildExit {
    /// Frame the dead child owned.
    pub frame_id: FrameId,
    /// Process that died.
    pub process_id: ProcessId,
    /// OS pid, when it was a real process.
    pub os_process_id: Option<u32>,
    /// Exit code, when the platform reported one.
    pub code: Option<i32>,
}

/// Either a session-owned renderer handle or one shared across tabs via [`BrowserKernel`].
#[derive(Debug)]
enum ProcHandle {
    Owned(Box<RendererHandle>),
    Shared(Arc<Mutex<SharedRenderer>>),
}

impl ProcHandle {
    fn os_process_id(&self) -> Option<u32> {
        match self {
            Self::Owned(handle) => handle.os_process_id(),
            Self::Shared(shared) => shared.lock().ok().and_then(|guard| guard.os_process_id()),
        }
    }

    fn send(&mut self, msg: &KernelToRenderer) -> Result<(), KernelError> {
        match self {
            Self::Owned(handle) => handle.send(msg),
            Self::Shared(shared) => shared
                .lock()
                .map_err(|_| KernelError::ProtocolViolation("shared renderer lock poisoned"))?
                .send(msg),
        }
    }

    /// See [`RendererHandle::bind_document`].
    fn bind_document(&self, view: ViewId, url: &str, top_url: &str) {
        match self {
            Self::Owned(handle) => handle.bind_document(view, url, top_url),
            Self::Shared(shared) => {
                if let Ok(guard) = shared.lock() {
                    guard.bind_document(view, url, top_url);
                }
            }
        }
    }

    /// Delivers a host-brokered `AEFB` font bundle over read-only sealed SHM (`R03`).
    fn attach_font_bundle(&mut self, bundle: &[u8]) -> Result<(), KernelError> {
        match self {
            Self::Owned(handle) => handle.attach_font_bundle(bundle),
            Self::Shared(shared) => shared
                .lock()
                .map_err(|_| KernelError::ProtocolViolation("shared renderer lock poisoned"))?
                .attach_font_bundle(bundle),
        }
    }

    /// Hands `view`'s next document its loader endpoint.
    fn attach_loader(&mut self, view: ViewId, loader: &DocumentLoader) -> Result<(), KernelError> {
        match self {
            Self::Owned(handle) => handle.attach_loader(view, loader),
            Self::Shared(shared) => shared
                .lock()
                .map_err(|_| KernelError::ProtocolViolation("shared renderer lock poisoned"))?
                .attach_loader(view, loader),
        }
    }

    /// Sends `LoadDocument` inline or over read-only sealed SHM when the
    /// markup exceeds the inline message bound (`R03`).
    #[allow(clippy::too_many_arguments)]
    fn send_load_document(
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
        match self {
            Self::Owned(handle) => handle.send_load_document(
                view,
                nav,
                task,
                request,
                url,
                html,
                scroll_x,
                scroll_y,
                first_frame,
            ),
            Self::Shared(shared) => shared
                .lock()
                .map_err(|_| KernelError::ProtocolViolation("shared renderer lock poisoned"))?
                .send_load_document(
                    view,
                    nav,
                    task,
                    request,
                    url,
                    html,
                    scroll_x,
                    scroll_y,
                    first_frame,
                ),
        }
    }

    fn try_take_for_view(
        &mut self,
        view: ViewId,
    ) -> Result<Option<ae_ipc_schema::RendererToKernel>, KernelError> {
        match self {
            Self::Owned(handle) => handle.try_take(),
            Self::Shared(shared) => shared
                .lock()
                .map_err(|_| KernelError::ProtocolViolation("shared renderer lock poisoned"))?
                .try_take_for_view(view),
        }
    }

    fn take_within_for_view(
        &mut self,
        view: ViewId,
        deadline: Duration,
    ) -> Result<Option<ae_ipc_schema::RendererToKernel>, KernelError> {
        match self {
            Self::Owned(handle) => Ok(handle.take_within(deadline)?.map(|(message, _)| message)),
            Self::Shared(shared) => shared
                .lock()
                .map_err(|_| KernelError::ProtocolViolation("shared renderer lock poisoned"))?
                .take_within_for_view(view, deadline),
        }
    }

    fn read_following_frame(
        &mut self,
        view: ViewId,
        nav: NavId,
        deadline: Duration,
    ) -> Result<InboundFrame, KernelError> {
        match self {
            Self::Owned(handle) => handle.read_following_frame(view, nav, deadline),
            Self::Shared(shared) => shared
                .lock()
                .map_err(|_| KernelError::ProtocolViolation("shared renderer lock poisoned"))?
                .read_following_frame(view, nav, deadline),
        }
    }

    fn complete_frame(
        &mut self,
        view: ViewId,
        nav: NavId,
        start: &ae_ipc_schema::RendererToKernel,
        deadline: Duration,
    ) -> Result<InboundFrame, KernelError> {
        match self {
            Self::Owned(handle) => handle.complete_frame(view, nav, start, deadline),
            Self::Shared(shared) => shared
                .lock()
                .map_err(|_| KernelError::ProtocolViolation("shared renderer lock poisoned"))?
                .complete_frame(view, nav, start, deadline),
        }
    }

    fn attach_ring(
        &mut self,
        view: ViewId,
        width: u32,
        height: u32,
        deadline: Duration,
    ) -> Result<bool, KernelError> {
        match self {
            Self::Owned(handle) => handle.attach_ring(view, width, height, deadline),
            Self::Shared(shared) => shared
                .lock()
                .map_err(|_| KernelError::ProtocolViolation("shared renderer lock poisoned"))?
                .attach_ring(view, width, height, deadline),
        }
    }

    fn destroy_view(&mut self, view: ViewId) -> Result<(), KernelError> {
        match self {
            Self::Owned(handle) => handle.destroy_view(view),
            Self::Shared(shared) => shared
                .lock()
                .map_err(|_| KernelError::ProtocolViolation("shared renderer lock poisoned"))?
                .destroy_view(view),
        }
    }

    fn cancel(&mut self, task: TaskId) -> Result<(), KernelError> {
        match self {
            Self::Owned(handle) => handle.cancel(task),
            Self::Shared(shared) => shared
                .lock()
                .map_err(|_| KernelError::ProtocolViolation("shared renderer lock poisoned"))?
                .cancel(task),
        }
    }

    fn ping(&mut self, nonce: u64) -> Result<(), KernelError> {
        match self {
            Self::Owned(handle) => handle.ping(nonce),
            Self::Shared(shared) => shared
                .lock()
                .map_err(|_| KernelError::ProtocolViolation("shared renderer lock poisoned"))?
                .ping(nonce),
        }
    }

    fn try_exit_status(&mut self) -> Result<Option<std::process::ExitStatus>, KernelError> {
        match self {
            Self::Owned(handle) => handle.try_exit_status(),
            Self::Shared(shared) => shared
                .lock()
                .map_err(|_| KernelError::ProtocolViolation("shared renderer lock poisoned"))?
                .try_exit_status(),
        }
    }

    fn shutdown(self) -> Result<std::process::ExitStatus, KernelError> {
        match self {
            Self::Owned(handle) => handle.shutdown(),
            Self::Shared(_) => Ok(crate::zero_exit_status()),
        }
    }
}

#[derive(Debug)]
struct SiteProcesses {
    pool: RendererPool,
    browser_kernel: Option<(Arc<Mutex<BrowserKernel>>, TabId)>,
    assignments: HashMap<AgentClusterKey, ProcessId>,
    handles: HashMap<ProcessId, ProcHandle>,
    /// Host-brokered `AEFB` font bundle, attached to every renderer before
    /// its first document — late site assignments, warm spares and crash
    /// restarts included (`R03`). Fonts must not change across a cross-site
    /// navigation.
    font_bundle: Option<Arc<[u8]>>,
}

impl SiteProcesses {
    fn from_pool(pool: RendererPool) -> Self {
        Self {
            pool,
            browser_kernel: None,
            font_bundle: None,
            assignments: HashMap::new(),
            handles: HashMap::new(),
        }
    }

    fn from_browser_kernel(
        kernel: Arc<Mutex<BrowserKernel>>,
        tab_id: TabId,
        cluster: AgentClusterKey,
        process_id: ProcessId,
        shared: Arc<Mutex<SharedRenderer>>,
    ) -> Self {
        let mut assignments = HashMap::new();
        assignments.insert(cluster, process_id);
        let mut handles = HashMap::new();
        handles.insert(process_id, ProcHandle::Shared(shared));
        Self {
            pool: RendererPool::in_process_ipc(),
            browser_kernel: Some((kernel, tab_id)),
            font_bundle: None,
            assignments,
            handles,
        }
    }

    fn warm_spare(&mut self) -> Result<(), KernelError> {
        if self.browser_kernel.is_some() {
            return Ok(());
        }
        self.pool.warm_spare()
    }

    /// Stores the host font bundle and attaches it to every live renderer;
    /// renderers assigned or restarted later receive it before their first
    /// document (`R03`).
    fn set_font_bundle(&mut self, bundle: &[u8]) -> Result<(), KernelError> {
        // A bundle no renderer can receive must not stop later assignments.
        if bundle.len() > ae_ipc_schema::MAX_FONT_SHM_BYTES {
            return Err(KernelError::Inbound("font bundle exceeds 64 MiB"));
        }
        self.font_bundle = Some(Arc::from(bundle));
        let ids: Vec<ProcessId> = self.handles.keys().copied().collect();
        for id in ids {
            if let Some(handle) = self.handles.get_mut(&id) {
                handle.attach_font_bundle(bundle)?;
            }
        }
        Ok(())
    }

    /// Attaches the stored font bundle (when any) to a renderer before it is
    /// recorded, so none is ever assigned without its fonts.
    fn attach_fonts_to(&self, handle: &mut ProcHandle) -> Result<(), KernelError> {
        match &self.font_bundle {
            Some(bundle) => handle.attach_font_bundle(bundle),
            None => Ok(()),
        }
    }

    fn assign(
        &mut self,
        parent: Option<&AgentClusterKey>,
        destination: AgentClusterKey,
    ) -> Result<ProcessId, KernelError> {
        let parent_process_id = match parent {
            Some(key) => Some(
                self.assignments
                    .get(key)
                    .copied()
                    .ok_or(IsolationError::UnmappedParent)?,
            ),
            None => None,
        };
        if let Some(process_id) = self.assignments.get(&destination).copied() {
            // A reaped child leaves its site assignment behind; respawn for the
            // same site instead of handing out a pid with no endpoint.
            if self.handles.contains_key(&process_id) {
                return Ok(process_id);
            }
            self.assignments.remove(&destination);
        }

        if let Some((browser, _)) = &self.browser_kernel {
            let (process_id, shared) = browser
                .lock()
                .map_err(|_| KernelError::ProtocolViolation("browser kernel lock poisoned"))?
                .acquire_for_cluster(&destination)?;
            let crosses = parent.is_some_and(|key| key != &destination);
            if crosses && parent_process_id == Some(process_id) {
                return Err(KernelError::ProtocolViolation(
                    "cross-site navigation reused the parent process",
                ));
            }
            let mut handle = ProcHandle::Shared(shared);
            self.attach_fonts_to(&mut handle)?;
            self.handles.insert(process_id, handle);
            self.assignments.insert(destination, process_id);
            return Ok(process_id);
        }

        let site = destination.lock_site()?;
        let handle = self.pool.acquire_for_site(destination.partition(), site)?;
        let process_id = handle.process_id();
        let crosses = parent.is_some_and(|key| key != &destination);
        if crosses && parent_process_id == Some(process_id) {
            return match handle.shutdown() {
                Ok(_) => Err(KernelError::ProtocolViolation(
                    "cross-site navigation reused the parent process",
                )),
                Err(err) => Err(err),
            };
        }
        let mut handle = ProcHandle::Owned(Box::new(handle));
        self.attach_fonts_to(&mut handle)?;
        self.handles.insert(process_id, handle);
        self.assignments.insert(destination, process_id);
        Ok(process_id)
    }

    fn handle(&mut self, process_id: ProcessId) -> Result<&mut ProcHandle, KernelError> {
        self.handles
            .get_mut(&process_id)
            .ok_or(KernelError::MissingProcess(process_id))
    }

    fn ping(&mut self, process_id: ProcessId, nonce: u64) -> Result<(), KernelError> {
        self.handle(process_id)?.ping(nonce)
    }

    fn restart(
        &mut self,
        crashed_pid: ProcessId,
        ping_nonce: u64,
    ) -> Result<ProcessId, KernelError> {
        // The handle is usually already reaped by `collect_exits`; the site keys
        // outlive it and are what the replacement is locked to.
        let keys: Vec<AgentClusterKey> = self
            .assignments
            .iter()
            .filter(|&(_, &pid)| pid == crashed_pid)
            .map(|(key, _)| key.clone())
            .collect();
        let Some(primary) = keys.first() else {
            return Err(KernelError::MissingProcess(crashed_pid));
        };
        let site = primary.lock_site()?;
        let partition = primary.partition();

        // Drop the crashed handle so its OS process or socket endpoint closes
        // without disturbing any parent or sibling renderer handles.
        drop(self.handles.remove(&crashed_pid));

        if let Some((browser, _)) = &self.browser_kernel {
            let (new_pid, shared) = browser
                .lock()
                .map_err(|_| KernelError::ProtocolViolation("browser kernel lock poisoned"))?
                .restart_process(crashed_pid, primary, ping_nonce)?;
            let mut handle = ProcHandle::Shared(shared);
            self.attach_fonts_to(&mut handle)?;
            for key in keys {
                self.assignments.insert(key, new_pid);
            }
            self.handles.insert(new_pid, handle);
            return Ok(new_pid);
        }

        let mut replacement = self.pool.acquire_for_site(partition, site)?;
        let new_pid = replacement.process_id();
        if new_pid == crashed_pid {
            let _ = replacement.shutdown();
            return Err(KernelError::ProtocolViolation(
                "restarted renderer reused crashed process id",
            ));
        }
        replacement.ping(ping_nonce)?;
        let mut handle = ProcHandle::Owned(Box::new(replacement));
        self.attach_fonts_to(&mut handle)?;
        for key in keys {
            self.assignments.insert(key, new_pid);
        }
        self.handles.insert(new_pid, handle);
        Ok(new_pid)
    }

    fn os_process_id(&self, process_id: ProcessId) -> Option<u32> {
        self.handles
            .get(&process_id)
            .and_then(ProcHandle::os_process_id)
    }

    /// Reaps children that have already exited, returning one entry each.
    #[allow(clippy::type_complexity)]
    fn collect_exits(&mut self) -> Result<Vec<(ProcessId, Option<u32>, Option<i32>)>, KernelError> {
        let ids: Vec<ProcessId> = self.handles.keys().copied().collect();
        let mut exited = Vec::new();
        for id in ids {
            let Some(handle) = self.handles.get_mut(&id) else {
                continue;
            };
            let status = handle.try_exit_status()?;
            let Some(status) = status else {
                continue;
            };
            let os_pid = handle.os_process_id();
            self.handles.remove(&id);
            exited.push((id, os_pid, status.code()));
        }
        Ok(exited)
    }

    fn shutdown(&mut self) -> Result<(), KernelError> {
        if let Some((browser, tab_id)) = self.browser_kernel.take() {
            self.handles.clear();
            if let Ok(mut kernel) = browser.lock() {
                kernel.close_tab(tab_id);
            }
            return Ok(());
        }
        let ids: Vec<ProcessId> = self.handles.keys().copied().collect();
        let mut error = None;
        for id in ids {
            let Some(handle) = self.handles.remove(&id) else {
                continue;
            };
            if let Err(err) = handle.shutdown() {
                error.get_or_insert(err);
            }
        }
        if let Some(spare) = self.pool.spare.take()
            && let Err(err) = spare.shutdown()
        {
            error.get_or_insert(err);
        }
        match error {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }
}

/// One profile's renderers, frame tree, and site-scoped storage.
#[derive(Debug)]
pub struct IsolatedSession {
    processes: SiteProcesses,
    frames: FrameTree,
    partitions: PartitionRegistry,
    views: ViewBook,
    next_frame: u64,
    next_task: u64,
    partition_id: StoragePartitionId,
    /// URL of the top-level document, which partitions its frames' storage.
    top_url: String,
    extent: Extent,
    request_deadline: Duration,
    load_deadline: Duration,
    input_ack_timeout: Duration,
    hang_threshold: Duration,
    killed: Vec<FrameId>,
    /// Last navigation each frame committed, for duplicate-commit detection.
    commits: HashMap<FrameId, NavId>,
    /// Frames that have a shared-memory ring, and the view it belongs to.
    frame_ring: HashMap<FrameId, ViewId>,
    /// Requests in flight, by id.
    pending: HashMap<RequestId, Pending>,
    /// Cancelled requests whose child `Cancelled` ack has not yet been drained.
    awaiting_cancel: HashMap<RequestId, (FrameId, ViewId)>,
    /// Frames currently suspected unresponsive, mapped to first observed hang time.
    unresponsive: HashMap<FrameId, Instant>,
    /// Outcomes collected by a poll but not yet claimed, by id.
    settled: HashMap<RequestId, Settled>,
    next_request: u64,
    /// Loader of the document being submitted.
    next_loader: Option<DocumentLoader>,
    /// Shared browser-wide kernel binding when this tab participates in process sharing.
    shared_tab: Option<(Arc<Mutex<BrowserKernel>>, TabId, Option<ViewId>)>,
}

impl IsolatedSession {
    /// Creates a tab session backed by the shared browser-wide [`BrowserKernel`],
    /// reusing any live `(partition, site)` renderer process or taking an idle
    /// spare without spawning synchronously when one is available.
    ///
    /// # Errors
    /// Returns [`KernelError`] when `root_url` is invalid or assignment fails.
    pub fn with_browser_kernel(
        kernel: Arc<Mutex<BrowserKernel>>,
        partition: StoragePartitionId,
        root_url: &str,
        root_mode: IsolationMode,
    ) -> Result<Self, KernelError> {
        let reg = kernel
            .lock()
            .map_err(|_| KernelError::ProtocolViolation("browser kernel lock poisoned"))?
            .open_tab(partition, root_url, root_mode, Instant::now())?;
        let processes = SiteProcesses::from_browser_kernel(
            Arc::clone(&kernel),
            reg.tab_id,
            reg.cluster.clone(),
            reg.process_id,
            reg.handle,
        );
        let frames = FrameTree::new(reg.root_frame, reg.process_id, reg.cluster);
        Ok(Self {
            processes,
            frames,
            partitions: PartitionRegistry::default(),
            views: ViewBook::default(),
            next_frame: reg.root_frame.raw().saturating_add(1),
            next_task: 1,
            partition_id: partition,
            top_url: root_url.to_owned(),
            extent: Extent::new(800, 600, 2000),
            request_deadline: DEFAULT_REQUEST_TIMEOUT,
            load_deadline: DEFAULT_REQUEST_TIMEOUT,
            input_ack_timeout: DEFAULT_INPUT_ACK_TIMEOUT,
            hang_threshold: DEFAULT_HANG_THRESHOLD,
            killed: Vec::new(),
            commits: HashMap::new(),
            frame_ring: HashMap::new(),
            pending: HashMap::new(),
            awaiting_cancel: HashMap::new(),
            unresponsive: HashMap::new(),
            settled: HashMap::new(),
            next_request: 1,
            next_loader: None,
            shared_tab: Some((kernel, reg.tab_id, Some(reg.view_id))),
        })
    }

    /// Tab identifier inside the shared [`BrowserKernel`], if attached.
    #[must_use]
    pub fn browser_tab_id(&self) -> Option<TabId> {
        self.shared_tab.as_ref().map(|(_, tab_id, _)| *tab_id)
    }

    /// Spawns the root OS-sandboxed renderer and locks it to `root_url`.
    ///
    /// # Errors
    /// Returns [`KernelError`] when the URL is invalid or the renderer fails
    /// its sandbox handshake.
    pub fn new(
        renderer_binary: PathBuf,
        partition: StoragePartitionId,
        root_url: &str,
        root_mode: IsolationMode,
    ) -> Result<Self, KernelError> {
        Self::with_pool(
            RendererPool::new(renderer_binary),
            partition,
            root_url,
            root_mode,
        )
    }

    /// Creates an isolated session backed by real Unix-socket IPC workers
    /// speaking [`ae_ipc_schema`] (used when nested OS `sandbox_init` is
    /// unavailable inside an outer container).
    ///
    /// # Errors
    /// Returns [`KernelError`] when `root_url` is invalid or the IPC handshake fails.
    pub fn in_process_ipc(
        partition: StoragePartitionId,
        root_url: &str,
        root_mode: IsolationMode,
    ) -> Result<Self, KernelError> {
        Self::with_pool(
            RendererPool::in_process_ipc(),
            partition,
            root_url,
            root_mode,
        )
    }

    /// Builds a session whose pool offers `min_version..=max_version`.
    ///
    /// # Errors
    /// Returns [`KernelError`] when `root_url` is invalid or the handshake fails.
    pub fn with_offer(
        renderer_binary: PathBuf,
        partition: StoragePartitionId,
        root_url: &str,
        min_version: u16,
        max_version: u16,
    ) -> Result<Self, KernelError> {
        Self::with_pool(
            RendererPool::new(renderer_binary).with_offer(min_version, max_version),
            partition,
            root_url,
            IsolationMode::Site,
        )
    }

    fn with_pool(
        pool: RendererPool,
        partition: StoragePartitionId,
        root_url: &str,
        root_mode: IsolationMode,
    ) -> Result<Self, KernelError> {
        let parsed = Url::parse(root_url)?;
        let root_key = AgentClusterKey::from_url(partition, &parsed, root_mode)?;
        let mut processes = SiteProcesses::from_pool(pool);
        let process_id = processes.assign(None, root_key.clone())?;
        let frames = FrameTree::new(FrameId::new(1), process_id, root_key);
        Ok(Self {
            processes,
            frames,
            partitions: PartitionRegistry::default(),
            views: ViewBook::default(),
            next_frame: 2,
            next_task: 1,
            partition_id: partition,
            top_url: root_url.to_owned(),
            extent: Extent::new(800, 600, 2000),
            request_deadline: DEFAULT_REQUEST_TIMEOUT,
            load_deadline: DEFAULT_REQUEST_TIMEOUT,
            input_ack_timeout: DEFAULT_INPUT_ACK_TIMEOUT,
            hang_threshold: DEFAULT_HANG_THRESHOLD,
            killed: Vec::new(),
            commits: HashMap::new(),
            frame_ring: HashMap::new(),
            pending: HashMap::new(),
            awaiting_cancel: HashMap::new(),
            unresponsive: HashMap::new(),
            settled: HashMap::new(),
            next_request: 1,
            next_loader: None,
            shared_tab: None,
        })
    }

    /// Device extent new views are created with.
    #[must_use]
    pub const fn extent(&self) -> Extent {
        self.extent
    }

    /// Sets the device extent every new view is created with.
    pub fn set_extent(&mut self, extent: Extent) {
        if self.extent != extent {
            // Rings are sized for the old extent; the next load must attach a
            // fresh ring instead of reusing the old geometry.
            self.frame_ring.clear();
        }
        self.extent = extent;
    }

    /// Bounds every child request.
    pub const fn set_request_deadline(&mut self, deadline: Duration) {
        self.request_deadline = deadline;
    }

    /// Bounds pointer, key, and IME input acknowledgements independently of
    /// longer document loads.
    pub const fn set_input_ack_timeout(&mut self, timeout: Duration) {
        self.input_ack_timeout = timeout;
    }

    /// Sets how long a load may take. A load that fetches subresources over
    /// the network needs longer than other requests.
    pub const fn set_load_deadline(&mut self, deadline: Duration) {
        self.load_deadline = deadline;
    }

    /// Sets the pending-request age after which a frame is marked unresponsive.
    pub const fn set_hang_threshold(&mut self, threshold: Duration) {
        self.hang_threshold = threshold;
    }

    /// Earliest instant at which `frame` was detected as unresponsive, if any.
    #[must_use]
    pub fn frame_unresponsive_since(&self, frame: FrameId) -> Option<Instant> {
        self.unresponsive.get(&frame).copied()
    }

    /// Whether the hang monitor currently marks `frame` unresponsive.
    #[must_use]
    pub fn is_frame_unresponsive(&self, frame: FrameId) -> bool {
        self.unresponsive.contains_key(&frame)
    }

    /// All frames currently marked unresponsive.
    #[must_use]
    pub fn unresponsive_frames(&self) -> Vec<FrameId> {
        self.unresponsive.keys().copied().collect()
    }

    /// Age of the oldest unanswered request on `frame` at `now`, if any.
    #[must_use]
    pub fn oldest_pending_age(&self, frame: FrameId, now: Instant) -> Option<Duration> {
        self.pending
            .values()
            .filter(|entry| entry.frame == frame)
            .map(|entry| now.saturating_duration_since(entry.since))
            .max()
    }

    /// Returns whether any cancelled task on `frame` is still waiting for the
    /// renderer's `Cancelled` acknowledgement.
    #[must_use]
    pub fn awaiting_cancel_ack(&self, frame: FrameId) -> bool {
        self.awaiting_cancel
            .values()
            .any(|(pending_frame, _)| *pending_frame == frame)
    }

    fn deadline_for(&self, kind: Kind) -> Duration {
        match kind {
            Kind::Pointer | Kind::Key | Kind::Ime => {
                self.input_ack_timeout.min(self.request_deadline)
            }
            Kind::Load => self.load_deadline,
            _ => self.request_deadline,
        }
    }

    /// Pre-warms an idle sandboxed spare renderer in the session pool.
    ///
    /// # Errors
    /// Returns [`KernelError`] if spawning or verifying the spare renderer fails.
    pub fn warm_spare(&mut self) -> Result<(), KernelError> {
        self.processes.warm_spare()
    }

    /// Root frame id.
    #[must_use]
    pub const fn root_frame(&self) -> FrameId {
        self.frames.root()
    }

    /// Process id of the root frame.
    ///
    /// # Errors
    /// Returns [`KernelError`] when the root frame is missing.
    pub fn root_process(&self) -> Result<ProcessId, KernelError> {
        Ok(self.frames.process_id(self.frames.root())?)
    }

    /// Process id currently owning `frame`.
    ///
    /// # Errors
    /// Returns [`KernelError`] when `frame` is missing.
    pub fn frame_process(&self, frame: FrameId) -> Result<ProcessId, KernelError> {
        Ok(self.frames.process_id(frame)?)
    }

    /// Real OS pid of the child owning `frame`.
    ///
    /// # Errors
    /// Returns [`KernelError`] when the frame or process is unknown.
    pub fn frame_os_pid(&self, frame: FrameId) -> Result<u32, KernelError> {
        let process_id = self.frame_process(frame)?;
        self.processes
            .os_process_id(process_id)
            .ok_or(KernelError::MissingProcess(process_id))
    }

    /// Re-offers a previously accepted frame tuple and reports why it is stale.
    ///
    /// # Errors
    /// Returns [`KernelError::ProtocolViolation`] when the frame is still fresh.
    pub fn reject_saved(
        &mut self,
        frame: FrameId,
        view: ViewId,
        nav: NavId,
        seq: ae_ipc_schema::FrameSeq,
        trace: &mut Trace,
    ) -> Result<StaleReason, KernelError> {
        match self.views.accept(frame, view, nav, seq) {
            Ok(()) => Err(KernelError::ProtocolViolation("saved frame was not stale")),
            Err(reason) => {
                let os_pid = self
                    .frame_process(frame)
                    .ok()
                    .and_then(|process| self.processes.os_process_id(process));
                trace.counted(
                    CounterKind::FrameMiss,
                    Some(view.raw()),
                    os_pid,
                    &[
                        ("frame", Val::Num(seq.raw())),
                        ("why_stale", Val::Str(reason.as_str().to_owned())),
                    ],
                )?;
                Ok(reason)
            }
        }
    }

    /// Current generation of `frame`, if it has one.
    #[must_use]
    pub fn frame_view(&self, frame: FrameId) -> Option<(ViewId, NavId)> {
        self.views.current(frame).map(|(view, nav, _)| (view, nav))
    }

    /// Frames presented on `frame` so far.
    #[must_use]
    pub fn frames_presented(&self, frame: FrameId) -> u64 {
        self.views.presented(frame)
    }

    /// Parent-coordinate box of `frame`.
    ///
    /// # Errors
    /// Returns [`KernelError`] when `frame` is missing.
    pub fn frame_box(&self, frame: FrameId) -> Result<FrameBox, KernelError> {
        Ok(self.frames.frame_box(frame)?)
    }

    /// Process for `url` in this profile. Same-site keys reuse a renderer.
    ///
    /// # Errors
    /// Returns [`KernelError`] when the URL or the renderer spawn fails.
    pub fn process_for_url(
        &mut self,
        url: &str,
        mode: IsolationMode,
    ) -> Result<ProcessId, KernelError> {
        let parsed = Url::parse(url)?;
        let key = AgentClusterKey::from_url(self.partition_id, &parsed, mode)?;
        self.processes.assign(None, key)
    }

    /// Navigates the root frame to `url`, detaching superseded child subframes
    /// and rebinding the root frame to the destination site's renderer process.
    ///
    /// # Errors
    /// Returns [`KernelError`] when `url` is invalid or renderer assignment fails.
    pub fn navigate_root(
        &mut self,
        url: &str,
        mode: IsolationMode,
    ) -> Result<(ProcessId, Vec<FrameId>), KernelError> {
        let parsed = Url::parse(url)?;
        let key = AgentClusterKey::from_url(self.partition_id, &parsed, mode)?;
        let process_id = self.processes.assign(None, key.clone())?;
        let detached = self
            .frames
            .rebind_frame(self.frames.root(), process_id, key)?;
        Ok((process_id, detached))
    }

    /// Opens a child frame. A different site gets a different process id.
    ///
    /// # Errors
    /// Returns [`KernelError`] when the parent is missing, the URL is invalid,
    /// or the child renderer fails.
    pub fn open_child(
        &mut self,
        parent: FrameId,
        url: &str,
        mode: IsolationMode,
        rect: FrameBox,
    ) -> Result<ChildFrame, KernelError> {
        let parent_key = self.frames.cluster(parent)?.clone();
        let parsed = Url::parse(url)?;
        let child_key = AgentClusterKey::from_url(self.partition_id, &parsed, mode)?;
        let process_id = self
            .processes
            .assign(Some(&parent_key), child_key.clone())?;
        let frame_id = self.alloc_frame()?;
        if let Some((kernel, tab_id, _)) = &self.shared_tab {
            kernel
                .lock()
                .map_err(|_| KernelError::ProtocolViolation("browser kernel lock poisoned"))?
                .attach_frame(*tab_id, frame_id, None, process_id, child_key.clone());
        }
        self.frames
            .attach_child(parent, frame_id, process_id, child_key, rect)?;
        Ok(ChildFrame {
            frame_id,
            process_id,
        })
    }

    /// Loads `html` into `frame` through its child and returns the accepted
    /// frame for presentation.
    ///
    /// # Errors
    /// Returns [`KernelError`] on assignment, transport, deadline, validation or
    /// renderer failure.
    /// Loads `html` into `frame` through its child and returns the accepted
    /// frame. Synchronous wrapper over [`Self::submit_load`] + polling.
    ///
    /// # Errors
    /// Returns [`KernelError`] on assignment, transport, deadline, validation or
    /// renderer failure.
    pub fn load_in_frame(
        &mut self,
        frame: FrameId,
        url: &str,
        html: &str,
        trace: &mut Trace,
    ) -> Result<NavigationOutcome, KernelError> {
        let id = self.submit_load(frame, url, html, trace, Instant::now())?;
        match self.wait_for(id, trace)? {
            Outcome::Load(outcome) => Ok(outcome),
            _ => Err(KernelError::ProtocolViolation("unexpected load outcome")),
        }
    }

    /// [`Self::load_in_frame`] with an explicit generation, so a caller can
    /// re-issue the same navigation and observe duplicate-commit handling.
    ///
    /// # Errors
    /// See [`Self::load_in_frame`].
    #[allow(clippy::too_many_arguments)]
    pub fn load_in_frame_at(
        &mut self,
        frame: FrameId,
        url: &str,
        html: &str,
        view: ViewId,
        nav: NavId,
        first_frame: u64,
        trace: &mut Trace,
    ) -> Result<NavigationOutcome, KernelError> {
        let id = self.submit_load_at(
            frame,
            url,
            html,
            view,
            nav,
            first_frame,
            trace,
            Instant::now(),
        )?;
        match self.wait_for(id, trace)? {
            Outcome::Load(outcome) => Ok(outcome),
            _ => Err(KernelError::ProtocolViolation("unexpected load outcome")),
        }
    }

    /// Releases `frame`'s current document in the renderer and forgets its ring.
    ///
    /// Safe to call for a frame that has no view. Hosts call it when a tab
    /// closes; `load_in_frame` calls it on every navigation.
    ///
    /// # Errors
    /// Returns [`KernelError`] when the command cannot be written.
    pub fn destroy_view_in_frame(&mut self, frame: FrameId) -> Result<(), KernelError> {
        let Some((view, _, process_id)) = self.views.current(frame) else {
            return Ok(());
        };
        // The ring itself stays: the view id survives the document swap, so the
        // renderer can keep writing into the same slot.
        if let Ok(handle) = self.processes.handle(process_id) {
            handle.destroy_view(view)?;
        }
        Ok(())
    }

    /// Bound on requests in flight for the whole session.
    pub const MAX_PENDING: usize = 32;

    /// Requests in flight on `frame`.
    #[must_use]
    pub fn pending_on(&self, frame: FrameId) -> usize {
        self.pending
            .values()
            .filter(|entry| entry.frame == frame)
            .count()
    }

    fn alloc_request(&mut self) -> Result<RequestId, KernelError> {
        if self.pending.len() >= Self::MAX_PENDING {
            return Err(KernelError::QueueFull);
        }
        if let Some((kernel, _, _)) = &self.shared_tab {
            let raw = kernel
                .lock()
                .map_err(|_| KernelError::ProtocolViolation("browser kernel lock poisoned"))?
                .services_mut()
                .alloc_request();
            return Ok(RequestId(raw));
        }
        let id = RequestId(self.next_request.max(1));
        self.next_request = self.next_request.saturating_add(1);
        Ok(id)
    }

    /// Opens a generation, releases the old document, and submits the load.
    ///
    /// # Errors
    /// See [`Self::submit_load_at`].
    pub fn submit_load(
        &mut self,
        frame: FrameId,
        url: &str,
        html: &str,
        trace: &mut Trace,
        now: Instant,
    ) -> Result<RequestId, KernelError> {
        let process_id = self.frame_process(frame)?;
        // A navigation supersedes everything still in flight on this frame.
        self.settle_pending_on(
            frame,
            KernelError::Stale(StaleReason::SupersededView),
            trace,
        );
        self.destroy_view_in_frame(frame)?;
        let opened = if let Some((kernel, _, initial_view)) = &mut self.shared_tab {
            let mut guard = kernel
                .lock()
                .map_err(|_| KernelError::ProtocolViolation("browser kernel lock poisoned"))?;
            let view_id = if frame == self.frames.root()
                && let Some(first_view) = initial_view.take()
            {
                first_view
            } else {
                guard.alloc_view().ok_or(KernelError::MissingView)?
            };
            let nav = guard.alloc_nav();
            let opened = self.views.open_with_view(frame, process_id, view_id, nav);
            // A frame keeps its first view id; closing the tab must name that one.
            guard.set_frame_view(frame, Some(opened.0));
            Some(opened)
        } else {
            self.views.open(frame, process_id)
        };
        let Some((view, nav, first_frame)) = opened else {
            return Err(KernelError::MissingView);
        };
        self.submit_load_at(frame, url, html, view, nav, first_frame, trace, now)
    }

    /// Delivers a host-brokered `AEFB` font bundle over read-only sealed SHM
    /// to every renderer of this session, present and future.
    ///
    /// # Errors
    /// Returns [`KernelError`] when the SHM transfer fails.
    pub fn attach_font_bundle(&mut self, bundle: &[u8]) -> Result<(), KernelError> {
        // The session keeps the bundle so every renderer assigned later —
        // cross-site navigations, warm spares and crash restarts included —
        // receives it before its first document (`R03`); a page's fonts must
        // not change when its site changes.
        self.processes.set_font_bundle(bundle)
    }

    /// [`Self::submit_load`] for a document that may load subresources.
    ///
    /// `loader` is handed over before the document, so the first script and
    /// stylesheet can use it.
    ///
    /// # Errors
    /// See [`Self::submit_load_at`].
    pub fn submit_load_with_loader(
        &mut self,
        frame: FrameId,
        url: &str,
        html: &str,
        loader: DocumentLoader,
        trace: &mut Trace,
        now: Instant,
    ) -> Result<RequestId, KernelError> {
        self.next_loader = Some(loader);
        let submitted = self.submit_load(frame, url, html, trace, now);
        self.next_loader = None;
        submitted
    }

    /// Submits a load for an explicit `(view, nav)`.
    ///
    /// # Errors
    /// Returns [`KernelError`] on assignment, transport or bound failure.
    #[allow(clippy::too_many_arguments)]
    pub fn submit_load_at(
        &mut self,
        frame: FrameId,
        url: &str,
        html: &str,
        view: ViewId,
        nav: NavId,
        first_frame: u64,
        trace: &mut Trace,
        now: Instant,
    ) -> Result<RequestId, KernelError> {
        let process_id = self.frame_process(frame)?;
        let task = self.alloc_task()?;
        let id = self.alloc_request()?;
        let extent = self.extent;
        if frame == self.frames.root() {
            url.clone_into(&mut self.top_url);
        }
        let handle = self.processes.handle(process_id)?;
        handle.bind_document(view, url, &self.top_url);
        handle.send(&KernelToRenderer::CreateView {
            view,
            width: extent.width,
            height: extent.height,
            scale_milli: extent.scale_milli,
        })?;
        if let Some(loader) = self.next_loader.take() {
            handle.attach_loader(view, &loader)?;
        }
        handle.send_load_document(view, nav, task, id.raw(), url, html, 0, 0, first_frame)?;
        trace.event(
            "nav_started",
            Some(view.raw()),
            handle.os_process_id(),
            &[
                ("url_redacted", Val::Str(redact_url(url))),
                ("frame", Val::Num(frame.raw())),
                ("request", Val::Num(id.raw())),
            ],
        )?;
        self.pending.insert(
            id,
            Pending {
                id,
                frame,
                view,
                nav,
                kind: Kind::Load,
                task: Some(task),
                since: now,
            },
        );
        Ok(id)
    }

    /// Submits an expression evaluation.
    ///
    /// # Errors
    /// Returns [`KernelError::Stale`] when the frame's generation is retired.
    pub fn submit_eval(
        &mut self,
        frame: FrameId,
        expr: &str,
        trace: &mut Trace,
        now: Instant,
    ) -> Result<RequestId, KernelError> {
        let (view, nav) = self.frame_view(frame).ok_or(KernelError::MissingView)?;
        self.live(frame, view, nav, trace)?;
        let process_id = self.frame_process(frame)?;
        let task = self.alloc_task()?;
        let id = self.alloc_request()?;
        let handle = self.processes.handle(process_id)?;
        handle.send(&KernelToRenderer::Eval {
            view,
            nav,
            task,
            request: id.raw(),
            expr: expr.to_owned(),
        })?;
        self.record(id, frame, view, nav, Kind::Eval, Some(task), now);
        Ok(id)
    }

    /// Submits a hit test.
    ///
    /// # Errors
    /// See [`Self::submit_eval`].
    pub fn submit_hit_test(
        &mut self,
        frame: FrameId,
        x: f32,
        y: f32,
        trace: &mut Trace,
        now: Instant,
    ) -> Result<RequestId, KernelError> {
        let (view, nav) = self.frame_view(frame).ok_or(KernelError::MissingView)?;
        self.live(frame, view, nav, trace)?;
        let process_id = self.frame_process(frame)?;
        let id = self.alloc_request()?;
        let handle = self.processes.handle(process_id)?;
        handle.send(&KernelToRenderer::HitTest {
            view,
            nav,
            request: id.raw(),
            x,
            y,
        })?;
        self.record(id, frame, view, nav, Kind::HitTest, None, now);
        Ok(id)
    }

    /// Submits a focus-stop scan.
    ///
    /// # Errors
    /// See [`Self::submit_eval`].
    pub fn submit_focusables(
        &mut self,
        frame: FrameId,
        trace: &mut Trace,
        now: Instant,
    ) -> Result<RequestId, KernelError> {
        let (view, nav) = self.frame_view(frame).ok_or(KernelError::MissingView)?;
        self.live(frame, view, nav, trace)?;
        let process_id = self.frame_process(frame)?;
        let id = self.alloc_request()?;
        let handle = self.processes.handle(process_id)?;
        handle.send(&KernelToRenderer::Focusables {
            view,
            nav,
            request: id.raw(),
        })?;
        self.record(id, frame, view, nav, Kind::Focusables, None, now);
        Ok(id)
    }

    /// Submits a rendered-text scan.
    ///
    /// # Errors
    /// See [`Self::submit_eval`].
    pub fn submit_visible_text(
        &mut self,
        frame: FrameId,
        trace: &mut Trace,
        now: Instant,
    ) -> Result<RequestId, KernelError> {
        let (view, nav) = self.frame_view(frame).ok_or(KernelError::MissingView)?;
        self.live(frame, view, nav, trace)?;
        let process_id = self.frame_process(frame)?;
        let id = self.alloc_request()?;
        let handle = self.processes.handle(process_id)?;
        handle.send(&KernelToRenderer::VisibleText {
            view,
            nav,
            request: id.raw(),
        })?;
        self.record(id, frame, view, nav, Kind::Text, None, now);
        Ok(id)
    }

    /// Submits an accessibility tree scan.
    ///
    /// # Errors
    /// See [`Self::submit_eval`].
    pub fn submit_accessibility(
        &mut self,
        frame: FrameId,
        trace: &mut Trace,
        now: Instant,
    ) -> Result<RequestId, KernelError> {
        let (view, nav) = self.frame_view(frame).ok_or(KernelError::MissingView)?;
        self.live(frame, view, nav, trace)?;
        let process_id = self.frame_process(frame)?;
        let id = self.alloc_request()?;
        let handle = self.processes.handle(process_id)?;
        handle.send(&KernelToRenderer::Accessibility {
            view,
            nav,
            request: id.raw(),
        })?;
        self.record(id, frame, view, nav, Kind::Accessibility, None, now);
        Ok(id)
    }

    /// Submits a scroll.
    ///
    /// # Errors
    /// See [`Self::submit_eval`].
    pub fn submit_scroll(
        &mut self,
        frame: FrameId,
        x: i32,
        y: i32,
        trace: &mut Trace,
        now: Instant,
    ) -> Result<RequestId, KernelError> {
        let (view, nav) = self.frame_view(frame).ok_or(KernelError::MissingView)?;
        self.live(frame, view, nav, trace)?;
        let process_id = self.frame_process(frame)?;
        let id = self.alloc_request()?;
        let handle = self.processes.handle(process_id)?;
        handle.send(&KernelToRenderer::Scroll {
            view,
            request: id.raw(),
            x,
            y,
        })?;
        self.record(id, frame, view, nav, Kind::Scroll, None, now);
        Ok(id)
    }

    /// Resizes `frame`'s live document. The answer is its frame at the new size.
    ///
    /// Later loads use `extent` too, as after [`Self::set_extent`].
    ///
    /// # Errors
    /// See [`Self::submit_eval`].
    pub fn submit_resize(
        &mut self,
        frame: FrameId,
        extent: Extent,
        trace: &mut Trace,
        now: Instant,
    ) -> Result<RequestId, KernelError> {
        let (view, nav) = self.frame_view(frame).ok_or(KernelError::MissingView)?;
        self.live(frame, view, nav, trace)?;
        let process_id = self.frame_process(frame)?;
        let id = self.alloc_request()?;
        self.set_extent(extent);
        self.processes
            .handle(process_id)?
            .send(&KernelToRenderer::Resize {
                view,
                width: extent.width,
                height: extent.height,
                scale_milli: extent.scale_milli,
            })?;
        self.record(id, frame, view, nav, Kind::Resize, None, now);
        Ok(id)
    }

    /// Submits a tick or animation-clock-only advance.
    ///
    /// # Errors
    /// See [`Self::submit_eval`].
    pub fn submit_tick(
        &mut self,
        frame: FrameId,
        now_ms: u64,
        advance_clock_only: bool,
        trace: &mut Trace,
        now: Instant,
    ) -> Result<RequestId, KernelError> {
        let (view, nav) = self.frame_view(frame).ok_or(KernelError::MissingView)?;
        self.live(frame, view, nav, trace)?;
        let process_id = self.frame_process(frame)?;
        let task = self.alloc_task()?;
        let id = self.alloc_request()?;
        let handle = self.processes.handle(process_id)?;
        handle.send(&KernelToRenderer::Tick {
            view,
            nav,
            task,
            request: id.raw(),
            now_ms,
            advance_clock_only,
        })?;
        self.record(
            id,
            frame,
            view,
            nav,
            Kind::Tick,
            (!advance_clock_only).then_some(task),
            now,
        );
        Ok(id)
    }

    /// Submits one typed DOM operation.
    ///
    /// # Errors
    /// See [`Self::submit_eval`].
    pub fn submit_dom(
        &mut self,
        frame: FrameId,
        op: DomOp,
        trace: &mut Trace,
        now: Instant,
    ) -> Result<RequestId, KernelError> {
        let (view, nav) = self.frame_view(frame).ok_or(KernelError::MissingView)?;
        self.live(frame, view, nav, trace)?;
        let process_id = self.frame_process(frame)?;
        let id = self.alloc_request()?;
        let handle = self.processes.handle(process_id)?;
        handle.send(&KernelToRenderer::Dom {
            view,
            nav,
            request: id.raw(),
            op,
        })?;
        self.record(id, frame, view, nav, Kind::Dom, None, now);
        Ok(id)
    }

    /// Submits a pointer event.
    ///
    /// # Errors
    /// See [`Self::submit_eval`].
    #[allow(clippy::too_many_arguments)]
    pub fn submit_pointer(
        &mut self,
        frame: FrameId,
        pointer: PointerKind,
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
        button: u8,
        click_count: u8,
        modifiers: u8,
        trace: &mut Trace,
        now: Instant,
    ) -> Result<RequestId, KernelError> {
        let (view, nav) = self.frame_view(frame).ok_or(KernelError::MissingView)?;
        self.live(frame, view, nav, trace)?;
        let process_id = self.frame_process(frame)?;
        let id = self.alloc_request()?;
        let handle = self.processes.handle(process_id)?;
        handle.send(&KernelToRenderer::Pointer {
            view,
            nav,
            request: id.raw(),
            pointer,
            x,
            y,
            dx,
            dy,
            button,
            click_count,
            modifiers,
        })?;
        self.record(id, frame, view, nav, Kind::Pointer, None, now);
        Ok(id)
    }

    /// Submits a key transition.
    ///
    /// # Errors
    /// See [`Self::submit_eval`].
    #[allow(clippy::too_many_arguments)]
    pub fn submit_key(
        &mut self,
        frame: FrameId,
        key: KeyKind,
        name: &str,
        code: &str,
        text: &str,
        modifiers: u8,
        repeat: bool,
        trace: &mut Trace,
        now: Instant,
    ) -> Result<RequestId, KernelError> {
        let (view, nav) = self.frame_view(frame).ok_or(KernelError::MissingView)?;
        self.live(frame, view, nav, trace)?;
        let process_id = self.frame_process(frame)?;
        let id = self.alloc_request()?;
        let handle = self.processes.handle(process_id)?;
        handle.send(&KernelToRenderer::Key {
            view,
            nav,
            request: id.raw(),
            key,
            name: name.to_owned(),
            code: code.to_owned(),
            text: text.to_owned(),
            modifiers,
            repeat,
        })?;
        self.record(id, frame, view, nav, Kind::Key, None, now);
        Ok(id)
    }

    /// Submits an IME composition step.
    ///
    /// # Errors
    /// See [`Self::submit_eval`].
    pub fn submit_ime(
        &mut self,
        frame: FrameId,
        ime: ImeKind,
        text: &str,
        trace: &mut Trace,
        now: Instant,
    ) -> Result<RequestId, KernelError> {
        let (view, nav) = self.frame_view(frame).ok_or(KernelError::MissingView)?;
        self.live(frame, view, nav, trace)?;
        let process_id = self.frame_process(frame)?;
        let id = self.alloc_request()?;
        let handle = self.processes.handle(process_id)?;
        handle.send(&KernelToRenderer::Ime {
            view,
            nav,
            request: id.raw(),
            ime,
            text: text.to_owned(),
        })?;
        self.record(id, frame, view, nav, Kind::Ime, None, now);
        Ok(id)
    }

    /// Scrolls `frame`. Synchronous wrapper over [`Self::submit_scroll`].
    ///
    /// # Errors
    /// See [`Self::submit_scroll`].
    pub fn scroll_frame(
        &mut self,
        frame: FrameId,
        x: i32,
        y: i32,
        trace: &mut Trace,
    ) -> Result<NavigationOutcome, KernelError> {
        let id = self.submit_scroll(frame, x, y, trace, Instant::now())?;
        match self.wait_for(id, trace)? {
            Outcome::Scroll(outcome) => Ok(outcome),
            _ => Err(KernelError::ProtocolViolation("unexpected scroll outcome")),
        }
    }

    /// Evaluates `expr` in `frame`. Synchronous wrapper.
    ///
    /// # Errors
    /// See [`Self::submit_eval`].
    pub fn eval_in_frame(
        &mut self,
        frame: FrameId,
        view: ViewId,
        nav: NavId,
        expr: &str,
        trace: &mut Trace,
    ) -> Result<EvalOutcome, KernelError> {
        self.live(frame, view, nav, trace)?;
        let id = self.submit_eval(frame, expr, trace, Instant::now())?;
        match self.wait_for(id, trace)? {
            Outcome::Eval(outcome) => Ok(outcome),
            _ => Err(KernelError::ProtocolViolation("unexpected eval outcome")),
        }
    }

    /// Hit-tests `frame`. Synchronous wrapper.
    ///
    /// # Errors
    /// See [`Self::submit_hit_test`].
    pub fn hit_test_in_frame(
        &mut self,
        frame: FrameId,
        view: ViewId,
        nav: NavId,
        x: f32,
        y: f32,
        trace: &mut Trace,
    ) -> Result<HitTargetInfo, KernelError> {
        self.live(frame, view, nav, trace)?;
        let id = self.submit_hit_test(frame, x, y, trace, Instant::now())?;
        match self.wait_for(id, trace)? {
            Outcome::Hit(hit) => Ok(hit),
            _ => Err(KernelError::ProtocolViolation(
                "unexpected hit-test outcome",
            )),
        }
    }

    /// Focus stops of `frame`. Synchronous wrapper.
    ///
    /// # Errors
    /// See [`Self::submit_focusables`].
    pub fn focusables_in_frame(
        &mut self,
        frame: FrameId,
        view: ViewId,
        nav: NavId,
        trace: &mut Trace,
    ) -> Result<Vec<FocusStop>, KernelError> {
        self.live(frame, view, nav, trace)?;
        let id = self.submit_focusables(frame, trace, Instant::now())?;
        match self.wait_for(id, trace)? {
            Outcome::Focusables(stops) => Ok(stops),
            _ => Err(KernelError::ProtocolViolation(
                "unexpected focusables outcome",
            )),
        }
    }

    /// Accessibility tree of `frame`. Synchronous wrapper.
    ///
    /// # Errors
    /// See [`Self::submit_accessibility`].
    pub fn accessibility_in_frame(
        &mut self,
        frame: FrameId,
        view: ViewId,
        nav: NavId,
        trace: &mut Trace,
    ) -> Result<Vec<ae_ipc_schema::A11yNode>, KernelError> {
        self.live(frame, view, nav, trace)?;
        let id = self.submit_accessibility(frame, trace, Instant::now())?;
        match self.wait_for(id, trace)? {
            Outcome::A11y(nodes) => Ok(nodes),
            _ => Err(KernelError::ProtocolViolation(
                "unexpected accessibility outcome",
            )),
        }
    }

    /// Rendered text of `frame`. Synchronous wrapper.
    ///
    /// # Errors
    /// See [`Self::submit_visible_text`].
    pub fn visible_text_in_frame(
        &mut self,
        frame: FrameId,
        view: ViewId,
        nav: NavId,
        trace: &mut Trace,
    ) -> Result<String, KernelError> {
        self.live(frame, view, nav, trace)?;
        let id = self.submit_visible_text(frame, trace, Instant::now())?;
        match self.wait_for(id, trace)? {
            Outcome::Text(text) => Ok(text),
            _ => Err(KernelError::ProtocolViolation("unexpected text outcome")),
        }
    }

    /// Pointer event in `frame`. Synchronous wrapper.
    ///
    /// # Errors
    /// See [`Self::submit_pointer`].
    #[allow(clippy::too_many_arguments)]
    pub fn pointer_in_frame(
        &mut self,
        frame: FrameId,
        view: ViewId,
        nav: NavId,
        pointer: PointerKind,
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
        button: u8,
        click_count: u8,
        modifiers: u8,
        trace: &mut Trace,
    ) -> Result<InputOutcome, KernelError> {
        self.live(frame, view, nav, trace)?;
        let id = self.submit_pointer(
            frame,
            pointer,
            x,
            y,
            dx,
            dy,
            button,
            click_count,
            modifiers,
            trace,
            Instant::now(),
        )?;
        match self.wait_for(id, trace)? {
            Outcome::Input(outcome) => Ok(outcome),
            _ => Err(KernelError::ProtocolViolation("unexpected input outcome")),
        }
    }

    /// Key transition in `frame`. Synchronous wrapper.
    ///
    /// # Errors
    /// See [`Self::submit_key`].
    #[allow(clippy::too_many_arguments)]
    pub fn key_in_frame(
        &mut self,
        frame: FrameId,
        view: ViewId,
        nav: NavId,
        key: KeyKind,
        name: &str,
        code: &str,
        text: &str,
        modifiers: u8,
        repeat: bool,
        trace: &mut Trace,
    ) -> Result<InputOutcome, KernelError> {
        self.live(frame, view, nav, trace)?;
        let id = self.submit_key(
            frame,
            key,
            name,
            code,
            text,
            modifiers,
            repeat,
            trace,
            Instant::now(),
        )?;
        match self.wait_for(id, trace)? {
            Outcome::Input(outcome) => Ok(outcome),
            _ => Err(KernelError::ProtocolViolation("unexpected input outcome")),
        }
    }

    /// IME step in `frame`. Synchronous wrapper.
    ///
    /// # Errors
    /// See [`Self::submit_ime`].
    pub fn ime_in_frame(
        &mut self,
        frame: FrameId,
        view: ViewId,
        nav: NavId,
        ime: ImeKind,
        text: &str,
        trace: &mut Trace,
    ) -> Result<InputOutcome, KernelError> {
        self.live(frame, view, nav, trace)?;
        let id = self.submit_ime(frame, ime, text, trace, Instant::now())?;
        match self.wait_for(id, trace)? {
            Outcome::Input(outcome) => Ok(outcome),
            _ => Err(KernelError::ProtocolViolation("unexpected input outcome")),
        }
    }

    /// Runs timers on `frame`. Synchronous wrapper.
    ///
    /// # Errors
    /// Returns [`KernelError`] on transport failure.
    pub fn tick_frame(
        &mut self,
        frame: FrameId,
        now_ms: u64,
        trace: &mut Trace,
    ) -> Result<TickOutcome, KernelError> {
        let id = self.submit_tick(frame, now_ms, false, trace, Instant::now())?;
        match self.wait_for(id, trace)? {
            Outcome::Tick(outcome) => Ok(outcome),
            _ => Err(KernelError::ProtocolViolation("unexpected tick outcome")),
        }
    }

    /// Advances only the child animation clock on `frame`.
    ///
    /// # Errors
    /// See [`Self::submit_tick`].
    pub fn advance_animation_clock_frame(
        &mut self,
        frame: FrameId,
        now_ms: u64,
        trace: &mut Trace,
    ) -> Result<TickOutcome, KernelError> {
        let id = self.submit_tick(frame, now_ms, true, trace, Instant::now())?;
        match self.wait_for(id, trace)? {
            Outcome::Tick(outcome) => Ok(outcome),
            _ => Err(KernelError::ProtocolViolation("unexpected tick outcome")),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn record(
        &mut self,
        id: RequestId,
        frame: FrameId,
        view: ViewId,
        nav: NavId,
        kind: Kind,
        task: Option<TaskId>,
        now: Instant,
    ) {
        self.pending.insert(
            id,
            Pending {
                id,
                frame,
                view,
                nav,
                kind,
                task,
                since: now,
            },
        );
    }

    fn send_cancel_for(&mut self, entry: &Pending) {
        let Some(task) = entry.task else {
            return;
        };
        if let Ok(pid) = self.frame_process(entry.frame)
            && let Ok(handle) = self.processes.handle(pid)
            && handle.cancel(task).is_ok()
        {
            self.awaiting_cancel
                .insert(entry.id, (entry.frame, entry.view));
        }
    }

    /// Settles every pending request on `frame` with `err`.
    #[allow(clippy::needless_pass_by_value)]
    fn settle_pending_on(&mut self, frame: FrameId, err: KernelError, trace: &mut Trace) {
        let ids: Vec<RequestId> = self
            .pending
            .values()
            .filter(|entry| entry.frame == frame)
            .map(|entry| entry.id)
            .collect();
        for id in ids {
            if let Some(entry) = self.pending.remove(&id) {
                self.send_cancel_for(&entry);
                if matches!(err, KernelError::Stale(_)) {
                    let _ = trace.counted(
                        CounterKind::StaleInput,
                        Some(entry.view.raw()),
                        None,
                        &[("why_stale", Val::Str("superseded".to_owned()))],
                    );
                }
                self.settled.insert(
                    id,
                    Settled {
                        id,
                        frame: entry.frame,
                        result: Err(err.clone_for_settle()),
                    },
                );
            }
        }
    }

    /// Evaluates pending request ages against `hang_threshold` and returns any
    /// frames that newly transitioned to unresponsive.
    pub fn poll_hangs(&mut self, now: Instant, trace: &mut Trace) -> Vec<FrameId> {
        let hung: Vec<(FrameId, ViewId, Instant)> = self
            .pending
            .values()
            .filter(|entry| now.saturating_duration_since(entry.since) >= self.hang_threshold)
            .map(|entry| (entry.frame, entry.view, entry.since))
            .collect();
        let mut newly = Vec::new();
        for (frame, view, since) in hung {
            if let std::collections::hash_map::Entry::Vacant(slot) = self.unresponsive.entry(frame)
            {
                slot.insert(since);
                let _ = trace.event(
                    "frame_unresponsive",
                    Some(view.raw()),
                    self.frame_os_pid(frame).ok(),
                    &[("frame", Val::Num(frame.raw()))],
                );
                newly.push(frame);
            }
        }
        newly
    }

    /// Settles requests whose deadline passed at `now`.
    #[must_use]
    pub fn poll_deadline(&mut self, now: Instant, trace: &mut Trace) -> Vec<Settled> {
        let _ = self.poll_hangs(now, trace);
        let expired: Vec<RequestId> = self
            .pending
            .values()
            .filter(|entry| {
                now.saturating_duration_since(entry.since) >= self.deadline_for(entry.kind)
            })
            .map(|entry| entry.id)
            .collect();
        let mut out = Vec::new();
        for id in expired {
            if let Some(entry) = self.pending.remove(&id) {
                self.unresponsive.entry(entry.frame).or_insert(entry.since);
                self.send_cancel_for(&entry);
                let _ = trace.counted(
                    CounterKind::DeadlineExit,
                    Some(entry.view.raw()),
                    None,
                    &[("what", Val::Str("request".to_owned()))],
                );
                let settled = Settled {
                    id,
                    frame: entry.frame,
                    result: Err(KernelError::Timeout),
                };
                self.settled.insert(
                    id,
                    Settled {
                        id,
                        frame: settled.frame,
                        result: Err(KernelError::Timeout),
                    },
                );
                out.push(settled);
            }
        }
        out
    }

    /// Settles one request as cancelled and sends `Cancel` for its real task id.
    #[must_use]
    pub fn cancel_request(&mut self, id: RequestId) -> Option<Settled> {
        let entry = self.pending.remove(&id)?;
        self.send_cancel_for(&entry);
        let settled = Settled {
            id,
            frame: entry.frame,
            result: Ok(Outcome::Cancelled),
        };
        self.settled.insert(
            id,
            Settled {
                id,
                frame: settled.frame,
                result: Ok(Outcome::Cancelled),
            },
        );
        Some(settled)
    }

    /// Cancels every pending request on `frame` without blocking the caller.
    ///
    /// Returns the number of requests cancelled. The renderer's `Cancelled`
    /// acknowledgement is drained on subsequent [`Self::try_poll`] calls and
    /// clears the frame's unresponsive state.
    pub fn stop_frame(&mut self, frame: FrameId, trace: &mut Trace) -> usize {
        let ids: Vec<RequestId> = self
            .pending
            .values()
            .filter(|entry| entry.frame == frame)
            .map(|entry| entry.id)
            .collect();
        let mut stopped = 0_usize;
        for id in ids {
            if self.cancel_request(id).is_some() {
                stopped = stopped.saturating_add(1);
            }
        }
        if stopped > 0 {
            let _ = trace.event(
                "frame_stop_requested",
                self.views.current(frame).map(|(view, _, _)| view.raw()),
                self.frame_os_pid(frame).ok(),
                &[
                    ("frame", Val::Num(frame.raw())),
                    ("cancelled", Val::Num(stopped as u64)),
                ],
            );
        }
        stopped
    }

    /// Drains every completed request without blocking.
    ///
    /// # Errors
    /// Returns [`KernelError`] on transport failure.
    pub fn try_poll(&mut self, trace: &mut Trace) -> Result<Vec<Settled>, KernelError> {
        let views: Vec<ViewId> = self
            .pending
            .values()
            .map(|entry| entry.view)
            .chain(self.awaiting_cancel.values().map(|(_, view)| *view))
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        // Anything settled outside the socket (superseded, cancelled, expired)
        // is handed over first.
        let mut out: Vec<Settled> = self.settled.drain().map(|(_, settled)| settled).collect();
        for view in views {
            let frame = self.oldest_for(view).map(|entry| entry.frame).or_else(|| {
                self.awaiting_cancel
                    .values()
                    .find(|(_, cancel_view)| *cancel_view == view)
                    .map(|(frame, _)| *frame)
            });
            let Some(frame) = frame else {
                continue;
            };
            let Ok(process_id) = self.frame_process(frame) else {
                continue;
            };
            let message = match self
                .processes
                .handle(process_id)
                .and_then(|handle| handle.try_take_for_view(view))
            {
                Ok(Some(message)) => message,
                Ok(None) => continue,
                Err(err) => {
                    self.awaiting_cancel
                        .retain(|_, (_, cancel_view)| *cancel_view != view);
                    let ids: Vec<RequestId> = self
                        .pending
                        .values()
                        .filter(|entry| entry.view == view)
                        .map(|entry| entry.id)
                        .collect();
                    for id in ids {
                        if let Some(entry) = self.pending.remove(&id) {
                            out.push(Settled {
                                id,
                                frame: entry.frame,
                                result: Err(KernelError::Timeout),
                            });
                        }
                    }
                    let _ = err;
                    continue;
                }
            };
            self.handle_message(view, message, trace, &mut out)?;
        }
        Ok(out)
    }

    fn oldest_for(&self, view: ViewId) -> Option<Pending> {
        self.pending
            .values()
            .filter(|entry| entry.view == view)
            .min_by_key(|entry| entry.id)
            .map(|entry| Pending {
                id: entry.id,
                frame: entry.frame,
                view: entry.view,
                nav: entry.nav,
                kind: entry.kind,
                task: entry.task,
                since: entry.since,
            })
    }

    #[allow(clippy::too_many_lines)]
    #[allow(clippy::unnecessary_wraps)]
    fn handle_message(
        &mut self,
        view: ViewId,
        message: ae_ipc_schema::RendererToKernel,
        trace: &mut Trace,
        out: &mut Vec<Settled>,
    ) -> Result<(), KernelError> {
        use ae_ipc_schema::RendererToKernel as M;
        let request = match &message {
            M::DocLoaded { request, .. }
            | M::EvalDone { request, .. }
            | M::TickDone { request, .. }
            | M::HitTestDone { request, .. }
            | M::FocusablesDone { request, .. }
            | M::VisibleTextDone { request, .. }
            | M::InputDone { request, .. }
            | M::AccessibilityDone { request, .. }
            | M::DomDone { request, .. }
            | M::Cancelled { request, .. }
            | M::Error { request, .. } => *request,
            _ => 0,
        };
        // A frame arriving before any reply is a scroll or a resize, which
        // answer with the frame itself. Frames trailing a reply we already settled are noise.
        if matches!(
            message,
            ae_ipc_schema::RendererToKernel::FrameHeader { .. }
                | ae_ipc_schema::RendererToKernel::FrameReady { .. }
        ) {
            let Some(entry) = self.oldest_for(view) else {
                return Ok(());
            };
            if !matches!(entry.kind, Kind::Scroll | Kind::Resize) {
                return Ok(());
            }
            // A frame from a request that already expired carries its old nav;
            // consume it without settling the newer request behind it.
            let stale_nav = match &message {
                ae_ipc_schema::RendererToKernel::FrameReady { nav, .. }
                | ae_ipc_schema::RendererToKernel::FrameHeader { nav, .. } => *nav != entry.nav,
                _ => false,
            };
            if stale_nav {
                let nav = match &message {
                    ae_ipc_schema::RendererToKernel::FrameReady { nav, .. }
                    | ae_ipc_schema::RendererToKernel::FrameHeader { nav, .. } => *nav,
                    _ => return Ok(()),
                };
                if let Ok(pid) = self.frame_process(entry.frame)
                    && let Ok(handle) = self.processes.handle(pid)
                {
                    let _ = handle.complete_frame(view, nav, &message, self.request_deadline);
                }
                return Ok(());
            }
            self.pending.remove(&entry.id);
            let nav = match &message {
                ae_ipc_schema::RendererToKernel::FrameReady { nav, .. }
                | ae_ipc_schema::RendererToKernel::FrameHeader { nav, .. } => *nav,
                _ => return Ok(()),
            };
            let read = {
                match self.frame_process(entry.frame) {
                    Ok(pid) => match self.processes.handle(pid) {
                        Ok(handle) => {
                            handle.complete_frame(view, nav, &message, self.request_deadline)
                        }
                        Err(err) => Err(err),
                    },
                    Err(err) => Err(err),
                }
            };
            let result = match read {
                Ok(pixels) => self
                    .finish_frame(entry.frame, view, nav, 0, 0, 0, pixels, trace)
                    .map(Outcome::Scroll),
                Err(err) => Err(err),
            };
            if entry.kind == Kind::Resize {
                // The new geometry needs a ring of its own size.
                let _ = self.attach_ring_for(entry.frame, view, trace);
            }
            out.push(Settled {
                id: entry.id,
                frame: entry.frame,
                result,
            });
            return Ok(());
        }
        if matches!(message, ae_ipc_schema::RendererToKernel::FrameChunk { .. }) {
            return Ok(());
        }
        // A request that already settled (deadline/supersede/cancel) is not ours,
        // except that a matching `Cancelled` ack confirms the child actually stopped.
        if request != 0 && !self.pending.contains_key(&RequestId(request)) {
            if let Some((frame, _)) = self.awaiting_cancel.remove(&RequestId(request))
                && !self.awaiting_cancel_ack(frame)
            {
                self.unresponsive.remove(&frame);
            }
            return Ok(());
        }
        // A `Cancel` that found nothing running is acknowledged without a
        // request id. It confirms earlier cancellations and answers nothing.
        if request == 0 && matches!(message, M::Cancelled { .. }) {
            self.awaiting_cancel
                .retain(|_, (_, waiting)| *waiting != view);
            return Ok(());
        }
        let Some(id) = (if request == 0 {
            self.oldest_for(view).map(|entry| entry.id)
        } else {
            Some(RequestId(request))
        }) else {
            return Ok(());
        };
        let Some(entry) = self.pending.remove(&id) else {
            return Ok(());
        };
        self.unresponsive.remove(&entry.frame);
        self.awaiting_cancel.remove(&id);
        let result = match message {
            M::DocLoaded {
                nav,
                dom_mutations,
                script_errors,
                elapsed_us,
                ..
            } => {
                if self.commits.get(&entry.frame) == Some(&nav) {
                    let _ = trace.counted(
                        CounterKind::Error,
                        Some(view.raw()),
                        None,
                        &[("what", Val::Str("duplicate-commit".to_owned()))],
                    );
                    Err(KernelError::DuplicateCommit)
                } else {
                    self.commits.insert(entry.frame, nav);
                    // Read the frame before attaching: `attach_ring` waits for
                    // its own reply, and the child is already streaming chunks.
                    let read = self.read_following(entry.frame, view, nav);
                    let _ = self.attach_ring_for(entry.frame, view, trace);
                    match read {
                        Ok(pixels) => self
                            .finish_frame(
                                entry.frame,
                                view,
                                nav,
                                dom_mutations,
                                script_errors,
                                elapsed_us,
                                pixels,
                                trace,
                            )
                            .map(Outcome::Load),
                        Err(err) => Err(err),
                    }
                }
            }
            M::EvalDone {
                nav,
                dom_mutations,
                painted,
                value,
                ..
            } => {
                let frame_out = if painted {
                    match self.read_following(entry.frame, view, nav) {
                        Ok(pixels) => self
                            .finish_frame(
                                entry.frame,
                                view,
                                nav,
                                dom_mutations,
                                0,
                                0,
                                pixels,
                                trace,
                            )
                            .ok(),
                        Err(_) => None,
                    }
                } else {
                    None
                };
                let _ = nav;
                Ok(Outcome::Eval(EvalOutcome {
                    value,
                    dom_mutations,
                    frame: frame_out,
                }))
            }
            M::TickDone {
                nav,
                dom_mutations,
                painted,
                callbacks_ran,
                active_dom_animations,
                ..
            } => {
                let frame = if painted {
                    match self.read_following(entry.frame, view, nav) {
                        Ok(pixels) => self
                            .finish_frame(
                                entry.frame,
                                view,
                                nav,
                                dom_mutations,
                                0,
                                0,
                                pixels,
                                trace,
                            )
                            .ok(),
                        Err(_) => None,
                    }
                } else {
                    None
                };
                Ok(Outcome::Tick(TickOutcome {
                    dom_mutations,
                    frame,
                    callbacks_ran,
                    active_dom_animations,
                }))
            }
            M::HitTestDone {
                found,
                tag,
                dom_id,
                handle,
                href,
                x,
                y,
                width,
                height,
                ..
            } => Ok(Outcome::Hit(HitTargetInfo {
                found,
                tag,
                dom_id,
                handle,
                href,
                bounds: (x, y, width, height),
            })),
            M::FocusablesDone { stops, .. } => Ok(Outcome::Focusables(stops)),
            M::VisibleTextDone { text, .. } => Ok(Outcome::Text(text)),
            M::AccessibilityDone { nodes, .. } => Ok(Outcome::A11y(nodes)),
            M::DomDone { result, .. } => Ok(Outcome::Dom(result)),
            M::InputDone {
                nav,
                changed,
                painted,
                allowed,
                hover_changed,
                ..
            } => {
                let produced = if painted {
                    match self.read_following(entry.frame, view, nav) {
                        Ok(pixels) => self
                            .finish_frame(entry.frame, view, nav, 0, 0, 0, pixels, trace)
                            .ok(),
                        Err(_) => None,
                    }
                } else {
                    None
                };
                Ok(Outcome::Input(InputOutcome {
                    changed,
                    allowed,
                    hover_changed,
                    frame: produced,
                }))
            }
            M::Cancelled { .. } => Ok(Outcome::Cancelled),
            M::Error { code, detail, .. } => {
                if matches!(code, ErrorCode::StaleGeneration) {
                    let _ = trace.counted(
                        CounterKind::StaleInput,
                        Some(view.raw()),
                        None,
                        &[("why_stale", Val::Str("child-rejected".to_owned()))],
                    );
                    Err(KernelError::Stale(StaleReason::OlderNavigation))
                } else {
                    Err(KernelError::Renderer { code, detail })
                }
            }
            _ => {
                // A frame that trails a reply we already answered, or noise.
                if !entry.kind.paints() {
                    self.pending.insert(entry.id, entry);
                }
                return Ok(());
            }
        };
        out.push(Settled {
            id,
            frame: entry.frame,
            result,
        });
        Ok(())
    }

    fn read_following(
        &mut self,
        frame: FrameId,
        view: ViewId,
        nav: NavId,
    ) -> Result<InboundFrame, KernelError> {
        let process_id = self.frame_process(frame)?;
        let handle = self.processes.handle(process_id)?;
        handle.read_following_frame(view, nav, self.request_deadline)
    }

    /// Waits for one request to settle, blocking on the owning renderer's
    /// socket until its reply arrives or the deadline expires.
    ///
    /// Replies for other requests on the same process are handled and kept in
    /// [`Self::settled`] for a later poll, exactly like [`Self::try_poll`].
    ///
    /// # Errors
    /// Returns the request's own error, or [`KernelError::Timeout`].
    pub fn wait_for(&mut self, id: RequestId, trace: &mut Trace) -> Result<Outcome, KernelError> {
        let deadline = Instant::now() + self.request_deadline;
        self.wait_for_until(id, deadline, trace)
    }

    /// [`Self::wait_for`] with an explicit absolute deadline (used by shutdown
    /// wind-down so every pending reply shares one grace window).
    fn wait_for_until(
        &mut self,
        id: RequestId,
        deadline: Instant,
        trace: &mut Trace,
    ) -> Result<Outcome, KernelError> {
        use ae_ipc_schema::RendererToKernel as M;
        loop {
            if let Some(settled) = self.settled.remove(&id) {
                return settled.result;
            }
            let now = Instant::now();
            if now >= deadline {
                let _ = self.poll_deadline(now, trace);
                if let Some(settled) = self.settled.remove(&id) {
                    return settled.result;
                }
                return Err(KernelError::Timeout);
            }
            let Some((view, frame)) = self.pending.get(&id).map(|entry| (entry.view, entry.frame))
            else {
                // The request was settled/cancelled elsewhere; drain anything
                // already queued before reporting the miss.
                for settled in self.try_poll(trace)? {
                    if settled.id == id {
                        return settled.result;
                    }
                    self.settled.insert(settled.id, settled);
                }
                if let Some(settled) = self.settled.remove(&id) {
                    return settled.result;
                }
                return Err(KernelError::Timeout);
            };
            let process_id = self.frame_process(frame)?;
            let remaining = deadline.saturating_duration_since(now);
            if remaining.is_zero() {
                continue;
            }
            let message = match self
                .processes
                .handle(process_id)?
                .take_within_for_view(view, remaining)
            {
                Ok(Some(message)) => message,
                Ok(None) => continue,
                Err(_) => {
                    let ids: Vec<RequestId> = self
                        .pending
                        .values()
                        .filter(|entry| entry.view == view)
                        .map(|entry| entry.id)
                        .collect();
                    for pending_id in ids {
                        if let Some(entry) = self.pending.remove(&pending_id) {
                            let settled = Settled {
                                id: pending_id,
                                frame: entry.frame,
                                result: Err(KernelError::Timeout),
                            };
                            if pending_id == id {
                                return settled.result;
                            }
                            self.settled.insert(pending_id, settled);
                        }
                    }
                    continue;
                }
            };
            let message_view = match &message {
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
                M::Cancelled { request, .. } | M::Error { request, .. } if *request != 0 => self
                    .pending
                    .get(&RequestId(*request))
                    .map(|entry| entry.view),
                _ => None,
            };
            let Some(message_view) = message_view else {
                continue;
            };
            let mut out = Vec::new();
            self.handle_message(message_view, message, trace, &mut out)?;
            for settled in out {
                if settled.id == id {
                    return settled.result;
                }
                self.settled.insert(settled.id, settled);
            }
        }
    }

    /// Records a presented frame (host-side copy) in the trace and counters.
    ///
    /// # Errors
    /// Returns [`KernelError::Ipc`] when the trace write fails.
    /// Current generation of `frame`, or a stale error when the caller's
    /// generation has already been retired.
    fn live(
        &self,
        frame: FrameId,
        view: ViewId,
        nav: NavId,
        trace: &mut Trace,
    ) -> Result<(), KernelError> {
        match self.views.current(frame) {
            None => Err(KernelError::MissingView),
            Some((live_view, live_nav, process)) => {
                if live_view != view || live_nav != nav {
                    let os_pid = self.processes.os_process_id(process);
                    trace.counted(
                        CounterKind::StaleInput,
                        Some(view.raw()),
                        os_pid,
                        &[("why_stale", Val::Str("guarded-before-send".to_owned()))],
                    )?;
                    return Err(KernelError::Stale(StaleReason::OlderNavigation));
                }
                Ok(())
            }
        }
    }

    /// Attaches a shared-memory ring for `frame` once, if the renderer allows.
    ///
    /// # Errors
    /// Returns [`KernelError`] on transport failure.
    pub fn attach_ring_for(
        &mut self,
        frame: FrameId,
        view: ViewId,
        _trace: &mut Trace,
    ) -> Result<bool, KernelError> {
        if self.frame_ring.get(&frame) == Some(&view) {
            return Ok(true);
        }
        let process_id = self.frame_process(frame)?;
        let extent = self.extent;
        let ok = match self.processes.handle(process_id) {
            Ok(handle) => handle
                .attach_ring(view, extent.width, extent.height, self.request_deadline)
                .unwrap_or(false),
            Err(_) => false,
        };
        if ok {
            self.frame_ring.insert(frame, view);
        }
        Ok(ok)
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_frame(
        &mut self,
        frame_id: FrameId,
        view: ViewId,
        nav: NavId,
        dom_mutations: u32,
        script_errors: u16,
        child_elapsed_us: u64,
        pixels: InboundFrame,
        trace: &mut Trace,
    ) -> Result<NavigationOutcome, KernelError> {
        let process_id = self.frame_process(frame_id)?;
        let os_pid = self.processes.os_process_id(process_id);
        if let Err(reason) = self.views.accept(frame_id, view, nav, pixels.frame) {
            trace.counted(
                CounterKind::FrameMiss,
                Some(view.raw()),
                os_pid,
                &[("why_stale", Val::Str(reason.as_str().to_owned()))],
            )?;
            return Err(KernelError::Stale(reason));
        }
        // Ringed frames copy only their damage; chunked frames copy in full.
        let copied_bytes = if pixels.ringed {
            u64::from(pixels.damage.width) * u64::from(pixels.damage.height) * 4
        } else {
            u64::from(pixels.width) * u64::from(pixels.height) * 4
        };
        let copies = 1_u64;
        trace.counted(
            CounterKind::Copy,
            Some(view.raw()),
            os_pid,
            &[
                ("bytes", Val::Num(copied_bytes)),
                (
                    "where",
                    Val::Str(
                        if pixels.ringed {
                            "ring-damage"
                        } else {
                            "child-to-kernel"
                        }
                        .to_owned(),
                    ),
                ),
            ],
        )?;
        if dom_mutations > 0 {
            trace.event(
                "dom_mutation",
                Some(view.raw()),
                os_pid,
                &[
                    ("count", Val::Num(u64::from(dom_mutations))),
                    ("frame", Val::Num(frame_id.raw())),
                ],
            )?;
        }
        trace.event(
            "frame_produced",
            Some(view.raw()),
            os_pid,
            &[
                ("nav", Val::Num(nav.raw())),
                ("frame", Val::Num(pixels.frame.raw())),
                (
                    "damage",
                    Val::Str(format!(
                        "{}x{}+{}+{}",
                        pixels.damage.width, pixels.damage.height, pixels.damage.x, pixels.damage.y
                    )),
                ),
                (
                    "bytes",
                    Val::Num(u64::from(pixels.width) * u64::from(pixels.height) * 4),
                ),
                ("copies", Val::Num(copies)),
            ],
        )?;
        Ok(NavigationOutcome {
            frame_id,
            view,
            nav,
            frame_seq: pixels.frame,
            process_id,
            os_process_id: os_pid,
            width: pixels.width,
            height: pixels.height,
            damage: pixels.damage,
            copies,
            dom_mutations,
            script_errors,
            child_elapsed_us,
            pixels: pixels.pixels,
        })
    }

    /// # Errors
    /// Returns [`KernelError`] when the trace cannot be written.
    pub fn note_presented(
        &mut self,
        outcome: &NavigationOutcome,
        trace: &mut Trace,
    ) -> Result<(), KernelError> {
        trace.counted(
            CounterKind::Copy,
            Some(outcome.view.raw()),
            outcome.os_process_id,
            &[
                (
                    "bytes",
                    Val::Num(u64::from(outcome.width) * u64::from(outcome.height) * 4),
                ),
                ("where", Val::Str("kernel-to-surface".to_owned())),
            ],
        )?;
        trace.event(
            "frame_presented",
            Some(outcome.view.raw()),
            outcome.os_process_id,
            &[
                ("nav", Val::Num(outcome.nav.raw())),
                ("frame", Val::Num(outcome.frame_seq.raw())),
                (
                    "presented_total",
                    Val::Num(self.views.presented(outcome.frame_id)),
                ),
            ],
        )?;
        Ok(())
    }

    /// Reaps dead children. Each death is reported exactly once because the
    /// handle is dropped on collection.
    ///
    /// # Errors
    /// Returns [`KernelError`] when `waitpid` fails.
    pub fn poll_exits(&mut self, trace: &mut Trace) -> Result<Vec<ChildExit>, KernelError> {
        let exited = self.processes.collect_exits()?;
        let mut report = Vec::new();
        for (process_id, os_pid, code) in exited {
            let frames = self.frames.frames_for_process(process_id);
            for frame_id in frames {
                self.views.orphan(frame_id, process_id);
                self.killed.push(frame_id);
                self.unresponsive.remove(&frame_id);
                self.awaiting_cancel
                    .retain(|_, (cancel_frame, _)| *cancel_frame != frame_id);
                // A request in flight for the now-dead child can never answer;
                // settle it immediately as `Exited` instead of leaving it to
                // expire at its deadline or be misreported as a timeout.
                let ids: Vec<RequestId> = self
                    .pending
                    .values()
                    .filter(|entry| entry.frame == frame_id)
                    .map(|entry| entry.id)
                    .collect();
                for id in ids {
                    if let Some(entry) = self.pending.remove(&id) {
                        self.settled.insert(
                            id,
                            Settled {
                                id,
                                frame: entry.frame,
                                result: Err(KernelError::Exited),
                            },
                        );
                    }
                }
                trace.counted(
                    CounterKind::Error,
                    self.views.current(frame_id).map(|(view, _, _)| view.raw()),
                    os_pid,
                    &[
                        ("what", Val::Str("renderer-exit".to_owned())),
                        (
                            "exit_status",
                            code.map_or(Val::Str("signal".to_owned()), |c| Val::Int(i64::from(c))),
                        ),
                    ],
                )?;
                trace.event(
                    "terminate",
                    self.views.current(frame_id).map(|(view, _, _)| view.raw()),
                    os_pid,
                    &[("reason", Val::Str("observed".to_owned()))],
                )?;
                report.push(ChildExit {
                    frame_id,
                    process_id,
                    os_process_id: os_pid,
                    code,
                });
            }
            if frames_is_empty(&mut self.frames, process_id) {
                // Assignments stay so a same-site reload can reuse the key.
            }
        }
        Ok(report)
    }

    /// Frames awaiting restore after a child death.
    #[must_use]
    pub fn killed_frames(&self) -> &[FrameId] {
        &self.killed
    }

    /// Acquires a replacement child for a dead frame's site and rebinds the
    /// frame. Every previously produced frame becomes stale.
    ///
    /// # Errors
    /// Returns [`KernelError`] when the frame is unknown or the replacement
    /// renderer fails.
    pub fn restore_frame(
        &mut self,
        frame: FrameId,
        ping_nonce: u64,
    ) -> Result<ProcessId, KernelError> {
        let crashed = self.frame_process(frame)?;
        let (new_pid, affected) = self.restart_process(crashed, ping_nonce)?;
        if !affected.contains(&frame) {
            return Err(KernelError::ProtocolViolation(
                "restarted process did not rebind the target frame",
            ));
        }
        self.killed.retain(|f| *f != frame);
        self.unresponsive.remove(&frame);
        self.awaiting_cancel
            .retain(|_, (cancel_frame, _)| *cancel_frame != frame);
        self.views.rebind(frame, new_pid);
        Ok(new_pid)
    }

    /// Sends a liveness `Ping` to `process_id` and verifies the matching `Pong`.
    ///
    /// # Errors
    /// Returns [`KernelError`] when `process_id` is unknown or fails the ping.
    pub fn ping_process(&mut self, process_id: ProcessId, nonce: u64) -> Result<(), KernelError> {
        self.processes.ping(process_id, nonce)
    }

    /// Terminates `crashed_pid`, acquires and verifies a replacement sandboxed
    /// renderer locked to the same site, and rebinds affected frames in place
    /// while leaving parent and sibling processes untouched.
    ///
    /// # Errors
    /// Returns [`KernelError`] when `crashed_pid` is unknown or replacement fails.
    pub fn restart_process(
        &mut self,
        crashed_pid: ProcessId,
        ping_nonce: u64,
    ) -> Result<(ProcessId, Vec<FrameId>), KernelError> {
        let new_pid = self.processes.restart(crashed_pid, ping_nonce)?;
        let affected = self.frames.replace_process(crashed_pid, new_pid);
        Ok((new_pid, affected))
    }

    /// Replaces the opaque focusable ids owned by `frame`.
    ///
    /// # Errors
    /// Returns [`KernelError`] when `frame` is missing.
    pub fn set_focusables(&mut self, frame: FrameId, local_ids: &[u32]) -> Result<(), KernelError> {
        Ok(self.frames.set_focusables(frame, local_ids)?)
    }

    /// Current keyboard focus target in the frame tree.
    #[must_use]
    pub const fn focused(&self) -> FocusTarget {
        self.frames.focused()
    }

    /// Hit-tests a root-viewport point.
    ///
    /// # Errors
    /// Returns [`KernelError`] when the point is not finite.
    pub fn hit_test(&self, x: f32, y: f32) -> Result<HitTarget, KernelError> {
        Ok(self.frames.hit_test(x, y)?)
    }

    /// Converts a root-viewport point into a frame's viewport.
    ///
    /// # Errors
    /// Returns [`KernelError`] when the frame is missing or the point is not finite.
    pub fn viewport_from_root(
        &self,
        frame: FrameId,
        x: f32,
        y: f32,
    ) -> Result<FramePoint, KernelError> {
        Ok(self.frames.viewport_from_root(frame, x, y)?)
    }

    /// Converts a point in `frame`'s viewport back to the root viewport.
    ///
    /// # Errors
    /// Returns [`KernelError`] when the frame is missing or the point is not finite.
    pub fn viewport_to_root(
        &self,
        frame: FrameId,
        x: f32,
        y: f32,
    ) -> Result<FramePoint, KernelError> {
        Ok(self.frames.viewport_to_root(frame, x, y)?)
    }

    /// Moves keyboard focus to the next stop, including stops in other processes.
    ///
    /// # Errors
    /// Returns [`KernelError`] when the frame tree has no stops.
    pub fn focus_next(&mut self) -> Result<FocusTarget, KernelError> {
        Ok(self.frames.focus_next()?)
    }

    /// Moves keyboard focus to the previous stop, including stops in other processes.
    ///
    /// # Errors
    /// Returns [`KernelError`] when the frame tree has no stops.
    pub fn focus_prev(&mut self) -> Result<FocusTarget, KernelError> {
        Ok(self.frames.focus_prev()?)
    }

    /// Sets `frame`'s scroll offset directly.
    ///
    /// # Errors
    /// Returns [`KernelError`] when `frame` is missing or an offset is not finite.
    pub fn set_scroll(&mut self, frame: FrameId, x: f32, y: f32) -> Result<(), KernelError> {
        Ok(self.frames.set_scroll(frame, x, y)?)
    }

    /// Scrolls the frame under a root-viewport point.
    ///
    /// # Errors
    /// Returns [`KernelError`] when a coordinate is not finite.
    pub fn scroll_frame_at(
        &mut self,
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
    ) -> Result<HitTarget, KernelError> {
        Ok(self.frames.scroll_at(x, y, dx, dy)?)
    }

    /// Site-scoped cookie jars and caches for this session.
    #[must_use]
    pub fn partitions(&mut self) -> &mut PartitionRegistry {
        &mut self.partitions
    }

    /// Storage partition id of this session.
    #[must_use]
    pub const fn partition_id(&self) -> StoragePartitionId {
        self.partition_id
    }

    /// Shuts down every renderer this session spawned.
    ///
    /// # Errors
    /// Returns [`KernelError`] when a child refuses the shutdown handshake.
    pub fn shutdown(mut self) -> Result<(), KernelError> {
        // Let in-flight replies land so they do not arrive under the ack.
        // Block on the owning renderer socket (event-driven completion) rather
        // than polling with fixed sleeps; the 500 ms grace is a wind-down bound.
        let mut trace = crate::Trace::sink();
        let deadline = Instant::now() + Duration::from_millis(500);
        loop {
            let _ = self.try_poll(&mut trace);
            let Some(id) = self.pending.keys().next().copied() else {
                break;
            };
            if Instant::now() >= deadline {
                break;
            }
            let _ = self.wait_for_until(id, deadline, &mut trace);
        }
        self.processes.shutdown()
    }

    fn alloc_frame(&mut self) -> Result<FrameId, KernelError> {
        if let Some((kernel, _, _)) = &self.shared_tab {
            return Ok(kernel
                .lock()
                .map_err(|_| KernelError::ProtocolViolation("browser kernel lock poisoned"))?
                .services_mut()
                .alloc_frame());
        }
        if self.next_frame == u64::MAX {
            return Err(KernelError::Frame(FrameError::TooManyFrames));
        }
        let id = FrameId::new(self.next_frame);
        self.next_frame += 1;
        Ok(id)
    }

    fn alloc_task(&mut self) -> Result<TaskId, KernelError> {
        if let Some((kernel, _, _)) = &self.shared_tab {
            return kernel
                .lock()
                .map_err(|_| KernelError::ProtocolViolation("browser kernel lock poisoned"))?
                .alloc_task()
                .ok_or(KernelError::MissingView);
        }
        let raw = self.next_task.max(1);
        self.next_task = self.next_task.saturating_add(1);
        TaskId::new(raw).ok_or(KernelError::MissingView)
    }
}

fn frames_is_empty(frames: &mut FrameTree, process_id: ProcessId) -> bool {
    frames.frames_for_process(process_id).is_empty()
}

/// Reports a renderer-side error code as text for diagnostics.
#[must_use]
pub fn error_code_name(code: ErrorCode) -> &'static str {
    match code {
        ErrorCode::UnexpectedMessage => "unexpected-message",
        ErrorCode::UnknownView => "unknown-view",
        ErrorCode::TooManyChunks => "too-many-chunks",
        ErrorCode::SequenceMismatch => "sequence-mismatch",
        ErrorCode::RenderFailed => "render-failed",
        ErrorCode::PayloadTooLarge => "payload-too-large",
        ErrorCode::Cancelled => "cancelled",
        ErrorCode::QueueFull => "queue-full",
        ErrorCode::StaleGeneration => "stale-generation",
    }
}

#[cfg(test)]
mod tests {
    use ae_base::StoragePartitionId;

    use super::IsolatedSession;
    use crate::{FrameBox, IsolationMode, KernelError, StaleReason};
    use ae_ipc_schema::PointerKind;

    fn trace(name: &str) -> Result<crate::Trace, KernelError> {
        let dir = std::env::temp_dir().join("ae-kernel-session-tests");
        let path = dir.join(format!("{name}.jsonl"));
        let _ = std::fs::remove_file(&path);
        Ok(crate::Trace::create(&path, "P", "headless")?)
    }

    fn stub_session() -> Result<IsolatedSession, KernelError> {
        IsolatedSession::in_process_ipc(
            StoragePartitionId::new(1),
            "https://app.example.com/",
            IsolationMode::Site,
        )
    }

    #[test]
    fn a_renderer_that_cannot_take_the_fonts_is_never_assigned()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut session = stub_session()?;
        // Too large to hand over, placed past the size check of the setter.
        session.processes.font_bundle = Some(vec![0; ae_ipc_schema::MAX_FONT_SHM_BYTES + 1].into());
        let site = "https://other.example.net/";
        for _ in 0..2 {
            assert!(session.process_for_url(site, IsolationMode::Site).is_err());
        }
        session.processes.font_bundle = None;
        let assigned = session.process_for_url(site, IsolationMode::Site)?;
        // A replacement after a crash is held to the same rule.
        session.processes.font_bundle = Some(vec![0; ae_ipc_schema::MAX_FONT_SHM_BYTES + 1].into());
        assert!(session.restart_process(assigned, 0x51).is_err());
        session.processes.font_bundle = None;
        assert!(session.restart_process(assigned, 0x52).is_ok());
        Ok(())
    }

    #[test]
    fn socket_ipc_session_isolates_sites_and_restarts_crashed_child()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut session = stub_session()?;
        session.warm_spare()?;
        let root_pid = session.root_process()?;
        let same_site =
            session.process_for_url("https://sub.example.com/page", IsolationMode::Site)?;
        assert_eq!(same_site, root_pid);

        let cross = session.open_child(
            session.root_frame(),
            "https://widget.other.test/embed",
            IsolationMode::Site,
            FrameBox::new(20.0, 40.0, 240.0, 120.0)?,
        )?;
        assert_ne!(cross.process_id, root_pid);
        assert_eq!(session.hit_test(40.0, 60.0)?.process_id, cross.process_id);
        assert_eq!(session.hit_test(5.0, 5.0)?.process_id, root_pid);

        session.warm_spare()?;
        let crashed = cross.process_id;
        let (restarted_pid, affected) = session.restart_process(crashed, 0xCAFE_1234)?;
        assert_ne!(restarted_pid, crashed);
        assert_ne!(restarted_pid, root_pid);
        assert_eq!(affected, vec![cross.frame_id]);
        assert_eq!(session.frame_process(cross.frame_id)?, restarted_pid);
        assert!(session.ping_process(crashed, 1).is_err());
        session.ping_process(root_pid, 2)?;
        session.ping_process(restarted_pid, 3)?;

        let (next_root_pid, detached) =
            session.navigate_root("https://second.example/home", IsolationMode::Site)?;
        assert_ne!(next_root_pid, root_pid);
        assert_ne!(next_root_pid, restarted_pid);
        assert_eq!(detached, vec![cross.frame_id]);
        assert_eq!(session.hit_test(40.0, 60.0)?.process_id, next_root_pid);

        session.shutdown()?;
        Ok(())
    }

    #[test]
    fn queries_and_input_answer_from_the_child() -> Result<(), Box<dyn std::error::Error>> {
        let mut session = stub_session()?;
        let mut trace = trace("queries")?;
        let frame = session.root_frame();
        session.load_in_frame(frame, "https://app.example.com/", "<p>x", &mut trace)?;
        let (view, nav) = session.frame_view(frame).ok_or(KernelError::MissingView)?;

        assert_eq!(
            session
                .eval_in_frame(frame, view, nav, "document.title", &mut trace)?
                .value,
            "stub"
        );
        let hit = session.hit_test_in_frame(frame, view, nav, 4.0, 5.0, &mut trace)?;
        assert!(hit.found);
        assert_eq!(hit.bounds, (4.0, 5.0, 10.0, 10.0));
        assert_eq!(
            session
                .focusables_in_frame(frame, view, nav, &mut trace)?
                .len(),
            1
        );
        assert_eq!(
            session.visible_text_in_frame(frame, view, nav, &mut trace)?,
            "stub text"
        );
        let dom_id = session.submit_dom(
            frame,
            ae_ipc_schema::DomOp::State { now_ms: 25 },
            &mut trace,
            std::time::Instant::now(),
        )?;
        match session.wait_for(dom_id, &mut trace)? {
            crate::Outcome::Dom(ae_ipc_schema::DomResult::State(state)) => {
                assert_eq!(state.next_wake_deadline_ms, Some(25));
            }
            other => return Err(format!("unexpected dom outcome {other:?}").into()),
        }
        let a11y = session.accessibility_in_frame(frame, view, nav, &mut trace)?;
        assert_eq!(a11y.len(), 1);
        assert_eq!(a11y[0].name, "stub button");
        assert!(a11y[0].focused);
        let input = session.pointer_in_frame(
            frame,
            view,
            nav,
            PointerKind::Down,
            1.0,
            2.0,
            0.0,
            0.0,
            0,
            1,
            0,
            &mut trace,
        )?;
        assert!(input.changed);
        session.shutdown()?;
        Ok(())
    }

    #[test]
    fn blocking_wait_preserves_other_pending_request_outcomes()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut session = stub_session()?;
        let mut trace = trace("wait-for-preserves")?;
        let frame = session.root_frame();
        session.load_in_frame(frame, "https://app.example.com/", "<p>x", &mut trace)?;
        let first = session.submit_dom(
            frame,
            ae_ipc_schema::DomOp::State { now_ms: 7 },
            &mut trace,
            std::time::Instant::now(),
        )?;
        let second = session.submit_dom(
            frame,
            ae_ipc_schema::DomOp::State { now_ms: 9 },
            &mut trace,
            std::time::Instant::now(),
        )?;
        // The first reply arrives while waiting for the second; it must be
        // retained for a later wait/poll rather than dropped.
        match session.wait_for(second, &mut trace)? {
            crate::Outcome::Dom(ae_ipc_schema::DomResult::State(state)) => {
                assert_eq!(state.next_wake_deadline_ms, Some(9));
            }
            other => return Err(format!("unexpected second outcome {other:?}").into()),
        }
        match session.wait_for(first, &mut trace)? {
            crate::Outcome::Dom(ae_ipc_schema::DomResult::State(state)) => {
                assert_eq!(state.next_wake_deadline_ms, Some(7));
            }
            other => return Err(format!("unexpected first outcome {other:?}").into()),
        }
        session.shutdown()?;
        Ok(())
    }

    #[test]
    fn a_superseded_generation_is_rejected_before_send() -> Result<(), Box<dyn std::error::Error>> {
        let mut session = stub_session()?;
        let mut trace = trace("stale")?;
        let frame = session.root_frame();
        session.load_in_frame(frame, "https://app.example.com/one", "<p>1", &mut trace)?;
        let (old_view, old_nav) = session.frame_view(frame).ok_or(KernelError::MissingView)?;
        session.load_in_frame(frame, "https://app.example.com/two", "<p>2", &mut trace)?;
        let (new_view, new_nav) = session.frame_view(frame).ok_or(KernelError::MissingView)?;
        assert_ne!(old_nav, new_nav);

        assert!(matches!(
            session.eval_in_frame(frame, old_view, old_nav, "1", &mut trace),
            Err(KernelError::Stale(StaleReason::OlderNavigation))
        ));
        assert!(matches!(
            session.hit_test_in_frame(frame, old_view, old_nav, 0.0, 0.0, &mut trace),
            Err(KernelError::Stale(_))
        ));
        assert!(matches!(
            session.accessibility_in_frame(frame, old_view, old_nav, &mut trace),
            Err(KernelError::Stale(_))
        ));
        assert!(matches!(
            session.pointer_in_frame(
                frame,
                old_view,
                old_nav,
                PointerKind::Up,
                0.0,
                0.0,
                0.0,
                0.0,
                0,
                1,
                0,
                &mut trace
            ),
            Err(KernelError::Stale(_))
        ));
        session.eval_in_frame(frame, new_view, new_nav, "2", &mut trace)?;
        assert!(trace.counters().stale_inputs >= 3);
        session.shutdown()?;
        Ok(())
    }

    /// The kernel attaches the frame ring after a load, while the answer to a
    /// request made during that load may already be on its way.
    #[test]
    fn a_reply_that_arrives_while_the_ring_is_attached_is_kept()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::time::{Duration, Instant};

        let mut session = stub_session()?;
        let mut trace = trace("ring-race")?;
        let frame = session.root_frame();
        session.set_request_deadline(Duration::from_secs(5));
        let load = session.submit_load(
            frame,
            "https://app.example.com/",
            "<p>",
            &mut trace,
            Instant::now(),
        )?;
        let eval = session.submit_eval(frame, "1 + 1", &mut trace, Instant::now())?;
        // Both answers are in the socket before either is read.
        std::thread::sleep(Duration::from_millis(200));
        let mut settled = Vec::new();
        let started = Instant::now();
        while settled.len() < 2 {
            settled.extend(session.try_poll(&mut trace)?);
            settled.extend(session.poll_deadline(Instant::now(), &mut trace));
            assert!(started.elapsed() < Duration::from_secs(20), "{settled:?}");
        }
        for (id, expected) in [(load, "Load"), (eval, "Eval")] {
            let answer = settled
                .iter()
                .find(|item| item.id == id)
                .ok_or("unanswered")?;
            assert!(
                matches!(
                    (&answer.result, expected),
                    (Ok(crate::Outcome::Load(_)), "Load") | (Ok(crate::Outcome::Eval(_)), "Eval")
                ),
                "{expected}: {:?}",
                answer.result
            );
        }
        session.shutdown()?;
        Ok(())
    }

    #[test]
    fn a_second_commit_for_one_navigation_is_a_duplicate() -> Result<(), Box<dyn std::error::Error>>
    {
        let mut session = stub_session()?;
        let mut trace = trace("duplicate")?;
        let frame = session.root_frame();
        let first = session.load_in_frame(frame, "https://app.example.com/", "<p>", &mut trace)?;
        assert!(matches!(
            session.load_in_frame_at(
                frame,
                "https://app.example.com/",
                "<p>",
                first.view,
                first.nav,
                first.frame_seq.raw() + 1,
                &mut trace
            ),
            Err(KernelError::DuplicateCommit)
        ));
        session.shutdown()?;
        Ok(())
    }

    #[test]
    fn hang_monitor_input_ack_timeout_and_stop_frame_cancel_real_task()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::time::{Duration, Instant};

        let mut session = stub_session()?;
        let mut trace = trace("hang-stop")?;
        let frame = session.root_frame();
        session.load_in_frame(frame, "https://app.example.com/", "<p>x", &mut trace)?;
        session.set_request_deadline(Duration::from_secs(10));
        session.set_input_ack_timeout(Duration::from_millis(50));
        session.set_hang_threshold(Duration::from_millis(40));

        let submitted_at = Instant::now();
        let eval_id = session.submit_eval(frame, "1 + 1", &mut trace, submitted_at)?;
        let expected_task = session.pending.get(&eval_id).and_then(|entry| entry.task);
        assert!(expected_task.is_some(), "eval must record its real task id");
        assert!(!session.is_frame_unresponsive(frame));
        assert_eq!(
            session.poll_hangs(submitted_at + Duration::from_millis(20), &mut trace),
            Vec::<ae_base::FrameId>::new()
        );
        let hung = session.poll_hangs(submitted_at + Duration::from_millis(50), &mut trace);
        assert_eq!(hung, vec![frame]);
        assert!(session.is_frame_unresponsive(frame));

        // Stopping cancels the pending request without blocking and records awaiting_cancel.
        let stopped = session.stop_frame(frame, &mut trace);
        assert_eq!(stopped, 1);
        assert_eq!(session.pending_on(frame), 0);
        assert!(session.awaiting_cancel_ack(frame));
        let settled = session.try_poll(&mut trace)?;
        assert!(settled.iter().any(|item| {
            item.id == eval_id && matches!(item.result, Ok(crate::Outcome::Cancelled))
        }));

        // A Cancelled reply referencing the cancelled request clears unresponsive state.
        let (view, _) = session.frame_view(frame).ok_or(KernelError::MissingView)?;
        let mut out = Vec::new();
        session.handle_message(
            view,
            ae_ipc_schema::RendererToKernel::Cancelled {
                task: expected_task.ok_or("missing task")?,
                request: eval_id.raw(),
            },
            &mut trace,
            &mut out,
        )?;
        assert!(!session.awaiting_cancel_ack(frame));
        assert!(!session.is_frame_unresponsive(frame));

        // A `Cancel` that reached the child between tasks is acknowledged with
        // no request id. It answers nothing, so what is pending stays pending.
        let later = session.submit_eval(frame, "2 + 2", &mut trace, Instant::now())?;
        let mut out = Vec::new();
        session.handle_message(
            view,
            ae_ipc_schema::RendererToKernel::Cancelled {
                task: expected_task.ok_or("missing task")?,
                request: 0,
            },
            &mut trace,
            &mut out,
        )?;
        assert_eq!(out.len(), 0, "an acknowledgement settled another request");
        assert!(matches!(
            session.wait_for(later, &mut trace)?,
            crate::Outcome::Eval(_)
        ));

        // Pointer input expires on input_ack_timeout even when request_deadline is 10s.
        let input_at = Instant::now();
        let pointer_id = session.submit_pointer(
            frame,
            PointerKind::Down,
            1.0,
            2.0,
            0.0,
            0.0,
            0,
            1,
            0,
            &mut trace,
            input_at,
        )?;
        assert_eq!(
            session
                .poll_deadline(input_at + Duration::from_millis(20), &mut trace)
                .len(),
            0
        );
        let expired = session.poll_deadline(input_at + Duration::from_millis(60), &mut trace);
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].id, pointer_id);
        assert!(matches!(expired[0].result, Err(KernelError::Timeout)));
        assert!(session.is_frame_unresponsive(frame));

        // A real reply clears unresponsive state once the renderer answers again.
        let _ = session.try_poll(&mut trace)?;
        let recovery_id = session.submit_visible_text(frame, &mut trace, Instant::now())?;
        assert!(matches!(
            session.wait_for(recovery_id, &mut trace)?,
            crate::Outcome::Text(_)
        ));
        assert!(!session.is_frame_unresponsive(frame));

        session.shutdown()?;
        Ok(())
    }
}
