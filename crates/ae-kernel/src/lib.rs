#![forbid(unsafe_code)]

//! Trusted UI-free browser kernel broker: process lifecycle, pre-warmed spare
//! renderer pool, site-per-process assignment, out-of-process frames,
//! site-scoped storage, capability minting, and fail-closed IPC coordination.
//!
//! The kernel owns no document. It negotiates a protocol version with each
//! child, hands it one site and one document at a time, validates the frames
//! that come back, and rejects anything stale before a host can present it.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::num::NonZeroU64;
use std::os::fd::AsRawFd as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ae_base::{CapabilityToken, ProcessId, SiteKey, StoragePartitionId, stack};
use ae_ipc::{IpcError, KernelChannel, RendererChannel, channel_pair};
use ae_ipc_schema::{
    DamageRect, ErrorCode, FrameSeq, KernelToRenderer, MAX_FRAME_BYTES, NavId,
    PROTOCOL_MAX_VERSION, PROTOCOL_MIN_VERSION, RendererToKernel, ShutdownReason, TaskId, ViewId,
    negotiate_version,
};
use ae_sandbox::{
    CHILD_EXIT_DEADLINE, SandboxError, SandboxProfile, SandboxedChild, spawn_sandboxed_child,
};
use ae_url::UrlError;

mod assign;
mod browser;
mod bulk;
pub mod decoder;
mod frame;
pub mod gpu_service;
mod history;
pub mod idb_broker;
mod inbound;
mod partition;
#[cfg(test)]
mod peer_tests;
mod session;
pub mod storage_proc;
mod trace;
mod view;

pub use ae_ipc_schema::{
    A11yNode, ActivationResult, ActivationTarget, DocumentState, DomOp, DomResult, EditableOp,
    FocusAction, FocusStop, GeometryQuery, GeometryReport, ImeKind, KeyKind, MAX_BULK_BYTES,
    PendingNavigation, PointerKind, SelectionOp, SelectionReport, TextSource,
};
pub use ae_storage::IdbLimits;
pub use assign::{AgentClusterKey, IsolationError, IsolationMode};
pub use browser::{
    BrowserKernel, BrowserKernelStats, KernelServices, MemoryPressure, SparePolicy, TabId, TabInfo,
    TabRegistration,
};
#[cfg(feature = "fuzzing")]
pub use bulk::fuzz_bulk_ledger;
pub use decoder::{
    DEFAULT_DECODER_OUTPUT_BYTES, DecodedImage, DecodedPdfPage, DecoderError, DecoderErrorCode,
    DecoderRequest, DecoderResponse, DecoderRole, DecoderService, DecoderStats, FontInfo,
    MAX_DECODER_INPUT_BYTES, MAX_DECODER_OUTPUT_BYTES, decode_request, decode_response,
    encode_ready, encode_request, encode_response, encode_set_output, encode_shutdown,
    inspect_font_bytes,
};
pub use frame::{FocusTarget, FrameBox, FrameError, FramePoint, FrameTree, HitTarget};
pub use gpu_service::{
    DEFAULT_GPU_TIMEOUT, GPU_MAGIC, GPU_VERSION, GpuBackingKind, GpuProducedFrame, GpuRequest,
    GpuResponse, GpuService, GpuServiceError, GpuServiceStats, GpuSwapchainInfo,
    MAX_SWAPCHAIN_BUFFERS, MIN_SWAPCHAIN_BUFFERS,
};
pub use history::{
    BfcachePolicy, DocumentSnapshot, HistoryError, HistoryEvent, HistoryOutcome,
    NavigateDisposition, NavigationEntry, NavigationType, SessionHistory,
};
pub use idb_broker::{BrokerClient, DatabaseBroker};
pub use inbound::{Assembly, InboundFrame};
pub use partition::{PartitionError, PartitionRegistry, StoragePartition, StoragePartitionKey};
pub use session::{
    ChildExit, ChildFrame, DEFAULT_HANG_THRESHOLD, DEFAULT_INPUT_ACK_TIMEOUT, DocumentLoader,
    EvalOutcome, HitTargetInfo, InputOutcome, IsolatedSession, NavigationOutcome, Outcome,
    RequestId, Settled, TickOutcome, error_code_name,
};
pub use storage_proc::{StorageProcessClient, StorageScopeHeader};
pub use trace::{CounterKind, Counters, SCHEMA, Trace, Val, redact_url};
pub use view::{StaleReason, ViewBook};

/// Default time a renderer has to answer one request before the call fails.
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// Time allowed for the version handshake. The child does no work before it.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Replies kept while the kernel waits for one particular answer. A renderer
/// that sends more than this instead of the answer has broken the protocol.
const MAX_EARLY_REPLIES: usize = 4096;

/// Longest one non-blocking poll spends collecting a streamed answer, so a
/// large one never holds up the caller's other tabs.
const MAX_POLL_TIME: Duration = Duration::from_millis(50);

/// Errors produced by kernel process lifecycle operations.
#[derive(Debug)]
pub enum KernelError {
    /// Failed to spawn a sandboxed child process.
    Sandbox(SandboxError),
    /// IPC transport or schema violation.
    Ipc(IpcError),
    /// Child violated protocol or failed to confirm OS sandbox enforcement.
    ProtocolViolation(&'static str),
    /// The child and the kernel share no protocol version.
    Negotiation {
        /// Range the kernel offered.
        offered: (u16, u16),
        /// Range the child reported.
        spoke: (u16, u16),
    },
    /// A bounded wait expired. The child may still be healthy.
    Timeout,
    /// The child exited or closed the channel.
    Exited,
    /// A frame failed header or reassembly validation.
    Inbound(&'static str),
    /// A frame arrived for a retired generation, navigation or sequence.
    Stale(StaleReason),
    /// The same navigation committed twice in one generation.
    DuplicateCommit,
    /// The pending-request bound is reached.
    QueueFull,
    /// The renderer reported a typed failure.
    Renderer {
        /// Reported code.
        code: ErrorCode,
        /// Reported detail.
        detail: String,
    },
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
    /// The frame has no live renderer (never loaded, or its child died).
    MissingView,
    /// The trace file could not be written.
    Trace(std::io::Error),
}

impl fmt::Display for KernelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sandbox(err) => write!(f, "kernel sandbox error: {err}"),
            Self::Ipc(err) => write!(f, "kernel IPC error: {err}"),
            Self::ProtocolViolation(reason) => write!(f, "renderer protocol violation: {reason}"),
            Self::Negotiation { offered, spoke } => write!(
                f,
                "no shared protocol version: kernel offers {}..={}, renderer speaks {}..={}",
                offered.0, offered.1, spoke.0, spoke.1
            ),
            Self::Timeout => f.write_str("renderer deadline expired"),
            Self::Exited => f.write_str("renderer exited"),
            Self::Inbound(what) => write!(f, "invalid inbound frame: {what}"),
            Self::Stale(why) => write!(f, "stale frame: {}", why.as_str()),
            Self::DuplicateCommit => f.write_str("navigation committed twice"),
            Self::QueueFull => f.write_str("too many requests in flight"),
            Self::Renderer { code, detail } => write!(f, "renderer error {code:?}: {detail}"),
            Self::Isolation(err) => write!(f, "site isolation error: {err}"),
            Self::Frame(err) => write!(f, "frame tree error: {err}"),
            Self::Partition(err) => write!(f, "storage partition error: {err}"),
            Self::Url(err) => write!(f, "navigation URL error: {err}"),
            Self::MissingProcess(pid) => write!(f, "unknown renderer process {pid:?}"),
            Self::MissingView => f.write_str("frame has no live renderer view"),
            Self::Trace(err) => write!(f, "trace write failed: {err}"),
        }
    }
}

