//! Length-framed Unix domain socket IPC channels carrying `ae-ipc-schema` messages.
//!
//! Tier 1 crate: permits minimal audited `unsafe` blocks to adopt descriptors
//! passed by `ae-sandbox` or `recvmsg`, and POSIX shared-memory FFI in `shm`.
//!
//! Every wait is bounded and no read is ever destructive on a deadline. A
//! [`Wire`] accumulates bytes until a whole frame is present, so
//! [`KernelChannel::recv_within`] can expire mid-frame and a later call resumes
//! at exactly the same place. [`RendererChannel::try_recv`] uses the same
//! property for cancellation pumping: it never consumes half a frame, and it
//! needs no `MSG_PEEK` (not stable on `std`).

use std::cell::Cell;
use std::collections::VecDeque;
use std::fmt;
use std::io::{self, Write};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use ae_ipc_schema::{
    KernelToRenderer, MAX_MESSAGE_BYTES, RendererToKernel, WireError, decode_kernel_message,
    decode_renderer_message, encode_kernel_message, encode_renderer_message,
};

pub mod handles;
pub mod shm;

/// Environment variable naming the inherited IPC socket descriptor in child processes.
pub const INHERITED_IPC_ENV: &str = "AE_IPC_FD";

/// Fixed file descriptor index reserved for the child side of the kernel IPC channel.
pub const INHERITED_IPC_FD: i32 = 3;

/// Descriptor a Chromium-convention `--remote-debugging-pipe` launcher leaves
/// open for the browser to read protocol frames from.
pub const DEVTOOLS_PIPE_READ_FD: std::os::fd::RawFd = 3;

/// Descriptor such a launcher reads the browser's protocol frames from.
pub const DEVTOOLS_PIPE_WRITE_FD: std::os::fd::RawFd = 4;

/// Takes sole ownership of an inherited descriptor this process has not
/// adopted anywhere else.
///
/// Callers assert that `fd` is open, was inherited across `exec` for exactly
/// this purpose, and that no other owner exists or will be created: the same
/// contract [`RendererChannel::from_inherited_env`] has always relied on.
fn adopt_inherited_fd(fd: std::os::fd::RawFd) -> OwnedFd {
    // SAFETY: Per this function's contract the descriptor is open, inherited,
    // and unowned elsewhere in the process, so the returned `OwnedFd` is its
    // single owner.
    #[allow(unsafe_code)]
    unsafe {
        OwnedFd::from_raw_fd(fd)
    }
}

/// Adopts the two inherited Chromium-convention `DevTools` pipe descriptors:
/// `(read fd 3, write fd 4)`.
///
/// Launchers such as Puppeteer and Playwright pass these as pipes or socket
/// pairs, which Linux refuses to reopen through `/dev/fd`, so the descriptors
/// themselves are adopted. Call it at most once, only in a process started
/// with `--remote-debugging-pipe`, before anything else could have adopted or
/// closed descriptors 3 and 4.
///
/// # Errors
/// Returns [`IpcError::InvalidInheritedFd`] when either descriptor is not
/// open.
pub fn inherited_devtools_pipe() -> Result<(OwnedFd, OwnedFd), IpcError> {
    for fd in [DEVTOOLS_PIPE_READ_FD, DEVTOOLS_PIPE_WRITE_FD] {
        let probe = std::path::PathBuf::from(format!("/dev/fd/{fd}"));
        if std::fs::symlink_metadata(&probe).is_err() {
            return Err(IpcError::InvalidInheritedFd);
        }
    }
    Ok((
        adopt_inherited_fd(DEVTOOLS_PIPE_READ_FD),
        adopt_inherited_fd(DEVTOOLS_PIPE_WRITE_FD),
    ))
}

/// Bytes read from the socket per `read` call while accumulating a frame.
const READ_CHUNK: usize = 64 * 1024;

/// Read deadline used for a non-blocking probe. `std` rejects a zero timeout on
/// macOS, so a probe is one microsecond rather than zero.
pub const PROBE_DEADLINE: Duration = Duration::from_micros(1);

/// Errors returned by framed IPC channel operations.
#[derive(Debug)]
pub enum IpcError {
    /// Underlying socket I/O error.
    Io(io::Error),
    /// Schema encode/decode or validation failure.
    Wire(WireError),
    /// Inherited IPC environment variable was missing or invalid.
    InvalidInheritedFd,
    /// The deadline expired with no new bytes. Any partial frame is retained.
    Timeout,
    /// The peer closed the channel.
    Closed,
}

impl fmt::Display for IpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "IPC I/O error: {err}"),
            Self::Wire(err) => write!(f, "IPC wire error: {err}"),
            Self::InvalidInheritedFd => f.write_str("missing or invalid inherited IPC descriptor"),
            Self::Timeout => f.write_str("IPC deadline expired"),
            Self::Closed => f.write_str("IPC peer closed the channel"),
        }
    }
}

impl std::error::Error for IpcError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Wire(err) => Some(err),
            Self::InvalidInheritedFd | Self::Timeout | Self::Closed => None,
        }
    }
}

impl From<io::Error> for IpcError {
    fn from(err: io::Error) -> Self {
        if matches!(
            err.kind(),
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
        ) {
            return Self::Timeout;
        }
        if err.kind() == io::ErrorKind::UnexpectedEof {
            return Self::Closed;
        }
        // macOS reports `EINVAL` from `read` on a connected `AF_UNIX` stream once
        // the peer is gone and a read timeout is set; treat it as closure rather
        // than as a transport fault the caller has to special-case.
        if err.kind() == io::ErrorKind::InvalidInput {
            return Self::Closed;
        }
        Self::Io(err)
    }
}

impl From<WireError> for IpcError {
    fn from(err: WireError) -> Self {
        Self::Wire(err)
    }
}

/// Read timeout last applied to a stream, when known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReadTimeout {
    /// No timeout has been applied yet, or the last attempt was skipped because
    /// the peer had already closed.
    Unknown,
    /// The stream is blocking.
    Blocking,
    /// The stream waits at most this long.
    Deadline(Duration),
}

impl ReadTimeout {
    const fn for_deadline(deadline: Option<Duration>) -> Self {
        match deadline {
            Some(duration) => Self::Deadline(duration),
            None => Self::Blocking,
        }
    }

    fn matches(self, deadline: Option<Duration>) -> bool {
        match (self, deadline) {
            (Self::Blocking, None) => true,
            (Self::Deadline(current), Some(deadline)) => current == deadline,
            _ => false,
        }
    }
}

/// Framed byte transport with a retained partial frame.
#[derive(Debug)]
struct Wire {
    /// Shared so that one descriptor can serve a reader and a writer.
    stream: std::sync::Arc<UnixStream>,
    /// Descriptors received with the last frames, oldest first.
    fds: VecDeque<std::os::fd::OwnedFd>,
    /// Whether the peer may send any. The kernel end takes none, so a sandboxed
    /// child cannot make it hold one.
    keeps_fds: bool,
    buffered: Vec<u8>,
    /// Offset of the first byte of the next frame header. Everything before it
    /// has already been returned to the caller.
    consumed: usize,
    /// Last read timeout applied to `stream`.
    read_timeout: Cell<ReadTimeout>,
}

