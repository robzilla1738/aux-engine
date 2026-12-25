//! Shared-memory frame rings (Tier 1).
//!
//! On Linux, rings use anonymous `memfd_create` descriptors sealed with
//! `F_SEAL_GROW` and `F_SEAL_SEAL`, plus `F_SEAL_SHRINK` when this process goes
//! on reading them and `F_SEAL_WRITE` when it only sends them. On macOS and other Unix
//! targets, rings use mode-`0o600` POSIX shared memory with a 128-bit random
//! name that is unlinked immediately upon creation; pending Mach memory entries
//! in HOST-10b, descriptors are passed exclusively over `SCM_RIGHTS`.
//!
//! The handshake is ordered by the control socket, so there is one slot and no
//! atomics: the child writes, sends `FrameReady`; the kernel reads, presents,
//! then sends `FrameRelease`; only then may the child write the slot again.

// One `SAFETY:` proof covers these blocks, and each states every access it makes
// (a multi-byte read is one operation split across `ptr::read` calls on purpose),
// so the crate's one-operation-per-block rule is relaxed for this module only.
#![allow(clippy::multiple_unsafe_ops_per_block)]
// The whole module is the Tier 1 FFI boundary; every `unsafe` block below still
// carries its own SAFETY proof.
#![allow(unsafe_code)]

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fmt;
use std::io;
use std::ptr;

use crate::IpcError;

/// Magic at offset 0 of every ring.
pub const MAGIC: u32 = 0x4853_4541; // "AESH"

/// Ring layout version.
pub const VERSION: u32 = 1;

/// Bytes before the pixel slot: magic, version, slot bytes, then the frame
/// header (state, seq, nav, frame, damage count, copied bytes).
pub const HEADER_BYTES: usize = 44 + MAX_DAMAGE * 16;

/// Maximum damage rectangles one frame may report.
pub const MAX_DAMAGE: usize = 8;

/// A damage rectangle in device pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    /// Left edge.
    pub x: u32,
    /// Top edge.
    pub y: u32,
    /// Width.
    pub width: u32,
    /// Height.
    pub height: u32,
}

/// Header written by the renderer for the frame now in the slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameMeta {
    /// Frame sequence.
    pub frame: u64,
    /// Navigation the frame answers.
    pub nav: u64,
    /// Bytes actually copied into the slot.
    pub copied: u32,
    /// Damaged rectangles, already clipped to the frame.
    pub damage: Vec<Rect>,
    /// Stride of the frame.
    pub stride: u32,
    /// Width of the frame.
    pub width: u32,
    /// Height of the frame.
    pub height: u32,
}

/// A live mapping of a ring.
#[derive(Debug)]
pub struct Ring {
    base: *mut u8,
    len: usize,
    fd: c_int,
    name: CString,
    writable: bool,
    /// Private bytes of a read-only ring on targets whose shared memory cannot
    /// be sealed against writes. `base` points into this buffer while it is set.
    owned: Option<Box<[u8]>>,
}

/// An object a peer was given to read. Dropping this releases its pages,
/// whatever descriptors or mappings the peer still holds. Linux only: macOS
/// cannot resize a shared-memory object, so there the pages last as long as
/// the peer keeps them.
#[derive(Debug)]
pub struct Lent(Ring);

impl Drop for Lent {
    fn drop(&mut self) {
        // Refused on macOS; see the type.
        let _ = set_size(self.0.fd, 0);
    }
}

// SAFETY: `Ring` owns its mapping and descriptor; the mapping stays valid until
// `Drop` and is not otherwise aliased by the type's own methods.
#[allow(unsafe_code)]
unsafe impl Send for Ring {}

impl fmt::Display for Ring {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "ring {} ({} bytes)",
            self.name.to_string_lossy(),
            self.len
        )
    }
}

// SAFETY: POSIX/Linux shared-memory, descriptor, CSPRNG, and mapping symbols
// from the platform C runtime, called below with live descriptors and checked
// lengths.
#[allow(unsafe_code)]
unsafe extern "C" {
    #[cfg(not(target_os = "linux"))]
    fn shm_open(name: *const c_char, flags: c_int, ...) -> c_int;
    #[cfg(not(target_os = "linux"))]
    fn shm_unlink(name: *const c_char) -> c_int;
    #[cfg(not(target_os = "linux"))]
    fn arc4random_buf(buf: *mut c_void, nbytes: usize);
    #[cfg(target_os = "linux")]
    fn memfd_create(name: *const c_char, flags: u32) -> c_int;
    #[cfg(target_os = "linux")]
    fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
    fn ftruncate(fd: c_int, len: i64) -> c_int;
    fn mmap(
        addr: *mut c_void,
        len: usize,
        prot: c_int,
        flags: c_int,
        fd: c_int,
        off: i64,
    ) -> *mut c_void;
    fn munmap(addr: *mut c_void, len: usize) -> c_int;
    fn close(fd: c_int) -> c_int;
    fn sendmsg(fd: c_int, msg: *const MsgHdr, flags: c_int) -> isize;
    fn recvmsg(fd: c_int, msg: *mut MsgHdr, flags: c_int) -> isize;
}

#[cfg(not(target_os = "linux"))]
const O_RDWR: c_int = 0x0002;
#[cfg(not(target_os = "linux"))]
const O_CREAT: c_int = 0x0200;
#[cfg(not(target_os = "linux"))]
const O_EXCL: c_int = 0x0800;
#[cfg(target_os = "linux")]
const MFD_CLOEXEC: u32 = 0x0001;
#[cfg(target_os = "linux")]
const MFD_ALLOW_SEALING: u32 = 0x0002;
#[cfg(target_os = "linux")]
const F_ADD_SEALS: c_int = 1033;
#[cfg(target_os = "linux")]
const F_SEAL_SEAL: c_int = 0x0001;
#[cfg(target_os = "linux")]
const F_SEAL_SHRINK: c_int = 0x0002;
#[cfg(target_os = "linux")]
const F_SEAL_GROW: c_int = 0x0004;
#[cfg(target_os = "linux")]
const F_SEAL_WRITE: c_int = 0x0008;
const PROT_READ: c_int = 0x01;
const PROT_WRITE: c_int = 0x02;
const MAP_SHARED: c_int = 0x0001;
const MAP_FAILED: *mut c_void = std::ptr::without_provenance_mut::<c_void>(usize::MAX);
#[cfg(not(target_os = "linux"))]
const SOL_SOCKET: c_int = 0xffff;
#[cfg(target_os = "linux")]
const SOL_SOCKET: c_int = 1;
const SCM_RIGHTS: c_int = 1;