impl std::error::Error for KernelError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Sandbox(err) => Some(err),
            Self::Ipc(err) => Some(err),
            Self::Isolation(err) => Some(err),
            Self::Frame(err) => Some(err),
            Self::Partition(err) => Some(err),
            Self::Url(err) => Some(err),
            Self::Trace(err) => Some(err),
            Self::ProtocolViolation(_)
            | Self::Negotiation { .. }
            | Self::Timeout
            | Self::Exited
            | Self::Inbound(_)
            | Self::Stale(_)
            | Self::DuplicateCommit
            | Self::QueueFull
            | Self::Renderer { .. }
            | Self::MissingProcess(_)
            | Self::MissingView => None,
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

impl KernelError {
    /// A copy for settling a request while keeping the original for reporting.
    #[must_use]
    pub fn clone_for_settle(&self) -> Self {
        match self {
            Self::Stale(reason) => Self::Stale(*reason),
            Self::DuplicateCommit => Self::DuplicateCommit,
            Self::QueueFull => Self::QueueFull,
            Self::MissingView => Self::MissingView,
            Self::Renderer { code, detail } => Self::Renderer {
                code: *code,
                detail: detail.clone(),
            },
            Self::ProtocolViolation(reason) => Self::ProtocolViolation(reason),
            Self::Inbound(what) => Self::Inbound(what),
            Self::Negotiation { offered, spoke } => Self::Negotiation {
                offered: *offered,
                spoke: *spoke,
            },
            Self::Exited => Self::Exited,
            Self::MissingProcess(pid) => Self::MissingProcess(*pid),
            Self::Timeout
            | Self::Isolation(_)
            | Self::Frame(_)
            | Self::Partition(_)
            | Self::Url(_)
            | Self::Sandbox(_)
            | Self::Ipc(_)
            | Self::Trace(_) => Self::Timeout,
        }
    }
}

impl From<std::io::Error> for KernelError {
    fn from(err: std::io::Error) -> Self {
        Self::Trace(err)
    }
}

impl From<IpcError> for KernelError {
    fn from(err: IpcError) -> Self {
        match err {
            IpcError::Timeout => Self::Timeout,
            IpcError::Closed => Self::Exited,
            other => Self::Ipc(other),
        }
    }
}

/// The terminal answer to one kernel request.
#[derive(Debug)]
pub enum Reply {
    DocLoaded {
        nav: NavId,
        dom_mutations: u32,
        script_errors: u16,
        elapsed_us: u64,
        frame: Option<InboundFrame>,
    },
    TickDone {
        dom_mutations: u32,
        painted: bool,
        frame: Option<InboundFrame>,
    },
    Frame(InboundFrame),
    Cancelled,
    Failed {
        code: ErrorCode,
        detail: String,
    },
    EvalDone {
        task: TaskId,
        dom_mutations: u32,
        painted: bool,
        value: String,
        frame: Option<InboundFrame>,
    },
    HitTestDone {
        found: bool,
        tag: String,
        dom_id: String,
        href: String,
        bounds: (f32, f32, f32, f32),
    },
    FocusablesDone {
        stops: Vec<(u32, String)>,
    },
    VisibleTextDone {
        text: String,
    },
    InputDone {
        changed: bool,
        painted: bool,
    },
    Pong,
    SiteAssigned,
    ShuttingDown,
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
    accepted_version: u16,
    /// A request timed out, so its reply is still in flight and must be
    /// consumed before the next request can be trusted.
    pending_reply: bool,
    /// Shared-memory frame ring per view, once attached.
    rings: HashMap<ViewId, RingState>,
    /// Replies to other requests that arrived while the kernel waited for the
    /// answer to an attach, oldest first, with their encoded lengths. Every
    /// later read takes them first.
    early: VecDeque<(RendererToKernel, usize)>,
    /// What this renderer's views show, once it has a database socket.
    documents: Option<idb_broker::RendererDocuments>,
    /// Large messages in flight in either direction.
    bulk: bulk::BulkLedger,
}

/// One attached ring plus the frame buffer its damage is applied to.
#[derive(Debug)]
struct RingState {
    ring: ae_ipc::shm::Ring,
    buffer: Vec<u8>,
    width: u32,
    height: u32,
    stride: u32,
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

    /// Negotiated protocol version.
    #[must_use]
    pub const fn protocol_version(&self) -> u16 {
        self.accepted_version
    }

    /// OS process id, when the endpoint is a real child.
    #[must_use]
    pub fn os_process_id(&self) -> Option<u32> {
        match &self.endpoint {
            RendererEndpoint::Child(child) => Some(child.id()),
            RendererEndpoint::SocketWorker(_) => None,
        }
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
        self.assign(partition_id, site, capability_token, None)
    }

    /// [`Self::assign_site`], handing a sandboxed child the socket it reaches
    /// `databases` through.
    pub(crate) fn assign_site_with_databases(
        &mut self,
        partition_id: StoragePartitionId,
        site: SiteKey,
        capability_token: CapabilityToken,
        databases: &Arc<DatabaseBroker>,
    ) -> Result<(), KernelError> {
        self.assign(partition_id, site, capability_token, Some(databases))
    }

    fn assign(
        &mut self,
        partition_id: StoragePartitionId,
        site: SiteKey,
        capability_token: CapabilityToken,
        databases: Option<&Arc<DatabaseBroker>>,
    ) -> Result<(), KernelError> {
        if self.assigned_site.is_some() {
            return Err(KernelError::ProtocolViolation(
                "renderer is already locked to a site",
            ));
        }

        let message = KernelToRenderer::AssignSite {
            partition_id,
            site: site.clone(),
            capability_token,
        };
        // An in-process worker runs no page scripts and takes no descriptor.
        let databases = databases.filter(|_| matches!(self.endpoint, RendererEndpoint::Child(_)));
        if let Some(databases) = databases {
            let (documents, socket) = databases.connect(partition_id)?;
            self.channel.send_with_fd(&message, socket.as_raw_fd())?;
            self.documents = Some(documents);
        } else {
            self.channel.send(&message)?;
        }

        if let RendererToKernel::SiteAssigned { .. } = self.read_any(HANDSHAKE_TIMEOUT)? {
            self.assigned_site = Some(site);
            return Ok(());
        }
        self.kill_and_reap();
        Err(KernelError::ProtocolViolation(
            "unexpected response to AssignSite",
        ))
    }

    /// Sends a liveness `Ping` and verifies the matching `Pong` nonce.
    ///
    /// # Errors
    /// Returns [`KernelError`] on IPC error or mismatched nonce (terminating the child).
    pub fn ping(&mut self, nonce: u64) -> Result<(), KernelError> {
        self.channel.send(&KernelToRenderer::Ping { nonce })?;
        if let RendererToKernel::Pong { .. } = self.read_any(DEFAULT_REQUEST_TIMEOUT)? {
            return Ok(());
        }
        self.kill_and_reap();
        Err(KernelError::ProtocolViolation("mismatched Pong nonce"))
    }

