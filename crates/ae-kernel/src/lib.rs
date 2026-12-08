#![forbid(unsafe_code)]

//! Trusted UI-free browser kernel broker: process lifecycle, pre-warmed spare
//! renderer pool, site-per-process assignment, out-of-process frames,
//! site-scoped storage, capability minting, and fail-closed IPC coordination.

use std::fmt;
use std::num::NonZeroU64;
use std::path::PathBuf;

use ae_base::{CapabilityToken, ProcessId, SiteKey, StoragePartitionId};
use ae_ipc::{IpcError, KernelChannel};
use ae_ipc_schema::{KernelToRenderer, PROTOCOL_VERSION, RendererToKernel};
use ae_sandbox::{SandboxError, SandboxProfile, SandboxedChild, spawn_sandboxed_child};
use ae_url::UrlError;

mod assign;
mod frame;
mod history;
mod partition;
mod session;

pub use assign::{AgentClusterKey, IsolationError, IsolationMode};
pub use frame::{FocusTarget, FrameBox, FrameError, FramePoint, FrameTree, HitTarget};
pub use history::{
    BfcachePolicy, DocumentSnapshot, HistoryError, HistoryEvent, HistoryOutcome,
    NavigateDisposition, NavigationEntry, NavigationType, SessionHistory,
};
pub use partition::{PartitionError, PartitionRegistry, StoragePartition, StoragePartitionKey};
pub use session::{ChildFrame, IsolatedSession};

/// Errors produced by kernel process lifecycle operations.
#[derive(Debug)]
pub enum KernelError {
    /// Failed to spawn a sandboxed child process.
    Sandbox(SandboxError),
    /// IPC transport or schema violation.
    Ipc(IpcError),
    /// Child violated protocol or failed to confirm OS sandbox enforcement.
    ProtocolViolation(&'static str),
    /// Site or origin key could not be formed.
    Isolation(IsolationError),
    /// Frame tree rejected the operation.
    Frame(FrameError),
    /// Storage partition rejected the network key.
    Partition(PartitionError),
    /// Navigation URL failed to parse.
    Url(UrlError),
}

impl fmt::Display for KernelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sandbox(err) => write!(f, "kernel sandbox error: {err}"),
            Self::Ipc(err) => write!(f, "kernel IPC error: {err}"),
            Self::ProtocolViolation(reason) => write!(f, "renderer protocol violation: {reason}"),
            Self::Isolation(err) => write!(f, "site isolation error: {err}"),
            Self::Frame(err) => write!(f, "frame tree error: {err}"),
            Self::Partition(err) => write!(f, "storage partition error: {err}"),
            Self::Url(err) => write!(f, "navigation URL error: {err}"),
        }
    }
}

impl std::error::Error for KernelError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Sandbox(err) => Some(err),
            Self::Ipc(err) => Some(err),
            Self::ProtocolViolation(_) => None,
            Self::Isolation(err) => Some(err),
            Self::Frame(err) => Some(err),
            Self::Partition(err) => Some(err),
            Self::Url(err) => Some(err),
        }
    }
}

impl From<IsolationError> for KernelError {
    fn from(err: IsolationError) -> Self {
        Self::Isolation(err)
    }
}

impl From<FrameError> for KernelError {
    fn from(err: FrameError) -> Self {
        Self::Frame(err)
    }
}

impl From<PartitionError> for KernelError {
    fn from(err: PartitionError) -> Self {
        Self::Partition(err)
    }
}

impl From<UrlError> for KernelError {
    fn from(err: UrlError) -> Self {
        Self::Url(err)
    }
}

impl From<SandboxError> for KernelError {
    fn from(err: SandboxError) -> Self {
        Self::Sandbox(err)
    }
}

impl From<IpcError> for KernelError {
    fn from(err: IpcError) -> Self {
        Self::Ipc(err)
    }
}

/// Active sandboxed renderer process managed by the browser kernel.
#[derive(Debug)]
pub struct RendererHandle {
    process_id: ProcessId,
    assigned_site: Option<SiteKey>,
    child: std::process::Child,
    channel: KernelChannel,
}

impl RendererHandle {
    /// Kernel-assigned process identifier.
    #[must_use]
    pub const fn process_id(&self) -> ProcessId {
        self.process_id
    }

    /// Site locked to this renderer, or `None` while still an unspecialized spare.
    #[must_use]
    pub fn assigned_site(&self) -> Option<&SiteKey> {
        self.assigned_site.as_ref()
    }

    /// Locks a spare renderer to exactly one `(StoragePartitionId, SiteKey)` pair.
    ///
    /// # Errors
    /// Returns [`KernelError`] if already assigned, IPC fails, or the renderer replies
    /// with a mismatched site (terminating the renderer fail-closed).
    pub fn assign_site(
        &mut self,
        partition_id: StoragePartitionId,
        site: SiteKey,
        capability_token: CapabilityToken,
    ) -> Result<(), KernelError> {
        if self.assigned_site.is_some() {
            return Err(KernelError::ProtocolViolation(
                "renderer is already locked to a site",
            ));
        }

        self.channel.send(&KernelToRenderer::AssignSite {
            partition_id,
            site: site.clone(),
            capability_token,
        })?;

        match self.channel.recv()? {
            RendererToKernel::SiteAssigned { site: ack } if ack == site => {
                self.assigned_site = Some(site);
                Ok(())
            }
            _ => {
                self.kill_and_reap();
                Err(KernelError::ProtocolViolation(
                    "unexpected response to AssignSite",
                ))
            }
        }
    }