/// `iovec` element count type: Darwin `int`, Linux `size_t`.
#[cfg(target_os = "linux")]
type IovLen = usize;
#[cfg(not(target_os = "linux"))]
type IovLen = c_int;

/// `msghdr` control buffer length type: Darwin `socklen_t`, Linux `size_t`.
#[cfg(target_os = "linux")]
type ControlLen = usize;
#[cfg(not(target_os = "linux"))]
type ControlLen = u32;

/// C `iovec` (same two-field layout on Darwin and Linux).
#[repr(C)]
#[derive(Debug)]
pub struct IoVec {
    /// Base address.
    pub base: *mut c_void,
    /// Length in bytes.
    pub len: usize,
}

/// C `msghdr` with the platform's exact `msg_iovlen`/`msg_controllen` widths.
///
/// Darwin uses 32-bit `msg_iovlen`/`msg_controllen`; Linux uses 64-bit
/// `size_t` for both, which shifts every later field. A single Darwin-shaped
/// struct interprets Linux's `msg_iovlen` as a huge vector count and fails
/// reads with `EMSGSIZE`.
#[repr(C)]
#[derive(Debug)]
pub struct MsgHdr {
    /// Optional address.
    pub name: *mut c_void,
    /// Address length.
    pub namelen: u32,
    /// Scatter/gather array.
    pub iov: *mut IoVec,
    /// Element count.
    pub iovlen: IovLen,
    /// Ancillary data.
    pub control: *mut c_void,
    /// Ancillary byte length.
    pub controllen: ControlLen,
    /// Received flags.
    pub flags: c_int,
}

/// Size of `cmsghdr.cmsg_len`: `socklen_t` on Darwin, `size_t` on Linux.
#[cfg(not(target_os = "linux"))]
const CMSG_LEN_BYTES: usize = 4;
/// Size of `cmsghdr.cmsg_len`: `size_t` on Linux.
#[cfg(target_os = "linux")]
const CMSG_LEN_BYTES: usize = 8;
/// `CMSG_LEN(sizeof(int))`: header plus one descriptor.
#[cfg(not(target_os = "linux"))]
const CMSG_LEN_RIGHTS: usize = 16;
/// `CMSG_LEN(sizeof(int))`: header plus one descriptor.
#[cfg(target_os = "linux")]
const CMSG_LEN_RIGHTS: usize = 20;
const CMSG_LEVEL_OFFSET: usize = CMSG_LEN_BYTES;
const CMSG_TYPE_OFFSET: usize = CMSG_LEN_BYTES + 4;
const CMSG_DATA_OFFSET: usize = CMSG_TYPE_OFFSET + 4;
const CMSG_RECEIVE_BYTES: usize = 2048;

/// Sends `payload` with `fd` attached as `SCM_RIGHTS`.
///
/// # Errors
/// Returns [`IpcError::Io`] on a short or failed send.
pub fn send_fd(
    stream: &std::os::unix::net::UnixStream,
    payload: &[u8],
    fd: std::os::fd::RawFd,
) -> Result<(), IpcError> {
    send_fds(stream, payload, &[fd])
}

/// [`send_fd`] with any number of descriptors on the one message.
pub(crate) fn send_fds(
    stream: &std::os::unix::net::UnixStream,
    payload: &[u8],
    fds: &[std::os::fd::RawFd],
) -> Result<(), IpcError> {
    let too_long = || IpcError::Io(io::Error::from(io::ErrorKind::InvalidInput));
    let mut iov = IoVec {
        base: payload.as_ptr().cast_mut().cast::<c_void>(),
        len: payload.len(),
    };
    let data: Vec<u8> = fds.iter().flat_map(|fd| fd.to_le_bytes()).collect();
    let length = CMSG_DATA_OFFSET + data.len();
    let mut control = vec![0_u8; length.next_multiple_of(CMSG_LEN_BYTES)];
    let length = u64::try_from(length).map_err(|_| too_long())?;
    control[..CMSG_LEN_BYTES].copy_from_slice(&length.to_le_bytes()[..CMSG_LEN_BYTES]);
    control[CMSG_LEVEL_OFFSET..CMSG_LEVEL_OFFSET + 4].copy_from_slice(&SOL_SOCKET.to_le_bytes());
    control[CMSG_TYPE_OFFSET..CMSG_TYPE_OFFSET + 4].copy_from_slice(&SCM_RIGHTS.to_le_bytes());
    control[CMSG_DATA_OFFSET..CMSG_DATA_OFFSET + data.len()].copy_from_slice(&data);
    let msg = MsgHdr {
        name: ptr::null_mut(),
        namelen: 0,
        iov: &raw mut iov,
        iovlen: 1,
        control: control.as_mut_ptr().cast::<c_void>(),
        controllen: ControlLen::try_from(control.len()).map_err(|_| too_long())?,
        flags: 0,
    };
    // SAFETY: `msg` describes one live iovec and a control buffer of the declared
    // length; the descriptors are valid for the duration of the call.
    let written = unsafe { sendmsg(fd_of(stream), &raw const msg, 0) };
    if written < 0 {
        return Err(IpcError::from(io::Error::last_os_error()));
    }
    Ok(())
}

