//! Sandboxed utility/decoder process broker and shared-memory wire protocol (`HOST-12`).
//!
//! Launches child processes under [`SandboxProfile::Decoder`] (no network, no
//! filesystem, no JIT on macOS/Linux) and transfers both untrusted input bytes
//! and decoded pixel/text output through kernel-allocated shared-memory [`Ring`]
//! objects passed via `SCM_RIGHTS` (the child never calls `shm_open` or
//! `memfd_create`). Any decoder crash fails only the single in-flight request
//! and automatically restarts a fresh sandboxed child on the next call.
//!
//! Spec: Aux Engine SPEC §4 (OS sandboxes; isolated decoder role).

use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use ae_ipc::shm::Ring;
use ae_ipc::{IpcError, KernelChannel};
use ae_sandbox::{
    CHILD_EXIT_DEADLINE, SandboxError, SandboxProfile, SandboxedChild, spawn_sandboxed_child,
};

/// Wire magic identifying decoder IPC frames (`"AED1"`).
pub const DECODER_MAGIC: [u8; 4] = *b"AED1";
/// Wire protocol version for decoder IPC frames.
pub const DECODER_VERSION: u16 = 1;
/// Maximum input payload accepted by the decoder service (64 MiB).
pub const MAX_DECODER_INPUT_BYTES: usize = 64 * 1024 * 1024;
/// Initial kernel-allocated reusable output SHM slot capacity (1 MiB).
pub const DEFAULT_DECODER_OUTPUT_BYTES: usize = 1024 * 1024;
/// Maximum decoded output payload accepted by the decoder service (64 MiB).
pub const MAX_DECODER_OUTPUT_BYTES: usize = 64 * 1024 * 1024;
/// Maximum error detail bytes echoed back by the decoder child.
pub const MAX_DECODER_DETAIL_BYTES: usize = 1024;
/// Default per-request deadline before treating a decoder child as hung.
pub const DEFAULT_DECODER_TIMEOUT: Duration = Duration::from_secs(10);
/// Default deadline for a freshly spawned decoder to finish its handshake.
pub const DEFAULT_DECODER_READY_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a failed startup is remembered before another spawn is tried.
const DECODER_STARTUP_BACKOFF: Duration = Duration::from_secs(5);

const TAG_READY: u8 = 0;
const TAG_REQUEST: u8 = 1;
const TAG_OK: u8 = 2;
const TAG_ERROR: u8 = 3;
const TAG_SHUTDOWN: u8 = 4;
const TAG_SET_OUTPUT: u8 = 5;
const TAG_NEED_BUFFER: u8 = 6;

/// Untrusted media/resource decoding role executed inside [`SandboxProfile::Decoder`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum DecoderRole {
    /// Image decoding (`PNG`, `JPEG`, `GIF`, `WebP`, `BMP`, `ICO`).
    Image = 1,
    /// Font container header inspection (`TTF`, `OTF`, `TTC`, `WOFF`, `WOFF2`).
    Font = 2,
    /// Audio container decoding (reserved until `MEDIA-01`).
    Audio = 3,
    /// Video container decoding (reserved until `MEDIA-03`).
    Video = 4,
    /// PDF text extraction and page rasterization (`ae-pdf`).
    Pdf = 5,
}

impl DecoderRole {
    const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            1 => Some(Self::Image),
            2 => Some(Self::Font),
            3 => Some(Self::Audio),
            4 => Some(Self::Video),
            5 => Some(Self::Pdf),
            _ => None,
        }
    }
}

/// Typed error code returned by the sandboxed decoder child without crashing it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum DecoderErrorCode {
    /// Input payload failed container or codec validation.
    InvalidInput = 1,
    /// Codec or format is not yet implemented for this role.
    UnsupportedFormat = 2,
    /// Input or decoded output exceeded safety bounds.
    LimitExceeded = 3,
    /// Unexpected internal error inside the decoder child.
    Internal = 4,
}

impl DecoderErrorCode {
    const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            1 => Some(Self::InvalidInput),
            2 => Some(Self::UnsupportedFormat),
            3 => Some(Self::LimitExceeded),
            4 => Some(Self::Internal),
            _ => None,
        }
    }
}

/// Decoded request frame sent from the kernel to the decoder child.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecoderRequest {
    /// Decode `input_len` bytes carried in the accompanying shared-memory [`Ring`].
    Decode {
        /// Monotonic request identifier.
        req_id: u64,
        /// Target decoder role.
        role: DecoderRole,
        /// Exact byte length stored at the front of the input SHM slot.
        input_len: u64,
        /// Role parameter 0 (PDF page index, otherwise 0).
        param0: u32,
        /// Role parameter 1 (PDF render scale percent `1..=800`; 0 extracts text).
        param1: u32,
        /// Role parameter 2 (reserved, 0).
        param2: u32,
    },
    /// Installs or replaces the kernel-allocated output SHM [`Ring`] sent via `SCM_RIGHTS`.
    SetOutput {
        /// Output slot capacity in bytes (excluding the ring header).
        capacity: u64,
    },
    /// Graceful shutdown request.
    Shutdown,
}

