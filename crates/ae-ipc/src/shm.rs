//! Sealed read-only shared-memory frame rings (Tier 1).
//!
//! The renderer child owns the writer side: it creates a POSIX shared-memory
//! object large enough for one frame, maps it read-write and writes only the
//! damaged spans. The kernel opens the same object by name, maps it read-only and
//! borrows the pixels instead of copying them out of the socket.
//!
//! The handshake is ordered by the control socket, so there is one slot and no
//! atomics: the child writes, sends `FrameReady`; the kernel reads, presents,
//! then sends `FrameRelease`; only then may the child write the slot again.
//!
//! Names live in the POSIX shm namespace, never on a mapped path, so a renderer
//! still needs no filesystem access.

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

// SAFETY: POSIX shm and mapping symbols from libSystem, used below with live
// descriptors and page-aligned lengths.
#[allow(unsafe_code)]
unsafe extern "C" {
    fn shm_open(name: *const c_char, flags: c_int, mode: u32) -> c_int;
    fn shm_unlink(name: *const c_char) -> c_int;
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
    fn sendmsg(fd: c_int, msg: *const MsgHdr, flags: c_int) -> isize;
    fn recvmsg(fd: c_int, msg: *mut MsgHdr, flags: c_int) -> isize;

}

#[cfg(not(target_os = "linux"))]
const O_RDWR: c_int = 0x0002;
#[cfg(not(target_os = "linux"))]
const O_RDONLY: c_int = 0x0000;
#[cfg(not(target_os = "linux"))]
const O_CREAT: c_int = 0x0200;
#[cfg(not(target_os = "linux"))]
const O_EXCL: c_int = 0x0800;
#[cfg(target_os = "linux")]
const O_RDWR: c_int = 0o2;
#[cfg(target_os = "linux")]
const O_RDONLY: c_int = 0;
#[cfg(target_os = "linux")]
const O_CREAT: c_int = 0o100;
#[cfg(target_os = "linux")]
const O_EXCL: c_int = 0o200;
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
/// Same value as `u64` for writing the platform-sized length prefix.
#[cfg(not(target_os = "linux"))]
const CMSG_LEN_RIGHTS_U64: u64 = 16;
/// Same value as `u64` for writing the platform-sized length prefix.
#[cfg(target_os = "linux")]
const CMSG_LEN_RIGHTS_U64: u64 = 20;
/// `CMSG_SPACE(sizeof(int))`: aligned control buffer size.
#[cfg(not(target_os = "linux"))]
const CMSG_SPACE_RIGHTS: ControlLen = 16;
/// `CMSG_SPACE(sizeof(int))`: aligned control buffer size.
#[cfg(target_os = "linux")]
const CMSG_SPACE_RIGHTS: ControlLen = 24;
const CMSG_LEVEL_OFFSET: usize = CMSG_LEN_BYTES;
const CMSG_TYPE_OFFSET: usize = CMSG_LEN_BYTES + 4;
const CMSG_DATA_OFFSET: usize = CMSG_TYPE_OFFSET + 4;
const CMSG_SPACE_BYTES: usize = 24;
const _: () = assert!(CMSG_LEN_RIGHTS <= CMSG_SPACE_BYTES);