/// Receives `payload` and the descriptors that came with it, non-blocking.
///
/// Returns the byte count (possibly 0) and every descriptor this process was
/// given: the caller owns them all.
///
/// # Errors
/// Returns [`IpcError::Io`] on failure; `Timeout` when nothing is readable.
pub fn recv_fd(
    stream: &std::os::unix::net::UnixStream,
    payload: &mut [u8],
) -> Result<(usize, Vec<std::os::fd::RawFd>), IpcError> {
    let mut iov = IoVec {
        base: payload.as_mut_ptr().cast::<c_void>(),
        len: payload.len(),
    };
    // Room for more descriptors than one message can carry, so that none is
    // installed without being returned.
    let mut control = [0_u8; CMSG_RECEIVE_BYTES];
    let mut msg = MsgHdr {
        name: ptr::null_mut(),
        namelen: 0,
        iov: &raw mut iov,
        iovlen: 1,
        control: control.as_mut_ptr().cast::<c_void>(),
        controllen: ControlLen::try_from(CMSG_RECEIVE_BYTES).unwrap_or_default(),
        flags: 0,
    };
    // SAFETY: `msg` points at a live iovec and a control buffer of the declared
    // length, which the kernel fills in place.
    let read = unsafe { recvmsg(fd_of(stream), &raw mut msg, 0) };
    if read < 0 {
        return Err(IpcError::from(io::Error::last_os_error()));
    }
    let mut received = Vec::new();
    let filled = control_len_usize(msg.controllen).min(control.len());
    if filled >= CMSG_LEN_RIGHTS {
        // The kernel reported at least one complete cmsg; validate the header
        // and adopt its descriptors from the platform's data offset.
        let cmsg_len = usize::try_from(read_cmsg_len(&control)).unwrap_or(usize::MAX);
        let level = i32::from_le_bytes(
            control[CMSG_LEVEL_OFFSET..CMSG_LEVEL_OFFSET + 4]
                .try_into()
                .unwrap_or([0; 4]),
        );
        let kind = i32::from_le_bytes(
            control[CMSG_TYPE_OFFSET..CMSG_TYPE_OFFSET + 4]
                .try_into()
                .unwrap_or([0; 4]),
        );
        if cmsg_len >= CMSG_LEN_RIGHTS && level == SOL_SOCKET && kind == SCM_RIGHTS {
            let data = control.get(CMSG_DATA_OFFSET..cmsg_len.min(filled));
            received.extend(
                data.unwrap_or_default()
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|bytes| c_int::from_le_bytes(*bytes)),
            );
        }
    }
    Ok((usize::try_from(read).unwrap_or(0), received))
}

/// Converts a `msg_controllen` value to `usize` without a redundant cast on
/// platforms where it is already `size_t`.
#[cfg(target_os = "linux")]
fn control_len_usize(value: ControlLen) -> usize {
    value
}

/// Converts a `msg_controllen` value to `usize`.
#[cfg(not(target_os = "linux"))]
fn control_len_usize(value: ControlLen) -> usize {
    usize::try_from(value).unwrap_or(usize::MAX)
}

/// Reads the platform-sized `cmsghdr.cmsg_len` from a control buffer.
#[cfg(not(target_os = "linux"))]
fn read_cmsg_len(control: &[u8]) -> u64 {
    u64::from(u32::from_le_bytes(
        control[..4].try_into().unwrap_or([0; 4]),
    ))
}

/// Reads the platform-sized `cmsghdr.cmsg_len` from a control buffer.
#[cfg(target_os = "linux")]
fn read_cmsg_len(control: &[u8]) -> u64 {
    u64::from_le_bytes(control[..8].try_into().unwrap_or([0; 8]))
}

fn fd_of(stream: &std::os::unix::net::UnixStream) -> c_int {
    use std::os::fd::AsRawFd;
    stream.as_raw_fd()
}

#[cfg(not(target_os = "linux"))]
fn random_shm_name() -> Result<CString, IpcError> {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut raw = [0_u8; 16];
    // SAFETY: `raw` is a live writable 16-byte buffer; `arc4random_buf` fills it
    // with CSPRNG bytes and cannot fail.
    unsafe {
        arc4random_buf(raw.as_mut_ptr().cast::<c_void>(), raw.len());
    }
    // 128 bits encoded as 22 unpadded base64url chars: "/ae-" + 22 = 26 bytes,
    // fitting within Darwin's 31-byte PSHMNAMLEN limit.
    let mut out = String::with_capacity(26);
    out.push_str("/ae-");
    let mut acc = 0_u32;
    let mut bits = 0_u32;
    for byte in raw {
        acc = (acc << 8) | u32::from(byte);
        bits += 8;
        while bits >= 6 {
            bits -= 6;
            let idx = usize::try_from((acc >> bits) & 0x3f).unwrap_or(0);
            out.push(char::from(ALPHABET[idx]));
        }
    }
    if bits > 0 {
        let idx = usize::try_from((acc << (6 - bits)) & 0x3f).unwrap_or(0);
        out.push(char::from(ALPHABET[idx]));
    }
    CString::new(out).map_err(|_| IpcError::Io(io::Error::from(io::ErrorKind::InvalidInput)))
}

/// Sizes the object behind `fd`.
fn set_size(fd: c_int, len: usize) -> Result<(), IpcError> {
    // SAFETY: the caller holds `fd` open for the duration of the call.
    let rc = unsafe { ftruncate(fd, i64::try_from(len).unwrap_or(i64::MAX)) };
    if rc < 0 {
        return Err(IpcError::from(io::Error::last_os_error()));
    }
    Ok(())
}

/// Applies the read-only seals once no writable mapping is left.
///
/// A thread that forks while the object is being filled gives the child a copy
/// of the writable mapping, and the kernel answers `EBUSY` until that child
/// executes or exits. This process has already unmapped, so no later fork can
/// take another copy and the wait ends.
#[cfg(target_os = "linux")]
fn seal_readonly_memfd(fd: c_int) -> Result<(), IpcError> {
    let started = std::time::Instant::now();
    loop {
        match seal_memfd(fd, true) {
            Err(IpcError::Io(error))
                if error.kind() == io::ErrorKind::ResourceBusy
                    && started.elapsed() < std::time::Duration::from_secs(5) =>
            {
                std::thread::sleep(std::time::Duration::from_micros(50));
            }
            sealed => return sealed,
        }
    }
}