/// Decoded response frame sent from the decoder child to the kernel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecoderResponse {
    /// Startup handshake announcing sandbox status and child PID.
    Ready {
        /// `true` only when every role self-test probe was actively denied.
        sandbox_enforced: bool,
        /// OS PID reported by the child process.
        pid: u32,
    },
    /// Successful decode whose payload sits in the kernel-owned output SHM [`Ring`].
    Ok {
        /// Matching request identifier (`0` acknowledges `SetOutput`).
        req_id: u64,
        /// Exact byte length stored at the front of the output SHM slot.
        out_len: u64,
        /// Image/PDF width in pixels (or SFNT table count for fonts).
        width: u32,
        /// Image/PDF height in pixels (or 0 for text/font responses).
        height: u32,
    },
    /// Output exceeded the current kernel-owned output SHM slot; allocate larger and retry.
    NeedBuffer {
        /// Matching request identifier.
        req_id: u64,
        /// Required output slot capacity in bytes.
        required_bytes: u64,
    },
    /// Typed failure for a single decode; the child remains healthy.
    Error {
        /// Matching request identifier.
        req_id: u64,
        /// Error classification.
        code: DecoderErrorCode,
        /// Bounded diagnostic message.
        detail: String,
    },
}

/// Decoded RGBA image returned from a sandboxed decoder child.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedImage {
    /// Pixel width.
    pub width: u32,
    /// Pixel height.
    pub height: u32,
    /// Tightly packed RGBA8 pixel buffer.
    pub pixels: Vec<u8>,
}

/// Rasterized RGBA PDF page returned from a sandboxed decoder child.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedPdfPage {
    /// Pixel width.
    pub width: u32,
    /// Pixel height.
    pub height: u32,
    /// Tightly packed RGBA8 pixel buffer.
    pub pixels: Vec<u8>,
}

/// Validated font container metadata returned from a sandboxed decoder child.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FontInfo {
    /// Detected font container format (`"ttf"`, `"otf"`, `"ttc"`, `"woff"`, `"woff2"`).
    pub format: String,
    /// Table count recorded in the container header.
    pub table_count: u16,
}

/// Lifetime counters for [`DecoderService`] crash isolation and restarts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DecoderStats {
    /// Total decoder child spawns (initial + restarts).
    pub spawns: u64,
    /// Crashes, hangs, or malformed IPC responses that triggered teardown.
    pub crashes: u64,
    /// Automatic respawns after a prior crash or timeout.
    pub restarts: u64,
    /// Total decode requests issued.
    pub requests: u64,
    /// Total failed requests (typed codec failures + crashes).
    pub failures: u64,
}

/// Errors produced by [`DecoderService`].
#[derive(Debug)]
pub enum DecoderError {
    /// Failed to spawn the sandboxed decoder executable.
    Sandbox(SandboxError),
    /// Decoder child failed to confirm OS sandbox enforcement.
    SandboxNotEnforced,
    /// IPC or shared-memory transport error.
    Ipc(IpcError),
    /// Input or output exceeded the service safety cap.
    LimitExceeded(&'static str),
    /// Typed decode failure returned by a healthy child.
    Decode {
        /// Error class reported by the decoder child.
        code: DecoderErrorCode,
        /// Bounded diagnostic detail.
        detail: String,
    },
    /// Decoder child crashed, timed out, or broke protocol; next call restarts it.
    Crashed {
        /// Reason the child was torn down.
        reason: String,
    },
}

impl fmt::Display for DecoderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sandbox(err) => write!(f, "decoder sandbox error: {err}"),
            Self::SandboxNotEnforced => f.write_str("decoder OS sandbox not enforced"),
            Self::Ipc(err) => write!(f, "decoder IPC error: {err}"),
            Self::LimitExceeded(what) => write!(f, "decoder limit exceeded: {what}"),
            Self::Decode { code, detail } => write!(f, "decoder error {code:?}: {detail}"),
            Self::Crashed { reason } => write!(f, "decoder crashed: {reason}"),
        }
    }
}

impl std::error::Error for DecoderError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Sandbox(err) => Some(err),
            Self::Ipc(err) => Some(err),
            Self::SandboxNotEnforced
            | Self::LimitExceeded(_)
            | Self::Decode { .. }
            | Self::Crashed { .. } => None,
        }
    }
}

impl From<SandboxError> for DecoderError {
    fn from(err: SandboxError) -> Self {
        Self::Sandbox(err)
    }
}

impl From<IpcError> for DecoderError {
    fn from(err: IpcError) -> Self {
        Self::Ipc(err)
    }
}

/// Encodes the child startup handshake frame.
#[must_use]
pub fn encode_ready(sandbox_enforced: bool, pid: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(12);
    out.extend_from_slice(&DECODER_MAGIC);
    out.extend_from_slice(&DECODER_VERSION.to_le_bytes());
    out.push(TAG_READY);
    out.push(u8::from(sandbox_enforced));
    out.extend_from_slice(&pid.to_le_bytes());
    out
}