impl Wire {
    fn new(stream: UnixStream, keeps_fds: bool) -> Self {
        Self::shared(std::sync::Arc::new(stream), keeps_fds)
    }

    fn shared(stream: std::sync::Arc<UnixStream>, keeps_fds: bool) -> Self {
        Self {
            stream,
            fds: VecDeque::new(),
            keeps_fds,
            buffered: Vec::new(),
            consumed: 0,
            read_timeout: Cell::new(ReadTimeout::Unknown),
        }
    }

    fn set_deadline(&self, deadline: Option<Duration>) -> Result<(), IpcError> {
        if deadline.is_some_and(|duration| duration.is_zero()) {
            return Err(IpcError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot set a 0 duration timeout",
            )));
        }
        self.set_read_deadline(deadline)?;
        match self.stream.set_write_timeout(deadline) {
            Ok(()) => Ok(()),
            // See `set_read_deadline`: a closed peer rejects SO_SNDTIMEO with
            // EINVAL on macOS, and writes to it cannot block.
            Err(err) if err.kind() == io::ErrorKind::InvalidInput => Ok(()),
            Err(err) => Err(err.into()),
        }
    }

    fn set_read_deadline(&self, deadline: Option<Duration>) -> Result<(), IpcError> {
        // `UnixStream::set_read_timeout` rejects zero duration with
        // `InvalidInput`. A zero read deadline is an immediate, bounded check,
        // so use the shortest probe timeout the socket accepts instead.
        let effective = match deadline {
            Some(duration) if duration.is_zero() => Some(PROBE_DEADLINE),
            other => other,
        };
        if self.read_timeout.get().matches(effective) {
            return Ok(());
        }
        match self.stream.set_read_timeout(effective) {
            Ok(()) => {
                self.read_timeout.set(ReadTimeout::for_deadline(effective));
                Ok(())
            }
            // On macOS, setting SO_RCVTIMEO on a connected Unix stream whose
            // peer has closed fails with EINVAL for any duration. Zero is
            // handled above, so this only occurs for a gone peer. The socket
            // cannot block once the peer is gone; keep the previous timeout
            // state and let the read return buffered bytes or EOF.
            Err(err) if err.kind() == io::ErrorKind::InvalidInput => Ok(()),
            Err(err) => Err(err.into()),
        }
    }

    /// Reads and discards bytes until the peer closes or `deadline` passes.
    /// Returns `true` on end of file or a connection error, both of which
    /// mean no peer process can still write; `false` when time ran out.
    fn wait_peer_closed(&mut self, deadline: Duration) -> bool {
        use std::io::Read as _;
        const STEP: Duration = Duration::from_millis(100);
        let started = Instant::now();
        let mut sink = [0_u8; 4096];
        loop {
            let Some(remaining) = deadline.checked_sub(started.elapsed()) else {
                return false;
            };
            if remaining.is_zero() {
                return false;
            }
            if self
                .stream
                .set_read_timeout(Some(remaining.min(STEP)))
                .is_err()
            {
                // The socket no longer accepts options; treat it as gone.
                return true;
            }
            match (&*self.stream).read(&mut sink) {
                Ok(0) => return true,
                Ok(_) => {}
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::WouldBlock
                            | io::ErrorKind::TimedOut
                            | io::ErrorKind::Interrupted
                    ) => {}
                Err(_) => return true,
            }
        }
    }

    /// Most descriptors a peer may leave queued before being read. One frame
    /// carries at most one descriptor on the send side; a peer that streams
    /// descriptor-bearing fragments faster than they are consumed is hostile
    /// or broken, and must not exhaust this process's descriptor table.
    const MAX_QUEUED_FDS: usize = 16;

    fn push_fd(&mut self, raw: std::os::fd::RawFd) {
        // SAFETY: `recvmsg` returned `raw` as a fresh descriptor owned by us, and
        // nothing else in this process holds it.
        #[allow(unsafe_code)]
        let owned = unsafe { OwnedFd::from_raw_fd(raw) };
        if !self.keeps_fds {
            return;
        }
        if self.fds.len() >= Self::MAX_QUEUED_FDS {
            // Rejecting means closing: dropping the newest arrival caps the
            // queue without disturbing descriptors a reader already expects.
            drop(owned);
            return;
        }
        self.fds.push_back(owned);
    }

    fn take_fd(&mut self) -> Option<std::os::fd::OwnedFd> {
        self.fds.pop_front()
    }

    /// Writes `payload` with `fd` attached.
    fn write_frame_with_fd(
        &mut self,
        payload: &[u8],
        fd: std::os::fd::RawFd,
    ) -> Result<(), IpcError> {
        if payload.len() > MAX_MESSAGE_BYTES {
            return Err(IpcError::Wire(WireError::FrameTooLarge));
        }
        let len =
            u32::try_from(payload.len()).map_err(|_| IpcError::Wire(WireError::FrameTooLarge))?;
        let mut framed = Vec::with_capacity(payload.len() + 4);
        framed.extend_from_slice(&len.to_le_bytes());
        framed.extend_from_slice(payload);
        crate::shm::send_fd(&self.stream, &framed, fd)
    }

    fn write_frame(&mut self, payload: &[u8]) -> Result<(), IpcError> {
        write_frame_to(&self.stream, payload)
    }

    fn send_long(&mut self, payload: &[u8], limit: usize) -> Result<(), IpcError> {
        let too_large = || IpcError::Wire(WireError::FrameTooLarge);
        if payload.len() > limit {
            return Err(too_large());
        }
        let total = u32::try_from(payload.len()).map_err(|_| too_large())?;
        let (head, rest) = payload.split_at(payload.len().min(MAX_MESSAGE_BYTES - 4));
        let mut first = Vec::with_capacity(4 + head.len());
        first.extend_from_slice(&total.to_le_bytes());
        first.extend_from_slice(head);
        self.write_frame(&first)?;
        for chunk in rest.chunks(MAX_MESSAGE_BYTES) {
            self.write_frame(chunk)?;
        }
        Ok(())
    }

    fn recv_long(&mut self, limit: usize, deadline: Option<Duration>) -> Result<Vec<u8>, IpcError> {
        let bad = || IpcError::Wire(WireError::FrameTooLarge);
        let first = self.read_frame(deadline)?;
        let (total, head) = first.split_first_chunk::<4>().ok_or_else(bad)?;
        let total = usize::try_from(u32::from_le_bytes(*total)).map_err(|_| bad())?;
        if total > limit || head.len() > total {
            return Err(bad());
        }
        let mut payload = head.to_vec();
        while payload.len() < total {
            let chunk = self.read_frame(deadline)?;
            if chunk.is_empty() || chunk.len() > total - payload.len() {
                return Err(bad());
            }
            payload.extend_from_slice(&chunk);
        }
        Ok(payload)
    }

    /// Length of the next frame once its 4-byte header is complete.
    fn pending_length(&self) -> Result<Option<usize>, IpcError> {
        let available = self.buffered.len().saturating_sub(self.consumed);
        if available < 4 {
            return Ok(None);
        }
        let len = u32::from_le_bytes([
            self.buffered[self.consumed],
            self.buffered[self.consumed + 1],
            self.buffered[self.consumed + 2],
            self.buffered[self.consumed + 3],
        ]) as usize;
        if len > MAX_MESSAGE_BYTES {
            #[allow(clippy::print_stderr)]
            if std::env::var_os("AUX_IPC_TRACE").is_some() {
                eprintln!(
                    "bogus frame length {len} at consumed {} of {}",
                    self.consumed,
                    self.buffered.len()
                );
            }
            return Err(IpcError::Wire(WireError::FrameTooLarge));
        }
        Ok(Some(len))
    }

    fn has_complete_frame(&self) -> bool {
        match self.pending_length() {
            Ok(Some(len)) => self.buffered.len().saturating_sub(self.consumed) >= len + 4,
            _ => false,
        }
    }

    /// Reads one frame, accumulating across calls. `deadline` bounds the wait
    /// for the whole frame; `None` blocks.
    fn read_frame(&mut self, deadline: Option<Duration>) -> Result<Vec<u8>, IpcError> {
        let until = deadline.and_then(|limit| Instant::now().checked_add(limit));
        let mut deadline_applied = false;
        loop {
            if self.has_complete_frame() {
                let Some(len) = self.pending_length()? else {
                    continue;
                };
                let start = self.consumed + 4;
                let end = start.saturating_add(len);
                let payload = self
                    .buffered
                    .get(start..end)
                    .ok_or_else(|| IpcError::Io(io::Error::from(io::ErrorKind::UnexpectedEof)))?;
                let frame = payload.to_vec();
                self.consumed = end;
                // Drop the consumed prefix so the accumulated buffer (and the
                // oversize guard below) measures only bytes still pending.
                if self.consumed >= self.buffered.len() {
                    self.buffered.clear();
                } else {
                    self.buffered.drain(..self.consumed);
                }
                self.consumed = 0;
                return Ok(frame);
            }
            if !deadline_applied {
                self.set_read_deadline(deadline)?;
                deadline_applied = true;
            }
            if self.buffered.len().saturating_sub(self.consumed) > MAX_MESSAGE_BYTES + 4 {
                return Err(IpcError::Wire(WireError::FrameTooLarge));
            }
            // 64 KiB stays below the 16 KiB stack-array lint threshold only when
            // boxed, and one allocation per wakeup is cheaper than a 64 KiB
            // stack frame.
            let mut chunk = vec![0_u8; READ_CHUNK];
            match crate::shm::recv_fd(&self.stream, &mut chunk) {
                Ok((count, fds)) => {
                    for fd in fds {
                        self.push_fd(fd);
                    }
                    if count == 0 {
                        return Err(IpcError::Closed);
                    }
                    match chunk.get(..count) {
                        Some(bytes) => {
                            self.buffered.extend_from_slice(bytes);
                        }
                        None => return Err(IpcError::Closed),
                    }
                    // A peer that trickles bytes must not restart the clock.
                    if let Some(until) = until
                        && !self.has_complete_frame()
                    {
                        let left = until.saturating_duration_since(Instant::now());
                        // Once the frame's deadline is spent, probe for already
                        // buffered bytes or closure instead of abandoning them;
                        // a blocking read then still expires on the next call.
                        self.set_read_deadline(Some(left.max(PROBE_DEADLINE)))?;
                    }
                }
                Err(err) => return Err(err),
            }
        }
    }
}