    /// Writes one command without waiting for the reply.
    ///
    /// A command longer than [`ae_ipc_schema::MAX_HTML_BYTES`] crosses in sealed
    /// shared memory, charged to this renderer until it answers.
    ///
    /// # Errors
    /// Returns [`KernelError`] when the command cannot be encoded or written, or
    /// [`KernelError::QueueFull`] when the renderer holds too many unanswered
    /// bytes already.
    pub fn send(&mut self, msg: &KernelToRenderer) -> Result<(), KernelError> {
        let payload = ae_ipc_schema::encode_kernel_message(msg).map_err(IpcError::from)?;
        if payload.len() <= ae_ipc_schema::MAX_HTML_BYTES {
            self.channel.send_raw(&payload)?;
            self.bulk.sent(msg, None);
            return Ok(());
        }
        self.bulk.admit(payload.len())?;
        let (announcement, ring) = ae_ipc::seal_bulk_command(&payload)?;
        self.channel.send_with_fd(&announcement, ring.raw_fd())?;
        self.bulk.sent(msg, Some((ring, payload.len())));
        Ok(())
    }

    /// Reads the next whole message, waiting up to `deadline` for it.
    ///
    /// A streamed answer keeps its progress when the deadline expires. A
    /// renderer that breaks the stream rules is terminated.
    fn receive(&mut self, deadline: Duration) -> Result<RendererToKernel, KernelError> {
        Ok(self.receive_sized(deadline)?.0)
    }

    /// [`Self::receive`] with the encoded length of the message.
    fn receive_sized(
        &mut self,
        deadline: Duration,
    ) -> Result<(RendererToKernel, usize), KernelError> {
        if let Some(message) = self.early.pop_front() {
            return Ok(message);
        }
        self.receive_wire_sized(deadline)
    }

    /// Reads the next complete message from the wire, passing streamed answers
    /// through the bulk ledger first.
    fn receive_wire_sized(
        &mut self,
        deadline: Duration,
    ) -> Result<(RendererToKernel, usize), KernelError> {
        let started = Instant::now();
        let mut remaining = deadline;
        while !remaining.is_zero() {
            let frame = match self.channel.recv_raw_within(remaining) {
                Ok(frame) => frame,
                Err(err) => return Err(self.read_failed(err)),
            };
            if let Some(message) = self.admit_answer(&frame)? {
                return Ok(message);
            }
            remaining = deadline.saturating_sub(started.elapsed());
        }
        self.bulk.expire(Instant::now());
        Err(KernelError::Timeout)
    }

    /// Frees what a read that failed leaves nobody to finish.
    fn read_failed(&mut self, err: IpcError) -> KernelError {
        if matches!(err, IpcError::Timeout) {
            self.bulk.expire(Instant::now());
        } else {
            self.release();
        }
        KernelError::from(err)
    }

    /// Releases what the kernel holds for a renderer that is gone.
    fn release(&mut self) {
        self.bulk.release();
        self.rings.clear();
        self.early.clear();
    }

    /// Decodes one inbound frame and passes it through the bulk ledger.
    fn admit_answer(
        &mut self,
        frame: &[u8],
    ) -> Result<Option<(RendererToKernel, usize)>, KernelError> {
        let message = ae_ipc_schema::decode_renderer_message(frame).map_err(IpcError::from)?;
        self.bulk
            .receive(message, frame.len())
            .inspect_err(|_| self.kill_and_reap())
    }

    /// Delivers a host-brokered `AEFB` font bundle over a read-only sealed SHM
    /// buffer (`R03`).
    ///
    /// # Errors
    /// Returns [`KernelError`] if the bundle exceeds [`ae_ipc_schema::MAX_FONT_SHM_BYTES`]
    /// or creating/sending the shared-memory descriptor fails.
    pub fn attach_font_bundle(&mut self, bundle: &[u8]) -> Result<(), KernelError> {
        if bundle.len() > ae_ipc_schema::MAX_FONT_SHM_BYTES {
            return Err(KernelError::Inbound("font bundle exceeds 64 MiB"));
        }
        let bytes = u32::try_from(bundle.len())
            .map_err(|_| KernelError::Inbound("font bundle overflow"))?;
        let ring = ae_ipc::shm::Ring::create_readonly("ae-fonts", bundle)
            .map_err(|_| KernelError::Inbound("font SHM create failed"))?;
        self.channel
            .send_with_fd(&KernelToRenderer::AttachFonts { bytes }, ring.raw_fd())?;
        Ok(())
    }

    /// Hands `view`'s next document its [`DocumentLoader`].
    ///
    /// # Errors
    /// Returns [`KernelError`] when the descriptor cannot be sent.
    pub fn attach_loader(
        &mut self,
        view: ViewId,
        loader: &DocumentLoader,
    ) -> Result<(), KernelError> {
        use std::os::fd::AsRawFd as _;
        let message = KernelToRenderer::AttachLoader {
            view,
            policy: loader.policy.clone(),
        };
        self.channel
            .send_with_fd(&message, loader.endpoint.as_raw_fd())?;
        Ok(())
    }

    /// Records, before it is sent there, that `view` shows the document at `url`
    /// under the top-level document at `top_url`; this fixes its storage key.
    pub(crate) fn bind_document(&self, view: ViewId, url: &str, top_url: &str) {
        if let Some(documents) = &self.documents {
            documents.bind(view.raw(), url, top_url);
        }
    }

    /// Sends `LoadDocument` inline when `html` fits [`ae_ipc_schema::MAX_HTML_BYTES`],
    /// or the URL and markup over a read-only sealed SHM buffer
    /// (`LoadDocumentShm`) otherwise (`R03`).
    ///
    /// # Errors
    /// Returns [`KernelError`] if `html` exceeds [`ae_ipc_schema::MAX_BULK_BYTES`],
    /// the renderer holds too many unanswered bytes, or transport fails.
    #[allow(clippy::too_many_arguments)]
    pub fn send_load_document(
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
        if html.len() <= ae_ipc_schema::MAX_HTML_BYTES {
            return self.send(&KernelToRenderer::LoadDocument {
                view,
                nav,
                task,
                request,
                url: url.to_owned(),
                html: html.to_owned(),
                scroll_x,
                scroll_y,
                first_frame,
            });
        }
        let length = |text: &str| {
            u32::try_from(text.len()).map_err(|_| KernelError::Inbound("document length overflow"))
        };
        let message = KernelToRenderer::LoadDocumentShm {
            view,
            nav,
            task,
            request,
            url_bytes: length(url)?,
            html_bytes: length(html)?,
            scroll_x,
            scroll_y,
            first_frame,
        };
        // Encoding checks both lengths before any memory is created for them.
        let payload = ae_ipc_schema::encode_kernel_message(&message).map_err(IpcError::from)?;
        let shared_bytes = url.len().saturating_add(html.len());
        self.bulk.admit(shared_bytes)?;
        let ring =
            ae_ipc::shm::Ring::create_readonly_from("ae-html", &[url.as_bytes(), html.as_bytes()])
                .map_err(|_| KernelError::Inbound("HTML SHM create failed"))?;
        self.channel.send_raw_with_fd(&payload, ring.raw_fd())?;
        self.bulk.sent(&message, Some((ring, shared_bytes)));
        Ok(())
    }

