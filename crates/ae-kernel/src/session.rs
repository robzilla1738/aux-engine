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
use std::time::Duration;

use ae_base::{FrameId, ProcessId, StoragePartitionId};
use ae_ipc_schema::{ErrorCode, ImeKind, KeyKind, NavId, PointerKind, TaskId, ViewId};
use ae_url::Url;

use crate::assign::{AgentClusterKey, IsolationError, IsolationMode};
use crate::frame::{FocusTarget, FrameBox, FrameError, FramePoint, FrameTree, HitTarget};
use crate::inbound::InboundFrame;
use crate::partition::PartitionRegistry;
use crate::trace::{CounterKind, Trace, Val, redact_url};
use crate::view::{StaleReason, ViewBook};
use crate::{DEFAULT_REQUEST_TIMEOUT, Extent, KernelError, RendererHandle, RendererPool, Reply};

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

/// One hit-test answer from a child.
#[derive(Debug, Clone, PartialEq)]
pub struct HitTargetInfo {
    /// Whether anything was under the point.
    pub found: bool,
    /// Element tag name, empty when `found` is false.
    pub tag: String,
    /// Element id, when it has one.
    pub dom_id: String,
    /// Nearest `href`, when the hit is inside a link.
    pub href: String,
    /// Border box in CSS pixels: left, top, width, height.
    pub bounds: (f32, f32, f32, f32),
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

#[derive(Debug)]
struct SiteProcesses {
    pool: RendererPool,
    assignments: HashMap<AgentClusterKey, ProcessId>,
    handles: HashMap<ProcessId, RendererHandle>,
}

impl SiteProcesses {
    fn from_pool(pool: RendererPool) -> Self {
        Self {
            pool,
            assignments: HashMap::new(),
            handles: HashMap::new(),
        }
    }

    fn warm_spare(&mut self) -> Result<(), KernelError> {
        self.pool.warm_spare()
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
        self.handles.insert(process_id, handle);
        self.assignments.insert(destination, process_id);
        Ok(process_id)
    }

    fn handle(&mut self, process_id: ProcessId) -> Result<&mut RendererHandle, KernelError> {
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

        let mut replacement = self.pool.acquire_for_site(partition, site)?;
        let new_pid = replacement.process_id();
        if new_pid == crashed_pid {
            let _ = replacement.shutdown();
            return Err(KernelError::ProtocolViolation(
                "restarted renderer reused crashed process id",
            ));
        }
        replacement.ping(ping_nonce)?;
        for key in keys {
            self.assignments.insert(key, new_pid);
        }
        self.handles.insert(new_pid, replacement);
        Ok(new_pid)
    }