/// Kernel endpoint communicating with a single sandboxed renderer process.
#[derive(Debug)]
pub struct KernelChannel {
    wire: Wire,
}

/// Renderer endpoint communicating with the trusted browser kernel.
#[derive(Debug)]
pub struct RendererChannel {
    wire: Wire,
}

/// Write-only clone of a [`RendererChannel`]'s underlying socket so a dedicated
/// control reader thread can drain incoming commands while the main thread
/// executes scripts and sends replies.
#[derive(Debug)]
pub struct RendererWriter {
    stream: UnixStream,
}

fn write_frame_to(mut stream: &UnixStream, payload: &[u8]) -> Result<(), IpcError> {
    if payload.len() > MAX_MESSAGE_BYTES {
        return Err(IpcError::Wire(WireError::FrameTooLarge));
    }
    let len = u32::try_from(payload.len()).map_err(|_| IpcError::Wire(WireError::FrameTooLarge))?;
    stream.write_all(&len.to_le_bytes())?;
    stream.write_all(payload)?;
    stream.flush()?;
    Ok(())
}

impl RendererWriter {
    /// Sends an already-encoded frame.
    ///
    /// # Errors
    /// Returns [`IpcError`] on socket write failure or an oversized payload.
    pub fn send_raw(&mut self, payload: &[u8]) -> Result<(), IpcError> {
        write_frame_to(&self.stream, payload)
    }
}

/// Creates a connected `(KernelChannel, RendererChannel)` pair over a Unix socket pair.
///
/// # Errors
/// Returns [`IpcError::Io`] if the OS refuses to create a socket pair.
pub fn channel_pair() -> Result<(KernelChannel, RendererChannel), IpcError> {
    let (kernel_stream, renderer_stream) = UnixStream::pair()?;
    Ok((
        KernelChannel {
            wire: Wire::new(kernel_stream, false),
        },
        RendererChannel {
            wire: Wire::new(renderer_stream, true),
        },
    ))
}

impl KernelChannel {
    /// [`Self::from_stream`] on a socket a second channel of this process also
    /// uses, so that the two cost one descriptor.
    #[must_use]
    pub fn from_shared(stream: std::sync::Arc<UnixStream>) -> Self {
        Self {
            wire: Wire::shared(stream, false),
        }
    }

    /// [`Self::from_shared`] for a loader endpoint whose renderer sends request
    /// body descriptors with its messages.
    #[must_use]
    pub fn from_shared_keeping_fds(stream: std::sync::Arc<UnixStream>) -> Self {
        Self {
            wire: Wire::shared(stream, true),
        }
    }

    /// Sends one message of up to `limit` bytes in as many frames as it takes.
    /// The first frame starts with the total length, as four little-endian bytes.
    ///
    /// # Errors
    /// Returns [`IpcError`] on socket write failure or a message past `limit`.
    pub fn send_long(&mut self, payload: &[u8], limit: usize) -> Result<(), IpcError> {
        self.wire.send_long(payload, limit)
    }

    /// Receives one message sent with `send_long`. The buffer grows as the
    /// frames arrive, so a length that is only announced costs nothing.
    /// `deadline` bounds the wait for each frame; `None` blocks. A zero deadline
    /// returns an already-arrived frame, else the closure when the peer is
    /// gone, or `Timeout` when the peer is still open.
    ///
    /// # Errors
    /// Returns [`IpcError`] on EOF, an expired deadline, a message past `limit`,
    /// or frames that do not add up to the announced length.
    pub fn recv_long(
        &mut self,
        limit: usize,
        deadline: Option<Duration>,
    ) -> Result<Vec<u8>, IpcError> {
        self.wire.recv_long(limit, deadline)
    }

