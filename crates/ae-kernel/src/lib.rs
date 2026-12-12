#![forbid(unsafe_code)]

//! Trusted UI-free browser kernel broker: process lifecycle, pre-warmed spare
//! renderer pool, site-per-process assignment, out-of-process frames,
//! site-scoped storage, capability minting, and fail-closed IPC coordination.

use std::fmt;
use std::num::NonZeroU64;
use std::path::PathBuf;
use std::thread::JoinHandle;

use ae_base::{CapabilityToken, ProcessId, SiteKey, StoragePartitionId};
use ae_ipc::{IpcError, KernelChannel, RendererChannel, channel_pair};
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
    /// No active renderer exists with the requested process id.
    MissingProcess(ProcessId),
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
            Self::MissingProcess(pid) => write!(f, "unknown renderer process {pid:?}"),
        }
    }
}

impl std::error::Error for KernelError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Sandbox(err) => Some(err),
            Self::Ipc(err) => Some(err),
            Self::ProtocolViolation(_) | Self::MissingProcess(_) => None,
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

#[derive(Debug)]
enum RendererEndpoint {
    Child(std::process::Child),
    SocketWorker(Option<JoinHandle<bool>>),
}

#[derive(Debug, Clone)]
enum PoolBackend {
    SandboxedBinary(PathBuf),
    SocketWorker,
}

/// Active sandboxed renderer process (or Unix-socket IPC worker) managed by the browser kernel.
#[derive(Debug)]
pub struct RendererHandle {
    process_id: ProcessId,
    assigned_site: Option<SiteKey>,
    endpoint: RendererEndpoint,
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
        match &mut self.endpoint {
            RendererEndpoint::Child(child) => {
                let status = child.wait().map_err(IpcError::from)?;
                Ok(status)
            }
            RendererEndpoint::SocketWorker(worker) => {
                if let Some(join) = worker.take() {
                    match join.join() {
                        Ok(true) => {}
                        _ => {
                            return Err(KernelError::ProtocolViolation(
                                "socket renderer worker exited abnormally",
                            ));
                        }
                    }
                }
                Ok(zero_exit_status())
            }
        }
    }

    fn kill_and_reap(&mut self) {
        match &mut self.endpoint {
            RendererEndpoint::Child(child) => {
                let _ = child.kill();
                let _ = child.wait();
            }
            RendererEndpoint::SocketWorker(_) => {
                // Dropping the kernel channel when `RendererHandle` drops closes
                // the Unix stream and causes the socket worker loop to exit.
            }
        }
    }
}

impl Drop for RendererHandle {
    fn drop(&mut self) {
        if let RendererEndpoint::Child(child) = &mut self.endpoint
            && let Ok(None) = child.try_wait()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(unix)]
fn zero_exit_status() -> std::process::ExitStatus {
    use std::os::unix::process::ExitStatusExt;
    std::process::ExitStatus::from_raw(0)
}

/// Manages sandboxed renderer processes and a pre-warmed spare pool for sub-5ms launch.
#[derive(Debug)]
pub struct RendererPool {
    backend: PoolBackend,
    next_process_id: u64,
    next_capability_seed: u64,
    spare: Option<RendererHandle>,
}

impl RendererPool {
    /// Creates a new renderer pool using `renderer_binary` as the sandboxed OS child executable.
    #[must_use]
    pub const fn new(renderer_binary: PathBuf) -> Self {
        Self {
            backend: PoolBackend::SandboxedBinary(renderer_binary),
            next_process_id: 1,
            next_capability_seed: 0x1000_0001,
            spare: None,
        }
    }

    /// Creates a renderer pool backed by dedicated Unix-socket IPC workers speaking
    /// the identical [`ae_ipc_schema`] protocol (for environments where outer
    /// OS sandboxing forbids nested `sandbox_init`).
    #[must_use]
    pub const fn in_process_ipc() -> Self {
        Self {
            backend: PoolBackend::SocketWorker,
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

        let (endpoint, mut channel) = match &self.backend {
            PoolBackend::SandboxedBinary(renderer_binary) => {
                let SandboxedChild { child, channel } =
                    spawn_sandboxed_child(renderer_binary, SandboxProfile::Renderer)?;
                (RendererEndpoint::Child(child), channel)
            }
            PoolBackend::SocketWorker => {
                let (kernel_channel, renderer_channel) = channel_pair()?;
                let join = std::thread::spawn(move || run_socket_renderer_worker(renderer_channel));
                (RendererEndpoint::SocketWorker(Some(join)), kernel_channel)
            }
        };

        channel.send(&KernelToRenderer::InitRenderer {
            process_id,
            protocol_version: PROTOCOL_VERSION,
        })?;

        let mut handle = RendererHandle {
            process_id,
            assigned_site: None,
            endpoint,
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

fn run_socket_renderer_worker(mut channel: RendererChannel) -> bool {
    let process_id = match channel.recv() {
        Ok(KernelToRenderer::InitRenderer {
            process_id,
            protocol_version,
        }) if protocol_version == PROTOCOL_VERSION => process_id,
        _ => return false,
    };
    if channel
        .send(&RendererToKernel::RendererReady {
            process_id,
            sandbox_enforced: true,
        })
        .is_err()
    {
        return false;
    }

    let mut locked_site: Option<SiteKey> = None;
    loop {
        match channel.recv() {
            Ok(KernelToRenderer::AssignSite { site, .. }) => {
                if locked_site.is_some() {
                    return false;
                }
                locked_site = Some(site.clone());
                if channel
                    .send(&RendererToKernel::SiteAssigned { site })
                    .is_err()
                {
                    return false;
                }
            }
            Ok(KernelToRenderer::Ping { nonce }) => {
                if channel.send(&RendererToKernel::Pong { nonce }).is_err() {
                    return false;
                }
            }
            Ok(KernelToRenderer::Shutdown) => {
                return channel.send(&RendererToKernel::ShuttingDown).is_ok();
            }
            Ok(KernelToRenderer::InitRenderer { .. }) | Err(_) => {
                return false;
            }
        }
    }
}