    /// Reads one reply if the child has already produced one.
    ///
    /// # Errors
    /// Returns [`KernelError`] on a transport failure.
    pub fn try_take(&mut self) -> Result<Option<RendererToKernel>, KernelError> {
        Ok(self.try_take_sized()?.map(|(message, _)| message))
    }

    /// [`Self::try_take`] with the encoded length of the message.
    fn try_take_sized(&mut self) -> Result<Option<(RendererToKernel, usize)>, KernelError> {
        if let Some(message) = self.early.pop_front() {
            return Ok(Some(message));
        }
        let started = Instant::now();
        while started.elapsed() < MAX_POLL_TIME {
            match self.channel.recv_raw_within(ae_ipc::PROBE_DEADLINE) {
                Ok(frame) => {
                    if let Some(message) = self.admit_answer(&frame)? {
                        return Ok(Some(message));
                    }
                }
                Err(err) => {
                    let timed_out = matches!(err, IpcError::Timeout);
                    let err = self.read_failed(err);
                    return if timed_out { Ok(None) } else { Err(err) };
                }
            }
        }
        Ok(None)
    }

    /// Blocks until the child produces one reply or `deadline` expires.
    ///
    /// Event-driven counterpart to [`Self::try_take`]: the kernel sleeps in the
    /// socket read instead of polling with fixed sleeps, while still retaining
    /// any partial frame across a deadline expiry.
    ///
    /// # Errors
    /// Returns [`KernelError`] on a transport failure.
    fn take_within(
        &mut self,
        deadline: Duration,
    ) -> Result<Option<(RendererToKernel, usize)>, KernelError> {
        let deadline = deadline.max(ae_ipc::PROBE_DEADLINE);
        match self.receive_sized(deadline) {
            Ok(message) => Ok(Some(message)),
            Err(KernelError::Timeout) => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// Reads one message with a deadline, for the lifecycle handshakes.
    fn read_any(&mut self, deadline: Duration) -> Result<RendererToKernel, KernelError> {
        self.receive(deadline)
    }

    /// Drops a view generation in the renderer (fire and forget, idempotent).
    ///
    /// # Errors
    /// Returns [`KernelError`] when the command cannot be written.
    pub fn destroy_view(&mut self, view: ViewId) -> Result<(), KernelError> {
        // The ring stays mapped: the view id survives the document swap.
        self.drop_view(view, true)
    }

    /// [`Self::destroy_view`] for a view that will have no further document:
    /// its frame ring goes too, here and in the renderer.
    ///
    /// # Errors
    /// Returns [`KernelError`] when the command cannot be written.
    pub fn close_view(&mut self, view: ViewId) -> Result<(), KernelError> {
        self.rings.remove(&view);
        self.drop_view(view, false)
    }

    fn drop_view(&mut self, view: ViewId, keep_ring: bool) -> Result<(), KernelError> {
        if let Some(documents) = &self.documents {
            documents.unbind(view.raw());
        }
        self.bulk.forget_view(view);
        let message = KernelToRenderer::DestroyView { view, keep_ring };
        Ok(self.channel.send(&message)?)
    }

    /// Cancels a task without waiting for its outcome.
    ///
    /// # Errors
    /// Returns [`KernelError`] when the command cannot be written.
    pub fn cancel(&mut self, task: TaskId) -> Result<(), KernelError> {
        self.bulk.cancel(task);
        Ok(self.channel.send(&KernelToRenderer::Cancel { task })?)
    }

    /// Reads until a non-frame terminal message arrives.
    #[allow(clippy::never_loop)]
    #[allow(clippy::too_many_lines)]
    /// Reads one whole frame for `expect`.
    #[allow(clippy::never_loop)]
    fn read_frame(
        &mut self,
        deadline: Duration,
        expect: &Expect,
    ) -> Result<InboundFrame, KernelError> {
        let started = Instant::now();
        let header = loop {
            let remaining = deadline.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                return Err(KernelError::Timeout);
            }
            match self.receive(remaining)? {
                RendererToKernel::FrameReady {
                    view,
                    nav,
                    frame,
                    copied,
                    damage,
                } => {
                    return self.read_ringed(view, nav, frame, copied, &damage, expect);
                }
                message @ RendererToKernel::FrameHeader { .. } => break message,
                RendererToKernel::Error { code, detail, .. } => {
                    return Err(KernelError::Renderer { code, detail });
                }
                RendererToKernel::Cancelled { .. } => return Err(KernelError::Exited),
                other => {
                    return Err(KernelError::ProtocolViolation(match other {
                        RendererToKernel::FrameChunk { .. } => "chunk without a header",
                        _ => "expected a frame header",
                    }));
                }
            }
        };
        let RendererToKernel::FrameHeader {
            view, nav, frame, ..
        } = header
        else {
            return Err(KernelError::Inbound("expected a frame header"));
        };
        let assembly = self.open_assembly(view, nav, frame, &header)?;
        self.finish_assembly(assembly, deadline, expect)
    }

    #[allow(clippy::unused_self)]
    fn open_assembly(
        &mut self,
        view: ViewId,
        nav: NavId,
        frame: FrameSeq,
        header: &RendererToKernel,
    ) -> Result<Assembly, KernelError> {
        let RendererToKernel::FrameHeader {
            width,
            height,
            stride,
            format,
            total_bytes,
            chunks,
            damage,
            paint_kind,
            ..
        } = header
        else {
            return Err(KernelError::Inbound("not a header"));
        };
        Assembly::begin(
            view,
            nav,
            frame,
            *width,
            *height,
            *stride,
            *format,
            *total_bytes,
            *chunks,
            *damage,
            *paint_kind,
        )
    }

    fn finish_assembly(
        &mut self,
        assembly: Assembly,
        deadline: Duration,
        expect: &Expect,
    ) -> Result<InboundFrame, KernelError> {
        Self::finish_assembly_with(assembly, deadline, expect, |remaining| {
            self.receive(remaining)
        })
    }

    pub(crate) fn finish_assembly_with(
        mut assembly: Assembly,
        deadline: Duration,
        expect: &Expect,
        mut next_message: impl FnMut(Duration) -> Result<RendererToKernel, KernelError>,
    ) -> Result<InboundFrame, KernelError> {
        let started = Instant::now();
        let frame = loop {
            if assembly.complete() {
                break assembly.finish()?;
            }
            let remaining = deadline.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                return Err(KernelError::Timeout);
            }
            match next_message(remaining)? {
                RendererToKernel::FrameChunk {
                    frame,
                    index,
                    bytes,
                    ..
                } => assembly.push(frame, index, &bytes)?,
                RendererToKernel::Error { code, detail, .. } => {
                    return Err(KernelError::Renderer { code, detail });
                }
                other => {
                    return Err(KernelError::ProtocolViolation(match other {
                        RendererToKernel::FrameHeader { .. } => "header inside a frame",
                        _ => "expected a frame chunk",
                    }));
                }
            }
        };
        Self::check_generation(expect, frame.view, frame.nav)?;
        Ok(frame)
    }