    /// Wraps an already-connected Unix stream as the kernel side.
    #[must_use]
    pub fn from_stream(stream: UnixStream) -> Self {
        Self {
            wire: Wire::new(stream, false),
        }
    }

    /// Bounds every subsequent read and write.
    ///
    /// A `None` deadline restores blocking operation. A zero deadline is
    /// rejected because a socket cannot be given a zero timeout.
    ///
    /// # Errors
    /// Returns [`IpcError::Io`] for a zero deadline or if the OS rejects the
    /// socket option.
    pub fn set_deadline(&self, deadline: Option<Duration>) -> Result<(), IpcError> {
        self.wire.set_deadline(deadline)
    }

    /// Takes the oldest descriptor received with a frame on a channel that
    /// keeps descriptors (a loader endpoint). Ordinary kernel channels drop
    /// descriptors as they arrive, so this returns `None` for them.
    pub fn take_fd(&mut self) -> Option<std::os::fd::OwnedFd> {
        self.wire.take_fd()
    }

    /// Sends a typed [`KernelToRenderer`] message with `fd` attached.
    ///
    /// # Errors
    /// Returns [`IpcError`] on encoding or socket write failure.
    pub fn send_with_fd(
        &mut self,
        msg: &KernelToRenderer,
        fd: std::os::fd::RawFd,
    ) -> Result<(), IpcError> {
        let payload = encode_kernel_message(msg)?;
        self.wire.write_frame_with_fd(&payload, fd)
    }

    /// Sends a typed [`KernelToRenderer`] message.
    ///
    /// # Errors
    /// Returns [`IpcError`] on encoding or socket write failure.
    pub fn send(&mut self, msg: &KernelToRenderer) -> Result<(), IpcError> {
        let payload = encode_kernel_message(msg)?;
        self.wire.write_frame(&payload)
    }

    /// Receives and validates the next [`RendererToKernel`] message.
    ///
    /// # Errors
    /// Returns [`IpcError`] on EOF, oversized frame, or malformed wire payload.
    pub fn recv(&mut self) -> Result<RendererToKernel, IpcError> {
        let payload = self.wire.read_frame(None)?;
        Ok(decode_renderer_message(&payload)?)
    }

    /// Sends an already-encoded frame.
    ///
    /// # Errors
    /// Returns [`IpcError`] on socket write failure or an oversized payload.
    pub fn send_raw(&mut self, payload: &[u8]) -> Result<(), IpcError> {
        self.wire.write_frame(payload)
    }

    /// Sends an already-encoded frame with `fd` attached via `SCM_RIGHTS`.
    ///
    /// # Errors
    /// Returns [`IpcError`] on socket write failure or an oversized payload.
    pub fn send_raw_with_fd(
        &mut self,
        payload: &[u8],
        fd: std::os::fd::RawFd,
    ) -> Result<(), IpcError> {
        self.wire.write_frame_with_fd(payload, fd)
    }

    /// Receives the next raw frame, giving up after `deadline`.
    ///
    /// A zero deadline returns a ready or buffered frame, else the closure when
    /// the peer is gone, or `Timeout` when the peer is still open.
    ///
    /// # Errors
    /// Returns [`IpcError::Timeout`] when the deadline expires, or [`IpcError`]
    /// on EOF or an oversized frame.
    pub fn recv_raw_within(&mut self, deadline: Duration) -> Result<Vec<u8>, IpcError> {
        self.wire.read_frame(Some(deadline))
    }

    /// Receives the next frame without decoding it.
    ///
    /// # Errors
    /// Returns [`IpcError`] on EOF or an oversized frame.
    pub fn recv_raw(&mut self) -> Result<Vec<u8>, IpcError> {
        self.wire.read_frame(None)
    }

