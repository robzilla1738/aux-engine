#![forbid(unsafe_code)]

//! Sandboxed child renderer process entry point.
//!
//! Enforces the OS sandbox (`SandboxProfile::Renderer`) immediately on startup
//! before decoding a single byte from the kernel IPC channel, negotiates a
//! protocol version, locks to one site, then owns every untrusted document
//! operation: parsing, DOM, JavaScript, style, layout, paint and rasterization.
//! The kernel receives damage-bounded pixel chunks and presents them.
//!
//! # Cancellation and bounds
//!
//! A dedicated IPC reader thread drains incoming commands while the main thread
//! runs scripts. When `Cancel` or `Shutdown` arrives for the active task, the
//! reader thread flips the JS VM's `Arc<AtomicBool>` interrupt flag immediately
//! so runaway scripts unwind at the next safepoint instead of blocking the
//! renderer forever. Commands that arrive mid-task are parked in a queue capped
//! at [`MAX_PENDING_COMMANDS`] per view; beyond that the newest command is
//! dropped and reported as `Error { code: QueueFull }` naming its request.

mod loader;
mod page;

use std::collections::{HashMap, VecDeque};
use std::os::fd::OwnedFd;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

use ae_base::{ProcessId, SiteKey};
use ae_ipc::{IpcError, RendererChannel, RendererWriter};
use ae_ipc_schema::{
    ErrorCode, FrameSeq, KernelToRenderer, MAX_CHUNK_BYTES, MAX_INLINE_ANSWER_BYTES,
    MAX_PENDING_COMMANDS, NavId, PROTOCOL_LEGACY_VERSION, PROTOCOL_MAX_VERSION,
    PROTOCOL_MIN_VERSION, PROTOCOL_MISMATCH_EXIT, PROTOCOL_VERSION, PixelFormat, RendererToKernel,
    ShutdownReason, TaskId, ViewId, WireError, negotiate_version,
};
use ae_sandbox::{SandboxProfile, apply_current_process_sandbox, run_sandbox_self_test};
use loader::LoaderClient;
use page::{DocumentNetwork, FRAME_FORMAT, Page, stride};

/// Exit code for a renderer that broke the protocol or lost its site lock.
const EXIT_PROTOCOL_VIOLATION: u8 = 4;

/// Exit code for an unrecoverable internal failure.
const EXIT_INTERNAL: u8 = 5;

/// Renderer failure modes.
struct Fail {
    code: ErrorCode,
    detail: String,
}

impl Fail {
    fn new(code: ErrorCode, detail: impl Into<String>) -> Self {
        Self {
            code,
            detail: detail.into(),
        }
    }
}

impl std::fmt::Display for Fail {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{:?}: {}", self.code, self.detail)
    }
}

impl From<ae_ipc_schema::WireError> for Fail {
    fn from(err: ae_ipc_schema::WireError) -> Self {
        Self::new(ErrorCode::UnexpectedMessage, err.to_string())
    }
}

impl From<page::PageError> for Fail {
    fn from(err: page::PageError) -> Self {
        Self::new(err.code, err.detail)
    }
}

impl From<IpcError> for Fail {
    fn from(err: IpcError) -> Self {
        Self::new(ErrorCode::UnexpectedMessage, err.to_string())
    }
}

#[allow(clippy::print_stderr)]
fn main() -> ExitCode {
    ae_base::stack::declare_main_thread();
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            // stderr is inherited by the kernel terminal; never a protocol channel.
            eprintln!("ae-renderer: {err}");
            ExitCode::from(exit_code_for(&err))
        }
    }
}

/// Handshake failures carry their own exit code so a supervisor can classify
/// the death without parsing stderr.
fn exit_code_for(err: &Fail) -> u8 {
    match err.code {
        ErrorCode::UnexpectedMessage if err.detail.starts_with("protocol ") => {
            PROTOCOL_MISMATCH_EXIT
        }
        ErrorCode::UnexpectedMessage => EXIT_PROTOCOL_VIOLATION,
        _ => EXIT_INTERNAL,
    }
}

fn run() -> Result<(), Fail> {
    apply_current_process_sandbox(SandboxProfile::Renderer)
        .map_err(|err| Fail::new(ErrorCode::UnexpectedMessage, err.to_string()))?;
    let report = run_sandbox_self_test();
    let sandbox_enforced = report.is_enforced();
    if !sandbox_enforced {
        let failed = report.failed_checks.join(", ");
        // On macOS, a failed self-test stops immediately before reading any IPC message.
        if cfg!(target_os = "macos") {
            return Err(Fail::new(
                ErrorCode::UnexpectedMessage,
                format!("not isolated: sandbox checks failed ({failed})"),
            ));
        }
    }

    let mut channel = RendererChannel::from_inherited_env()?;
    let opener = channel.recv_raw()?;
    // `process_id` is echoed back inside the handshake itself.
    let (wire, _process_id) = handshake(&mut channel, &opener, sandbox_enforced)?;
    if !sandbox_enforced {
        let failed = report.failed_checks.join(", ");
        return Err(Fail::new(
            ErrorCode::UnexpectedMessage,
            format!("not isolated: OS sandbox not enforced ({failed})"),
        ));
    }

    let mut writer = channel.split_writer()?;
    let control = Arc::new(ControlState::new());
    let reader_control = Arc::clone(&control);
    let _reader = std::thread::Builder::new()
        .name("ae-renderer-ipc".to_owned())
        .spawn(move || reader_loop(channel, wire, &reader_control))
        .map_err(|err| Fail::new(ErrorCode::UnexpectedMessage, err.to_string()))?;

    let mut state = State::default();
    loop {
        let (queued, dropped) = control.next_command()?;
        for request in dropped {
            send(
                &mut writer,
                wire,
                &RendererToKernel::Error {
                    code: ErrorCode::QueueFull,
                    request,
                    detail: "command queue full".to_owned(),
                },
            )?;
        }
        let (command, fd) = match queued {
            QueuedCommand::Command { cmd, fd } => (cmd, fd),
            QueuedCommand::Cancelled { task, request } => {
                send(
                    &mut writer,
                    wire,
                    &RendererToKernel::Cancelled { task, request },
                )?;
                continue;
            }
        };
        if let Some(reason) = state.dispatch(&mut writer, command, fd, &control, wire)? {
            return match reason {
                ShutdownReason::ProtocolViolation => Err(Fail::new(
                    ErrorCode::UnexpectedMessage,
                    "protocol violation reported to kernel",
                )),
                other => {
                    send(
                        &mut writer,
                        wire,
                        &RendererToKernel::ShuttingDown { reason: other },
                    )?;
                    Ok(())
                }
            };
        }
    }
}

/// Returns the cancellable task id of commands that execute page script.
const fn command_task(cmd: &KernelToRenderer) -> Option<TaskId> {
    match cmd {
        KernelToRenderer::LoadDocument { task, .. }
        | KernelToRenderer::LoadDocumentShm { task, .. }
        | KernelToRenderer::Eval { task, .. }
        | KernelToRenderer::Tick {
            task,
            advance_clock_only: false,
            ..
        } => Some(*task),
        _ => None,
    }
}