    /// Sends a liveness `Ping` and verifies the matching `Pong` nonce.
    ///
    /// # Errors
    /// Returns [`KernelError`] on IPC error or mismatched nonce (terminating the child).
    pub fn ping(&mut self, nonce: u64) -> Result<(), KernelError> {
        self.channel.send(&KernelToRenderer::Ping { nonce })?;
        match self.channel.recv()? {
            RendererToKernel::Pong { nonce: reply } if reply == nonce => Ok(()),
            _ => {
                self.kill_and_reap();
                Err(KernelError::ProtocolViolation("mismatched Pong nonce"))
            }
        }
    }

    /// Requests graceful shutdown and waits for child exit.
    ///
    /// # Errors
    /// Returns [`KernelError`] if the child fails to acknowledge shutdown cleanly.
    pub fn shutdown(mut self) -> Result<std::process::ExitStatus, KernelError> {
        self.channel.send(&KernelToRenderer::Shutdown)?;
        let reply = self.channel.recv()?;
        if reply != RendererToKernel::ShuttingDown {
            self.kill_and_reap();
            return Err(KernelError::ProtocolViolation(
                "unexpected response to Shutdown",
            ));
        }
        let status = self.child.wait().map_err(IpcError::from)?;
        Ok(status)
    }

    fn kill_and_reap(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for RendererHandle {
    fn drop(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            self.kill_and_reap();
        }
    }
}

/// Manages sandboxed renderer processes and a pre-warmed spare pool for sub-5ms launch.
#[derive(Debug)]
pub struct RendererPool {
    renderer_binary: PathBuf,
    next_process_id: u64,
    next_capability_seed: u64,
    spare: Option<RendererHandle>,
}

impl RendererPool {
    /// Creates a new renderer pool using `renderer_binary` as the child executable.
    #[must_use]
    pub const fn new(renderer_binary: PathBuf) -> Self {
        Self {
            renderer_binary,
            next_process_id: 1,
            next_capability_seed: 0x1000_0001,
            spare: None,
        }
    }

    /// Pre-warms a sandboxed idle renderer if none is currently parked in the pool.
    ///
    /// # Errors
    /// Returns [`KernelError`] if spawning or verifying the spare renderer fails.
    pub fn warm_spare(&mut self) -> Result<(), KernelError> {
        if self.spare.is_none() {
            self.spare = Some(self.spawn_verified_renderer()?);
        }
        Ok(())
    }

    /// Acquires a sandboxed renderer locked to `(partition_id, site)`, preferring a
    /// pre-warmed spare when available.
    ///
    /// # Errors
    /// Returns [`KernelError`] if spawning or specializing the renderer fails.
    pub fn acquire_for_site(
        &mut self,
        partition_id: StoragePartitionId,
        site: SiteKey,
    ) -> Result<RendererHandle, KernelError> {
        let mut handle = match self.spare.take() {
            Some(spare) => spare,
            None => self.spawn_verified_renderer()?,
        };
        let token = self.mint_capability_token();
        handle.assign_site(partition_id, site, token)?;
        Ok(handle)
    }

    fn spawn_verified_renderer(&mut self) -> Result<RendererHandle, KernelError> {
        let process_id = ProcessId::new(self.next_process_id);
        self.next_process_id = self.next_process_id.saturating_add(1);

        let SandboxedChild { child, mut channel } =
            spawn_sandboxed_child(&self.renderer_binary, SandboxProfile::Renderer)?;

        channel.send(&KernelToRenderer::InitRenderer {
            process_id,
            protocol_version: PROTOCOL_VERSION,
        })?;

        let mut handle = RendererHandle {
            process_id,
            assigned_site: None,
            child,
            channel,
        };

        match handle.channel.recv()? {
            RendererToKernel::RendererReady {
                process_id: ready_pid,
                sandbox_enforced: true,
            } if ready_pid == process_id => Ok(handle),
            RendererToKernel::RendererReady {
                sandbox_enforced: false,
                ..
            } => {
                handle.kill_and_reap();
                Err(KernelError::ProtocolViolation(
                    "renderer failed to enforce OS sandbox",
                ))
            }
            _ => {
                handle.kill_and_reap();
                Err(KernelError::ProtocolViolation(
                    "unexpected renderer handshake response",
                ))
            }
        }
    }

    fn mint_capability_token(&mut self) -> CapabilityToken {
        let raw = self.next_capability_seed.max(1);
        self.next_capability_seed = raw.wrapping_add(0x9E37_79B9_7F4A_7C15).max(1);
        let non_zero = NonZeroU64::new(raw).unwrap_or(NonZeroU64::MIN);
        CapabilityToken::from_non_zero(non_zero)
    }
}
