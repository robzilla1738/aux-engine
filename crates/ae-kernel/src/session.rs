//! Live site processes, OOPIF frames, and storage jars.
//!
//! A cross-site navigation mints a different sandboxed renderer than its parent.
//! The same site key reuses the renderer. Origin isolation never joins the
//! site-wide process.

use std::collections::HashMap;
use std::path::PathBuf;

use ae_base::{FrameId, ProcessId, StoragePartitionId};
use ae_url::Url;

use crate::assign::{AgentClusterKey, IsolationError, IsolationMode};
use crate::frame::{FocusTarget, FrameBox, FrameError, FramePoint, FrameTree, HitTarget};
use crate::partition::PartitionRegistry;
use crate::{KernelError, RendererHandle, RendererPool};

/// Result of attaching an out-of-process child frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChildFrame {
    /// New frame id.
    pub frame_id: FrameId,
    /// Process that owns the child. Different from the parent when the sites differ.
    pub process_id: ProcessId,
}

#[derive(Debug)]
struct SiteProcesses {
    pool: RendererPool,
    assignments: HashMap<AgentClusterKey, ProcessId>,
    handles: HashMap<ProcessId, RendererHandle>,
}

impl SiteProcesses {
    fn new(renderer_binary: PathBuf) -> Self {
        Self {
            pool: RendererPool::new(renderer_binary),
            assignments: HashMap::new(),
            handles: HashMap::new(),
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
        self.handles.insert(process_id, handle);
        self.assignments.insert(destination, process_id);
        Ok(process_id)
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
    next_frame: u64,
    partition_id: StoragePartitionId,
}

impl IsolatedSession {
    /// Spawns the root renderer and locks it to `root_url`.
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
        let parsed = Url::parse(root_url)?;
        let root_key = AgentClusterKey::from_url(partition, &parsed, root_mode)?;
        let mut processes = SiteProcesses::new(renderer_binary);
        let process_id = processes.assign(None, root_key.clone())?;
        let frames = FrameTree::new(FrameId::new(1), process_id, root_key);
        Ok(Self {
            processes,
            frames,
            partitions: PartitionRegistry::default(),
            next_frame: 2,
            partition_id: partition,
        })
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

    /// Moves keyboard focus to the next stop, including stops in other processes.
    ///
    /// # Errors
    /// Returns [`KernelError`] when the frame tree has no stops.
    pub fn focus_next(&mut self) -> Result<FocusTarget, KernelError> {
        Ok(self.frames.focus_next()?)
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

    /// Shuts down every renderer this session spawned.
    ///
    /// # Errors
    /// Returns [`KernelError`] when a child refuses the shutdown handshake.
    pub fn shutdown(mut self) -> Result<(), KernelError> {
        self.processes.shutdown()
    }

    fn alloc_frame(&mut self) -> Result<FrameId, FrameError> {
        if self.next_frame == u64::MAX {
            return Err(FrameError::TooManyFrames);
        }
        let id = FrameId::new(self.next_frame);
        self.next_frame += 1;
        Ok(id)
    }
}