/// The request a command opens, or 0 for commands without one.
fn command_request(cmd: &KernelToRenderer) -> u64 {
    cmd.request_route().map_or(0, |(request, _)| request)
}

/// Currently executing cancellable task and its JS VM interrupt handle.
struct ActiveTask {
    task: TaskId,
    interrupt: Option<Arc<AtomicBool>>,
    /// Loader the task may be waiting on.
    loader: Option<Arc<LoaderClient>>,
    cancelled: bool,
}

impl ActiveTask {
    /// Interrupts the task's script and whatever load it waits for.
    fn stop(&mut self) {
        self.cancelled = true;
        if let Some(flag) = &self.interrupt {
            flag.store(true, Ordering::Release);
        }
        if let Some(loader) = &self.loader {
            loader.stop();
        }
    }
}

enum QueuedCommand {
    Command {
        cmd: KernelToRenderer,
        fd: Option<OwnedFd>,
    },
    Cancelled {
        task: TaskId,
        request: u64,
    },
}

struct CommandQueue {
    items: VecDeque<QueuedCommand>,
    /// Requests of the commands dropped since the last one was taken; 0 stands
    /// for any number of commands that open no request.
    dropped: Vec<u64>,
    closed: bool,
    fatal: Option<Fail>,
}

impl CommandQueue {
    /// Parks `cmd` behind the commands already waiting, unless its view has as
    /// many waiting as it may. Destroying a view is always accepted: it is what
    /// frees the view and its queue.
    fn park(&mut self, cmd: KernelToRenderer, fd: Option<OwnedFd>) {
        let view = cmd.view();
        let waiting = self
            .items
            .iter()
            .filter(|item| matches!(item, QueuedCommand::Command { cmd, .. } if cmd.view() == view))
            .count();
        if waiting < MAX_PENDING_COMMANDS || matches!(cmd, KernelToRenderer::DestroyView { .. }) {
            self.items.push_back(QueuedCommand::Command { cmd, fd });
            return;
        }
        let request = command_request(&cmd);
        if request != 0 || !self.dropped.contains(&0) {
            self.dropped.push(request);
        }
    }
}

/// Shared IPC queue and active-task interrupt state.
///
/// Lock order invariant: always lock `queue` before `active` to prevent deadlock.
struct ControlState {
    queue: Mutex<CommandQueue>,
    active: Mutex<Option<ActiveTask>>,
    wake: Condvar,
}

impl ControlState {
    fn new() -> Self {
        Self {
            queue: Mutex::new(CommandQueue {
                items: VecDeque::new(),
                dropped: Vec::new(),
                closed: false,
                fatal: None,
            }),
            active: Mutex::new(None),
            wake: Condvar::new(),
        }
    }

    /// Blocks until a command arrives, returning the requests dropped from a
    /// full queue.
    /// When the popped command is cancellable, `active` is installed before
    /// releasing `queue` so a concurrent `Cancel` can never fall between them.
    fn next_command(&self) -> Result<(QueuedCommand, Vec<u64>), Fail> {
        let mut guard = self
            .queue
            .lock()
            .map_err(|_| Fail::new(ErrorCode::UnexpectedMessage, "command queue poisoned"))?;
        loop {
            if let Some(item) = guard.items.pop_front() {
                let dropped = std::mem::take(&mut guard.dropped);
                if let QueuedCommand::Command { cmd, .. } = &item
                    && let Some(task) = command_task(cmd)
                {
                    let mut active = self.active.lock().map_err(|_| {
                        Fail::new(ErrorCode::UnexpectedMessage, "active task lock poisoned")
                    })?;
                    *active = Some(ActiveTask {
                        task,
                        interrupt: None,
                        loader: None,
                        cancelled: false,
                    });
                }
                return Ok((item, dropped));
            }
            if let Some(err) = guard.fatal.take() {
                return Err(err);
            }
            if guard.closed {
                return Err(Fail::new(
                    ErrorCode::UnexpectedMessage,
                    IpcError::Closed.to_string(),
                ));
            }
            guard = self
                .wake
                .wait(guard)
                .map_err(|_| Fail::new(ErrorCode::UnexpectedMessage, "command queue poisoned"))?;
        }
    }

    fn attach_interrupt(&self, flag: Arc<AtomicBool>, loader: Option<Arc<LoaderClient>>) {
        if let Ok(mut guard) = self.active.lock()
            && let Some(active) = guard.as_mut()
        {
            if active.cancelled {
                flag.store(true, Ordering::Release);
                if let Some(loader) = &loader {
                    loader.stop();
                }
            }
            active.interrupt = Some(flag);
            active.loader = loader;
        }
    }

    fn finish_active(&self) -> bool {
        let Ok(mut guard) = self.active.lock() else {
            return false;
        };
        let Some(active) = guard.take() else {
            return false;
        };
        if let Some(flag) = active.interrupt {
            flag.store(false, Ordering::Release);
        }
        if let Some(loader) = active.loader {
            loader.resume();
        }
        active.cancelled
    }

    fn handle_cancel(&self, task: TaskId) {
        let Ok(mut queue) = self.queue.lock() else {
            return;
        };
        if let Ok(mut active_guard) = self.active.lock()
            && let Some(active) = active_guard.as_mut()
            && active.task == task
        {
            active.stop();
            return;
        }
        for slot in &mut queue.items {
            if let QueuedCommand::Command { cmd, .. } = slot
                && command_task(cmd) == Some(task)
            {
                *slot = QueuedCommand::Cancelled {
                    task,
                    request: command_request(cmd),
                };
                self.wake.notify_one();
                return;
            }
        }
        queue.park(KernelToRenderer::Cancel { task }, None);
        self.wake.notify_one();
    }

    fn push_shutdown(&self, cmd: KernelToRenderer) {
        let Ok(mut queue) = self.queue.lock() else {
            return;
        };
        if let Ok(mut active_guard) = self.active.lock()
            && let Some(active) = active_guard.as_mut()
        {
            active.stop();
        }
        queue
            .items
            .push_back(QueuedCommand::Command { cmd, fd: None });
        self.wake.notify_one();
    }

    fn push_command(&self, cmd: KernelToRenderer, fd: Option<OwnedFd>) {
        let Ok(mut queue) = self.queue.lock() else {
            return;
        };
        queue.park(cmd, fd);
        self.wake.notify_one();
    }

    fn mark_closed(&self, fatal: Option<Fail>) {
        let Ok(mut queue) = self.queue.lock() else {
            return;
        };
        if let Ok(active_guard) = self.active.lock()
            && let Some(active) = active_guard.as_ref()
            && let Some(flag) = active.interrupt.as_ref()
        {
            flag.store(true, Ordering::Release);
        }
        queue.closed = true;
        queue.fatal = fatal;
        self.wake.notify_one();
    }
}

/// Ensures `control.active` and any attached interrupt flag are always cleared
/// even on early error returns.
struct ActiveTaskGuard<'a>(&'a ControlState);

impl Drop for ActiveTaskGuard<'_> {
    fn drop(&mut self) {
        let _ = self.0.finish_active();
    }
}