/// Encodes a kernel-to-decoder decode request frame.
#[must_use]
pub fn encode_request(
    req_id: u64,
    role: DecoderRole,
    input_len: u64,
    param0: u32,
    param1: u32,
    param2: u32,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(36);
    out.extend_from_slice(&DECODER_MAGIC);
    out.extend_from_slice(&DECODER_VERSION.to_le_bytes());
    out.push(TAG_REQUEST);
    out.extend_from_slice(&req_id.to_le_bytes());
    out.push(role as u8);
    out.extend_from_slice(&input_len.to_le_bytes());
    out.extend_from_slice(&param0.to_le_bytes());
    out.extend_from_slice(&param1.to_le_bytes());
    out.extend_from_slice(&param2.to_le_bytes());
    out
}

/// Encodes a kernel-to-decoder output-ring installation frame.
#[must_use]
pub fn encode_set_output(capacity: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(15);
    out.extend_from_slice(&DECODER_MAGIC);
    out.extend_from_slice(&DECODER_VERSION.to_le_bytes());
    out.push(TAG_SET_OUTPUT);
    out.extend_from_slice(&capacity.to_le_bytes());
    out
}

/// Encodes a graceful shutdown frame.
#[must_use]
pub fn encode_shutdown() -> Vec<u8> {
    let mut out = Vec::with_capacity(7);
    out.extend_from_slice(&DECODER_MAGIC);
    out.extend_from_slice(&DECODER_VERSION.to_le_bytes());
    out.push(TAG_SHUTDOWN);
    out
}

/// Encodes a decoder-to-kernel response frame.
#[must_use]
pub fn encode_response(resp: &DecoderResponse) -> Vec<u8> {
    match resp {
        DecoderResponse::Ready {
            sandbox_enforced,
            pid,
        } => encode_ready(*sandbox_enforced, *pid),
        DecoderResponse::Ok {
            req_id,
            out_len,
            width,
            height,
        } => {
            let mut out = Vec::with_capacity(31);
            out.extend_from_slice(&DECODER_MAGIC);
            out.extend_from_slice(&DECODER_VERSION.to_le_bytes());
            out.push(TAG_OK);
            out.extend_from_slice(&req_id.to_le_bytes());
            out.extend_from_slice(&out_len.to_le_bytes());
            out.extend_from_slice(&width.to_le_bytes());
            out.extend_from_slice(&height.to_le_bytes());
            out
        }
        DecoderResponse::NeedBuffer {
            req_id,
            required_bytes,
        } => {
            let mut out = Vec::with_capacity(23);
            out.extend_from_slice(&DECODER_MAGIC);
            out.extend_from_slice(&DECODER_VERSION.to_le_bytes());
            out.push(TAG_NEED_BUFFER);
            out.extend_from_slice(&req_id.to_le_bytes());
            out.extend_from_slice(&required_bytes.to_le_bytes());
            out
        }
        DecoderResponse::Error {
            req_id,
            code,
            detail,
        } => {
            let truncated_len = detail.len().min(MAX_DECODER_DETAIL_BYTES);
            let mut end = truncated_len;
            while end > 0 && !detail.is_char_boundary(end) {
                end -= 1;
            }
            let bytes = &detail.as_bytes()[..end];
            let mut out = Vec::with_capacity(20 + bytes.len());
            out.extend_from_slice(&DECODER_MAGIC);
            out.extend_from_slice(&DECODER_VERSION.to_le_bytes());
            out.push(TAG_ERROR);
            out.extend_from_slice(&req_id.to_le_bytes());
            out.push(*code as u8);
            out.extend_from_slice(&u32::try_from(bytes.len()).unwrap_or(0).to_le_bytes());
            out.extend_from_slice(bytes);
            out
        }
    }
}

fn read_header(buf: &[u8]) -> Result<(u8, &[u8]), &'static str> {
    if buf.len() < 7 {
        return Err("decoder frame truncated");
    }
    if buf[0..4] != DECODER_MAGIC {
        return Err("decoder frame magic mismatch");
    }
    let version = u16::from_le_bytes([buf[4], buf[5]]);
    if version != DECODER_VERSION {
        return Err("decoder frame version mismatch");
    }
    Ok((buf[6], &buf[7..]))
}

fn take_u32(rest: &mut &[u8]) -> Result<u32, &'static str> {
    if rest.len() < 4 {
        return Err("decoder frame truncated u32");
    }
    let val = u32::from_le_bytes([rest[0], rest[1], rest[2], rest[3]]);
    *rest = &rest[4..];
    Ok(val)
}

fn take_u64(rest: &mut &[u8]) -> Result<u64, &'static str> {
    if rest.len() < 8 {
        return Err("decoder frame truncated u64");
    }
    let val = u64::from_le_bytes([
        rest[0], rest[1], rest[2], rest[3], rest[4], rest[5], rest[6], rest[7],
    ]);
    *rest = &rest[8..];
    Ok(val)
}

