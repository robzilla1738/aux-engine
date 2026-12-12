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

    fn ping(&mut self, process_id: ProcessId, nonce: u64) -> Result<(), KernelError> {
        let handle = self
            .handles
            .get_mut(&process_id)
            .ok_or(KernelError::MissingProcess(process_id))?;
        handle.ping(nonce)
    }

    fn restart(
        &mut self,
        crashed_pid: ProcessId,
        ping_nonce: u64,
    ) -> Result<ProcessId, KernelError> {
        if !self.handles.contains_key(&crashed_pid) {
            return Err(KernelError::MissingProcess(crashed_pid));
        }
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
    next_frame: u64,
    partition_id: StoragePartitionId,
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
            next_frame: 2,
            partition_id: partition,
        })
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

    fn alloc_frame(&mut self) -> Result<FrameId, FrameError> {
        if self.next_frame == u64::MAX {
            return Err(FrameError::TooManyFrames);
        }
        let id = FrameId::new(self.next_frame);
        self.next_frame += 1;
        Ok(id)
    }
}

#[cfg(test)]
mod tests {
    use ae_base::StoragePartitionId;

    use super::IsolatedSession;
    use crate::{FrameBox, IsolationMode};

    #[test]
    fn socket_ipc_session_isolates_sites_and_restarts_crashed_child()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut session = IsolatedSession::in_process_ipc(
            StoragePartitionId::new(1),
            "https://app.example.com/",
            IsolationMode::Site,
        )?;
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
}