/// Whether `cmd` is sent with an `SCM_RIGHTS` descriptor attached.
///
/// A socket read can coalesce several frames, so a descriptor may already be
/// queued while an earlier descriptor-less frame is decoded. Popping the fd
/// queue only for the commands that carry one keeps each descriptor paired
/// with its own frame. `AssignSite` may carry the database socket: the kernel
/// sends nothing with a descriptor before its answer.
const fn command_carries_fd(cmd: &KernelToRenderer) -> bool {
    matches!(
        cmd,
        KernelToRenderer::AssignSite { .. }
            | KernelToRenderer::AttachRing { .. }
            | KernelToRenderer::LoadDocumentShm { .. }
            | KernelToRenderer::AttachFonts { .. }
            | KernelToRenderer::AttachLoader { .. }
            | KernelToRenderer::BulkCommand { .. }
    )
}

fn reader_loop(mut channel: RendererChannel, wire: Wire, control: &ControlState) {
    loop {
        let payload = match channel.recv_raw() {
            Ok(frame) => frame,
            Err(IpcError::Closed) => {
                control.mark_closed(None);
                return;
            }
            Err(err) => {
                control.mark_closed(Some(err.into()));
                return;
            }
        };
        let message = match wire {
            Wire::Legacy => ae_ipc_schema::decode_kernel_message_v1(&payload),
            Wire::Current => ae_ipc_schema::decode_kernel_message(&payload),
        };
        let cmd = match message {
            Ok(cmd) => cmd,
            Err(err) => {
                control.mark_closed(Some(err.into()));
                return;
            }
        };
        let fd = if command_carries_fd(&cmd) {
            channel.take_fd()
        } else {
            None
        };
        let (cmd, fd) = match (cmd, fd) {
            (KernelToRenderer::BulkCommand { bytes }, Some(fd)) => {
                match ae_ipc::open_bulk_command(fd, bytes) {
                    Ok(cmd) => (cmd, None),
                    Err(err) => {
                        control.mark_closed(Some(err.into()));
                        return;
                    }
                }
            }
            other => other,
        };
        match cmd {
            KernelToRenderer::Cancel { task } => control.handle_cancel(task),
            shutdown @ KernelToRenderer::Shutdown { .. } => {
                control.push_shutdown(shutdown);
                return;
            }
            other => control.push_command(other, fd),
        }
    }
}

/// Wire version in force. Chosen by the peer's opener, never changed afterwards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wire {
    /// Pre-negotiation peer: `InitRenderer` first, lifecycle messages only.
    Legacy,
    /// Negotiated current version.
    Current,
}

/// Answers the opener and returns the wire version plus the process id.
///
/// A current peer opens with `Hello`; a legacy peer opens with `InitRenderer` at
/// [`PROTOCOL_LEGACY_VERSION`] and never negotiates. Both are accepted, so a host
/// built from an older revision keeps working while the kernel speaks v2.
fn handshake(
    channel: &mut RendererChannel,
    opener: &[u8],
    sandbox_enforced: bool,
) -> Result<(Wire, ProcessId), Fail> {
    let message = ae_ipc_schema::decode_kernel_message_any(opener)?;
    if let KernelToRenderer::Hello {
        min_version,
        max_version,
    } = message
    {
        let Ok(accepted) = negotiate_version(
            (PROTOCOL_MIN_VERSION, PROTOCOL_MAX_VERSION),
            (min_version, max_version),
            PROTOCOL_VERSION,
        ) else {
            send_handshake(
                channel,
                Wire::Current,
                &RendererToKernel::Reject {
                    min_version: PROTOCOL_MIN_VERSION,
                    max_version: PROTOCOL_MAX_VERSION,
                },
            )?;
            return Err(Fail::new(
                ErrorCode::UnexpectedMessage,
                format!(
                    "protocol mismatch: kernel offered {min_version}..={max_version}, renderer speaks {PROTOCOL_MIN_VERSION}..={PROTOCOL_MAX_VERSION}"
                ),
            ));
        };
        send_handshake(
            channel,
            Wire::Current,
            &RendererToKernel::HelloAck {
                accepted_version: accepted,
            },
        )?;
        match read_command(channel, Wire::Current)? {
            KernelToRenderer::InitRenderer {
                process_id,
                protocol_version,
            } if protocol_version == accepted => {
                send_handshake(
                    channel,
                    Wire::Current,
                    &RendererToKernel::RendererReady {
                        process_id,
                        sandbox_enforced,
                    },
                )?;
                return Ok((Wire::Current, process_id));
            }
            other => {
                return Err(Fail::new(
                    ErrorCode::UnexpectedMessage,
                    format!("expected InitRenderer at v{accepted}, got {other:?}"),
                ));
            }
        }
    }

    if let KernelToRenderer::InitRenderer {
        process_id,
        protocol_version,
    } = message
    {
        if protocol_version != PROTOCOL_LEGACY_VERSION {
            return Err(Fail::new(
                ErrorCode::UnexpectedMessage,
                format!(
                    "legacy opener at v{protocol_version}, renderer speaks v{PROTOCOL_LEGACY_VERSION} this way"
                ),
            ));
        }
        send_handshake(
            channel,
            Wire::Legacy,
            &RendererToKernel::RendererReady {
                process_id,
                sandbox_enforced,
            },
        )?;
        return Ok((Wire::Legacy, process_id));
    }

    Err(Fail::new(
        ErrorCode::UnexpectedMessage,
        "opener was neither Hello nor InitRenderer".to_owned(),
    ))
}

fn read_command(channel: &mut RendererChannel, wire: Wire) -> Result<KernelToRenderer, Fail> {
    let payload = {
        let _ipc_span = ae_base::phase_trace::span(ae_base::phase_trace::Phase::Ipc);
        channel.recv_raw()?
    };
    let message = match wire {
        Wire::Legacy => ae_ipc_schema::decode_kernel_message_v1(&payload)?,
        Wire::Current => ae_ipc_schema::decode_kernel_message(&payload)?,
    };
    Ok(message)
}

fn send_handshake(
    channel: &mut RendererChannel,
    wire: Wire,
    message: &RendererToKernel,
) -> Result<(), Fail> {
    let payload = {
        let _ipc_span = ae_base::phase_trace::span(ae_base::phase_trace::Phase::Ipc);
        match wire {
            Wire::Legacy => {
                ae_ipc_schema::encode_renderer_message_at(PROTOCOL_LEGACY_VERSION, message)?
            }
            Wire::Current => ae_ipc_schema::encode_renderer_message(message)?,
        }
    };
    let _ipc_span = ae_base::phase_trace::span(ae_base::phase_trace::Phase::Ipc);
    channel.send_raw(&payload)?;
    Ok(())
}