#[cfg(target_os = "linux")]
fn seal_memfd(fd: c_int, readonly: bool) -> Result<(), IpcError> {
    // An object that is only sent can be shrunk later, to release it.
    let held = if readonly {
        F_SEAL_WRITE
    } else {
        F_SEAL_SHRINK
    };
    let seals = F_SEAL_GROW | F_SEAL_SEAL | held;
    // SAFETY: `fd` is a live descriptor created with `MFD_ALLOW_SEALING`;
    // `F_ADD_SEALS` accepts one `c_int` seal bitmask.
    let rc = unsafe { fcntl(fd, F_ADD_SEALS, seals) };
    if rc < 0 {
        return Err(IpcError::from(io::Error::last_os_error()));
    }
    Ok(())
}

fn create_shm_fd() -> Result<(c_int, CString), IpcError> {
    #[cfg(target_os = "linux")]
    {
        let name = CString::new("ae-ring")
            .map_err(|_| IpcError::Io(io::Error::from(io::ErrorKind::InvalidInput)))?;
        // SAFETY: `name` is a valid NUL-terminated label and the flags are
        // standard Linux `memfd_create` constants.
        let fd = unsafe { memfd_create(name.as_ptr(), MFD_CLOEXEC | MFD_ALLOW_SEALING) };
        if fd < 0 {
            return Err(IpcError::from(io::Error::last_os_error()));
        }
        Ok((fd, name))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let name = random_shm_name()?;
        // SAFETY: `name` is a valid NUL-terminated POSIX shm name within
        // `PSHMNAMLEN`; `shm_open` is variadic so the mode is promoted to
        // `c_int` (`0o600`, owner-only). Unlink immediately on success so
        // the object can only be shared via descriptor passing; close `fd`
        // if unlinking fails.
        let fd = unsafe {
            let fd = shm_open(name.as_ptr(), O_RDWR | O_CREAT | O_EXCL, 0o600_i32);
            if fd >= 0 && shm_unlink(name.as_ptr()) < 0 {
                let err = io::Error::last_os_error();
                let _ = close(fd);
                return Err(IpcError::from(err));
            }
            fd
        };
        if fd < 0 {
            return Err(IpcError::from(io::Error::last_os_error()));
        }
        Ok((fd, name))
    }
}

impl Ring {
    /// Creates and maps a writable ring of [`HEADER_BYTES`] + `slot_bytes`.
    ///
    /// `_name_seed` is retained for caller compatibility; Linux creates an
    /// anonymous sealed `memfd`, and macOS creates a mode-`0o600` object under a
    /// 128-bit random name and unlinks it immediately before returning.
    ///
    /// # Errors
    /// Returns [`IpcError::Io`] when the object cannot be created, sealed, or mapped.
    pub fn create(_name_seed: &str, slot_bytes: usize) -> Result<Self, IpcError> {
        let len = HEADER_BYTES
            .checked_add(slot_bytes)
            .ok_or_else(|| IpcError::Io(io::Error::from(io::ErrorKind::InvalidInput)))?;
        let (fd, name) = create_shm_fd()?;
        let mut ring = Self {
            base: ptr::null_mut(),
            len,
            fd,
            name,
            writable: true,
            owned: None,
        };
        ring.map(slot_bytes)?;
        #[cfg(target_os = "linux")]
        seal_memfd(ring.fd, false)?;
        Ok(ring)
    }

    /// Creates a ring populated with `bytes`, sealed against writes on Linux
    /// (`F_SEAL_WRITE`), and mapped read-only in this process.
    ///
    /// Pass [`Self::raw_fd`] over `SCM_RIGHTS` and adopt it with
    /// [`Self::from_fd_readonly`] for read-only consumers (e.g. brokered host
    /// fonts or oversized HTML documents). On platforms without a write seal,
    /// the receiver keeps a private copy made before it validates the payload.
    ///
    /// # Errors
    /// Returns [`IpcError::Io`] when creation, sealing, or mapping fails.
    pub fn create_readonly(name_seed: &str, bytes: &[u8]) -> Result<Self, IpcError> {
        Self::create_readonly_from(name_seed, &[bytes])
    }

    /// [`Self::create_readonly`] over the concatenation of `parts`.
    ///
    /// # Errors
    /// Returns [`IpcError`] when the object cannot be created, sized, mapped, or
    /// sealed.
    pub fn create_readonly_from(_name_seed: &str, parts: &[&[u8]]) -> Result<Self, IpcError> {
        let slot_bytes = parts
            .iter()
            .try_fold(0_usize, |sum, part| sum.checked_add(part.len()))
            .ok_or_else(|| IpcError::Io(io::Error::from(io::ErrorKind::InvalidInput)))?;
        let len = HEADER_BYTES
            .checked_add(slot_bytes)
            .ok_or_else(|| IpcError::Io(io::Error::from(io::ErrorKind::InvalidInput)))?;
        let (fd, name) = create_shm_fd()?;
        let mut ring = Self {
            base: ptr::null_mut(),
            len,
            fd,
            name,
            writable: true,
            owned: None,
        };
        ring.map(slot_bytes)?;
        let mut rest = ring.slot_mut()?;
        for part in parts {
            let (head, tail) = rest.split_at_mut(part.len());
            head.copy_from_slice(part);
            rest = tail;
        }
        // Tear down the writable mapping before applying `F_SEAL_WRITE` on Linux.
        ring.release(false);
        ring.writable = false;
        #[cfg(target_os = "linux")]
        seal_readonly_memfd(ring.fd)?;
        ring.map(slot_bytes)?;
        Ok(ring)
    }

    /// Unmaps an object this process only sends, keeping the means to release
    /// its pages.
    #[must_use]
    pub fn lend(mut self) -> Lent {
        self.release(false);
        Lent(self)
    }

    /// Writable slot capacity in bytes, excluding the header.
    #[must_use]
    pub fn slot_bytes(&self) -> usize {
        self.len.saturating_sub(HEADER_BYTES)
    }