    #[allow(clippy::unused_self)]
    /// Asks the renderer to own a shared-memory ring for `view` and maps it.
    ///
    /// Returns `false` when the renderer cannot provide one, in which case the
    /// chunk path stays in force for that view.
    ///
    /// # Errors
    /// Returns [`KernelError`] on transport failure.
    pub fn attach_ring(
        &mut self,
        view: ViewId,
        width: u32,
        height: u32,
        deadline: Duration,
    ) -> Result<bool, KernelError> {
        let stride = width.saturating_mul(4);
        let bytes = u64::from(stride) * u64::from(height);
        let bytes = u32::try_from(bytes).unwrap_or(u32::MAX);
        // A resize changes the slot size; the old mapping cannot serve the new
        // extent, so replace it instead of writing past it.
        if let Some(state) = self.rings.get(&view)
            && state.width == width
            && state.height == height
        {
            return Ok(true);
        }
        self.rings.remove(&view);
        // The kernel creates the object: a sandboxed renderer's own registration
        // is not openable by name afterwards, a kernel one is.
        let ring = ae_ipc::shm::Ring::create("ae-ring-k", bytes as usize)
            .map_err(|_| KernelError::Inbound("ring create failed"))?;
        let raw_fd = ring.raw_fd();
        ring.check_magic()
            .map_err(|_| KernelError::Inbound("ring magic mismatch"))?;
        let name = ring.name().to_owned();
        self.rings.insert(
            view,
            RingState {
                ring,
                buffer: vec![0; bytes as usize],
                width,
                height,
                stride,
            },
        );
        // The descriptor rides on the message, so nothing has to resolve a name
        // across the sandbox boundary.
        self.channel
            .send_with_fd(&KernelToRenderer::AttachRing { view, name, bytes }, raw_fd)?;
        self.await_ring(view, deadline)
    }

    /// Waits for the child's answer to an attach. Requests may be in flight, so
    /// their replies can arrive first; those are kept for whoever reads next.
    fn await_ring(&mut self, view: ViewId, deadline: Duration) -> Result<bool, KernelError> {
        let started = Instant::now();
        loop {
            let remaining = deadline.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                return Err(KernelError::Timeout);
            }
            let (message, wire_bytes) = self.receive_wire_sized(remaining)?;
            match message {
                RendererToKernel::RingAttached { .. } => return Ok(true),
                RendererToKernel::RingFailed { detail, .. } => {
                    let _ = detail;
                    self.rings.remove(&view);
                    return Ok(false);
                }
                RendererToKernel::Error {
                    code,
                    detail,
                    request: 0,
                } => return Err(KernelError::Renderer { code, detail }),
                other => {
                    if self.early.len() >= MAX_EARLY_REPLIES {
                        return Err(KernelError::ProtocolViolation("expected a ring answer"));
                    }
                    self.early.push_back((other, wire_bytes));
                }
            }
        }
    }

    /// Whether `view` has a ring.
    #[must_use]
    pub fn has_ring(&self, view: ViewId) -> bool {
        self.rings.contains_key(&view)
    }

    /// Reads one ringed frame, applying its damage to the view buffer.
    fn read_ringed(
        &mut self,
        view: ViewId,
        nav: NavId,
        frame: FrameSeq,
        copied: u32,
        damage: &[(u32, u32, u32, u32)],
        expect: &Expect,
    ) -> Result<InboundFrame, KernelError> {
        Self::check_generation(expect, view, nav)?;
        let Some(state) = self.rings.get_mut(&view) else {
            return Err(KernelError::Inbound("frame names a view without a ring"));
        };
        let meta = state
            .ring
            .read_header()
            .map_err(|_| KernelError::Inbound("ring header unreadable"))?;
        if meta.frame != frame.raw() || meta.nav != nav.raw() {
            return Err(KernelError::Inbound(
                "ring header disagrees with the message",
            ));
        }
        if meta.width != state.width || meta.height != state.height || meta.stride != state.stride {
            return Err(KernelError::Inbound("ring header changed geometry"));
        }
        if meta.damage.len() != damage.len() {
            return Err(KernelError::Inbound("ring damage count disagrees"));
        }
        let mut expected = 0_u32;
        for (rect, wire) in meta.damage.iter().zip(damage) {
            if (rect.x, rect.y, rect.width, rect.height) != *wire {
                return Err(KernelError::Inbound(
                    "ring damage disagrees with the message",
                ));
            }
            if rect.x.saturating_add(rect.width) > state.width
                || rect.y.saturating_add(rect.height) > state.height
            {
                return Err(KernelError::Inbound("ring damage exceeds the frame"));
            }
            expected =
                expected.saturating_add(rect.width.saturating_mul(rect.height).saturating_mul(4));
        }
        if expected != copied || meta.copied != copied {
            return Err(KernelError::Inbound("ring copied byte count disagrees"));
        }
        // Empty damage is a legitimate "nothing changed" frame; the buffer stays
        // as it was and the host simply re-presents it.
        let slot = state.ring.slot();
        let row = usize::try_from(state.stride).unwrap_or(0);
        for rect in &meta.damage {
            let x0 = usize::try_from(rect.x).unwrap_or(0) * 4;
            let x1 = usize::try_from(rect.x.saturating_add(rect.width)).unwrap_or(0) * 4;
            for y in rect.y..rect.y.saturating_add(rect.height) {
                let at = usize::try_from(y).unwrap_or(0) * row;
                let (Some(src), Some(dst)) = (
                    slot.get(at + x0..at + x1),
                    state.buffer.get_mut(at + x0..at + x1),
                ) else {
                    return Err(KernelError::Inbound("ring damage outside the slot"));
                };
                dst.copy_from_slice(src);
            }
        }
        let _ = self
            .channel
            .send(&KernelToRenderer::FrameRelease { view, frame });
        let damage_rect = meta.damage.first().copied().map_or(
            DamageRect::full(state.width, state.height),
            |rect| DamageRect {
                x: rect.x,
                y: rect.y,
                width: rect.width,
                height: rect.height,
            },
        );
        Ok(InboundFrame {
            view,
            nav,
            frame,
            width: state.width,
            height: state.height,
            damage: damage_rect,
            paint_kind: 1,
            pixels: state.buffer.clone(),
            ringed: true,
        })
    }

    /// Reads the frame that follows a terminal reply.
    ///
    /// # Errors
    /// Returns [`KernelError`] on transport failure or a malformed frame.
    pub fn read_following_frame(
        &mut self,
        view: ViewId,
        nav: NavId,
        deadline: Duration,
    ) -> Result<InboundFrame, KernelError> {
        self.read_frame(deadline, &Expect::view(view, nav))
    }

    /// Finishes a frame whose start message the caller already consumed.
    ///
    /// # Errors
    /// Returns [`KernelError`] on transport or validation failure.
    pub fn complete_frame(
        &mut self,
        view: ViewId,
        nav: NavId,
        start: &RendererToKernel,
        deadline: Duration,
    ) -> Result<InboundFrame, KernelError> {
        let expect = Expect::view(view, nav);
        match start {
            RendererToKernel::FrameReady {
                frame,
                copied,
                damage,
                ..
            } => self.read_ringed(view, nav, *frame, *copied, damage, &expect),
            RendererToKernel::FrameHeader { frame, .. } => {
                let assembly = self.open_assembly(view, nav, *frame, start)?;
                self.finish_assembly(assembly, deadline, &expect)
            }
            _ => Err(KernelError::ProtocolViolation("not a frame start")),
        }
    }

    /// Consumes one expired reply, discarding its frame, if anything is queued.
    ///
    /// # Errors
    /// Returns [`KernelError`] on a transport failure or protocol violation.
    fn drain_inflight(&mut self, deadline: Duration) -> Result<(), KernelError> {
        let started = Instant::now();
        let mut chunks_left: Option<u16> = None;
        loop {
            if chunks_left == Some(0) {
                return Ok(());
            }
            let remaining = deadline.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                return Err(KernelError::Timeout);
            }
            match self.receive(remaining) {
                Err(KernelError::Timeout) | Ok(RendererToKernel::FrameReady { .. }) => {
                    return Ok(());
                }
                Err(err) => return Err(err),
                Ok(RendererToKernel::FrameHeader { chunks, .. }) => chunks_left = Some(chunks),
                Ok(RendererToKernel::FrameChunk { .. }) => match chunks_left {
                    Some(left) => chunks_left = Some(left.saturating_sub(1)),
                    None => return Ok(()),
                },
                Ok(RendererToKernel::Error { code, detail, .. }) => {
                    return Err(KernelError::Renderer { code, detail });
                }
                // A non-frame terminal without a frame ends the expired reply.
                Ok(_) => {
                    if chunks_left.is_none() {
                        return Ok(());
                    }
                }
            }
        }
    }

    fn check_view(expect: &Expect, view: ViewId) -> Result<(), KernelError> {
        match expect.view {
            Some(expected) if expected != view => {
                Err(KernelError::ProtocolViolation("reply names another view"))
            }
            _ => Ok(()),
        }
    }

    fn check_generation(expect: &Expect, view: ViewId, nav: NavId) -> Result<(), KernelError> {
        Self::check_view(expect, view)?;
        if let Some(expected) = expect.nav
            && expected != nav
        {
            return Err(KernelError::ProtocolViolation(
                "reply names another navigation",
            ));
        }
        Ok(())
    }

    /// Requests graceful shutdown and waits for child exit.
    ///
    /// # Errors
    /// Returns [`KernelError`] if the child fails to acknowledge shutdown cleanly.
    pub fn shutdown(mut self) -> Result<std::process::ExitStatus, KernelError> {
        // An expired reply may still be queued; discard it before the ack.
        if self.pending_reply {
            let _ = self.drain_inflight(Duration::from_millis(500));
        }
        self.channel.send(&KernelToRenderer::Shutdown {
            reason: ShutdownReason::Clean,
        })?;
        let started = Instant::now();
        loop {
            let remaining = HANDSHAKE_TIMEOUT.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                self.kill_and_reap();
                return Err(KernelError::Timeout);
            }
            match self.channel.recv_within(remaining) {
                Ok(RendererToKernel::ShuttingDown { .. }) | Err(IpcError::Closed) => break,
                // Anything still in flight from an earlier request.
                Ok(_) => {}
                Err(err) => {
                    self.kill_and_reap();
                    return Err(KernelError::from(err));
                }
            }
        }
        match &mut self.endpoint {
            RendererEndpoint::Child(child) => Ok(child.wait().map_err(IpcError::from)?),
            RendererEndpoint::SocketWorker(worker) => {
                if let Some(join) = worker.take()
                    && !matches!(join.join(), Ok(true))
                {
                    return Err(KernelError::ProtocolViolation(
                        "socket renderer worker exited abnormally",
                    ));
                }
                Ok(zero_exit_status())
            }
        }
    }

    /// Whether the child has already exited.
    ///
    /// # Errors
    /// Returns [`KernelError::Ipc`] when `waitpid` fails.
    pub fn try_exit_status(&mut self) -> Result<Option<std::process::ExitStatus>, KernelError> {
        match &mut self.endpoint {
            RendererEndpoint::Child(child) => Ok(child.try_wait().map_err(IpcError::from)?),
            RendererEndpoint::SocketWorker(worker) => match worker {
                Some(join) if join.is_finished() => {
                    let finished = worker.take().is_some();
                    Ok(finished.then_some(zero_exit_status()))
                }
                _ => Ok(None),
            },
        }
    }

    fn kill_and_reap(&mut self) {
        self.release();
        match &mut self.endpoint {
            RendererEndpoint::Child(child) => {
                // Waits for the worker's socket end of file so a replacement
                // renderer cannot overlap a worker that outlives its
                // supervisor by a moment (Linux PID-namespace spawns).
                let _ = ae_sandbox::terminate_child(child, &mut self.channel, CHILD_EXIT_DEADLINE);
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
            let _ = ae_sandbox::terminate_child(child, &mut self.channel, CHILD_EXIT_DEADLINE);
        }
    }
}