/// Sends one message, streaming an answer longer than a frame.
///
/// An answer beyond the wire's own bounds becomes a `PayloadTooLarge` error for
/// its request: a page can make a value of any size, and that must fail one
/// query rather than the process.
fn send(writer: &mut RendererWriter, wire: Wire, message: &RendererToKernel) -> Result<(), Fail> {
    let encoded = {
        let _ipc_span = ae_base::phase_trace::span(ae_base::phase_trace::Phase::Ipc);
        match wire {
            Wire::Legacy => {
                ae_ipc_schema::encode_renderer_message_at(PROTOCOL_LEGACY_VERSION, message)
            }
            Wire::Current => ae_ipc_schema::encode_renderer_message(message),
        }
    };
    let payload = match (encoded, message.answered_request()) {
        (Ok(payload), _) => payload,
        (
            Err(
                err
                @ (WireError::BlobTooLong | WireError::StringTooLong | WireError::FrameTooLarge),
            ),
            Some(request),
        ) => ae_ipc_schema::encode_renderer_message(&RendererToKernel::Error {
            code: ErrorCode::PayloadTooLarge,
            request,
            detail: err.to_string(),
        })?,
        (Err(err), _) => return Err(err.into()),
    };
    let _ipc_span = ae_base::phase_trace::span(ae_base::phase_trace::Phase::Ipc);
    match message.answered_request() {
        Some(request) if payload.len() > MAX_INLINE_ANSWER_BYTES => {
            stream_answer(writer, request, &payload)
        }
        _ => Ok(writer.send_raw(&payload)?),
    }
}

/// Streams one encoded answer in frame-sized chunks. The socket paces it: each
/// write waits until the kernel has taken the earlier ones.
fn stream_answer(writer: &mut RendererWriter, request: u64, payload: &[u8]) -> Result<(), Fail> {
    let bytes = u32::try_from(payload.len()).map_err(|_| WireError::FrameTooLarge)?;
    let mut write = |message: &RendererToKernel| -> Result<(), Fail> {
        Ok(writer.send_raw(&ae_ipc_schema::encode_renderer_message(message)?)?)
    };
    write(&RendererToKernel::BulkBegin { request, bytes })?;
    for chunk in payload.chunks(MAX_CHUNK_BYTES) {
        write(&RendererToKernel::BulkChunk {
            request,
            bytes: chunk.to_vec(),
        })?;
    }
    Ok(())
}

/// Active per-page renderer trace. Clears the thread session on drop so a
/// cancelled or failed load never leaks a session into the next command.
struct RendererPageTrace {
    session: Option<ae_base::phase_trace::TraceSession>,
}

impl RendererPageTrace {
    fn start() -> Self {
        let session = ae_base::phase_trace::new_session();
        ae_base::phase_trace::install_session(session.clone());
        Self {
            session: Some(session),
        }
    }

    fn finish(mut self, view: ViewId, nav: NavId, request: u64, url: &str) {
        ae_base::phase_trace::clear_session();
        let Some(session) = self.session.take() else {
            return;
        };
        let mut trace = ae_base::phase_trace::finish_session(&session);
        if trace.page_url.is_none() {
            trace.page_url = Some(url.to_owned());
        }
        if let Some(dir) = std::env::var_os("AE_PHASE_TRACE_DIR") {
            let path = std::path::PathBuf::from(dir).join(format!(
                "renderer-{}-{}-{}-{request}.json",
                std::process::id(),
                view.raw(),
                nav.raw()
            ));
            let _ = std::fs::write(path, trace.to_json());
        }
    }
}

impl Drop for RendererPageTrace {
    fn drop(&mut self) {
        if self.session.is_some() {
            ae_base::phase_trace::clear_session();
        }
    }
}

/// A document URL and its markup, read in place from sealed shared memory.
struct DocumentSlot {
    ring: ae_ipc::shm::Ring,
    url_bytes: usize,
    total_bytes: usize,
}

impl DocumentSlot {
    fn map(fd: OwnedFd, url_bytes: u32, html_bytes: u32) -> Result<Self, Fail> {
        let refuse = |what: &str| Fail::new(ErrorCode::UnexpectedMessage, what);
        let url_bytes = usize::try_from(url_bytes).map_err(|_| refuse("URL length overflow"))?;
        let total_bytes = usize::try_from(html_bytes)
            .ok()
            .and_then(|html| html.checked_add(url_bytes))
            .ok_or_else(|| refuse("document length overflow"))?;
        let ring = ae_ipc::shm::Ring::from_fd_readonly(fd, total_bytes)?;
        ring.check_magic()?;
        Ok(Self {
            ring,
            url_bytes,
            total_bytes,
        })
    }

    fn texts(&self) -> Result<(&str, &str), Fail> {
        let parts = self
            .ring
            .slot()
            .get(..self.total_bytes)
            .and_then(|bytes| bytes.split_at_checked(self.url_bytes));
        let texts = parts.and_then(|(url, html)| {
            Some((
                std::str::from_utf8(url).ok()?,
                std::str::from_utf8(html).ok()?,
            ))
        });
        texts.ok_or_else(|| {
            Fail::new(
                ErrorCode::UnexpectedMessage,
                "document SHM payload is not valid UTF-8",
            )
        })
    }
}

#[derive(Default)]
struct State {
    locked_site: Option<SiteKey>,
    views: HashMap<ViewId, Page>,
    /// Frame rings, kept across documents so a navigation does not re-map one.
    rings: HashMap<ViewId, ae_ipc::shm::Ring>,
    /// Host-brokered read-only system font set shared across views (`R03`).
    brokered_fonts: Option<std::sync::Arc<ae_text::FontSet>>,
    /// Loader endpoints handed over for documents that have not loaded yet.
    loaders: HashMap<ViewId, DocumentNetwork>,
    /// The browser's databases, passed with the site assignment.
    databases: Option<ae_embed::BrokeredDatabases>,
    running: Option<(TaskId, u64)>,
}