    /// Adopts an inherited descriptor as a writable ring (the renderer side of
    /// an fd the kernel created and passed over the socket).
    ///
    /// # Errors
    /// Returns [`IpcError::Io`] when the mapping fails.
    pub fn from_fd(fd: std::os::fd::OwnedFd, slot_bytes: usize) -> Result<Self, IpcError> {
        Self::from_fd_mode(fd, slot_bytes, true)
    }

    /// Adopts an inherited descriptor as a read-only (`PROT_READ`) ring.
    ///
    /// On Linux an object created by [`Self::create_readonly`] is sealed
    /// against writes and mapped in place. On other Unix targets, where POSIX
    /// shared memory has no write seal, the payload is copied once into private
    /// storage and the descriptor is released before this function returns, so
    /// later changes through the shared object cannot alter what a receiver
    /// validates or reads.
    ///
    /// # Errors
    /// Returns [`IpcError::Io`] when the mapping or copy fails.
    pub fn from_fd_readonly(fd: std::os::fd::OwnedFd, slot_bytes: usize) -> Result<Self, IpcError> {
        Self::from_fd_mode(fd, slot_bytes, false)
    }

    fn from_fd_mode(
        fd: std::os::fd::OwnedFd,
        slot_bytes: usize,
        writable: bool,
    ) -> Result<Self, IpcError> {
        use std::os::fd::IntoRawFd;
        let len = HEADER_BYTES
            .checked_add(slot_bytes)
            .ok_or_else(|| IpcError::Io(io::Error::from(io::ErrorKind::InvalidInput)))?;
        #[cfg(not(target_os = "linux"))]
        if !writable {
            use std::os::fd::AsRawFd as _;
            let label = fd.as_raw_fd();
            // Read the shared object once through a read-only mapping and release
            // the descriptor. POSIX shm has no write seal on these targets, so
            // keeping the descriptor or mapping would let the payload change.
            // SAFETY: `label` is a live descriptor for the duration of the block;
            // `len` is the agreed readable length; `mmap` is checked against
            // `MAP_FAILED`, the slice covers exactly that readable mapping, and
            // `munmap` releases that same mapping before the pointer expires.
            let bytes = unsafe {
                let base = mmap(ptr::null_mut(), len, PROT_READ, MAP_SHARED, label, 0);
                if base == MAP_FAILED || base.is_null() {
                    return Err(IpcError::from(io::Error::last_os_error()));
                }
                let copy = std::slice::from_raw_parts(base.cast::<u8>(), len).to_vec();
                if munmap(base, len) < 0 {
                    return Err(IpcError::from(io::Error::last_os_error()));
                }
                copy
            };
            drop(fd);
            let mut owned = bytes.into_boxed_slice();
            let base = owned.as_mut_ptr();
            return Ok(Self {
                base,
                len,
                fd: -1,
                name: CString::new(format!("/inherited-{label}"))
                    .unwrap_or_else(|_| CString::new("/inherited").unwrap_or_default()),
                writable: false,
                owned: Some(owned),
            });
        }
        let raw = fd.into_raw_fd();
        let mut ring = Self {
            base: ptr::null_mut(),
            len,
            fd: raw,
            name: CString::new(format!("/inherited-{raw}"))
                .unwrap_or_else(|_| CString::new("/inherited").unwrap_or_default()),
            writable,
            owned: None,
        };
        // The kernel already sized the object.
        let prot = if writable {
            PROT_READ | PROT_WRITE
        } else {
            PROT_READ
        };
        // SAFETY: `raw` is a live descriptor owned by `ring` now, `len` is the
        // agreed mapping length and the result is checked against `MAP_FAILED`.
        let base = unsafe { mmap(ptr::null_mut(), len, prot, MAP_SHARED, raw, 0) };
        if base == MAP_FAILED || base.is_null() {
            return Err(IpcError::from(io::Error::last_os_error()));
        }
        // SAFETY: `base` is the mapping just made, `len` its exact size.
        ring.base = base.cast::<u8>();
        Ok(ring)
    }

    fn map(&mut self, slot_bytes: usize) -> Result<(), IpcError> {
        if self.writable {
            set_size(self.fd, self.len)?;
        }
        let prot = if self.writable {
            PROT_READ | PROT_WRITE
        } else {
            PROT_READ
        };
        // SAFETY: kernel-chosen length, a live descriptor and shared mapping; the
        // returned address is compared against `MAP_FAILED` before use.
        let base = unsafe { mmap(ptr::null_mut(), self.len, prot, MAP_SHARED, self.fd, 0) };
        if base == MAP_FAILED || base.is_null() {
            return Err(IpcError::from(io::Error::last_os_error()));
        }
        // SAFETY: `base` is the mapping just established above, `len` its exact
        // size, so the cast is to a valid `u8` span of that length.
        self.base = base.cast::<u8>();
        if self.writable {
            // `write_header` writes a full `HEADER_BYTES` snapshot including
            // zeroed damage entries, once before any shared reader exists.
            self.write_header(&FrameMeta {
                frame: 0,
                nav: 0,
                copied: 0,
                damage: Vec::new(),
                stride: u32::try_from(slot_bytes).unwrap_or(u32::MAX),
                width: 0,
                height: 0,
            });
        }
        Ok(())
    }

    /// Raw descriptor, for passing over a socket.
    #[must_use]
    pub const fn raw_fd(&self) -> std::os::fd::RawFd {
        self.fd
    }

    /// Shared object name, for the kernel to open.
    #[must_use]
    pub fn name(&self) -> &str {
        self.name.to_str().unwrap_or("/ae-ring")
    }