/// Sends `payload` with `fd` attached as `SCM_RIGHTS`.
///
/// # Errors
/// Returns [`IpcError::Io`] on a short or failed send.
pub fn send_fd(
    stream: &std::os::unix::net::UnixStream,
    payload: &[u8],
    fd: std::os::fd::RawFd,
) -> Result<(), IpcError> {
    let mut iov = IoVec {
        base: payload.as_ptr().cast_mut().cast::<c_void>(),
        len: payload.len(),
    };
    let mut control = [0_u8; CMSG_SPACE_BYTES];
    control[..CMSG_LEN_BYTES].copy_from_slice(&CMSG_LEN_RIGHTS_U64.to_le_bytes()[..CMSG_LEN_BYTES]);
    control[CMSG_LEVEL_OFFSET..CMSG_LEVEL_OFFSET + 4].copy_from_slice(&SOL_SOCKET.to_le_bytes());
    control[CMSG_TYPE_OFFSET..CMSG_TYPE_OFFSET + 4].copy_from_slice(&SCM_RIGHTS.to_le_bytes());
    control[CMSG_DATA_OFFSET..CMSG_DATA_OFFSET + 4].copy_from_slice(&fd.to_le_bytes());
    let msg = MsgHdr {
        name: ptr::null_mut(),
        namelen: 0,
        iov: &raw mut iov,
        iovlen: 1,
        control: control.as_mut_ptr().cast::<c_void>(),
        controllen: CMSG_SPACE_RIGHTS,
        flags: 0,
    };
    // SAFETY: `msg` describes one live iovec and a control buffer of the declared
    // length; the descriptor is valid for the duration of the call.
    let written = unsafe { sendmsg(fd_of(stream), &raw const msg, 0) };
    if written < 0 {
        return Err(IpcError::from(io::Error::last_os_error()));
    }
    Ok(())
}