impl State {
    /// Handles one command. Returns `Some(reason)` when the loop must end.
    #[allow(clippy::too_many_lines)]
    fn dispatch(
        &mut self,
        channel: &mut RendererWriter,
        command: KernelToRenderer,
        fd: Option<OwnedFd>,
        control: &ControlState,
        wire: Wire,
    ) -> Result<Option<ShutdownReason>, Fail> {
        let _active_guard = ActiveTaskGuard(control);
        match command {
            KernelToRenderer::AssignSite { site, .. } => {
                if self.locked_site.is_some() {
                    return Ok(Some(ShutdownReason::ProtocolViolation));
                }
                self.locked_site = Some(site.clone());
                self.databases = fd.map(ae_embed::BrokeredDatabases::new);
                send(channel, wire, &RendererToKernel::SiteAssigned { site })?;
            }
            KernelToRenderer::CreateView {
                view,
                width,
                height,
                scale_milli,
            } => {
                if self.locked_site.is_none() {
                    return Err(Fail::new(
                        ErrorCode::UnexpectedMessage,
                        "CreateView before AssignSite",
                    ));
                }
                // A view is created empty; the document arrives with LoadDocument.
                match Page::blank(view, width, height, scale_milli, 0) {
                    Ok(page) => {
                        self.views.insert(view, page);
                    }
                    Err(err) => {
                        send(
                            channel,
                            wire,
                            &RendererToKernel::Error {
                                code: err.code,
                                request: 0,
                                detail: err.detail,
                            },
                        )?;
                    }
                }
            }
            KernelToRenderer::LoadDocument {
                view,
                nav,
                task,
                request,
                url,
                html,
                scroll_x,
                scroll_y,
                first_frame,
            } => {
                self.dispatch_load_document(
                    channel,
                    wire,
                    control,
                    view,
                    nav,
                    task,
                    request,
                    &url,
                    &html,
                    (scroll_x, scroll_y),
                    first_frame,
                )?;
            }
            KernelToRenderer::LoadDocumentShm {
                view,
                nav,
                task,
                request,
                url_bytes,
                html_bytes,
                scroll_x,
                scroll_y,
                first_frame,
            } => {
                let Some(fd) = fd else {
                    send(
                        channel,
                        wire,
                        &RendererToKernel::Error {
                            code: ErrorCode::UnexpectedMessage,
                            request,
                            detail: "LoadDocumentShm missing SHM descriptor".to_owned(),
                        },
                    )?;
                    return Ok(None);
                };
                let slot = DocumentSlot::map(fd, url_bytes, html_bytes)?;
                let (url, html) = slot.texts()?;
                // The kernel takes the memory back once it is answered, and the
                // URL is still needed after that.
                let url = url.to_owned();
                self.dispatch_load_document(
                    channel,
                    wire,
                    control,
                    view,
                    nav,
                    task,
                    request,
                    &url,
                    html,
                    (scroll_x, scroll_y),
                    first_frame,
                )?;
            }
            KernelToRenderer::AttachLoader { view, policy } => {
                let connected = fd.map(LoaderClient::connect).transpose()?;
                let Some(client) = connected else {
                    send(
                        channel,
                        wire,
                        &RendererToKernel::Error {
                            code: ErrorCode::UnexpectedMessage,
                            request: 0,
                            detail: "AttachLoader missing its endpoint".to_owned(),
                        },
                    )?;
                    return Ok(None);
                };
                self.loaders
                    .insert(view, DocumentNetwork { client, policy });
            }
            KernelToRenderer::AttachFonts { bytes } => {
                let Some(fd) = fd else {
                    send(
                        channel,
                        wire,
                        &RendererToKernel::Error {
                            code: ErrorCode::UnexpectedMessage,
                            request: 0,
                            detail: "AttachFonts missing SHM descriptor".to_owned(),
                        },
                    )?;
                    return Ok(None);
                };
                let len = usize::try_from(bytes)
                    .map_err(|_| Fail::new(ErrorCode::UnexpectedMessage, "font bundle overflow"))?;
                let ring = ae_ipc::shm::Ring::from_fd_readonly(fd, len).map_err(|err| {
                    Fail::new(
                        ErrorCode::UnexpectedMessage,
                        format!("failed mapping font SHM: {err}"),
                    )
                })?;
                ring.check_magic().map_err(|err| {
                    Fail::new(
                        ErrorCode::UnexpectedMessage,
                        format!("invalid font SHM header: {err}"),
                    )
                })?;
                let font_set = ae_text::unpack_font_bundle(&ring.slot()[..len]).map_err(|err| {
                    Fail::new(
                        ErrorCode::UnexpectedMessage,
                        format!("invalid font bundle: {err}"),
                    )
                })?;
                let shared = std::sync::Arc::new(font_set);
                for page in self.views.values() {
                    page.set_brokered_fonts(Some(std::sync::Arc::clone(&shared)));
                }
                self.brokered_fonts = Some(shared);
            }
            KernelToRenderer::Tick {
                view,
                nav,
                task,
                request,
                now_ms,
                advance_clock_only,
            } => {
                if self.running.is_some() {
                    return Self::fail_view(channel, wire, ErrorCode::UnexpectedMessage, view);
                }
                let Some(page) = self.views.get_mut(&view) else {
                    return Self::fail_view(channel, wire, ErrorCode::UnknownView, view);
                };
                if page.nav() != nav {
                    send(
                        channel,
                        wire,
                        &RendererToKernel::Error {
                            code: ErrorCode::StaleGeneration,
                            request,
                            detail: format!(
                                "view {} at nav {}, asked {}",
                                view.raw(),
                                page.nav().raw(),
                                nav.raw()
                            ),
                        },
                    )?;
                    return Ok(None);
                }
                if advance_clock_only {
                    match page.advance_animation_clock(now_ms) {
                        Ok(active_dom_animations) => {
                            send(
                                channel,
                                wire,
                                &RendererToKernel::TickDone {
                                    view,
                                    nav,
                                    task,
                                    request,
                                    dom_mutations: 0,
                                    painted: false,
                                    callbacks_ran: false,
                                    active_dom_animations,
                                },
                            )?;
                        }
                        Err(err) => {
                            send(
                                channel,
                                wire,
                                &RendererToKernel::Error {
                                    code: err.code,
                                    request,
                                    detail: err.detail,
                                },
                            )?;
                        }
                    }
                    return Ok(None);
                }
                self.running = Some((task, request));
                control.attach_interrupt(page.interrupt_handle(), page.loader());
                let result = page.tick(now_ms);
                let cancelled = control.finish_active();
                self.running = None;
                let Some(page) = self.views.get_mut(&view) else {
                    return Ok(None);
                };
                if cancelled {
                    send(
                        channel,
                        wire,
                        &RendererToKernel::Cancelled { task, request },
                    )?;
                    return Ok(None);
                }
                match result {
                    Ok(report) => {
                        let painted = report.image.is_some();
                        send(
                            channel,
                            wire,
                            &RendererToKernel::TickDone {
                                view,
                                nav,
                                task,
                                request,
                                dom_mutations: report.dom_mutations,
                                painted,
                                callbacks_ran: report.callbacks_ran,
                                active_dom_animations: report.active_dom_animations,
                            },
                        )?;
                        if let Some(image) = report.image {
                            let seq = page.take_frame_seq();
                            send_frame(channel, wire, page, seq.raw(), &image)?;
                        }
                    }
                    Err(err) => {
                        send(
                            channel,
                            wire,
                            &RendererToKernel::Error {
                                code: err.code,
                                request,
                                detail: err.detail,
                            },
                        )?;
                    }
                }
            }
            KernelToRenderer::Scroll {
                view,
                request,
                x,
                y,
            } => {
                let _ = request;
                let Some(page) = self.views.get_mut(&view) else {
                    return Self::fail_view(channel, wire, ErrorCode::UnknownView, view);
                };
                match page.scroll(x, y) {
                    Ok(image) => {
                        let seq = page.take_frame_seq();
                        send_frame(channel, wire, page, seq.raw(), &image)?;
                    }
                    Err(err) => {
                        send(
                            channel,
                            wire,
                            &RendererToKernel::Error {
                                code: err.code,
                                request,
                                detail: err.detail,
                            },
                        )?;
                    }
                }
            }
            KernelToRenderer::Resize {
                view,
                width,
                height,
                scale_milli,
            } => {
                let Some(page) = self.views.get_mut(&view) else {
                    return Self::fail_view(channel, wire, ErrorCode::UnknownView, view);
                };
                match page.resize(width, height, scale_milli) {
                    Ok(image) => {
                        let seq = page.take_frame_seq();
                        send_frame(channel, wire, page, seq.raw(), &image)?;
                    }
                    Err(err) => {
                        send(
                            channel,
                            wire,
                            &RendererToKernel::Error {
                                code: err.code,
                                request: 0,
                                detail: err.detail,
                            },
                        )?;
                    }
                }
            }
            KernelToRenderer::Cancel { task } => {
                // Arriving between tasks: it cancels nothing, but stays observable.
                send(
                    channel,
                    wire,
                    &RendererToKernel::Cancelled { task, request: 0 },
                )?;
            }
            KernelToRenderer::Ping { nonce } => {
                send(channel, wire, &RendererToKernel::Pong { nonce })?;
            }
            KernelToRenderer::Shutdown { reason } => return Ok(Some(reason)),
            KernelToRenderer::Eval {
                view,
                nav,
                task,
                request,
                expr,
            } => {
                let Some(page) = self.page_at(channel, wire, view, nav, request)? else {
                    return Ok(None);
                };
                control.attach_interrupt(page.interrupt_handle(), page.loader());
                let result = page.mutate(&expr);
                let cancelled = control.finish_active();
                if cancelled {
                    send(
                        channel,
                        wire,
                        &RendererToKernel::Cancelled { task, request },
                    )?;
                    return Ok(None);
                }
                match result {
                    Ok((value, mutations)) => {
                        let painted = mutations > 0;
                        send(
                            channel,
                            wire,
                            &RendererToKernel::EvalDone {
                                view,
                                nav,
                                task,
                                request,
                                dom_mutations: mutations,
                                painted,
                                value,
                            },
                        )?;
                        if painted {
                            repaint(channel, wire, page, mutations)?;
                        }
                    }
                    Err(err) => {
                        send(
                            channel,
                            wire,
                            &RendererToKernel::Error {
                                code: err.code,
                                request,
                                detail: err.detail,
                            },
                        )?;
                    }
                }
            }
            KernelToRenderer::HitTest {
                view,
                nav,
                request,
                x,
                y,
            } => {
                let Some(page) = self.page_at(channel, wire, view, nav, request)? else {
                    return Ok(None);
                };
                match page.hit_test(x, y) {
                    Ok(hit) => {
                        let (found, tag, dom_id, handle, href, hx, hy, hw, hh) = match &hit {
                            Some(hit) => (
                                true,
                                hit.tag.clone(),
                                hit.dom_id.clone(),
                                hit.handle,
                                hit.href.clone(),
                                hit.x,
                                hit.y,
                                hit.width,
                                hit.height,
                            ),
                            None => (
                                false,
                                String::new(),
                                String::new(),
                                0,
                                String::new(),
                                0.0,
                                0.0,
                                0.0,
                                0.0,
                            ),
                        };
                        send(
                            channel,
                            wire,
                            &RendererToKernel::HitTestDone {
                                view,
                                nav,
                                request,
                                found,
                                tag,
                                dom_id,
                                handle,
                                href,
                                x: hx,
                                y: hy,
                                width: hw,
                                height: hh,
                            },
                        )?;
                    }
                    Err(err) => {
                        send(
                            channel,
                            wire,
                            &RendererToKernel::Error {
                                code: err.code,
                                request,
                                detail: err.detail,
                            },
                        )?;
                    }
                }
            }
            KernelToRenderer::Focusables { view, nav, request } => {
                let Some(page) = self.page_at(channel, wire, view, nav, request)? else {
                    return Ok(None);
                };
                match page.focusables() {
                    Ok(stops) => {
                        send(
                            channel,
                            wire,
                            &RendererToKernel::FocusablesDone {
                                view,
                                nav,
                                request,
                                stops,
                            },
                        )?;
                    }
                    Err(err) => {
                        send(
                            channel,
                            wire,
                            &RendererToKernel::Error {
                                code: err.code,
                                request,
                                detail: err.detail,
                            },
                        )?;
                    }
                }
            }
            KernelToRenderer::VisibleText { view, nav, request } => {
                let Some(page) = self.page_at(channel, wire, view, nav, request)? else {
                    return Ok(None);
                };
                match page.visible_text() {
                    Ok(text) => {
                        send(
                            channel,
                            wire,
                            &RendererToKernel::VisibleTextDone {
                                view,
                                nav,
                                request,
                                text,
                            },
                        )?;
                    }
                    Err(err) => {
                        send(
                            channel,
                            wire,
                            &RendererToKernel::Error {
                                code: err.code,
                                request,
                                detail: err.detail,
                            },
                        )?;
                    }
                }
            }
            KernelToRenderer::Pointer {
                view,
                nav,
                request,
                pointer,
                x,
                y,
                dx,
                dy,
                button,
                click_count,
                modifiers,
            } => {
                let _ = modifiers;
                let Some(page) = self.page_at(channel, wire, view, nav, request)? else {
                    return Ok(None);
                };
                match page.pointer(pointer, x, y, dx, dy, button, click_count) {
                    Ok(report) => {
                        let painted = report.changed > 0 || report.hover_changed;
                        send(
                            channel,
                            wire,
                            &RendererToKernel::InputDone {
                                view,
                                nav,
                                request,
                                changed: report.changed > 0,
                                painted,
                                allowed: report.allowed,
                                hover_changed: report.hover_changed,
                            },
                        )?;
                        if painted {
                            repaint(
                                channel,
                                wire,
                                page,
                                report.changed.max(u32::from(report.hover_changed)),
                            )?;
                        }
                    }
                    Err(err) => {
                        send(
                            channel,
                            wire,
                            &RendererToKernel::Error {
                                code: err.code,
                                request,
                                detail: err.detail,
                            },
                        )?;
                    }
                }
            }
            KernelToRenderer::Key {
                view,
                nav,
                request,
                key,
                name,
                code,
                text,
                modifiers,
                repeat,
            } => {
                let Some(page) = self.page_at(channel, wire, view, nav, request)? else {
                    return Ok(None);
                };
                match page.key(key, &name, &code, &text, modifiers, repeat) {
                    Ok(report) => {
                        send(
                            channel,
                            wire,
                            &RendererToKernel::InputDone {
                                view,
                                nav,
                                request,
                                changed: report.changed > 0,
                                painted: report.changed > 0,
                                allowed: report.allowed,
                                hover_changed: false,
                            },
                        )?;
                        if report.changed > 0 {
                            repaint(channel, wire, page, report.changed)?;
                        }
                    }
                    Err(err) => {
                        send(
                            channel,
                            wire,
                            &RendererToKernel::Error {
                                code: err.code,
                                request,
                                detail: err.detail,
                            },
                        )?;
                    }
                }
            }
            KernelToRenderer::Ime {
                view,
                nav,
                request,
                ime,
                text,
            } => {
                let Some(page) = self.page_at(channel, wire, view, nav, request)? else {
                    return Ok(None);
                };
                match page.ime(ime, &text) {
                    Ok(changed) => {
                        send(
                            channel,
                            wire,
                            &RendererToKernel::InputDone {
                                view,
                                nav,
                                request,
                                changed: changed > 0,
                                painted: changed > 0,
                                allowed: true,
                                hover_changed: false,
                            },
                        )?;
                        if changed > 0 {
                            repaint(channel, wire, page, changed)?;
                        }
                    }
                    Err(err) => {
                        send(
                            channel,
                            wire,
                            &RendererToKernel::Error {
                                code: err.code,
                                request,
                                detail: err.detail,
                            },
                        )?;
                    }
                }
            }
            KernelToRenderer::Accessibility { view, nav, request } => {
                let Some(page) = self.page_at(channel, wire, view, nav, request)? else {
                    return Ok(None);
                };
                match page.accessibility() {
                    Ok(nodes) => {
                        send(
                            channel,
                            wire,
                            &RendererToKernel::AccessibilityDone {
                                view,
                                nav,
                                request,
                                nodes,
                            },
                        )?;
                    }
                    Err(err) => {
                        send(
                            channel,
                            wire,
                            &RendererToKernel::Error {
                                code: err.code,
                                request,
                                detail: err.detail,
                            },
                        )?;
                    }
                }
            }
            KernelToRenderer::Dom {
                view,
                nav,
                request,
                op,
            } => {
                let Some(page) = self.page_at(channel, wire, view, nav, request)? else {
                    return Ok(None);
                };
                match page.dom(op) {
                    Ok(result) => {
                        send(
                            channel,
                            wire,
                            &RendererToKernel::DomDone {
                                view,
                                nav,
                                request,
                                result,
                            },
                        )?;
                    }
                    Err(err) => {
                        send(
                            channel,
                            wire,
                            &RendererToKernel::Error {
                                code: err.code,
                                request,
                                detail: err.detail,
                            },
                        )?;
                    }
                }
            }
            KernelToRenderer::DestroyView { view, keep_ring } => {
                // The document goes; the ring is carried to the next one,
                // unless the view is closing.
                self.loaders.remove(&view);
                let ring = self
                    .views
                    .remove(&view)
                    .and_then(|mut page| page.take_ring());
                if !keep_ring {
                    self.rings.remove(&view);
                } else if let Some(ring) = ring {
                    self.rings.insert(view, ring);
                }
            }
            KernelToRenderer::AttachRing { view, name, bytes } => {
                let Some(page) = self.views.get_mut(&view) else {
                    return Self::fail_view(channel, wire, ErrorCode::UnknownView, view);
                };
                let Some(fd) = fd else {
                    send(
                        channel,
                        wire,
                        &RendererToKernel::RingFailed {
                            view,
                            detail: "no descriptor".to_owned(),
                        },
                    )?;
                    return Ok(None);
                };
                match page.adopt_ring(fd, bytes as usize) {
                    Ok(()) => send(
                        channel,
                        wire,
                        &RendererToKernel::RingAttached { view, name, bytes },
                    )?,
                    Err(err) => send(
                        channel,
                        wire,
                        &RendererToKernel::RingFailed {
                            view,
                            detail: err.detail,
                        },
                    )?,
                }
            }
            KernelToRenderer::FrameRelease { view, frame: _ } => {
                // The kernel finished with the slot; nothing to do while the
                // release is socket-ordered and writing is synchronous.
                let _ = view;
            }
            // Handled before the loop body.
            // The reader replaces this with the command it announces, unless
            // the descriptor that carries it is missing.
            KernelToRenderer::BulkCommand { .. } => {
                return Err(Fail::new(
                    ErrorCode::UnexpectedMessage,
                    "bulk command without its shared memory",
                ));
            }
            KernelToRenderer::Hello { .. } | KernelToRenderer::InitRenderer { .. } => {}
        }
        Ok(None)
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_load_document(
        &mut self,
        channel: &mut RendererWriter,
        wire: Wire,
        control: &ControlState,
        view: ViewId,
        nav: NavId,
        task: TaskId,
        request: u64,
        url: &str,
        html: &str,
        scroll: (i32, i32),
        first_frame: u64,
    ) -> Result<(), Fail> {
        let Some(blank) = self.views.remove(&view) else {
            let _ = Self::fail_view(channel, wire, ErrorCode::UnknownView, view)?;
            return Ok(());
        };
        let (width, height, scale) = blank.geometry();
        self.running = Some((task, request));
        let network = self.loaders.remove(&view);
        let loader = network.as_ref().map(|network| Arc::clone(&network.client));
        let trace = RendererPageTrace::start();
        let started = Instant::now();
        let parsed = Page::load(
            view,
            nav,
            url,
            html,
            width,
            height,
            scale,
            scroll,
            first_frame,
            self.brokered_fonts.clone(),
            network,
            self.databases
                .as_ref()
                .map(|databases| databases.runtime_for(view.raw())),
            |flag| control.attach_interrupt(flag, loader),
        );
        let cancelled = control.finish_active();
        self.running = None;
        if cancelled {
            let _ = started;
            self.views.insert(view, blank);
            send(
                channel,
                wire,
                &RendererToKernel::Cancelled { task, request },
            )?;
            trace.finish(view, nav, request, url);
            return Ok(());
        }
        match parsed {
            Ok((mut page, report)) => {
                page.put_ring(self.rings.remove(&view));
                send(
                    channel,
                    wire,
                    &RendererToKernel::DocLoaded {
                        view,
                        nav,
                        request,
                        dom_mutations: report.dom_mutations,
                        script_errors: page.script_error_count(),
                        elapsed_us: report.elapsed_us,
                    },
                )?;
                let seq = page.take_frame_seq();
                send_frame(channel, wire, &mut page, seq.raw(), &report.image)?;
                self.views.insert(view, page);
            }
            Err(err) => {
                send(
                    channel,
                    wire,
                    &RendererToKernel::Error {
                        code: err.code,
                        request,
                        detail: format!("{} [{url}]", err.detail),
                    },
                )?;
            }
        }
        trace.finish(view, nav, request, url);
        Ok(())
    }

    /// Looks up the view and enforces that `nav` is still the live generation.
    ///
    /// Sends the matching error and returns `None` when the caller should stop.
    fn page_at<'a>(
        &'a mut self,
        channel: &mut RendererWriter,
        wire: Wire,
        view: ViewId,
        nav: NavId,
        pending: u64,
    ) -> Result<Option<&'a mut Page>, Fail> {
        let Some(page) = self.views.get_mut(&view) else {
            send(
                channel,
                wire,
                &RendererToKernel::Error {
                    code: ErrorCode::UnknownView,
                    request: 0,
                    detail: format!("view {}", view.raw()),
                },
            )?;
            return Ok(None);
        };
        if page.nav() != nav {
            send(
                channel,
                wire,
                &RendererToKernel::Error {
                    code: ErrorCode::StaleGeneration,
                    request: pending,
                    detail: format!(
                        "view {} at nav {}, asked {}",
                        view.raw(),
                        page.nav().raw(),
                        nav.raw()
                    ),
                },
            )?;
            return Ok(None);
        }
        Ok(Some(page))
    }

    fn fail_view(
        channel: &mut RendererWriter,
        wire: Wire,
        code: ErrorCode,
        view: ViewId,
    ) -> Result<Option<ShutdownReason>, Fail> {
        send(
            channel,
            wire,
            &RendererToKernel::Error {
                code,
                request: 0,
                detail: format!("view {}", view.raw()),
            },
        )?;
        Ok(None)
    }
}