#[cfg(unix)]
fn zero_exit_status() -> std::process::ExitStatus {
    use std::os::unix::process::ExitStatusExt;
    std::process::ExitStatus::from_raw(0)
}

/// Which generation an expected reply must name.
#[derive(Debug, Default, Clone, Copy)]
struct Expect {
    view: Option<ViewId>,
    nav: Option<NavId>,
}

impl Expect {
    const fn view(view: ViewId, nav: NavId) -> Self {
        Self {
            view: Some(view),
            nav: Some(nav),
        }
    }
}

/// Manages sandboxed renderer processes and a pre-warmed spare pool for sub-5ms launch.
#[derive(Debug)]
pub struct RendererPool {
    backend: PoolBackend,
    next_process_id: u64,
    next_capability_seed: u64,
    spare: Option<RendererHandle>,
    offer: (u16, u16),
    /// Ephemeral databases for the renderers this pool assigns, from first use.
    databases: Option<Arc<DatabaseBroker>>,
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
            databases: None,
            offer: (PROTOCOL_MIN_VERSION, PROTOCOL_MAX_VERSION),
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
            databases: None,
            offer: (PROTOCOL_MIN_VERSION, PROTOCOL_MAX_VERSION),
        }
    }

    /// Overrides the version range this pool offers during handshake.
    ///
    /// Used to prove that a version the renderer does not speak fails cleanly.
    #[must_use]
    pub const fn with_offer(mut self, min_version: u16, max_version: u16) -> Self {
        self.offer = (min_version, max_version);
        self
    }

    pub(crate) fn from_backend(backend: PoolBackend, offer: (u16, u16)) -> Self {
        Self {
            backend,
            next_process_id: 1,
            next_capability_seed: 0x1000_0001,
            spare: None,
            databases: None,
            offer,
        }
    }

    pub(crate) const fn set_counters(&mut self, next_process_id: u64, next_capability_seed: u64) {
        self.next_process_id = next_process_id;
        self.next_capability_seed = next_capability_seed;
    }

    pub(crate) const fn next_process_id(&self) -> u64 {
        self.next_process_id
    }

    pub(crate) const fn next_capability_seed(&self) -> u64 {
        self.next_capability_seed
    }

    /// Version range this pool offers.
    #[must_use]
    pub const fn offer(&self) -> (u16, u16) {
        self.offer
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
        let databases = self.databases.get_or_insert_with(DatabaseBroker::in_memory);
        handle.assign_site_with_databases(partition_id, site, token, databases)?;
        Ok(handle)
    }

    pub(crate) fn spawn_verified_renderer(&mut self) -> Result<RendererHandle, KernelError> {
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
                let join = std::thread::Builder::new()
                    .stack_size(stack::PAGE_THREAD_BYTES)
                    .spawn(move || {
                        stack::declare_thread(stack::PAGE_THREAD_BYTES);
                        run_socket_renderer_worker(renderer_channel)
                    })
                    .map_err(IpcError::from)?;
                (RendererEndpoint::SocketWorker(Some(join)), kernel_channel)
            }
        };

        let negotiation = Self::negotiate(&mut channel, self.offer);
        let accepted = match negotiation {
            Ok(accepted) => accepted,
            Err(err) => {
                let mut handle = RendererHandle {
                    process_id,
                    assigned_site: None,
                    endpoint,
                    channel,
                    accepted_version: PROTOCOL_MIN_VERSION,
                    pending_reply: false,
                    rings: HashMap::new(),
                    early: VecDeque::new(),
                    documents: None,
                    bulk: bulk::BulkLedger::default(),
                };
                handle.kill_and_reap();
                return Err(err);
            }
        };

        channel.send(&KernelToRenderer::InitRenderer {
            process_id,
            protocol_version: accepted,
        })?;

        let mut handle = RendererHandle {
            process_id,
            assigned_site: None,
            endpoint,
            channel,
            accepted_version: accepted,
            pending_reply: false,
            rings: HashMap::new(),
            early: VecDeque::new(),
            documents: None,
            bulk: bulk::BulkLedger::default(),
        };

        match handle.channel.recv_within(HANDSHAKE_TIMEOUT) {
            Ok(RendererToKernel::RendererReady {
                process_id: ready_pid,
                sandbox_enforced: true,
            }) if ready_pid == process_id => Ok(handle),
            Ok(RendererToKernel::RendererReady {
                sandbox_enforced: false,
                ..
            }) => {
                handle.kill_and_reap();
                Err(KernelError::ProtocolViolation(
                    "renderer sandbox not enforced (not isolated)",
                ))
            }
            Ok(_) => {
                handle.kill_and_reap();
                Err(KernelError::ProtocolViolation(
                    "unexpected renderer handshake response",
                ))
            }
            Err(err) => {
                handle.kill_and_reap();
                Err(KernelError::from(err))
            }
        }
    }

    /// Runs the version handshake. `Reject` and an out-of-range acceptance both
    /// fail closed.
    fn negotiate(channel: &mut KernelChannel, offer: (u16, u16)) -> Result<u16, KernelError> {
        let local = (PROTOCOL_MIN_VERSION, PROTOCOL_MAX_VERSION);
        channel.send(&KernelToRenderer::Hello {
            min_version: offer.0,
            max_version: offer.1,
        })?;
        match channel.recv_within(HANDSHAKE_TIMEOUT)? {
            RendererToKernel::HelloAck { accepted_version } => {
                if accepted_version < local.0
                    || accepted_version > local.1
                    || accepted_version < offer.0
                    || accepted_version > offer.1
                {
                    return Err(KernelError::Negotiation {
                        offered: offer,
                        spoke: local,
                    });
                }
                Ok(accepted_version)
            }
            RendererToKernel::Reject {
                min_version,
                max_version,
            } => Err(KernelError::Negotiation {
                offered: offer,
                spoke: (min_version, max_version),
            }),
            _ => Err(KernelError::ProtocolViolation(
                "renderer did not answer the handshake",
            )),
        }
    }

    pub(crate) fn mint_capability_token(&mut self) -> CapabilityToken {
        let raw = self.next_capability_seed.max(1);
        self.next_capability_seed = raw.wrapping_add(0x9E37_79B9_7F4A_7C15).max(1);
        let non_zero = NonZeroU64::new(raw).unwrap_or(NonZeroU64::MIN);
        CapabilityToken::from_non_zero(non_zero)
    }

    /// Maximum usable frame byte length, for hosts sizing surfaces.
    #[must_use]
    pub const fn max_frame_bytes() -> usize {
        MAX_FRAME_BYTES
    }
}