/// Receives `payload` plus at most one descriptor, non-blocking.
///
/// Returns the byte count (possibly 0) and the descriptor, if one arrived.
///
/// # Errors
/// Returns [`IpcError::Io`] on failure; `Timeout` when nothing is readable.
pub fn recv_fd(
    stream: &std::os::unix::net::UnixStream,
    payload: &mut [u8],
) -> Result<(usize, Option<std::os::fd::RawFd>), IpcError> {
    let mut iov = IoVec {
        base: payload.as_mut_ptr().cast::<c_void>(),
        len: payload.len(),
    };
    let mut control = [0_u8; CMSG_SPACE_BYTES];
    let mut msg = MsgHdr {
        name: ptr::null_mut(),
        namelen: 0,
        iov: &raw mut iov,
        iovlen: 1,
        control: control.as_mut_ptr().cast::<c_void>(),
        controllen: CMSG_SPACE_RIGHTS,
        flags: 0,
    };
    // SAFETY: `msg` points at a live iovec and a control buffer of the declared
    // length, which the kernel fills in place.
    let read = unsafe { recvmsg(fd_of(stream), &raw mut msg, 0) };
    if read < 0 {
        return Err(IpcError::from(io::Error::last_os_error()));
    }
    let mut received = None;
    let filled = control_len_usize(msg.controllen);
    if filled >= CMSG_LEN_RIGHTS {
        // The kernel reported at least one complete cmsg; validate the header
        // and adopt its descriptor from the platform's data offset.
        let cmsg_len = read_cmsg_len(&control);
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
        if cmsg_len >= CMSG_LEN_RIGHTS_U64
            && usize::try_from(cmsg_len).unwrap_or(usize::MAX) <= filled
            && level == SOL_SOCKET
            && kind == SCM_RIGHTS
        {
            let fd_bytes: [u8; 4] = control[CMSG_DATA_OFFSET..CMSG_DATA_OFFSET + 4]
                .try_into()
                .unwrap_or([0; 4]);
            received = Some(c_int::from_le_bytes(fd_bytes));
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

impl Ring {
    /// Creates and maps a writable ring of [`HEADER_BYTES`] + `slot_bytes`.
    ///
    /// # Errors
    /// Returns [`IpcError::Io`] when the object cannot be created or mapped.
    pub fn create(name_seed: &str, slot_bytes: usize) -> Result<Self, IpcError> {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
        let serial = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let name = CString::new(format!("/{name_seed}-{}-{serial}", std::process::id()))
            .map_err(|_| IpcError::Io(io::Error::from(io::ErrorKind::InvalidInput)))?;
        let len = HEADER_BYTES
            .checked_add(slot_bytes)
            .ok_or_else(|| IpcError::Io(io::Error::from(io::ErrorKind::InvalidInput)))?;
        // SAFETY: `name` is a valid NUL-terminated C string with the POSIX shm
        // prefix; the flags and mode are constants of the right types.
        let fd = unsafe { shm_open(name.as_ptr(), O_RDWR | O_CREAT | O_EXCL, 0o666) };
        if fd < 0 {
            return Err(IpcError::from(io::Error::last_os_error()));
        }
        let mut ring = Self {
            base: ptr::null_mut(),
            len,
            fd,
            name,
            writable: true,
        };
        ring.map(slot_bytes)?;
        Ok(ring)
    }

    /// Writable slot capacity in bytes, excluding the header.
    #[must_use]
    pub fn slot_bytes(&self) -> usize {
        self.len.saturating_sub(HEADER_BYTES)
    }

    /// Opens and maps an existing ring read-only (the kernel side).
    ///
    /// # Errors
    /// Returns [`IpcError::Io`] when the object cannot be opened or mapped.
    pub fn open(name: &str, slot_bytes: usize) -> Result<Self, IpcError> {
        Self::open_with(name, slot_bytes, false)
    }

    /// Opens an existing ring writable (a renderer taking over a ring the kernel
    /// created, which avoids the name being registered by a sandboxed process).
    ///
    /// # Errors
    /// Returns [`IpcError::Io`] when the object cannot be opened or mapped.
    pub fn open_writable(name: &str, slot_bytes: usize) -> Result<Self, IpcError> {
        Self::open_with(name, slot_bytes, true)
    }

    // being proven.
    fn open_with(name: &str, slot_bytes: usize, writable: bool) -> Result<Self, IpcError> {
        let name = CString::new(name)
            .map_err(|_| IpcError::Io(io::Error::from(io::ErrorKind::InvalidInput)))?;
        let len = HEADER_BYTES
            .checked_add(slot_bytes)
            .ok_or_else(|| IpcError::Io(io::Error::from(io::ErrorKind::InvalidInput)))?;
        // SAFETY: `name` is a valid NUL-terminated C string naming an existing
        // object; the flags are constants of the right types.
        // macOS registers a POSIX shm name asynchronously, so a reader on another
        // thread can see EACCES for a short window after creation. Retry briefly
        // instead of failing a whole frame path.
        let mut fd = -1;
        for _attempt in 0..200 {
            // SAFETY: `name` is the same live NUL-terminated C string checked
            // above; `O_RDONLY` and the mode are constants of the right types.
            fd = unsafe {
                shm_open(
                    name.as_ptr(),
                    if writable { O_RDWR } else { O_RDONLY },
                    0o600,
                )
            };
            if fd >= 0 {
                break;
            }
            let e = io::Error::last_os_error();
            let kind = e.kind();
            if !matches!(
                kind,
                io::ErrorKind::PermissionDenied | io::ErrorKind::TimedOut
            ) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        if fd < 0 {
            return Err(IpcError::from(io::Error::last_os_error()));
        }
        let mut ring = Self {
            base: ptr::null_mut(),
            len,
            fd,
            name,
            writable,
        };
        ring.map(slot_bytes)?;
        Ok(ring)
    }

    /// Adopts an inherited descriptor as a writable ring (the renderer side of
    /// an fd the kernel created and passed over the socket).
    ///
    /// # Errors
    /// Returns [`IpcError::Io`] when the mapping fails.
    pub fn from_fd(fd: std::os::fd::OwnedFd, slot_bytes: usize) -> Result<Self, IpcError> {
        use std::os::fd::IntoRawFd;
        let len = HEADER_BYTES
            .checked_add(slot_bytes)
            .ok_or_else(|| IpcError::Io(io::Error::from(io::ErrorKind::InvalidInput)))?;
        let raw = fd.into_raw_fd();
        let mut ring = Self {
            base: ptr::null_mut(),
            len,
            fd: raw,
            name: CString::new(format!("/inherited-{raw}"))
                .unwrap_or_else(|_| CString::new("/inherited").unwrap_or_default()),
            writable: true,
        };
        // The kernel already sized the object.
        let prot = PROT_READ | PROT_WRITE;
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
            // SAFETY: `self.fd` is a live shm descriptor created by `create`.
            let rc = unsafe { ftruncate(self.fd, i64::try_from(self.len).unwrap_or(i64::MAX)) };
            if rc < 0 {
                return Err(IpcError::from(io::Error::last_os_error()));
            }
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
            // SAFETY: the mapping is writable and at least `HEADER_BYTES` long;
            // the header is written once, before any shared reader exists.
            unsafe {
                self.base.write_bytes(0, HEADER_BYTES);
            }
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

    /// Reads the magic, rejecting a foreign or truncated object.
    ///
    /// # Errors
    /// Returns [`IpcError::Wire`] when the magic or version does not match.
    pub fn check_magic(&self) -> Result<(), IpcError> {
        // SAFETY: the mapping is at least `HEADER_BYTES` long for any ring that
        // was created through this module. The byte reads are performed one at a
        // time on purpose so the block states every access it makes.
        #[allow(clippy::multiple_unsafe_ops_per_block)]
        let magic = u32::from_le_bytes(unsafe {
            [
                self.base.read(),
                self.base.add(1).read(),
                self.base.add(2).read(),
                self.base.add(3).read(),
            ]
        });
        // SAFETY: same mapping and length guarantee as the magic read above.
        #[allow(clippy::multiple_unsafe_ops_per_block)]
        let version = u32::from_le_bytes(unsafe {
            [
                self.base.add(4).read(),
                self.base.add(5).read(),
                self.base.add(6).read(),
                self.base.add(7).read(),
            ]
        });
        if magic != MAGIC || version != VERSION {
            return Err(IpcError::Wire(ae_ipc_schema::WireError::InvalidDomainValue));
        }
        Ok(())
    }

    fn write_header(&self, meta: &FrameMeta) {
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

    /// Reads the frame header a renderer just wrote.
    ///
    /// # Errors
    /// Returns [`IpcError::Wire`] when a field is impossible.
    pub fn read_header(&self) -> Result<FrameMeta, IpcError> {
        let mut header = [0_u8; HEADER_BYTES];
        // SAFETY: the mapping is at least `HEADER_BYTES` long, and `header` is
        // exactly that size.
        unsafe {
            ptr::copy_nonoverlapping(self.base, header.as_mut_ptr(), HEADER_BYTES);
        }
        let word = |at: usize| {
            u32::from_le_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]])
        };
        let count = usize::try_from(word(12)).unwrap_or(0);
        if count > MAX_DAMAGE {
            return Err(IpcError::Wire(ae_ipc_schema::WireError::InvalidDomainValue));
        }
        let mut damage = Vec::with_capacity(count);
        for index in 0..count {
            let at = 44 + index * 16;
            damage.push(Rect {
                x: word(at),
                y: word(at + 4),
                width: word(at + 8),
                height: word(at + 12),
            });
        }
        Ok(FrameMeta {
            frame: u64::from_le_bytes(header[16..24].try_into().unwrap_or([0; 8])),
            nav: u64::from_le_bytes(header[24..32].try_into().unwrap_or([0; 8])),
            copied: word(32),
            stride: word(8),
            width: word(36),
            height: word(40),
            damage,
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
}

impl Drop for Ring {
    fn drop(&mut self) {
        if self.base.is_null() {
            return;
        }
        // SAFETY: `base` came from `mmap` with exactly `len` bytes and is unmapped
        // once here.
        unsafe {
            munmap(self.base.cast::<c_void>(), self.len);
        }
        // SAFETY: `fd` is the descriptor returned by `shm_open` and is closed once.
        unsafe {
            close(self.fd);
            if self.writable {
                shm_unlink(self.name.as_ptr());
            }
        }
    }
}

// SAFETY: `close` is the libc symbol taking a live descriptor.
#[allow(unsafe_code)]
unsafe extern "C" {
    fn close(fd: c_int) -> c_int;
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
}