/// Re-renders after a command that changed the document, sending a frame.
///
/// Returns whether a frame was sent.
fn repaint(
    channel: &mut RendererWriter,
    wire: Wire,
    page: &mut Page,
    changed: u32,
) -> Result<bool, Fail> {
    if changed == 0 {
        return Ok(false);
    }
    let image = page.render_now()?;
    let seq = page.take_frame_seq();
    send_frame(channel, wire, page, seq.raw(), &image)?;
    Ok(true)
}

/// Sends one frame: through the ring when one is attached, else as chunks.
fn send_frame(
    channel: &mut RendererWriter,
    wire: Wire,
    page: &mut Page,
    frame: u64,
    image: &page::Image,
) -> Result<(), Fail> {
    if page.has_ring() {
        let nav = page.nav();
        let damage = page.damage_for(image);
        match page.publish(image, frame, nav) {
            Ok(copied) => {
                send(
                    channel,
                    wire,
                    &RendererToKernel::FrameReady {
                        view: page.view(),
                        nav,
                        frame: FrameSeq::new(frame)
                            .ok_or_else(|| Fail::new(ErrorCode::SequenceMismatch, "frame 0"))?,
                        copied,
                        damage: damage
                            .iter()
                            .map(|r| (r.x, r.y, r.width, r.height))
                            .collect(),
                    },
                )?;
                return Ok(());
            }
            // A slot that cannot take this frame is not fatal: the chunk path
            // below carries it and the next attach re-sizes the ring.
            Err(_) => page.drop_ring(),
        }
    }
    let stride = stride(image.width);
    let Some(frame) = FrameSeq::new(frame) else {
        return Err(Fail::new(ErrorCode::SequenceMismatch, "frame sequence 0"));
    };
    let total = u32::try_from(image.pixels.len())
        .map_err(|_| Fail::new(ErrorCode::PayloadTooLarge, "frame exceeds u32"))?;
    let expected = usize::try_from(stride).ok().and_then(|s| {
        usize::try_from(image.height)
            .ok()
            .map(|h| s.saturating_mul(h))
    });
    if expected != Some(image.pixels.len()) {
        return Err(Fail::new(
            ErrorCode::RenderFailed,
            format!(
                "frame {}x{} stride {stride} does not match {} bytes",
                image.width,
                image.height,
                image.pixels.len()
            ),
        ));
    }
    let chunks = image.pixels.len().div_ceil(MAX_CHUNK_BYTES);
    let chunks_u16 = u16::try_from(chunks)
        .map_err(|_| Fail::new(ErrorCode::TooManyChunks, "chunk count exceeds u16"))?;
    send(
        channel,
        wire,
        &RendererToKernel::FrameHeader {
            view: page.view(),
            nav: page.nav(),
            frame,
            width: image.width,
            height: image.height,
            stride,
            format: FRAME_FORMAT,
            total_bytes: total,
            chunks: chunks_u16,
            damage: image.damage,
            paint_kind: 1,
        },
    )?;
    for (index, slice) in image.pixels.chunks(MAX_CHUNK_BYTES).enumerate() {
        let index = u16::try_from(index)
            .map_err(|_| Fail::new(ErrorCode::TooManyChunks, "chunk index exceeds u16"))?;
        send(
            channel,
            wire,
            &RendererToKernel::FrameChunk {
                view: page.view(),
                frame,
                index,
                bytes: slice.to_vec(),
            },
        )?;
    }
    Ok(())
}