    fn os_process_id(&self, process_id: ProcessId) -> Option<u32> {
        self.handles
            .get(&process_id)
            .and_then(RendererHandle::os_process_id)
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
    extent: Extent,
    request_deadline: Duration,
    killed: Vec<FrameId>,
    /// Last navigation each frame committed, for duplicate-commit detection.
    commits: HashMap<FrameId, NavId>,
    /// Frames that have a shared-memory ring, and the view it belongs to.
    frame_ring: HashMap<FrameId, ViewId>,
}

impl IsolatedSession {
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
            extent: Extent::new(800, 600, 2000),
            request_deadline: DEFAULT_REQUEST_TIMEOUT,
            killed: Vec::new(),
            commits: HashMap::new(),
            frame_ring: HashMap::new(),
        })
    }

    /// Device extent new views are created with.
    #[must_use]
    pub const fn extent(&self) -> Extent {
        self.extent
    }

    /// Sets the device extent every new view is created with.
    pub const fn set_extent(&mut self, extent: Extent) {
        self.extent = extent;
    }

    /// Bounds every child request.
    pub const fn set_request_deadline(&mut self, deadline: Duration) {
        self.request_deadline = deadline;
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
    pub fn load_in_frame(
        &mut self,
        frame: FrameId,
        url: &str,
        html: &str,
        trace: &mut Trace,
    ) -> Result<NavigationOutcome, KernelError> {
        let process_id = self.frame_process(frame)?;
        // Drop the previous document before the new generation is created: the
        // renderer must forget the old Page, its DOM and its ring.
        self.destroy_view_in_frame(frame)?;
        let Some((view, nav, first_frame)) = self.views.open(frame, process_id) else {
            return Err(KernelError::MissingView);
        };
        self.load_in_frame_at(frame, url, html, view, nav, first_frame, trace)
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
        let process_id = self.frame_process(frame)?;
        let task = self.alloc_task()?;
        let extent = self.extent;
        let handle = self.processes.handle(process_id)?;
        trace.event(
            "nav_started",
            Some(view.raw()),
            handle.os_process_id(),
            &[
                ("url_redacted", Val::Str(redact_url(url))),
                ("frame", Val::Num(frame.raw())),
                ("task", Val::Num(task.raw())),
            ],
        )?;
        let reply = handle.load_document(
            view,
            nav,
            task,
            url,
            html,
            extent.width,
            extent.height,
            extent.scale_milli,
            (0, 0),
            first_frame,
            self.request_deadline,
        );
        let os_pid = handle.os_process_id();
        let reply = reply.map_err(|err| {
            let _ = trace.counted(
                CounterKind::Error,
                Some(view.raw()),
                os_pid,
                &[
                    ("what", Val::Str("load".to_owned())),
                    ("detail", Val::Str(err.to_string())),
                ],
            );
            if matches!(err, KernelError::Timeout) {
                let _ = trace.counted(
                    CounterKind::DeadlineExit,
                    Some(view.raw()),
                    os_pid,
                    &[("what", Val::Str("load".to_owned()))],
                );
            }
            err
        })?;
        match reply {
            Reply::DocLoaded {
                nav,
                dom_mutations,
                script_errors,
                elapsed_us,
                frame: Some(frame_pixels),
            } => {
                if self.commits.get(&frame) == Some(&nav) {
                    trace.counted(
                        CounterKind::Error,
                        Some(view.raw()),
                        os_pid,
                        &[("what", Val::Str("duplicate-commit".to_owned()))],
                    )?;
                    return Err(KernelError::DuplicateCommit);
                }
                self.commits.insert(frame, nav);
                // Ring transport is attached lazily: `CreateView` precedes any
                // ring request, so the first frame always travels as chunks.
                let _ = self.attach_ring_for(frame, view, trace);
                self.finish_frame(
                    frame,
                    view,
                    nav,
                    dom_mutations,
                    script_errors,
                    elapsed_us,
                    frame_pixels,
                    trace,
                )
            }
            Reply::Cancelled => {
                trace.counted(
                    CounterKind::Cancelled,
                    Some(view.raw()),
                    os_pid,
                    &[("what", Val::Str("load".to_owned()))],
                )?;
                Err(KernelError::Exited)
            }
            Reply::Failed { code, detail } => Err(KernelError::Renderer { code, detail }),
            _ => Err(KernelError::ProtocolViolation("unexpected load reply")),
        }
    }

    /// Scrolls `frame` and returns the accepted frame.
    ///
    /// # Errors
    /// See [`Self::load_in_frame`].
    pub fn scroll_frame(
        &mut self,
        frame: FrameId,
        x: i32,
        y: i32,
        trace: &mut Trace,
    ) -> Result<NavigationOutcome, KernelError> {
        let (view, nav) = self.frame_view(frame).ok_or(KernelError::MissingView)?;
        let process_id = self.frame_process(frame)?;
        let handle = self.processes.handle(process_id)?;
        let os_pid = handle.os_process_id();
        let reply = handle
            .scroll(view, nav, x, y, self.request_deadline)
            .map_err(|err| {
                let _ = trace.counted(
                    CounterKind::Error,
                    Some(view.raw()),
                    os_pid,
                    &[
                        ("what", Val::Str("scroll".to_owned())),
                        ("detail", Val::Str(err.to_string())),
                    ],
                );
                if matches!(err, KernelError::Timeout) {
                    let _ = trace.counted(
                        CounterKind::DeadlineExit,
                        Some(view.raw()),
                        os_pid,
                        &[("what", Val::Str("scroll".to_owned()))],
                    );
                }
                err
            })?;
        match reply {
            Reply::Frame(pixels) => self.finish_frame(frame, view, nav, 0, 0, 0, pixels, trace),
            Reply::Failed { code, detail } => Err(KernelError::Renderer { code, detail }),
            _ => Err(KernelError::ProtocolViolation("unexpected scroll reply")),
        }
    }

    /// Runs timers on `frame`.
    ///
    /// # Errors
    /// See [`Self::load_in_frame`].
    pub fn tick_frame(
        &mut self,
        frame: FrameId,
        now_ms: u64,
        trace: &mut Trace,
    ) -> Result<Option<NavigationOutcome>, KernelError> {
        let Some((view, nav)) = self.frame_view(frame) else {
            return Ok(None);
        };
        let process_id = self.frame_process(frame)?;
        let task = self.alloc_task()?;
        let handle = self.processes.handle(process_id)?;
        let os_pid = handle.os_process_id();
        let reply = handle
            .tick(view, nav, task, now_ms, self.request_deadline)
            .map_err(|err| {
                let _ = trace.counted(
                    CounterKind::Error,
                    Some(view.raw()),
                    os_pid,
                    &[
                        ("what", Val::Str("tick".to_owned())),
                        ("detail", Val::Str(err.to_string())),
                    ],
                );
                if matches!(err, KernelError::Timeout) {
                    let _ = trace.counted(
                        CounterKind::DeadlineExit,
                        Some(view.raw()),
                        os_pid,
                        &[("what", Val::Str("tick".to_owned()))],
                    );
                }
                err
            })?;
        match reply {
            Reply::TickDone {
                dom_mutations,
                painted: true,
                frame: Some(pixels),
            } => Ok(Some(self.finish_frame(
                frame,
                view,
                nav,
                dom_mutations,
                0,
                0,
                pixels,
                trace,
            )?)),
            Reply::TickDone { .. } => Ok(None),
            Reply::Cancelled => {
                trace.counted(
                    CounterKind::Cancelled,
                    Some(view.raw()),
                    os_pid,
                    &[("what", Val::Str("tick".to_owned()))],
                )?;
                Ok(None)
            }
            Reply::Failed { code, detail } => Err(KernelError::Renderer { code, detail }),
            _ => Err(KernelError::ProtocolViolation("unexpected tick reply")),
        }
    }

    /// Cancels the newest task on `frame`.
    ///
    /// # Errors
    /// Returns [`KernelError`] when `frame` has no live child.
    pub fn cancel_frame_task(&mut self, frame: FrameId) -> Result<(), KernelError> {
        let process_id = self.frame_process(frame)?;
        let task = self.alloc_task()?;
        let handle = self.processes.handle(process_id)?;
        handle.cancel(task)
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
        trace: &mut Trace,
    ) -> Result<bool, KernelError> {
        if self.frame_ring.get(&frame) == Some(&view) {
            return Ok(true);
        }
        let process_id = self.frame_process(frame)?;
        let extent = self.extent;
        let Some((pid, ok)) = self.processes.handle(process_id).ok().map(|handle| {
            (
                handle.os_process_id(),
                handle.attach_ring(view, extent.width, extent.height, self.request_deadline),
            )
        }) else {
            return Ok(false);
        };
        let ok = ok.unwrap_or(false);
        if ok {
            self.frame_ring.insert(frame, view);
        }
        trace.event(
            "attach",
            Some(view.raw()),
            pid,
            &[
                ("cycle", Val::Num(1)),
                (
                    "transport",
                    Val::Str(if ok { "ring" } else { "chunk" }.to_owned()),
                ),
            ],
        )?;
        Ok(ok)
    }

    fn map_child_stale(
        &self,
        frame: FrameId,
        view: ViewId,
        err: KernelError,
        trace: &mut Trace,
    ) -> KernelError {
        if let KernelError::Renderer {
            code: ErrorCode::StaleGeneration,
            ..
        } = &err
        {
            let os_pid = self
                .frame_process(frame)
                .ok()
                .and_then(|process| self.processes.os_process_id(process));
            let _ = trace.counted(
                CounterKind::StaleInput,
                Some(view.raw()),
                os_pid,
                &[("why_stale", Val::Str("child-rejected".to_owned()))],
            );
            return KernelError::Stale(StaleReason::OlderNavigation);
        }
        err
    }

    /// Evaluates `expr` inside `frame`.
    ///
    /// # Errors
    /// Returns [`KernelError::Stale`] when the caller's generation is retired.
    pub fn eval_in_frame(
        &mut self,
        frame: FrameId,
        view: ViewId,
        nav: NavId,
        expr: &str,
        trace: &mut Trace,
    ) -> Result<EvalOutcome, KernelError> {
        self.live(frame, view, nav, trace)?;
        let process_id = self.frame_process(frame)?;
        let task = self.alloc_task()?;
        let handle = self.processes.handle(process_id)?;
        let reply = handle
            .eval(view, nav, task, expr, self.request_deadline)
            .map_err(|err| self.map_child_stale(frame, view, err, trace))?;
        match reply {
            Reply::EvalDone {
                dom_mutations,
                value,
                frame: Some(pixels),
                ..
            } => {
                let frame_out = Some(self.finish_frame(
                    frame,
                    view,
                    nav,
                    dom_mutations,
                    0,
                    0,
                    pixels,
                    trace,
                )?);
                Ok(EvalOutcome {
                    value,
                    dom_mutations,
                    frame: frame_out,
                })
            }
            Reply::EvalDone {
                dom_mutations,
                value,
                ..
            } => Ok(EvalOutcome {
                value,
                dom_mutations,
                frame: None,
            }),
            Reply::Failed { code, detail } => Err(KernelError::Renderer { code, detail }),
            Reply::Cancelled => Err(KernelError::Exited),
            _ => Err(KernelError::ProtocolViolation("unexpected eval reply")),
        }
    }

    /// Hit-tests a point inside `frame`.
    ///
    /// # Errors
    /// See [`Self::eval_in_frame`].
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
        let process_id = self.frame_process(frame)?;
        let handle = self.processes.handle(process_id)?;
        let reply = handle
            .hit_test(view, nav, x, y, self.request_deadline)
            .map_err(|err| self.map_child_stale(frame, view, err, trace))?;
        match reply {
            Reply::HitTestDone {
                found,
                tag,
                dom_id,
                href,
                bounds,
            } => Ok(HitTargetInfo {
                found,
                tag,
                dom_id,
                href,
                bounds,
            }),
            Reply::Failed { code, detail } => Err(KernelError::Renderer { code, detail }),
            _ => Err(KernelError::ProtocolViolation("unexpected hit-test reply")),
        }
    }

    /// Lists `frame`'s focus stops.
    ///
    /// # Errors
    /// See [`Self::eval_in_frame`].
    pub fn focusables_in_frame(
        &mut self,
        frame: FrameId,
        view: ViewId,
        nav: NavId,
        trace: &mut Trace,
    ) -> Result<Vec<(u32, String)>, KernelError> {
        self.live(frame, view, nav, trace)?;
        let process_id = self.frame_process(frame)?;
        let handle = self.processes.handle(process_id)?;
        let reply = handle
            .focusables(view, nav, self.request_deadline)
            .map_err(|err| self.map_child_stale(frame, view, err, trace))?;
        match reply {
            Reply::FocusablesDone { stops } => Ok(stops),
            Reply::Failed { code, detail } => Err(KernelError::Renderer { code, detail }),
            _ => Err(KernelError::ProtocolViolation(
                "unexpected focusables reply",
            )),
        }
    }

    /// Returns `frame`'s rendered text.
    ///
    /// # Errors
    /// See [`Self::eval_in_frame`].
    pub fn visible_text_in_frame(
        &mut self,
        frame: FrameId,
        view: ViewId,
        nav: NavId,
        trace: &mut Trace,
    ) -> Result<String, KernelError> {
        self.live(frame, view, nav, trace)?;
        let process_id = self.frame_process(frame)?;
        let handle = self.processes.handle(process_id)?;
        let reply = handle
            .visible_text(view, nav, self.request_deadline)
            .map_err(|err| self.map_child_stale(frame, view, err, trace))?;
        match reply {
            Reply::VisibleTextDone { text } => Ok(text),
            Reply::Failed { code, detail } => Err(KernelError::Renderer { code, detail }),
            _ => Err(KernelError::ProtocolViolation(
                "unexpected visible-text reply",
            )),
        }
    }

    /// Sends a pointer event into `frame`.
    ///
    /// # Errors
    /// See [`Self::eval_in_frame`].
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
        let process_id = self.frame_process(frame)?;
        let handle = self.processes.handle(process_id)?;
        let reply = handle
            .pointer(
                view,
                nav,
                pointer,
                x,
                y,
                dx,
                dy,
                button,
                click_count,
                modifiers,
                self.request_deadline,
            )
            .map_err(|err| self.map_child_stale(frame, view, err, trace))?;
        self.finish_input(frame, view, nav, reply, trace)
    }

    /// Sends a key transition into `frame`.
    ///
    /// # Errors
    /// See [`Self::eval_in_frame`].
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
        let process_id = self.frame_process(frame)?;
        let handle = self.processes.handle(process_id)?;
        let reply = handle
            .key(
                view,
                nav,
                key,
                name,
                code,
                text,
                modifiers,
                repeat,
                self.request_deadline,
            )
            .map_err(|err| self.map_child_stale(frame, view, err, trace))?;
        self.finish_input(frame, view, nav, reply, trace)
    }

    /// Advances an IME composition in `frame`.
    ///
    /// # Errors
    /// See [`Self::eval_in_frame`].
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
        let process_id = self.frame_process(frame)?;
        let handle = self.processes.handle(process_id)?;
        let reply = handle
            .ime(view, nav, ime, text, self.request_deadline)
            .map_err(|err| self.map_child_stale(frame, view, err, trace))?;
        self.finish_input(frame, view, nav, reply, trace)
    }

    fn finish_input(
        &mut self,
        frame: FrameId,
        view: ViewId,
        nav: NavId,
        reply: Reply,
        trace: &mut Trace,
    ) -> Result<InputOutcome, KernelError> {
        match reply {
            Reply::InputDone { changed, painted } => {
                let produced = if painted {
                    self.take_frame(frame, view, nav, trace)?
                } else {
                    None
                };
                Ok(InputOutcome {
                    changed,
                    frame: produced,
                })
            }
            Reply::Failed { code, detail } => Err(KernelError::Renderer { code, detail }),
            Reply::Cancelled => Err(KernelError::Exited),
            _ => Err(KernelError::ProtocolViolation("unexpected input reply")),
        }
    }

    /// Reads the frame that trails a painted reply.
    fn take_frame(
        &mut self,
        frame_id: FrameId,
        view: ViewId,
        nav: NavId,
        trace: &mut Trace,
    ) -> Result<Option<NavigationOutcome>, KernelError> {
        let process_id = self.frame_process(frame_id)?;
        let pixels = {
            let handle = self.processes.handle(process_id)?;
            handle.read_following_frame(view, nav, self.request_deadline)?
        };
        self.finish_frame(frame_id, view, nav, 0, 0, 0, pixels, trace)
            .map(Some)
    }

    /// Records a presented frame (host-side copy) in the trace and counters.
    ///
    /// # Errors
    /// Returns [`KernelError::Ipc`] when the trace write fails.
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
        self.processes.shutdown()
    }

    fn alloc_frame(&mut self) -> Result<FrameId, KernelError> {
        if self.next_frame == u64::MAX {
            return Err(KernelError::Frame(FrameError::TooManyFrames));
        }
        let id = FrameId::new(self.next_frame);
        self.next_frame += 1;
        Ok(id)
    }

    fn alloc_task(&mut self) -> Result<TaskId, KernelError> {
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
        ErrorCode::TooManyViews => "too-many-views",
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
}