    /// Receives the next message if one is already readable.
    ///
    /// Returns `Ok(None)` when nothing is buffered and nothing is readable now; a
    /// partial frame is retained and continued by the next call.
    ///
    /// # Errors
    /// Returns [`IpcError`] on EOF or a malformed frame.
    pub fn try_recv(&mut self) -> Result<Option<RendererToKernel>, IpcError> {
        if self.wire.has_complete_frame() {
            let payload = self.wire.read_frame(None)?;
            return Ok(Some(decode_renderer_message(&payload)?));
        }
        match self.wire.read_frame(Some(PROBE_DEADLINE)) {
            Ok(payload) => Ok(Some(decode_renderer_message(&payload)?)),
            Err(IpcError::Timeout) => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// Receives the next message, giving up after `deadline`.
    ///
    /// A zero deadline returns a ready or buffered frame, else the closure when
    /// the peer is gone, or `Timeout` when the peer is still open.
    ///
    /// # Errors
    /// Returns [`IpcError::Timeout`] when the deadline expires. Bytes already
    /// read are retained, so a later call resumes the same frame.
    pub fn recv_within(&mut self, deadline: Duration) -> Result<RendererToKernel, IpcError> {
        let payload = self.wire.read_frame(Some(deadline))?;
        Ok(decode_renderer_message(&payload)?)
    }

    /// Waits until the peer side of this socket is closed, bounded by
    /// `deadline`.
    ///
    /// The kernel reports end of file only once every process that holds the
    /// peer end has exited or closed it, so `true` proves no such process is
    /// left. Incoming bytes are read and discarded while waiting; the channel
    /// is not usable for framed messages afterwards.
    #[must_use]
    pub fn wait_peer_closed(&mut self, deadline: Duration) -> bool {
        self.wire.wait_peer_closed(deadline)
    }
}

/// Encodes `msg` into sealed shared memory and returns the command announcing it.
///
/// The caller sends the announcement with the ring's descriptor and may then
/// drop the ring: the descriptor in flight keeps the memory alive.
///
/// # Errors
/// Returns [`IpcError`] if the message is outside its bounds or shared memory
/// cannot be created.
pub fn seal_bulk_command(payload: &[u8]) -> Result<(KernelToRenderer, shm::Ring), IpcError> {
    let bytes =
        u32::try_from(payload.len()).map_err(|_| IpcError::Wire(WireError::FrameTooLarge))?;
    let ring = shm::Ring::create_readonly("ae-bulk", payload)?;
    Ok((KernelToRenderer::BulkCommand { bytes }, ring))
}

/// Decodes the command that [`seal_bulk_command`] stored behind `fd`.
///
/// # Errors
/// Returns [`IpcError`] if the memory cannot be mapped or does not hold exactly
/// one ordinary command.
pub fn open_bulk_command(fd: OwnedFd, bytes: u32) -> Result<KernelToRenderer, IpcError> {
    let len = usize::try_from(bytes).map_err(|_| IpcError::Wire(WireError::FrameTooLarge))?;
    let ring = shm::Ring::from_fd_readonly(fd, len)?;
    ring.check_magic()?;
    let payload = ring
        .slot()
        .get(..len)
        .ok_or(IpcError::Wire(WireError::UnexpectedEof))?;
    match decode_kernel_message(payload)? {
        KernelToRenderer::BulkCommand { .. } => Err(IpcError::Wire(WireError::InvalidDomainValue)),
        command => Ok(command),
    }
}

impl RendererChannel {
    /// Wraps an already-connected Unix stream as the renderer side.
    #[must_use]
    pub fn from_stream(stream: UnixStream) -> Self {
        Self {
            wire: Wire::new(stream, true),
        }
    }

    /// Sends one message of up to `limit` bytes in as many frames as it takes.
    /// The first frame starts with the total length, as four little-endian bytes.
    ///
    /// # Errors
    /// Returns [`IpcError`] on socket write failure or a message past `limit`.
    pub fn send_long(&mut self, payload: &[u8], limit: usize) -> Result<(), IpcError> {
        self.wire.send_long(payload, limit)
    }

    /// Receives one message sent with `send_long`. The buffer grows as the
    /// frames arrive, so a length that is only announced costs nothing.
    /// `deadline` bounds the wait for each frame; `None` blocks. A zero deadline
    /// returns an already-arrived frame, else the closure when the peer is
    /// gone, or `Timeout` when the peer is still open.
    ///
    /// # Errors
    /// Returns [`IpcError`] on EOF, an expired deadline, a message past `limit`,
    /// or frames that do not add up to the announced length.
    pub fn recv_long(
        &mut self,
        limit: usize,
        deadline: Option<Duration>,
    ) -> Result<Vec<u8>, IpcError> {
        self.wire.recv_long(limit, deadline)
    }

    /// Adopts the inherited IPC socket descriptor specified by [`INHERITED_IPC_ENV`].
    ///
    /// # Errors
    /// Returns [`IpcError::InvalidInheritedFd`] if the variable is missing or not
    /// equal to [`INHERITED_IPC_FD`].
    pub fn from_inherited_env() -> Result<Self, IpcError> {
        let raw = std::env::var(INHERITED_IPC_ENV).map_err(|_| IpcError::InvalidInheritedFd)?;
        let fd: i32 = raw.parse().map_err(|_| IpcError::InvalidInheritedFd)?;
        if fd != INHERITED_IPC_FD {
            return Err(IpcError::InvalidInheritedFd);
        }

        let owned = adopt_inherited_fd(fd);

        Ok(Self {
            wire: Wire::new(UnixStream::from(owned), true),
        })
    }

    /// Sends a typed [`RendererToKernel`] message.
    ///
    /// # Errors
    /// Returns [`IpcError`] on encoding or socket write failure.
    pub fn send(&mut self, msg: &RendererToKernel) -> Result<(), IpcError> {
        let payload = encode_renderer_message(msg)?;
        self.wire.write_frame(&payload)
    }

    /// Receives and validates the next [`KernelToRenderer`] message.
    ///
    /// # Errors
    /// Returns [`IpcError`] on EOF, oversized frame, or malformed wire payload.
    pub fn recv(&mut self) -> Result<KernelToRenderer, IpcError> {
        let payload = self.wire.read_frame(None)?;
        Ok(decode_kernel_message(&payload)?)
    }

    /// Takes the oldest descriptor received with a frame.
    pub fn take_fd(&mut self) -> Option<std::os::fd::OwnedFd> {
        self.wire.take_fd()
    }

    /// Sends an already-encoded frame (used when the wire version is chosen at
    /// runtime, e.g. for a legacy peer that never negotiates).
    ///
    /// # Errors
    /// Returns [`IpcError`] on socket write failure or an oversized payload.
    pub fn send_raw(&mut self, payload: &[u8]) -> Result<(), IpcError> {
        self.wire.write_frame(payload)
    }

    /// Sends an already-encoded frame with `fd` attached via `SCM_RIGHTS`.
    ///
    /// # Errors
    /// Returns [`IpcError`] on socket write failure or an oversized payload.
    pub fn send_raw_with_fd(
        &mut self,
        payload: &[u8],
        fd: std::os::fd::RawFd,
    ) -> Result<(), IpcError> {
        self.wire.write_frame_with_fd(payload, fd)
    }

    /// Receives the next frame without decoding it.
    ///
    /// # Errors
    /// Returns [`IpcError`] on EOF or an oversized frame.
    pub fn recv_raw(&mut self) -> Result<Vec<u8>, IpcError> {
        self.wire.read_frame(None)
    }

    /// Receives the next frame without decoding it, together with any queued
    /// descriptor received on the socket.
    ///
    /// # Errors
    /// Returns [`IpcError`] on EOF or an oversized frame.
    pub fn recv_raw_with_fd(&mut self) -> Result<(Vec<u8>, Option<OwnedFd>), IpcError> {
        let payload = self.wire.read_frame(None)?;
        let fd = self.wire.take_fd();
        Ok((payload, fd))
    }

    /// Clones the underlying socket for concurrent writes while this channel
    /// blocks in [`Self::recv_raw`] or [`Self::recv_raw_with_fd`].
    ///
    /// # Errors
    /// Returns [`IpcError::Io`] if the OS refuses to duplicate the descriptor.
    pub fn split_writer(&self) -> Result<RendererWriter, IpcError> {
        Ok(RendererWriter {
            stream: self.wire.stream.try_clone()?,
        })
    }

    /// Receives the next message if one is already available.
    ///
    /// Returns `Ok(None)` when nothing is buffered and nothing is readable right
    /// now. A partially received frame is retained, so the next call continues
    /// it instead of restarting.
    ///
    /// # Errors
    /// Returns [`IpcError`] on EOF or a malformed frame.
    pub fn try_recv(&mut self) -> Result<Option<KernelToRenderer>, IpcError> {
        if self.wire.has_complete_frame() {
            let payload = self.wire.read_frame(None)?;
            return Ok(Some(decode_kernel_message(&payload)?));
        }
        match self.wire.read_frame(Some(PROBE_DEADLINE)) {
            Ok(payload) => Ok(Some(decode_kernel_message(&payload)?)),
            Err(IpcError::Timeout) => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// Bounds every subsequent read and write.
    ///
    /// A `None` deadline restores blocking operation. A zero deadline is
    /// rejected because a socket cannot be given a zero timeout.
    ///
    /// # Errors
    /// Returns [`IpcError::Io`] for a zero deadline or if the OS rejects the
    /// socket option.
    pub fn set_deadline(&self, deadline: Option<Duration>) -> Result<(), IpcError> {
        self.wire.set_deadline(deadline)
    }
}

/// Preserves declaration order for callers that need a FIFO of pending commands.
pub type PendingCommands = VecDeque<KernelToRenderer>;

#[cfg(test)]
mod tests {
    use super::*;
    use ae_ipc_schema::{PROTOCOL_VERSION, ViewId};

    fn assert_peer_closed(stream: &mut UnixStream) -> Result<(), Box<dyn std::error::Error>> {
        use std::io::Read as _;
        match stream.read(&mut [0; 1]) {
            Ok(0) => Ok(()),
            // macOS reports EINVAL from read on an AF_UNIX stream once the
            // peer is gone and a read timeout is set.
            Err(err) if err.kind() == io::ErrorKind::InvalidInput => Ok(()),
            Ok(_) => Err("a received descriptor was left open".into()),
            Err(err) => Err(format!("a received descriptor was left open: {err}").into()),
        }
    }

    #[test]
    fn every_descriptor_a_message_brings_is_adopted_or_closed()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::os::fd::AsRawFd as _;
        let (sender, receiver) = UnixStream::pair()?;
        let (mut kept, passed) = UnixStream::pair()?;
        kept.set_read_timeout(Some(Duration::from_secs(5)))?;
        let frame = [&3_u32.to_le_bytes()[..], b"two"].concat();
        crate::shm::send_fds(&sender, &frame, &[passed.as_raw_fd(), passed.as_raw_fd()])?;
        drop(passed);
        let mut channel = KernelChannel::from_stream(receiver);
        assert_eq!(channel.recv_raw()?, b"two");
        drop(channel);
        // The other end is closed once nothing holds what was sent.
        assert_peer_closed(&mut kept)
    }

    #[test]
    fn several_descriptors_arrive_with_their_payload_and_are_all_adopted()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::os::fd::AsRawFd as _;
        let (sender, receiver) = UnixStream::pair()?;
        let mut pairs = Vec::new();
        for _ in 0..3 {
            let (kept, passed) = UnixStream::pair()?;
            kept.set_read_timeout(Some(Duration::from_secs(5)))?;
            pairs.push((kept, passed));
        }
        let passed: Vec<_> = pairs.iter().map(|(_, fd)| fd.as_raw_fd()).collect();
        let frame = [&5_u32.to_le_bytes()[..], b"three"].concat();
        crate::shm::send_fds(&sender, &frame, &passed)?;
        let mut kept = Vec::new();
        for (peer, passed) in pairs {
            kept.push(peer);
            drop(passed);
        }
        let mut channel = KernelChannel::from_stream(receiver);
        assert_eq!(channel.recv_raw()?, b"three");
        drop(channel);
        for mut peer in kept {
            assert_peer_closed(&mut peer)?;
        }
        Ok(())
    }

    #[test]
    fn a_message_with_no_descriptors_still_carries_its_payload()
    -> Result<(), Box<dyn std::error::Error>> {
        let (sender, receiver) = UnixStream::pair()?;
        let frame = [&5_u32.to_le_bytes()[..], b"plain"].concat();
        crate::shm::send_fds(&sender, &frame, &[])?;
        let mut channel = KernelChannel::from_stream(receiver);
        assert_eq!(channel.recv_raw()?, b"plain");
        Ok(())
    }

    #[test]
    fn a_receive_deadline_covers_the_whole_frame() -> Result<(), Box<dyn std::error::Error>> {
        use std::io::Write as _;
        let (ours, mut theirs) = UnixStream::pair()?;
        // A peer that keeps each read short of the deadline while the frame as
        // a whole never completes.
        let drip = std::thread::spawn(move || {
            let _ = theirs.write_all(&1000_u32.to_le_bytes());
            for _ in 0..40 {
                std::thread::sleep(Duration::from_millis(100));
                if theirs.write_all(&[0]).is_err() {
                    break;
                }
            }
        });
        let mut channel = KernelChannel::from_stream(ours);
        let started = Instant::now();
        let outcome = channel.recv_raw_within(Duration::from_millis(500));
        let waited = started.elapsed();
        assert!(matches!(outcome, Err(IpcError::Timeout)), "{outcome:?}");
        assert!(waited < Duration::from_secs(2), "waited {waited:?}");
        drop(channel);
        drip.join().map_err(|_| "drip thread")?;
        Ok(())
    }

    #[test]
    fn passes_a_descriptor_with_a_frame() -> Result<(), Box<dyn std::error::Error>> {
        use std::os::fd::AsRawFd as _;

        let (mut kernel, mut renderer) = channel_pair()?;
        let file = std::fs::File::open("/dev/null")?;
        kernel.send_with_fd(&KernelToRenderer::Ping { nonce: 7 }, file.as_raw_fd())?;
        assert_eq!(renderer.recv()?, KernelToRenderer::Ping { nonce: 7 });
        let received = renderer.take_fd().ok_or("missing SCM_RIGHTS descriptor")?;
        assert!(received.as_raw_fd() >= 0);
        Ok(())
    }

    #[test]
    fn the_kernel_end_keeps_no_descriptor_it_is_sent() -> Result<(), Box<dyn std::error::Error>> {
        use std::io::Read as _;
        use std::os::fd::AsRawFd as _;

        let (mut kernel, renderer) = channel_pair()?;
        let (mut watched, sent) = UnixStream::pair()?;
        let frame = encode_renderer_message(&RendererToKernel::Pong { nonce: 1 })?;
        let length = u32::try_from(frame.len())?.to_le_bytes();
        let framed: Vec<u8> = length.into_iter().chain(frame).collect();
        let descriptors = [sent.as_raw_fd(), sent.as_raw_fd()];
        // Set the timeout before the peer closes: macOS rejects a receive
        // timeout change on a Unix stream whose peer is already gone.
        watched.set_read_timeout(Some(Duration::from_secs(2)))?;
        shm::send_fds(&renderer.wire.stream, &framed, &descriptors)?;
        drop(sent);
        kernel.recv_raw()?;
        // End of file means no copy of the other end is left open anywhere.
        assert_eq!(watched.read(&mut [0])?, 0);
        Ok(())
    }

    #[test]
    fn a_long_message_arrives_whole_and_is_bounded() -> Result<(), Box<dyn std::error::Error>> {
        let (mut sender, mut peer) = channel_pair()?;
        let payload: Vec<u8> = (0..3 * MAX_MESSAGE_BYTES + 5)
            .map(|index| u8::try_from(index % 251).unwrap_or_default())
            .collect();
        let sent = payload.clone();
        let writer = std::thread::spawn(move || -> Result<(), IpcError> {
            sender.send_long(&sent, sent.len())?;
            sender.send_long(b"short", 5)?;
            assert!(sender.send_long(b"refused", 6).is_err());
            sender.send_long(&sent, sent.len())
        });
        assert_eq!(peer.recv_long(payload.len(), None)?, payload);
        assert_eq!(peer.recv_long(5, None)?, b"short");
        assert!(peer.recv_long(payload.len() - 1, None).is_err());
        drop(peer);
        let _ = writer.join().map_err(|_| "writer panicked")?;
        Ok(())
    }

    #[test]
    fn exchanges_typed_messages_over_socket_pair() -> Result<(), Box<dyn std::error::Error>> {
        let (mut kernel, mut renderer) = channel_pair()?;
        let pid = ae_base::ProcessId::new(1);

        kernel.send(&KernelToRenderer::InitRenderer {
            process_id: pid,
            protocol_version: PROTOCOL_VERSION,
        })?;
        assert_eq!(
            renderer.recv()?,
            KernelToRenderer::InitRenderer {
                process_id: pid,
                protocol_version: PROTOCOL_VERSION,
            }
        );

        renderer.send(&RendererToKernel::RendererReady {
            process_id: pid,
            sandbox_enforced: true,
        })?;
        assert_eq!(
            kernel.recv()?,
            RendererToKernel::RendererReady {
                process_id: pid,
                sandbox_enforced: true,
            }
        );
        Ok(())
    }

    #[test]
    fn deadline_separates_silence_from_closure() -> Result<(), Box<dyn std::error::Error>> {
        let (mut kernel, renderer) = channel_pair()?;
        assert!(matches!(
            kernel.recv_within(Duration::from_millis(30)),
            Err(IpcError::Timeout)
        ));
        drop(renderer);
        assert!(matches!(
            kernel.recv_within(Duration::from_millis(30)),
            Err(IpcError::Closed)
        ));
        Ok(())
    }

    #[test]
    fn frames_sent_before_peer_close_are_read_before_closure()
    -> Result<(), Box<dyn std::error::Error>> {
        let (mut kernel, mut renderer) = channel_pair()?;
        let first = encode_renderer_message(&RendererToKernel::Pong { nonce: 1 })?;
        let second = encode_renderer_message(&RendererToKernel::Pong { nonce: 2 })?;
        renderer.send(&RendererToKernel::Pong { nonce: 1 })?;
        renderer.send(&RendererToKernel::Pong { nonce: 2 })?;
        drop(renderer);
        assert_eq!(kernel.recv_raw()?, first);
        assert_eq!(kernel.recv_raw()?, second);
        assert!(matches!(kernel.recv_raw(), Err(IpcError::Closed)));
        Ok(())
    }

    #[test]
    fn deadline_reads_frames_sent_before_peer_close() -> Result<(), Box<dyn std::error::Error>> {
        let (mut kernel, mut renderer) = channel_pair()?;
        renderer.send(&RendererToKernel::Pong { nonce: 3 })?;
        drop(renderer);
        assert_eq!(
            kernel.recv_raw_within(Duration::from_millis(100))?,
            encode_renderer_message(&RendererToKernel::Pong { nonce: 3 })?
        );
        assert!(matches!(
            kernel.recv_raw_within(Duration::from_millis(200)),
            Err(IpcError::Closed)
        ));

        let (mut kernel, mut renderer) = channel_pair()?;
        renderer.send(&RendererToKernel::Pong { nonce: 4 })?;
        drop(renderer);
        assert_eq!(
            kernel.recv_within(Duration::from_secs(1))?,
            RendererToKernel::Pong { nonce: 4 }
        );
        assert!(matches!(
            kernel.recv_within(Duration::from_millis(5)),
            Err(IpcError::Closed)
        ));
        Ok(())
    }

    #[test]
    fn recv_long_reads_message_sent_before_peer_close() -> Result<(), Box<dyn std::error::Error>> {
        let (mut kernel, mut renderer) = channel_pair()?;
        renderer.send_long(b"framed", 64)?;
        drop(renderer);
        assert_eq!(
            kernel.recv_long(64, Some(Duration::from_millis(100)))?,
            b"framed"
        );
        assert!(matches!(
            kernel.recv_long(64, Some(Duration::from_millis(100))),
            Err(IpcError::Closed)
        ));
        Ok(())
    }

    #[test]
    fn zero_deadline_is_rejected_by_set_deadline() -> Result<(), Box<dyn std::error::Error>> {
        let (mut kernel, _renderer) = channel_pair()?;
        kernel.set_deadline(Some(Duration::from_millis(20)))?;
        let rejected = kernel.set_deadline(Some(Duration::ZERO));
        assert!(
            matches!(
                rejected,
                Err(IpcError::Io(ref err))
                    if err.kind() == std::io::ErrorKind::InvalidInput
            ),
            "{rejected:?}"
        );
        // The rejected call left the previous deadline in place.
        let started = std::time::Instant::now();
        assert!(matches!(
            kernel.recv_raw_within(Duration::from_millis(20)),
            Err(IpcError::Timeout)
        ));
        assert!(started.elapsed() >= Duration::from_millis(10));

        // A fresh channel stays blocking after the rejected call.
        let (mut kernel, mut renderer) = channel_pair()?;
        assert!(kernel.set_deadline(Some(Duration::ZERO)).is_err());
        let sender = std::thread::spawn(move || -> Result<(), IpcError> {
            std::thread::sleep(Duration::from_millis(30));
            renderer.send(&RendererToKernel::Pong { nonce: 11 })
        });
        let started = std::time::Instant::now();
        assert_eq!(kernel.recv()?, RendererToKernel::Pong { nonce: 11 });
        assert!(started.elapsed() >= Duration::from_millis(15));
        sender.join().map_err(|_| "sender panicked")??;
        Ok(())
    }

    #[test]
    fn zero_deadline_reads_are_bounded_and_keep_ready_results()
    -> Result<(), Box<dyn std::error::Error>> {
        let (mut kernel, renderer) = channel_pair()?;
        let (transmit, receive) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            let started = std::time::Instant::now();
            let raw = kernel.recv_raw_within(Duration::ZERO);
            let typed = kernel.recv_within(Duration::ZERO);
            let _ = transmit.send((
                started.elapsed(),
                matches!(raw, Err(IpcError::Timeout)),
                matches!(typed, Err(IpcError::Timeout)),
            ));
            kernel
        });
        if let Ok((elapsed, raw_timeout, typed_timeout)) =
            receive.recv_timeout(Duration::from_secs(2))
        {
            assert!(raw_timeout, "recv_raw_within(ZERO) did not time out");
            assert!(typed_timeout, "recv_within(ZERO) did not time out");
            assert!(elapsed < Duration::from_secs(1), "{elapsed:?}");
        } else {
            drop(renderer);
            let _ = reader.join();
            return Err("a zero deadline read blocked on a live silent peer".into());
        }
        let _kernel = reader.join().map_err(|_| "reader panicked")?;

        let (mut kernel, mut renderer) = channel_pair()?;
        renderer.send(&RendererToKernel::Pong { nonce: 6 })?;
        assert_eq!(
            kernel.recv_raw_within(Duration::ZERO)?,
            encode_renderer_message(&RendererToKernel::Pong { nonce: 6 })?
        );
        renderer.send(&RendererToKernel::Pong { nonce: 7 })?;
        renderer.send(&RendererToKernel::Pong { nonce: 8 })?;
        assert_eq!(
            kernel.recv_within(Duration::ZERO)?,
            RendererToKernel::Pong { nonce: 7 }
        );
        assert_eq!(
            kernel.recv_within(Duration::ZERO)?,
            RendererToKernel::Pong { nonce: 8 }
        );
        renderer.send(&RendererToKernel::Pong { nonce: 9 })?;
        drop(renderer);
        assert_eq!(
            kernel.recv_within(Duration::ZERO)?,
            RendererToKernel::Pong { nonce: 9 }
        );
        assert!(matches!(
            kernel.recv_within(Duration::ZERO),
            Err(IpcError::Closed)
        ));
        assert!(matches!(
            kernel.recv_raw_within(Duration::ZERO),
            Err(IpcError::Closed)
        ));

        let (mut kernel, mut renderer) = channel_pair()?;
        renderer.send_long(b"ready", 8)?;
        assert_eq!(kernel.recv_long(8, Some(Duration::ZERO))?, b"ready");
        drop(renderer);
        assert!(matches!(
            kernel.recv_long(8, Some(Duration::ZERO)),
            Err(IpcError::Closed)
        ));
        Ok(())
    }