/// Unused-import guard for the pixel format constant relationship.
const _: PixelFormat = FRAME_FORMAT;

#[cfg(test)]
mod tests {
    use super::{ControlState, KernelToRenderer, MAX_PENDING_COMMANDS, QueuedCommand, State, Wire};
    use ae_ipc_schema::{NavId, ViewId};

    fn hit_test(view: u64, request: u64) -> Option<KernelToRenderer> {
        Some(KernelToRenderer::HitTest {
            view: ViewId::new(view)?,
            nav: NavId::new(1),
            request,
            x: 0.0,
            y: 0.0,
        })
    }

    fn dropped_by_the_next_take(control: &ControlState) -> Option<Vec<u64>> {
        control.next_command().ok().map(|(_, dropped)| dropped)
    }

    #[test]
    fn the_queue_bound_is_per_view_and_names_what_it_drops() -> Result<(), &'static str> {
        let control = ControlState::new();
        let views = 4 * MAX_PENDING_COMMANDS as u64;
        for view in 1..=views {
            control.push_command(hit_test(view, view).ok_or("view id")?, None);
        }
        assert_eq!(dropped_by_the_next_take(&control), Some(Vec::new()));

        let busy = views + 1;
        for offset in 0..=MAX_PENDING_COMMANDS as u64 {
            let command = hit_test(busy, 1_000 + offset).ok_or("view id")?;
            control.push_command(command, None);
        }
        let last = 1_000 + MAX_PENDING_COMMANDS as u64;
        assert_eq!(dropped_by_the_next_take(&control), Some(vec![last]));
        Ok(())
    }

    #[test]
    fn destroying_a_view_is_accepted_however_full_its_queue_is() -> Result<(), &'static str> {
        let control = ControlState::new();
        for request in 0..MAX_PENDING_COMMANDS as u64 {
            control.push_command(hit_test(1, 1 + request).ok_or("view id")?, None);
        }
        let view = ViewId::new(1).ok_or("view id")?;
        let destroy = KernelToRenderer::DestroyView {
            view,
            keep_ring: false,
        };
        control.push_command(destroy.clone(), None);
        for _ in 0..MAX_PENDING_COMMANDS {
            assert_eq!(dropped_by_the_next_take(&control), Some(Vec::new()));
        }
        let (last, dropped) = control.next_command().map_err(|_| "closed")?;
        assert!(matches!(last, QueuedCommand::Command { cmd, .. } if cmd == destroy));
        assert_eq!(dropped, Vec::<u64>::new());
        Ok(())
    }

    #[test]
    fn only_a_closing_view_gives_up_its_ring() -> Result<(), Box<dyn std::error::Error>> {
        let (_kernel, renderer) = ae_ipc::channel_pair()?;
        let mut writer = renderer.split_writer()?;
        let control = ControlState::new();
        let view = ViewId::new(1).ok_or("view id")?;
        let mut state = State::default();
        let ring = ae_ipc::shm::Ring::create("renderer-test", 16)?;
        state.rings.insert(view, ring);
        for (keep_ring, kept) in [(true, 1), (false, 0)] {
            let destroy = KernelToRenderer::DestroyView { view, keep_ring };
            state
                .dispatch(&mut writer, destroy, None, &control, Wire::Current)
                .map_err(|_| "dispatch")?;
            assert_eq!(state.rings.len(), kept, "keep_ring {keep_ring}");
        }
        Ok(())
    }
}