/// Decodes a kernel-to-decoder request frame.
///
/// # Errors
/// Returns a static diagnostic when magic, version, tag, or length is invalid.
pub fn decode_request(buf: &[u8]) -> Result<DecoderRequest, &'static str> {
    let (tag, mut rest) = read_header(buf)?;
    match tag {
        TAG_SHUTDOWN if rest.is_empty() => Ok(DecoderRequest::Shutdown),
        TAG_SET_OUTPUT => {
            let capacity = take_u64(&mut rest)?;
            if !rest.is_empty() {
                return Err("trailing bytes in decoder set-output frame");
            }
            Ok(DecoderRequest::SetOutput { capacity })
        }
        TAG_REQUEST => {
            let req_id = take_u64(&mut rest)?;
            let (&role_byte, after_role) =
                rest.split_first().ok_or("decoder frame missing role")?;
            rest = after_role;
            let role = DecoderRole::from_u8(role_byte).ok_or("unknown decoder role")?;
            let input_len = take_u64(&mut rest)?;
            let param0 = take_u32(&mut rest)?;
            let param1 = take_u32(&mut rest)?;
            let param2 = take_u32(&mut rest)?;
            if !rest.is_empty() {
                return Err("trailing bytes in decoder request");
            }
            Ok(DecoderRequest::Decode {
                req_id,
                role,
                input_len,
                param0,
                param1,
                param2,
            })
        }
        _ => Err("unexpected decoder request tag"),
    }
}

/// Decodes a decoder-to-kernel response frame.
///
/// # Errors
/// Returns a static diagnostic when magic, version, tag, UTF-8, or length is invalid.
pub fn decode_response(buf: &[u8]) -> Result<DecoderResponse, &'static str> {
    let (tag, mut rest) = read_header(buf)?;
    match tag {
        TAG_READY => {
            let (&flag, after_flag) = rest
                .split_first()
                .ok_or("decoder ready frame missing flag")?;
            rest = after_flag;
            if flag > 1 {
                return Err("invalid sandbox_enforced byte");
            }
            let pid = take_u32(&mut rest)?;
            if !rest.is_empty() {
                return Err("trailing bytes in decoder ready frame");
            }
            Ok(DecoderResponse::Ready {
                sandbox_enforced: flag == 1,
                pid,
            })
        }
        TAG_OK => {
            let req_id = take_u64(&mut rest)?;
            let out_len = take_u64(&mut rest)?;
            let width = take_u32(&mut rest)?;
            let height = take_u32(&mut rest)?;
            if !rest.is_empty() {
                return Err("trailing bytes in decoder ok frame");
            }
            Ok(DecoderResponse::Ok {
                req_id,
                out_len,
                width,
                height,
            })
        }
        TAG_NEED_BUFFER => {
            let req_id = take_u64(&mut rest)?;
            let required_bytes = take_u64(&mut rest)?;
            if !rest.is_empty() {
                return Err("trailing bytes in decoder need-buffer frame");
            }
            Ok(DecoderResponse::NeedBuffer {
                req_id,
                required_bytes,
            })
        }
        TAG_ERROR => {
            let req_id = take_u64(&mut rest)?;
            let (&code_byte, after_code) = rest
                .split_first()
                .ok_or("decoder error frame missing code")?;
            rest = after_code;
            let code = DecoderErrorCode::from_u8(code_byte).ok_or("unknown decoder error code")?;
            let len = usize::try_from(take_u32(&mut rest)?).map_err(|_| "detail len overflow")?;
            if len > MAX_DECODER_DETAIL_BYTES || rest.len() != len {
                return Err("invalid decoder error detail length");
            }
            let detail = std::str::from_utf8(rest)
                .map_err(|_| "decoder error detail not valid UTF-8")?
                .to_owned();
            Ok(DecoderResponse::Error {
                req_id,
                code,
                detail,
            })
        }
        _ => Err("unexpected decoder response tag"),
    }
}

/// Validates font container headers (`TTF`, `OTF`, `TTC`, `WOFF`, `WOFF2`) in safe Rust.
///
/// # Errors
/// Returns a static diagnostic if bytes are truncated or fail container magic checks.
pub fn inspect_font_bytes(bytes: &[u8]) -> Result<FontInfo, &'static str> {
    if bytes.len() < 12 {
        return Err("font payload shorter than 12-byte header");
    }
    let tag = &bytes[0..4];
    match tag {
        [0x00, 0x01, 0x00, 0x00] | b"true" => Ok(FontInfo {
            format: "ttf".to_owned(),
            table_count: u16::from_be_bytes([bytes[4], bytes[5]]),
        }),
        b"OTTO" => Ok(FontInfo {
            format: "otf".to_owned(),
            table_count: u16::from_be_bytes([bytes[4], bytes[5]]),
        }),
        b"ttcf" => {
            let font_count = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
            if font_count == 0 {
                return Err("font collection declares zero fonts");
            }
            Ok(FontInfo {
                format: "ttc".to_owned(),
                table_count: u16::try_from(font_count).unwrap_or(u16::MAX),
            })
        }
        b"wOFF" if bytes.len() >= 44 => Ok(FontInfo {
            format: "woff".to_owned(),
            table_count: u16::from_be_bytes([bytes[12], bytes[13]]),
        }),
        b"wOF2" if bytes.len() >= 48 => Ok(FontInfo {
            format: "woff2".to_owned(),
            table_count: u16::from_be_bytes([bytes[12], bytes[13]]),
        }),
        b"wOFF" | b"wOF2" => Err("truncated WOFF header"),
        _ => Err("unrecognized font container signature"),
    }
}

struct ActiveDecoder {
    child: SandboxedChild,
    pid: u32,
    out_ring: Ring,
}