    #[test]
    fn deadline_changes_between_reads_are_applied() -> Result<(), Box<dyn std::error::Error>> {
        const SHORT: Duration = Duration::from_millis(20);
        const LONG: Duration = Duration::from_secs(3);

        // A shorter read deadline overrides a previously longer one while the
        // sender is blocked on a channel and guaranteed to stay silent.
        let (mut kernel, mut renderer) = channel_pair()?;
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let sender = std::thread::spawn(move || -> Result<(), String> {
            release_rx
                .recv()
                .map_err(|_| "release sender dropped".to_owned())?;
            renderer
                .send(&RendererToKernel::Pong { nonce: 5 })
                .map_err(|err| err.to_string())
        });
        kernel.set_deadline(Some(LONG))?;
        let started = std::time::Instant::now();
        let got = kernel.recv_raw_within(SHORT);
        let elapsed = started.elapsed();
        assert!(matches!(got, Err(IpcError::Timeout)), "{got:?}");
        assert!(
            elapsed < Duration::from_secs(1),
            "short deadline did not replace the previous {LONG:?} timeout: {elapsed:?}"
        );
        release_tx.send(()).map_err(|_| "sender exited")?;
        assert_eq!(
            kernel.recv_raw_within(Duration::from_secs(5))?,
            encode_renderer_message(&RendererToKernel::Pong { nonce: 5 })?
        );
        sender.join().map_err(|_| "sender panicked")??;

        // set_deadline: after decreasing the timeout, asking for the previous
        // longer read value must wait for that longer value rather than
        // reusing the short socket timeout that was left installed.
        let (mut kernel, mut renderer) = channel_pair()?;
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let sender = std::thread::spawn(move || -> Result<(), String> {
            release_rx
                .recv()
                .map_err(|_| "release sender dropped".to_owned())?;
            renderer
                .send(&RendererToKernel::Pong { nonce: 10 })
                .map_err(|err| err.to_string())
        });
        let long_read = Duration::from_millis(500);
        kernel.set_deadline(Some(long_read))?;
        kernel.set_deadline(Some(SHORT))?;
        let started = std::time::Instant::now();
        let got = kernel.recv_raw_within(long_read);
        let elapsed = started.elapsed();
        assert!(matches!(got, Err(IpcError::Timeout)), "{got:?}");
        // A correct reapplication cannot return early; CI scheduling can only
        // make this elapsed time larger.
        assert!(
            elapsed >= Duration::from_millis(250),
            "long deadline request reused the shorter socket timeout: {elapsed:?}"
        );
        release_tx.send(()).map_err(|_| "sender exited")?;
        assert_eq!(
            kernel.recv_raw_within(Duration::from_secs(5))?,
            encode_renderer_message(&RendererToKernel::Pong { nonce: 10 })?
        );
        sender.join().map_err(|_| "sender panicked")??;

        // set_deadline(None) restores blocking operation. The reader must
        // still be waiting after a window far longer than the old 20ms
        // timeout, until the sender is released.
        let (mut kernel, mut renderer) = channel_pair()?;
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let sender = std::thread::spawn(move || -> Result<(), String> {
            release_rx
                .recv()
                .map_err(|_| "release sender dropped".to_owned())?;
            renderer
                .send(&RendererToKernel::Pong { nonce: 12 })
                .map_err(|err| err.to_string())
        });
        kernel.set_deadline(Some(SHORT))?;
        assert!(matches!(
            kernel.recv_raw_within(SHORT),
            Err(IpcError::Timeout)
        ));
        kernel.set_deadline(None)?;
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            let result = kernel.recv();
            let _ = done_tx.send(result);
        });
        if let Ok(result) = done_rx.recv_timeout(Duration::from_millis(200)) {
            return Err(format!("blocking read ended before the sender: {result:?}").into());
        }
        release_tx.send(()).map_err(|_| "sender exited")?;
        let result = done_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| "blocking read did not receive the released frame")??;
        assert_eq!(result, RendererToKernel::Pong { nonce: 12 });
        reader.join().map_err(|_| "reader panicked")?;
        sender.join().map_err(|_| "sender panicked")??;
        Ok(())
    }

    #[test]
    fn a_partial_frame_survives_a_deadline() -> Result<(), Box<dyn std::error::Error>> {
        let (mut kernel, renderer) = channel_pair()?;
        let view = ViewId::new(1).ok_or("view")?;
        let frame = ae_ipc_schema::FrameSeq::new(1).ok_or("frame")?;
        // A full-size chunk is larger than one socket read (64 KiB) and larger
        // than the socket buffer, so the writer must run while the reader
        // expires mid-frame. Nothing may be lost.
        let payload = vec![3; ae_ipc_schema::MAX_CHUNK_BYTES];
        let writer = std::thread::spawn(move || -> Result<RendererChannel, IpcError> {
            let mut renderer = renderer;
            renderer.send(&RendererToKernel::FrameChunk {
                view,
                frame,
                index: 0,
                bytes: payload,
            })?;
            Ok(renderer)
        });
        let first = kernel.recv_within(Duration::from_millis(1));
        let message = match first {
            Ok(message) => message,
            Err(IpcError::Timeout) => kernel.recv()?,
            Err(err) => return Err(err.into()),
        };
        // Join after the frame has been drained: the writer is still inside
        // `write_all` while the frame exceeds the socket buffer, so joining
        // first can deadlock on a partial read.
        let mut renderer = writer.join().map_err(|_| "writer panicked")??;
        match message {
            RendererToKernel::FrameChunk { bytes, .. } => {
                assert_eq!(bytes.len(), ae_ipc_schema::MAX_CHUNK_BYTES);
                assert!(bytes.iter().all(|byte| *byte == 3));
            }
            other => return Err(format!("unexpected {other:?}").into()),
        }
        // The channel stays usable for the next frame.
        renderer.send(&RendererToKernel::Pong { nonce: 1 })?;
        assert_eq!(kernel.recv()?, RendererToKernel::Pong { nonce: 1 });
        Ok(())
    }

    #[test]
    fn try_recv_reports_none_without_consuming() -> Result<(), Box<dyn std::error::Error>> {
        let (mut kernel, mut renderer) = channel_pair()?;
        assert!(renderer.try_recv()?.is_none());
        kernel.send(&KernelToRenderer::Ping { nonce: 4 })?;
        let mut seen = None;
        for _ in 0..50 {
            if let Some(msg) = renderer.try_recv()? {
                seen = Some(msg);
                break;
            }
        }
        assert_eq!(seen, Some(KernelToRenderer::Ping { nonce: 4 }));
        Ok(())
    }
}