    /// Total mapped length.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Whether the mapping is empty.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Reads the magic and version once into local memory, rejecting a foreign
    /// or truncated object.
    ///
    /// # Errors
    /// Returns [`IpcError::Wire`] when the magic or version does not match.
    pub fn check_magic(&self) -> Result<(), IpcError> {
        let mut prefix = [0_u8; 8];
        // SAFETY: the mapping is at least `HEADER_BYTES` (>= 8) bytes long for
        // any ring created or adopted through this module. Copying once avoids
        // observing torn or mutated values across separate reads.
        unsafe {
            ptr::copy_nonoverlapping(self.base, prefix.as_mut_ptr(), prefix.len());
        }
        let magic = u32::from_le_bytes([prefix[0], prefix[1], prefix[2], prefix[3]]);
        let version = u32::from_le_bytes([prefix[4], prefix[5], prefix[6], prefix[7]]);
        if magic != MAGIC || version != VERSION {
            return Err(IpcError::Wire(ae_ipc_schema::WireError::InvalidDomainValue));
        }
        Ok(())
    }

    /// Writes frame metadata into the shared-memory ring header.
    ///
    /// A read-only ring ignores the write.
    pub fn write_header(&self, meta: &FrameMeta) {
        if !self.writable {
            return;
        }
        let mut header = [0_u8; HEADER_BYTES];
        header[0..4].copy_from_slice(&MAGIC.to_le_bytes());
        header[4..8].copy_from_slice(&VERSION.to_le_bytes());
        header[8..12].copy_from_slice(&meta.stride.to_le_bytes());
        header[12..16].copy_from_slice(
            &u32::try_from(meta.damage.len())
                .unwrap_or(u32::MAX)
                .to_le_bytes(),
        );
        header[16..24].copy_from_slice(&meta.frame.to_le_bytes());
        header[24..32].copy_from_slice(&meta.nav.to_le_bytes());
        header[32..36].copy_from_slice(&meta.copied.to_le_bytes());
        header[36..40].copy_from_slice(&meta.width.to_le_bytes());
        header[40..44].copy_from_slice(&meta.height.to_le_bytes());
        for (index, rect) in meta.damage.iter().take(MAX_DAMAGE).enumerate() {
            let at = 44 + index * 16;
            header[at..at + 4].copy_from_slice(&rect.x.to_le_bytes());
            header[at + 4..at + 8].copy_from_slice(&rect.y.to_le_bytes());
            header[at + 8..at + 12].copy_from_slice(&rect.width.to_le_bytes());
            header[at + 12..at + 16].copy_from_slice(&rect.height.to_le_bytes());
        }
        // SAFETY: the mapping is writable and `HEADER_BYTES` long, and `header`
        // is exactly that size.
        unsafe {
            ptr::copy_nonoverlapping(header.as_ptr(), self.base, HEADER_BYTES);
        }
    }

    /// Copies the frame header once into local memory and validates every field.
    ///
    /// # Errors
    /// Returns [`IpcError::Wire`] when any field is invalid or inconsistent.
    pub fn read_header(&self) -> Result<FrameMeta, IpcError> {
        let mut header = [0_u8; HEADER_BYTES];
        // SAFETY: the mapping is at least `HEADER_BYTES` long, and `header` is
        // exactly that size. All validation below runs on this local snapshot
        // so concurrent mutation by the peer cannot invalidate checks.
        unsafe {
            ptr::copy_nonoverlapping(self.base, header.as_mut_ptr(), HEADER_BYTES);
        }
        let invalid = || IpcError::Wire(ae_ipc_schema::WireError::InvalidDomainValue);
        let word = |at: usize| {
            u32::from_le_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]])
        };
        if word(0) != MAGIC || word(4) != VERSION {
            return Err(invalid());
        }
        let stride = word(8);
        let count = usize::try_from(word(12)).map_err(|_| invalid())?;
        if count > MAX_DAMAGE {
            return Err(invalid());
        }
        let frame = u64::from_le_bytes(header[16..24].try_into().unwrap_or([0; 8]));
        let nav = u64::from_le_bytes(header[24..32].try_into().unwrap_or([0; 8]));
        let copied = word(32);
        let width = word(36);
        let height = word(40);
        let min_stride = width.checked_mul(4).ok_or_else(invalid)?;
        if stride < min_stride {
            return Err(invalid());
        }
        let frame_bytes = usize::try_from(height)
            .ok()
            .and_then(|h| usize::try_from(stride).ok().and_then(|s| h.checked_mul(s)))
            .ok_or_else(invalid)?;
        if frame_bytes > self.slot_bytes() {
            return Err(invalid());
        }
        let mut damage = Vec::with_capacity(count);
        let mut expected_copied = 0_u32;
        for index in 0..count {
            let at = 44 + index * 16;
            let rect = Rect {
                x: word(at),
                y: word(at + 4),
                width: word(at + 8),
                height: word(at + 12),
            };
            let right = rect.x.checked_add(rect.width).ok_or_else(invalid)?;
            let bottom = rect.y.checked_add(rect.height).ok_or_else(invalid)?;
            if right > width || bottom > height {
                return Err(invalid());
            }
            let rect_bytes = rect
                .width
                .checked_mul(rect.height)
                .and_then(|px| px.checked_mul(4))
                .ok_or_else(invalid)?;
            expected_copied = expected_copied
                .checked_add(rect_bytes)
                .ok_or_else(invalid)?;
            damage.push(rect);
        }
        if copied != expected_copied
            || usize::try_from(copied).unwrap_or(usize::MAX) > self.slot_bytes()
        {
            return Err(invalid());
        }
        Ok(FrameMeta {
            frame,
            nav,
            copied,
            damage,
            stride,
            width,
            height,
        })
    }

    /// Whole slot as a slice (read-only view even when writable).
    #[must_use]
    pub fn slot(&self) -> &[u8] {
        // SAFETY: `HEADER_BYTES..len` is inside the mapping established in `map`.
        unsafe { std::slice::from_raw_parts(self.base.add(HEADER_BYTES), self.len - HEADER_BYTES) }
    }

    /// Mutable slot, for the writer side.
    ///
    /// # Errors
    /// Returns [`IpcError::Io`] when the mapping is read-only.
    pub fn slot_mut(&mut self) -> Result<&mut [u8], IpcError> {
        if !self.writable {
            return Err(IpcError::Io(io::Error::from(
                io::ErrorKind::PermissionDenied,
            )));
        }
        // SAFETY: as `slot`, and `&mut self` guarantees no other Rust borrow.
        Ok(unsafe {
            std::slice::from_raw_parts_mut(self.base.add(HEADER_BYTES), self.len - HEADER_BYTES)
        })
    }

    /// Copies only `damage` rows of `pixels` into the slot and publishes the
    /// header. Returns the number of bytes copied.
    ///
    /// # Errors
    /// Returns [`IpcError`] when the mapping is read-only or a rectangle lies
    /// outside the frame.
    #[allow(clippy::too_many_arguments)]
    pub fn publish(
        &mut self,
        pixels: &[u8],
        width: u32,
        height: u32,
        stride: u32,
        frame: u64,
        nav: u64,
        damage: &[Rect],
    ) -> Result<u32, IpcError> {
        if !self.writable {
            return Err(IpcError::Io(io::Error::from(
                io::ErrorKind::PermissionDenied,
            )));
        }
        let row = usize::try_from(stride).unwrap_or(0);
        let mut copied = 0_u32;
        {
            let slot = self.slot_mut()?;
            for rect in damage.iter().take(MAX_DAMAGE) {
                if rect.x.saturating_add(rect.width) > width
                    || rect.y.saturating_add(rect.height) > height
                {
                    return Err(IpcError::Wire(ae_ipc_schema::WireError::InvalidDomainValue));
                }
                let x0 = usize::try_from(rect.x).unwrap_or(0) * 4;
                let x1 = usize::try_from(rect.x.saturating_add(rect.width)).unwrap_or(0) * 4;
                for y in rect.y..rect.y.saturating_add(rect.height) {
                    let at = usize::try_from(y).unwrap_or(0) * row;
                    let (Some(src), Some(dst)) =
                        (pixels.get(at + x0..at + x1), slot.get_mut(at + x0..at + x1))
                    else {
                        return Err(IpcError::Wire(ae_ipc_schema::WireError::InvalidDomainValue));
                    };
                    dst.copy_from_slice(src);
                    copied = copied
                        .saturating_add(u32::try_from(x1.saturating_sub(x0)).unwrap_or(u32::MAX));
                }
            }
        }
        self.write_header(&FrameMeta {
            frame,
            nav,
            copied,
            damage: damage.iter().take(MAX_DAMAGE).copied().collect(),
            stride,
            width,
            height,
        });
        Ok(copied)
    }
    fn release(&mut self, close_fd: bool) {
        // SAFETY: `base` (when non-null and not backed by `owned`) came from
        // `mmap` with exactly `len` bytes, and `fd` (when non-negative and
        // `close_fd` is set) is the live ring descriptor owned by this `Ring`.
        // Each is reset after release so it is freed at most once.
        unsafe {
            if !self.base.is_null() {
                if self.owned.is_none() {
                    munmap(self.base.cast::<c_void>(), self.len);
                }
                self.base = ptr::null_mut();
            }
            if close_fd && self.fd >= 0 {
                close(self.fd);
                self.fd = -1;
            }
        }
        self.owned = None;
    }
}