/// Supervises a single sandboxed `ae-decoder` child with automatic restart on crash.
#[derive(Debug)]
pub struct DecoderService {
    executable: PathBuf,
    timeout: Duration,
    ready_timeout: Duration,
    retry_warm_after: Option<Instant>,
    next_req_id: u64,
    active: Option<ActiveDecoder>,
    stats: DecoderStats,
}

impl std::fmt::Debug for ActiveDecoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ActiveDecoder")
            .field("pid", &self.pid)
            .finish_non_exhaustive()
    }
}

impl DecoderService {
    /// Creates a new lazily-spawned decoder service pointing at `ae-decoder`.
    #[must_use]
    pub fn new(executable: PathBuf) -> Self {
        Self {
            executable,
            timeout: DEFAULT_DECODER_TIMEOUT,
            ready_timeout: DEFAULT_DECODER_READY_TIMEOUT,
            retry_warm_after: None,
            next_req_id: 1,
            active: None,
            stats: DecoderStats::default(),
        }
    }

    /// Overrides the per-request IPC deadline.
    #[must_use]
    pub const fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Current lifetime spawn/crash/restart counters.
    #[must_use]
    pub const fn stats(&self) -> DecoderStats {
        self.stats
    }

    /// OS PID of the currently running decoder child, if any.
    #[must_use]
    pub fn child_pid(&self) -> Option<u32> {
        self.active.as_ref().map(|active| active.pid)
    }

    /// Ensures a sandboxed decoder child is running and passed startup self-tests.
    ///
    /// # Errors
    /// Returns [`DecoderError`] if spawning, handshake, or sandbox enforcement fails.
    pub fn warm(&mut self) -> Result<u32, DecoderError> {
        if let Some(active) = &self.active {
            return Ok(active.pid);
        }
        if let Some(retry_at) = self.retry_warm_after
            && Instant::now() < retry_at
        {
            return Err(DecoderError::Crashed {
                reason: "decoder child is backing off after a failed startup".to_owned(),
            });
        }
        match self.start_child() {
            Ok(active) => {
                let pid = active.pid;
                if self.stats.spawns > 0 {
                    self.stats.restarts += 1;
                }
                self.stats.spawns += 1;
                self.retry_warm_after = None;
                self.active = Some(active);
                Ok(pid)
            }
            Err(err) => {
                self.retry_warm_after = Some(Instant::now() + DECODER_STARTUP_BACKOFF);
                Err(err)
            }
        }
    }

    fn start_child(&mut self) -> Result<ActiveDecoder, DecoderError> {
        let ready_timeout = self.ready_timeout.min(self.timeout);
        let mut child = spawn_sandboxed_child(&self.executable, SandboxProfile::Decoder)?;
        let pid = child.child.id();
        let ready = child
            .channel
            .recv_raw_within(ready_timeout)
            .map_err(|err| err.to_string())
            .and_then(|bytes| decode_response(&bytes).map_err(str::to_owned));
        let ready = match ready {
            Ok(ready) => ready,
            Err(reason) => {
                reap_child(&mut child);
                return Err(DecoderError::Crashed { reason });
            }
        };
        // An untrusted decoder must not park descriptors in this process:
        // nothing in the readiness handshake legitimately carries one.
        while child.channel.take_fd().is_some() {}
        match ready {
            DecoderResponse::Ready {
                sandbox_enforced: true,
                pid: _,
            } => {
                let out_ring = match Ring::create("ae-dec-out", DEFAULT_DECODER_OUTPUT_BYTES) {
                    Ok(ring) => ring,
                    Err(err) => {
                        reap_child(&mut child);
                        return Err(DecoderError::Ipc(err));
                    }
                };
                if let Err(reason) =
                    install_output_ring(&mut child.channel, &out_ring, ready_timeout)
                {
                    reap_child(&mut child);
                    return Err(DecoderError::Crashed { reason });
                }
                // Record the host-namespace PID (on Linux the child reports PID 1 inside
                // its PID namespace; signaling the host PID trips PR_SET_PDEATHSIG).
                Ok(ActiveDecoder {
                    child,
                    pid,
                    out_ring,
                })
            }
            DecoderResponse::Ready {
                sandbox_enforced: false,
                ..
            } => {
                reap_child(&mut child);
                Err(DecoderError::SandboxNotEnforced)
            }
            other => {
                reap_child(&mut child);
                Err(DecoderError::Crashed {
                    reason: format!("unexpected decoder handshake: {other:?}"),
                })
            }
        }
    }

    /// Decodes an image buffer inside the sandboxed decoder process via shared memory.
    ///
    /// # Errors
    /// Returns [`DecoderError`] on oversized payloads, invalid image bytes, or crash.
    pub fn decode_image(&mut self, bytes: &[u8]) -> Result<DecodedImage, DecoderError> {
        let (out, width, height) = self.exchange(DecoderRole::Image, bytes, 0, 0, 0)?;
        check_rgba_geometry(width, height, out.len())?;
        Ok(DecodedImage {
            width,
            height,
            pixels: out,
        })
    }