/// Answers a stale generation the way a real child does, returning whether the
/// worker should keep running.
fn stub_matches(
    current: Option<&(ViewId, NavId)>,
    view: ViewId,
    nav: NavId,
    channel: &mut RendererChannel,
) -> bool {
    if current == Some(&(view, nav)) {
        return true;
    }
    channel
        .send(&RendererToKernel::Error {
            code: ErrorCode::StaleGeneration,
            request: 0,
            detail: "stub stale".to_owned(),
        })
        .is_ok()
}

/// In-process peer used by the socket-worker backend. Speaks the same protocol,
/// including negotiation, but performs no document work.
#[allow(clippy::too_many_lines)]
fn run_socket_renderer_worker(mut channel: RendererChannel) -> bool {
    let accepted = match channel.recv() {
        Ok(KernelToRenderer::Hello {
            min_version,
            max_version,
        }) => match negotiate_version(
            (PROTOCOL_MIN_VERSION, PROTOCOL_MAX_VERSION),
            (min_version, max_version),
            PROTOCOL_MAX_VERSION,
        ) {
            Ok(accepted) => {
                if channel
                    .send(&RendererToKernel::HelloAck {
                        accepted_version: accepted,
                    })
                    .is_err()
                {
                    return false;
                }
                accepted
            }
            Err(_) => {
                return channel
                    .send(&RendererToKernel::Reject {
                        min_version: PROTOCOL_MIN_VERSION,
                        max_version: PROTOCOL_MAX_VERSION,
                    })
                    .is_ok();
            }
        },
        _ => return false,
    };
    let process_id = match channel.recv() {
        Ok(KernelToRenderer::InitRenderer {
            process_id,
            protocol_version,
        }) if protocol_version == accepted => process_id,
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
    // The worker is a document-free stub: it answers every query so kernel
    // paths can be tested without a sandboxed binary, and it still enforces the
    // generation check a real child enforces.
    let mut current: Option<(ViewId, NavId)> = None;
    let mut seq = 0_u64;
    let mut stub_frame = |channel: &mut RendererChannel, view: ViewId, nav: NavId| -> bool {
        seq = seq.saturating_add(1);
        let Some(frame) = FrameSeq::new(seq.max(1)) else {
            return false;
        };
        channel
            .send(&RendererToKernel::FrameHeader {
                view,
                nav,
                frame,
                width: 2,
                height: 2,
                stride: 8,
                format: ae_ipc_schema::PixelFormat::Rgba8,
                total_bytes: 16,
                chunks: 1,
                damage: DamageRect::full(2, 2),
                paint_kind: 1,
            })
            .and_then(|()| {
                channel.send(&RendererToKernel::FrameChunk {
                    view,
                    frame,
                    index: 0,
                    bytes: vec![9; 16],
                })
            })
            .is_ok()
    };
    loop {
        let () = match channel.recv() {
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
            Ok(KernelToRenderer::Shutdown { reason }) => {
                return channel
                    .send(&RendererToKernel::ShuttingDown { reason })
                    .is_ok();
            }
            Ok(KernelToRenderer::LoadDocument {
                view,
                nav,
                request,
                html,
                ..
            }) => {
                current = Some((view, nav));
                let mutations = u32::try_from(html.matches('<').count()).unwrap_or(0);
                if channel
                    .send(&RendererToKernel::DocLoaded {
                        view,
                        nav,
                        request,
                        dom_mutations: mutations,
                        script_errors: 0,
                        elapsed_us: 0,
                    })
                    .is_err()
                    || !stub_frame(&mut channel, view, nav)
                {
                    return false;
                }
            }
            Ok(KernelToRenderer::Eval {
                view, nav, request, ..
            }) => {
                if !stub_matches(current.as_ref(), view, nav, &mut channel) {
                    return false;
                }
                if channel
                    .send(&RendererToKernel::EvalDone {
                        view,
                        nav,
                        task: TaskId::FIRST,
                        request,
                        value: "stub".to_owned(),
                        dom_mutations: 0,
                        painted: false,
                    })
                    .is_err()
                {
                    return false;
                }
            }
            Ok(KernelToRenderer::HitTest {
                view,
                nav,
                request,
                x,
                y,
            }) => {
                if !stub_matches(current.as_ref(), view, nav, &mut channel) {
                    return false;
                }
                if channel
                    .send(&RendererToKernel::HitTestDone {
                        view,
                        nav,
                        request,
                        found: true,
                        tag: "a".to_owned(),
                        dom_id: "stub".to_owned(),
                        handle: 1,
                        href: String::new(),
                        x,
                        y,
                        width: 10.0,
                        height: 10.0,
                    })
                    .is_err()
                {
                    return false;
                }
            }
            Ok(KernelToRenderer::Focusables { view, nav, request }) => {
                if !stub_matches(current.as_ref(), view, nav, &mut channel) {
                    return false;
                }
                if channel
                    .send(&RendererToKernel::FocusablesDone {
                        view,
                        nav,
                        request,
                        stops: vec![ae_ipc_schema::FocusStop {
                            id: 1,
                            handle: 1,
                            label: "a#stub".to_owned(),
                        }],
                    })
                    .is_err()
                {
                    return false;
                }
            }
            Ok(KernelToRenderer::VisibleText { view, nav, request }) => {
                if !stub_matches(current.as_ref(), view, nav, &mut channel) {
                    return false;
                }
                if channel
                    .send(&RendererToKernel::VisibleTextDone {
                        view,
                        nav,
                        request,
                        text: "stub text".to_owned(),
                    })
                    .is_err()
                {
                    return false;
                }
            }
            Ok(KernelToRenderer::Accessibility { view, nav, request }) => {
                if !stub_matches(current.as_ref(), view, nav, &mut channel) {
                    return false;
                }
                if channel
                    .send(&RendererToKernel::AccessibilityDone {
                        view,
                        nav,
                        request,
                        nodes: vec![A11yNode {
                            id: 1,
                            role: "button".to_owned(),
                            level: 0,
                            name: "stub button".to_owned(),
                            description: String::new(),
                            dom_id: "stub".to_owned(),
                            handle: 1,
                            focused: true,
                            x: 0.0,
                            y: 0.0,
                            width: 10.0,
                            height: 10.0,
                        }],
                    })
                    .is_err()
                {
                    return false;
                }
            }
            Ok(
                KernelToRenderer::Pointer {
                    view, nav, request, ..
                }
                | KernelToRenderer::Key {
                    view, nav, request, ..
                }
                | KernelToRenderer::Ime {
                    view, nav, request, ..
                },
            ) => {
                if !stub_matches(current.as_ref(), view, nav, &mut channel) {
                    return false;
                }
                if channel
                    .send(&RendererToKernel::InputDone {
                        view,
                        nav,
                        request,
                        changed: true,
                        painted: false,
                        allowed: true,
                        hover_changed: false,
                    })
                    .is_err()
                {
                    return false;
                }
            }
            Ok(KernelToRenderer::Scroll { view, .. }) => {
                let Some((_, nav)) = current else {
                    return false;
                };
                if !stub_frame(&mut channel, view, nav) {
                    return false;
                }
            }
            Ok(KernelToRenderer::Tick {
                view,
                nav,
                task,
                request,
                ..
            }) => {
                if !stub_matches(current.as_ref(), view, nav, &mut channel) {
                    return false;
                }
                if channel
                    .send(&RendererToKernel::TickDone {
                        view,
                        nav,
                        task,
                        request,
                        dom_mutations: 0,
                        painted: false,
                        callbacks_ran: false,
                        active_dom_animations: false,
                    })
                    .is_err()
                {
                    return false;
                }
            }
            Ok(KernelToRenderer::Dom {
                view,
                nav,
                request,
                op,
            }) => {
                if !stub_matches(current.as_ref(), view, nav, &mut channel) {
                    return false;
                }
                let result = stub_dom_result(&op);
                if channel
                    .send(&RendererToKernel::DomDone {
                        view,
                        nav,
                        request,
                        result,
                    })
                    .is_err()
                {
                    return false;
                }
            }
            // The stub draws into no ring, and says so as a child does.
            Ok(KernelToRenderer::AttachRing { view, .. }) => {
                if channel
                    .send(&RendererToKernel::RingFailed {
                        view,
                        detail: "stub renderer".to_owned(),
                    })
                    .is_err()
                {
                    return false;
                }
            }
            Ok(_) => {}
            Err(_) => return false,
        };
    }
}

fn stub_dom_result(op: &ae_ipc_schema::DomOp) -> ae_ipc_schema::DomResult {
    use ae_ipc_schema::{DocumentState, DomOp, DomResult};
    match op {
        DomOp::State { now_ms } => DomResult::State(DocumentState {
            scroll_x: 0,
            scroll_y: 0,
            focused_handle: None,
            focused_id: String::new(),
            focused_tag: String::new(),
            focused_input_type: String::new(),
            focused_has_link: false,
            focused_is_password: false,
            focused_is_text_entry: false,
            focused_is_editable: false,
            has_selected_text: false,
            selected_fragments: 0,
            hovered_handle: None,
            active_transitions: false,
            pending_animation_events: false,
            next_wake_deadline_ms: Some(*now_ms),
            title: String::new(),
            history_index: 0,
            history_length: 1,
        }),
        DomOp::Selection(_) => DomResult::Selection(ae_ipc_schema::SelectionReport {
            changed: true,
            selected_text: "stub".to_owned(),
            copied_text: "stub".to_owned(),
            highlighted_fragments: 1,
        }),
        DomOp::FindText { .. } => DomResult::Find(Vec::new()),
        DomOp::Geometry(_) => DomResult::Geometry(ae_ipc_schema::GeometryReport {
            found: true,
            handle: 1,
            x: 0.0,
            y: 0.0,
            width: 10.0,
            height: 10.0,
        }),
        DomOp::Activate(_) => DomResult::Activation(ae_ipc_schema::ActivationResult::None),
        DomOp::Focus(_) => DomResult::Focus {
            focused: None,
            focused_id: String::new(),
        },
        DomOp::Editable(_) | DomOp::ReadText(_) => DomResult::Text {
            text: "stub".to_owned(),
        },
        DomOp::ControlWrite { .. } => DomResult::Ack { changed: true },
        DomOp::TakeNavigation => DomResult::Navigation { pending: None },
    }
}

/// Frame geometry a host asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Extent {
    /// Device pixel width.
    pub width: u32,
    /// Device pixel height.
    pub height: u32,
    /// Device scale in thousandths.
    pub scale_milli: u32,
}

impl Extent {
    /// Creates an extent.
    #[must_use]
    pub const fn new(width: u32, height: u32, scale_milli: u32) -> Self {
        Self {
            width,
            height,
            scale_milli,
        }
    }
}

/// Damage rectangle alias kept for host-side signatures.
pub type Damage = DamageRect;