impl Drop for Ring {
    fn drop(&mut self) {
        self.release(true);
    }
}

/// Name of a shm object as the kernel sees it, copied out of a `CStr`.
#[must_use]
pub fn name_of(raw: &CStr) -> String {
    raw.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publishes_only_the_damaged_rows() -> Result<(), Box<dyn std::error::Error>> {
        // `shm_open` by name from another thread of the same process is
        // unreliable on macOS, so this exercises the writer side through its own
        // mapping; the cross-process reader is covered by `kernel-demo`.
        let mut ring = Ring::create("ae-ring-test", 4 * 4 * 4)?;
        ring.check_magic()?;
        let meta = ring.read_header()?;
        assert_eq!(meta.width, 0);

        let pixels = vec![7_u8; 4 * 4 * 4];
        let damage = [Rect {
            x: 1,
            y: 1,
            width: 2,
            height: 2,
        }];
        let copied = ring.publish(&pixels, 4, 4, 16, 1, 9, &damage)?;
        assert_eq!(copied, 2 * 2 * 4);
        let meta = ring.read_header()?;
        assert_eq!(meta.frame, 1);
        assert_eq!(meta.nav, 9);
        assert_eq!(meta.copied, copied);
        assert_eq!(meta.damage, damage.to_vec());
        // Only the damaged rect landed in the slot.
        assert_eq!(ring.slot()[0], 0);
        assert_eq!(ring.slot()[5 * 4], 7);
        assert_eq!(ring.slot()[15 * 4 + 3], 0);
        Ok(())
    }

    #[test]
    fn rejects_a_damage_rect_outside_the_frame() -> Result<(), Box<dyn std::error::Error>> {
        let mut ring = Ring::create("ae-ring-bad", 2 * 2 * 4)?;
        let pixels = vec![1_u8; 2 * 2 * 4];
        let damage = [Rect {
            x: 1,
            y: 0,
            width: 2,
            height: 1,
        }];
        assert!(ring.publish(&pixels, 2, 2, 8, 1, 1, &damage).is_err());
        Ok(())
    }

    #[test]
    fn creates_unlinked_random_ring_and_shares_via_fd() -> Result<(), Box<dyn std::error::Error>> {
        let first = Ring::create("ae-ring-k", 64)?;
        let second = Ring::create("ae-ring-k", 64)?;
        #[cfg(not(target_os = "linux"))]
        {
            assert_ne!(first.name(), second.name());
            assert!(first.name().len() <= 31);
            assert!(!first.name().contains(&std::process::id().to_string()));
            assert!(!first.name().contains("ae-ring-k"));
        }
        let (mut sender, mut receiver) = crate::channel_pair()?;
        let view = ae_ipc_schema::ViewId::new(1).ok_or("view id")?;
        sender.send_with_fd(
            &ae_ipc_schema::KernelToRenderer::AttachRing {
                view,
                name: first.name().to_owned(),
                bytes: 64,
            },
            first.raw_fd(),
        )?;
        let _ = receiver.recv()?;
        let owned = receiver.take_fd().ok_or("missing received fd")?;
        let peer = Ring::from_fd(owned, 64)?;
        peer.check_magic()?;
        assert_eq!(peer.read_header()?.width, 0);
        let _ = second;
        Ok(())
    }

    #[test]
    fn write_header_is_a_noop_for_readonly_rings() -> Result<(), Box<dyn std::error::Error>> {
        fn header_bytes(ring: &Ring) -> Vec<u8> {
            let mut bytes = vec![0_u8; HEADER_BYTES];
            // SAFETY: `ring.base` is a live mapping of at least `HEADER_BYTES`
            // bytes and `bytes` has exactly `HEADER_BYTES` capacity.
            unsafe {
                ptr::copy_nonoverlapping(ring.base, bytes.as_mut_ptr(), HEADER_BYTES);
            }
            bytes
        }

        let meta = FrameMeta {
            frame: 7,
            nav: 11,
            copied: 4,
            damage: vec![Rect {
                x: 1,
                y: 0,
                width: 1,
                height: 1,
            }],
            stride: 8,
            width: 2,
            height: 1,
        };
        let writable = Ring::create("ae-hdr-rw", 8)?;
        let before_writable = header_bytes(&writable);
        writable.write_header(&meta);
        assert_ne!(
            header_bytes(&writable),
            before_writable,
            "writable control ring must update header bytes"
        );
        assert_eq!(writable.read_header()?, meta);

        let readonly = Ring::create_readonly("ae-hdr-ro", b"payload")?;
        let before_readonly = header_bytes(&readonly);
        let read_before = readonly.read_header()?;
        readonly.write_header(&meta);
        assert_eq!(
            header_bytes(&readonly),
            before_readonly,
            "read-only ring write_header changed header bytes"
        );
        assert_eq!(readonly.read_header()?, read_before);
        Ok(())
    }

    #[test]
    fn readonly_ring_shares_bytes_and_rejects_slot_mut() -> Result<(), Box<dyn std::error::Error>> {
        let payload = b"AEFB-readonly-test";
        let mut ring = Ring::create_readonly("ae-ro", payload)?;
        assert!(ring.slot_mut().is_err());
        assert_eq!(&ring.slot()[..payload.len()], payload);
        let (mut sender, mut receiver) = crate::channel_pair()?;
        let len = u32::try_from(payload.len())?;
        sender.send_with_fd(
            &ae_ipc_schema::KernelToRenderer::AttachFonts { bytes: len },
            ring.raw_fd(),
        )?;
        let _ = receiver.recv()?;
        let owned = receiver.take_fd().ok_or("missing received fd")?;
        let mut peer = Ring::from_fd_readonly(owned, payload.len())?;
        peer.check_magic()?;
        assert!(peer.slot_mut().is_err());
        assert_eq!(&peer.slot()[..payload.len()], payload);
        Ok(())
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn adopted_readonly_ring_copies_the_payload_before_reading()
    -> Result<(), Box<dyn std::error::Error>> {
        let payload = b"private-readonly-snapshot";
        let mut source = Ring::create("ae-copy", payload.len())?;
        source.slot_mut()?[..payload.len()].copy_from_slice(payload);
        let (mut sender, mut receiver) = crate::channel_pair()?;
        let len = u32::try_from(payload.len())?;
        sender.send_with_fd(
            &ae_ipc_schema::KernelToRenderer::AttachFonts { bytes: len },
            source.raw_fd(),
        )?;
        let _ = receiver.recv()?;
        let owned = receiver.take_fd().ok_or("missing received fd")?;
        let peer = Ring::from_fd_readonly(owned, payload.len())?;
        assert_eq!(&peer.slot()[..payload.len()], payload);
        // Mutating the shared object after adoption must not change the
        // receiver's validated bytes.
        source.slot_mut()?[0] ^= 0xff;
        assert_eq!(&peer.slot()[..payload.len()], payload);
        peer.write_header(&FrameMeta {
            frame: 1,
            nav: 1,
            copied: 0,
            damage: Vec::new(),
            stride: 4,
            width: 1,
            height: 1,
        });
        assert_eq!(&peer.slot()[..payload.len()], payload);
        Ok(())
    }

    #[test]
    fn read_header_rejects_corrupted_fields() -> Result<(), Box<dyn std::error::Error>> {
        let ring = Ring::create("ae-ring-val", 16)?;
        // Stride smaller than width * 4.
        ring.write_header(&FrameMeta {
            frame: 1,
            nav: 1,
            copied: 0,
            damage: Vec::new(),
            stride: 4,
            width: 2,
            height: 1,
        });
        assert!(ring.read_header().is_err());

        // Frame byte size larger than slot capacity.
        ring.write_header(&FrameMeta {
            frame: 1,
            nav: 1,
            copied: 0,
            damage: Vec::new(),
            stride: 16,
            width: 4,
            height: 2,
        });
        assert!(ring.read_header().is_err());

        // Damage rectangle exceeding frame bounds.
        ring.write_header(&FrameMeta {
            frame: 1,
            nav: 1,
            copied: 4,
            damage: vec![Rect {
                x: 2,
                y: 0,
                width: 1,
                height: 1,
            }],
            stride: 8,
            width: 2,
            height: 1,
        });
        assert!(ring.read_header().is_err());

        // Mismatched copied byte count.
        ring.write_header(&FrameMeta {
            frame: 1,
            nav: 1,
            copied: 99,
            damage: vec![Rect {
                x: 0,
                y: 0,
                width: 1,
                height: 1,
            }],
            stride: 8,
            width: 2,
            height: 1,
        });
        assert!(ring.read_header().is_err());

        // Damage count exceeding MAX_DAMAGE.
        ring.write_header(&FrameMeta {
            frame: 1,
            nav: 1,
            copied: 0,
            damage: vec![
                Rect {
                    x: 0,
                    y: 0,
                    width: 0,
                    height: 0,
                };
                MAX_DAMAGE + 1
            ],
            stride: 8,
            width: 2,
            height: 1,
        });
        assert!(ring.read_header().is_err());
        Ok(())
    }
}