    /// Extracts UTF-8 text from a PDF buffer inside the sandboxed decoder process via SHM.
    ///
    /// # Errors
    /// Returns [`DecoderError`] on invalid PDF bytes, non-UTF-8 output, or crash.
    pub fn extract_pdf_text(&mut self, bytes: &[u8]) -> Result<String, DecoderError> {
        let (out, _, _) = self.exchange(DecoderRole::Pdf, bytes, 0, 0, 0)?;
        String::from_utf8(out).map_err(|_| DecoderError::Decode {
            code: DecoderErrorCode::Internal,
            detail: "PDF text output was not valid UTF-8".to_owned(),
        })
    }

    /// Rasterizes one PDF page into RGBA pixels inside the sandboxed decoder process via SHM.
    ///
    /// `scale_percent` encodes the render scale (`100` = `1.0x`, `1..=800`).
    ///
    /// # Errors
    /// Returns [`DecoderError`] on invalid PDF bytes, scale bounds, or crash.
    pub fn render_pdf_page(
        &mut self,
        bytes: &[u8],
        page_index: u32,
        scale_percent: u32,
    ) -> Result<DecodedPdfPage, DecoderError> {
        if scale_percent == 0 || scale_percent > 800 {
            return Err(DecoderError::Decode {
                code: DecoderErrorCode::InvalidInput,
                detail: "PDF scale_percent must be in 1..=800".to_owned(),
            });
        }
        let (out, out_w, out_h) =
            self.exchange(DecoderRole::Pdf, bytes, page_index, scale_percent, 0)?;
        check_rgba_geometry(out_w, out_h, out.len())?;
        Ok(DecodedPdfPage {
            width: out_w,
            height: out_h,
            pixels: out,
        })
    }

    /// Validates a font container inside the sandboxed decoder process via SHM.
    ///
    /// # Errors
    /// Returns [`DecoderError`] on invalid font headers or crash.
    pub fn validate_font(&mut self, bytes: &[u8]) -> Result<FontInfo, DecoderError> {
        let (out, tables, _) = self.exchange(DecoderRole::Font, bytes, 0, 0, 0)?;
        let format = String::from_utf8(out).map_err(|_| DecoderError::Decode {
            code: DecoderErrorCode::Internal,
            detail: "font format tag not UTF-8".to_owned(),
        })?;
        Ok(FontInfo {
            format,
            table_count: u16::try_from(tables).unwrap_or(u16::MAX),
        })
    }

    /// Routes audio decoding through the sandboxed decoder role.
    ///
    /// # Errors
    /// Currently returns [`DecoderErrorCode::UnsupportedFormat`] until `MEDIA-01` adds codecs.
    pub fn decode_audio(&mut self, bytes: &[u8]) -> Result<Vec<u8>, DecoderError> {
        let (out, _, _) = self.exchange(DecoderRole::Audio, bytes, 0, 0, 0)?;
        Ok(out)
    }

    /// Routes video decoding through the sandboxed decoder role.
    ///
    /// # Errors
    /// Currently returns [`DecoderErrorCode::UnsupportedFormat`] until `MEDIA-03` adds codecs.
    pub fn decode_video(&mut self, bytes: &[u8]) -> Result<Vec<u8>, DecoderError> {
        let (out, _, _) = self.exchange(DecoderRole::Video, bytes, 0, 0, 0)?;
        Ok(out)
    }

    /// Gracefully shuts down the active decoder child if running.
    ///
    /// # Errors
    /// Returns [`DecoderError::Ipc`] if the child process could not be awaited cleanly.
    pub fn shutdown(&mut self) -> Result<(), DecoderError> {
        if let Some(mut active) = self.active.take() {
            let _ = active.child.channel.send_raw(&encode_shutdown());
            reap_child(&mut active.child);
        }
        Ok(())
    }

    fn exchange(
        &mut self,
        role: DecoderRole,
        input: &[u8],
        param0: u32,
        param1: u32,
        param2: u32,
    ) -> Result<(Vec<u8>, u32, u32), DecoderError> {
        if input.len() > MAX_DECODER_INPUT_BYTES {
            self.stats.failures += 1;
            return Err(DecoderError::LimitExceeded("input payload exceeds 64 MiB"));
        }
        self.stats.requests += 1;
        let _ = self.warm()?;

        let req_id = self.next_req_id;
        self.next_req_id = self.next_req_id.wrapping_add(1).max(1);

        let mut in_ring = Ring::create("ae-dec-in", input.len())?;
        in_ring.slot_mut()?[..input.len()].copy_from_slice(input);
        let req_frame = encode_request(
            req_id,
            role,
            u64::try_from(input.len()).unwrap_or(u64::MAX),
            param0,
            param1,
            param2,
        );

        let timeout = self.timeout;
        let outcome = self.run_decode_attempts(req_id, &req_frame, in_ring.raw_fd(), timeout);
        drop(in_ring);
        outcome
    }

    fn run_decode_attempts(
        &mut self,
        req_id: u64,
        req_frame: &[u8],
        in_fd: std::os::fd::RawFd,
        timeout: Duration,
    ) -> Result<(Vec<u8>, u32, u32), DecoderError> {
        for attempt in 0..2 {
            let Some(active) = self.active.as_mut() else {
                return Err(DecoderError::Crashed {
                    reason: "decoder child disappeared".to_owned(),
                });
            };
            let resp = send_and_recv(&mut active.child.channel, req_frame, in_fd, timeout)
                .map_err(|reason| self.drop_crashed(reason))?;
            match resp {
                DecoderResponse::Ok {
                    req_id: reply_id,
                    out_len,
                    width,
                    height,
                } if reply_id == req_id => {
                    return self.read_output_slot(out_len, width, height);
                }
                DecoderResponse::NeedBuffer {
                    req_id: reply_id,
                    required_bytes,
                } if reply_id == req_id && attempt == 0 => {
                    self.grow_output_ring(required_bytes, timeout)?;
                }
                DecoderResponse::Error {
                    req_id: reply_id,
                    code,
                    detail,
                } if reply_id == req_id => {
                    self.stats.failures += 1;
                    return Err(DecoderError::Decode { code, detail });
                }
                other => {
                    return Err(self.drop_crashed(format!("unexpected decoder reply: {other:?}")));
                }
            }
        }
        Err(self.drop_crashed("decoder repeatedly requested larger output buffer".to_owned()))
    }

    fn read_output_slot(
        &mut self,
        out_len: u64,
        width: u32,
        height: u32,
    ) -> Result<(Vec<u8>, u32, u32), DecoderError> {
        let len = usize::try_from(out_len)
            .map_err(|_| self.drop_crashed("decoder output length overflow".to_owned()))?;
        if len > MAX_DECODER_OUTPUT_BYTES {
            return Err(self.drop_crashed("decoder output exceeds 64 MiB".to_owned()));
        }
        let Some(active) = self.active.as_ref() else {
            return Err(DecoderError::Crashed {
                reason: "decoder child disappeared".to_owned(),
            });
        };
        if active.out_ring.check_magic().is_err() || len > active.out_ring.slot_bytes() {
            return Err(self.drop_crashed("invalid decoder output SHM header".to_owned()));
        }
        Ok((active.out_ring.slot()[..len].to_vec(), width, height))
    }

    fn grow_output_ring(
        &mut self,
        required_bytes: u64,
        timeout: Duration,
    ) -> Result<(), DecoderError> {
        let required = usize::try_from(required_bytes)
            .map_err(|_| self.drop_crashed("decoder required buffer overflow".to_owned()))?;
        if required > MAX_DECODER_OUTPUT_BYTES {
            return Err(self.drop_crashed("decoder output exceeds 64 MiB".to_owned()));
        }
        let current_cap = self
            .active
            .as_ref()
            .map_or(0, |active| active.out_ring.slot_bytes());
        if required <= current_cap {
            return Err(self.drop_crashed("decoder requested non-growing output buffer".to_owned()));
        }
        let new_ring = Ring::create("ae-dec-out", required).map_err(|err| {
            self.stats.failures += 1;
            DecoderError::Ipc(err)
        })?;
        let Some(active) = self.active.as_mut() else {
            return Err(DecoderError::Crashed {
                reason: "decoder child disappeared".to_owned(),
            });
        };
        if let Err(reason) = install_output_ring(&mut active.child.channel, &new_ring, timeout) {
            return Err(self.drop_crashed(reason));
        }
        active.out_ring = new_ring;
        Ok(())
    }

    fn drop_crashed(&mut self, reason: String) -> DecoderError {
        if let Some(mut active) = self.active.take() {
            reap_child(&mut active.child);
        }
        self.stats.crashes += 1;
        self.stats.failures += 1;
        DecoderError::Crashed { reason }
    }
}

impl Drop for DecoderService {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

fn install_output_ring(
    channel: &mut KernelChannel,
    out_ring: &Ring,
    timeout: Duration,
) -> Result<(), String> {
    let capacity = u64::try_from(out_ring.slot_bytes()).unwrap_or(u64::MAX);
    let resp = send_and_recv(
        channel,
        &encode_set_output(capacity),
        out_ring.raw_fd(),
        timeout,
    )?;
    match resp {
        DecoderResponse::Ok {
            req_id: 0,
            out_len: 0,
            ..
        } => Ok(()),
        other => Err(format!("unexpected SetOutput ack: {other:?}")),
    }
}

fn send_and_recv(
    channel: &mut KernelChannel,
    frame: &[u8],
    in_fd: std::os::fd::RawFd,
    timeout: Duration,
) -> Result<DecoderResponse, String> {
    channel
        .send_raw_with_fd(frame, in_fd)
        .map_err(|err| err.to_string())?;
    let reply = channel
        .recv_raw_within(timeout)
        .map_err(|err| err.to_string())?;
    // Drop every unexpected descriptor returned by the untrusted decoder
    // child, not just the first: replies legitimately carry none.
    while channel.take_fd().is_some() {}
    decode_response(&reply).map_err(str::to_owned)
}

/// Rejects a decoder reply whose claimed dimensions do not match its pixel
/// buffer: callers index the buffer by `width * height * 4`, and a hostile
/// child must not hand them mismatched geometry.
fn check_rgba_geometry(width: u32, height: u32, out_len: usize) -> Result<(), DecoderError> {
    let expected = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|px| px.checked_mul(4));
    let actual = u64::try_from(out_len).ok();
    if expected.is_some() && expected == actual {
        Ok(())
    } else {
        Err(DecoderError::Decode {
            code: DecoderErrorCode::Internal,
            detail: format!("decoder claimed {width}x{height} but returned {out_len} bytes"),
        })
    }
}

/// Decoder processes, one per site, so that a decoder flaw reached through one
/// site's bytes cannot see another's.
///
/// Spec: Aux Engine SPEC §4 (decoder, per site).
#[derive(Debug)]
pub struct DecoderPool {
    executable: PathBuf,
    /// Least recently used first.
    services: Mutex<Vec<(String, Arc<Mutex<DecoderService>>)>>,
}

/// Sites with a live decoder at once. The next one replaces the least recently
/// used, whose decoder starts again if that site comes back.
const LIVE_DECODER_SITES: usize = 8;

impl DecoderPool {
    /// Creates a pool that launches `executable` for each site.
    #[must_use]
    pub const fn new(executable: PathBuf) -> Self {
        Self {
            executable,
            services: Mutex::new(Vec::new()),
        }
    }

    /// The decoder of `site`. Its process starts with its first request.
    #[must_use]
    pub fn for_site(&self, site: &str) -> Arc<Mutex<DecoderService>> {
        let mut services = self.services.lock().unwrap_or_else(PoisonError::into_inner);
        let entry = if let Some(found) = services.iter().position(|(name, _)| name == site) {
            services.remove(found)
        } else {
            if services.len() >= LIVE_DECODER_SITES {
                services.remove(0);
            }
            let service = DecoderService::new(self.executable.clone());
            (site.to_owned(), Arc::new(Mutex::new(service)))
        };
        let service = Arc::clone(&entry.1);
        services.push(entry);
        service
    }
}

fn reap_child(child: &mut SandboxedChild) {
    // Kill, reap, then wait for the worker's socket end of file: where the
    // direct child is a PID-namespace supervisor the real worker exits just
    // after it, and the next decode must not race a still-running worker on
    // the shared-memory rings.
    let _ = child.terminate(CHILD_EXIT_DEADLINE);
}

#[cfg(test)]
mod tests {
    use super::{
        DECODER_MAGIC, DECODER_VERSION, DecoderErrorCode, DecoderRequest, DecoderResponse,
        DecoderRole, decode_request, decode_response, encode_ready, encode_request,
        encode_response, encode_set_output, encode_shutdown, inspect_font_bytes,
    };

    #[test]
    fn request_and_response_round_trip_and_reject_bad_frames() {
        let req = encode_request(42, DecoderRole::Pdf, 1024, 0, 128, 96);
        assert_eq!(
            decode_request(&req),
            Ok(DecoderRequest::Decode {
                req_id: 42,
                role: DecoderRole::Pdf,
                input_len: 1024,
                param0: 0,
                param1: 128,
                param2: 96,
            })
        );
        assert_eq!(
            decode_request(&encode_set_output(1_048_576)),
            Ok(DecoderRequest::SetOutput {
                capacity: 1_048_576,
            })
        );
        assert_eq!(
            decode_request(&encode_shutdown()),
            Ok(DecoderRequest::Shutdown)
        );
        assert_eq!(
            decode_response(&encode_ready(true, 99)),
            Ok(DecoderResponse::Ready {
                sandbox_enforced: true,
                pid: 99,
            })
        );
        let ok = DecoderResponse::Ok {
            req_id: 42,
            out_len: 49_152,
            width: 128,
            height: 96,
        };
        assert_eq!(decode_response(&encode_response(&ok)), Ok(ok));
        let need_buf = DecoderResponse::NeedBuffer {
            req_id: 42,
            required_bytes: 2_097_152,
        };
        let encoded_need_buf = encode_response(&need_buf);
        assert_eq!(decode_response(&encoded_need_buf), Ok(need_buf));
        let err = DecoderResponse::Error {
            req_id: 42,
            code: DecoderErrorCode::InvalidInput,
            detail: "bad png".to_owned(),
        };
        assert_eq!(decode_response(&encode_response(&err)), Ok(err));

        // Corrupt magic, version, and truncation must fail closed.
        let mut bad = req.clone();
        bad[0] = b'X';
        assert!(decode_request(&bad).is_err());
        let mut bad_ver = req;
        bad_ver[4] = DECODER_VERSION.to_le_bytes()[0].wrapping_add(1);
        assert!(decode_request(&bad_ver).is_err());
        assert!(decode_request(&encode_set_output(8)[..10]).is_err());
        assert!(decode_response(&encoded_need_buf[..12]).is_err());
        assert!(decode_response(&DECODER_MAGIC).is_err());
    }

    #[test]
    fn font_header_inspector_distinguishes_valid_and_invalid_inputs() {
        let mut ttf = [0_u8; 12];
        ttf[0..4].copy_from_slice(&[0x00, 0x01, 0x00, 0x00]);
        ttf[4..6].copy_from_slice(&14_u16.to_be_bytes());
        let info = inspect_font_bytes(&ttf);
        assert!(matches!(info, Ok(ref f) if f.format == "ttf" && f.table_count == 14));

        assert!(inspect_font_bytes(b"not a font file").is_err());
        assert!(inspect_font_bytes(b"wOFFshort").is_err());
    }
}
