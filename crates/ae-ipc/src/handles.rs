//! Move-only, typed cross-process GPU surface and timeline-fence handle descriptors (`HOST-09a`).
//!
//! Contains zero `unsafe` code: OS file descriptors ride on `ae-ipc`'s existing
//! `SCM_RIGHTS` transport (`OwnedFd`), macOS `IOSurfaceID` values travel as `u32`
//! identifiers, and Windows D3D12 shared handles travel as opaque descriptors.
//!
//! Spec: Aux Engine SPEC §7.3 (Surface contract 3) & §13 (Direct bare-metal GPU HAL).

use std::io;
use std::os::fd::OwnedFd;

use crate::IpcError;

/// Fixed byte length of an encoded [`SurfaceHandleMeta`] frame header.
pub const SURFACE_HANDLE_META_BYTES: usize = 24;

/// Discriminant for [`SharedSurfaceHandle`] wire metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SurfaceHandleKind {
    /// macOS `IOSurfaceID` (resolved with `IOSurfaceLookup`).
    IoSurfaceId = 1,
    /// Linux `dmabuf` file descriptor transferred via `SCM_RIGHTS`.
    DmaBuf = 2,
    /// Portable kernel-owned shared-memory surface descriptor (`SCM_RIGHTS`).
    ShmSurface = 3,
    /// Windows Direct3D 12 NT shared texture handle metadata.
    D3d12Shared = 4,
}

impl SurfaceHandleKind {
    /// Parses a wire discriminant byte.
    #[must_use]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            1 => Some(Self::IoSurfaceId),
            2 => Some(Self::DmaBuf),
            3 => Some(Self::ShmSurface),
            4 => Some(Self::D3d12Shared),
            _ => None,
        }
    }

    /// Returns whether this kind requires an accompanying `SCM_RIGHTS` descriptor.
    #[must_use]
    pub const fn carries_fd(self) -> bool {
        matches!(self, Self::DmaBuf | Self::ShmSurface)
    }
}

/// Move-only exportable GPU or shared-memory texture handle.
#[derive(Debug)]
pub enum SharedSurfaceHandle {
    /// macOS `IOSurfaceID` (non-zero).
    IoSurfaceId(u32),
    /// Linux `dmabuf` descriptor transferred via `SCM_RIGHTS`.
    DmaBuf(OwnedFd),
    /// Portable zero-copy shared-memory surface ring fd transferred via `SCM_RIGHTS`.
    ShmSurface {
        /// Owned shared-memory descriptor.
        fd: OwnedFd,
        /// Exact pixel buffer capacity in bytes (excluding ring header).
        byte_len: usize,
        /// Row stride in bytes.
        bytes_per_row: usize,
    },
    /// Windows Direct3D 12 shared texture handle paired with adapter LUID.
    D3d12Shared {
        /// Opaque NT handle value.
        handle: u64,
        /// Adapter `LUID` bytes.
        luid: [u8; 8],
    },
}

impl SharedSurfaceHandle {
    /// Returns the wire discriminant matching this handle.
    #[must_use]
    pub const fn kind(&self) -> SurfaceHandleKind {
        match self {
            Self::IoSurfaceId(_) => SurfaceHandleKind::IoSurfaceId,
            Self::DmaBuf(_) => SurfaceHandleKind::DmaBuf,
            Self::ShmSurface { .. } => SurfaceHandleKind::ShmSurface,
            Self::D3d12Shared { .. } => SurfaceHandleKind::D3d12Shared,
        }
    }

    /// Extracts serializable metadata (the fd, when present, travels separately via `SCM_RIGHTS`).
    ///
    /// # Errors
    /// Returns [`IpcError::Io`] (`InvalidInput`) when lengths overflow `u32` or IDs are zero.
    pub fn metadata(&self) -> Result<SurfaceHandleMeta, IpcError> {
        match self {
            Self::IoSurfaceId(id) => {
                if *id == 0 {
                    return Err(IpcError::Io(io::Error::from(io::ErrorKind::InvalidInput)));
                }
                Ok(SurfaceHandleMeta {
                    kind: SurfaceHandleKind::IoSurfaceId,
                    id_or_handle: u64::from(*id),
                    byte_len: 0,
                    bytes_per_row: 0,
                    luid: [0; 8],
                })
            }
            Self::DmaBuf(_) => Ok(SurfaceHandleMeta {
                kind: SurfaceHandleKind::DmaBuf,
                id_or_handle: 0,
                byte_len: 0,
                bytes_per_row: 0,
                luid: [0; 8],
            }),
            Self::ShmSurface {
                byte_len,
                bytes_per_row,
                ..
            } => {
                if *byte_len == 0 || *bytes_per_row == 0 {
                    return Err(IpcError::Io(io::Error::from(io::ErrorKind::InvalidInput)));
                }
                let byte_len = u32::try_from(*byte_len)
                    .map_err(|_| IpcError::Io(io::Error::from(io::ErrorKind::InvalidInput)))?;
                let bytes_per_row = u32::try_from(*bytes_per_row)
                    .map_err(|_| IpcError::Io(io::Error::from(io::ErrorKind::InvalidInput)))?;
                Ok(SurfaceHandleMeta {
                    kind: SurfaceHandleKind::ShmSurface,
                    id_or_handle: 0,
                    byte_len,
                    bytes_per_row,
                    luid: [0; 8],
                })
            }
            Self::D3d12Shared { handle, luid } => {
                if *handle == 0 {
                    return Err(IpcError::Io(io::Error::from(io::ErrorKind::InvalidInput)));
                }
                Ok(SurfaceHandleMeta {
                    kind: SurfaceHandleKind::D3d12Shared,
                    id_or_handle: *handle,
                    byte_len: 0,
                    bytes_per_row: 0,
                    luid: *luid,
                })
            }
        }
    }

    /// Reconstructs a move-only handle from validated metadata and optional `SCM_RIGHTS` fd.
    ///
    /// # Errors
    /// Returns [`IpcError::Io`] (`InvalidInput`) when the fd presence mismatches `meta.kind`
    /// or fields violate invariants.
    pub fn from_metadata(meta: SurfaceHandleMeta, fd: Option<OwnedFd>) -> Result<Self, IpcError> {
        match meta.kind {
            SurfaceHandleKind::IoSurfaceId => {
                if fd.is_some() {
                    return Err(IpcError::Io(io::Error::from(io::ErrorKind::InvalidInput)));
                }
                let id = u32::try_from(meta.id_or_handle)
                    .map_err(|_| IpcError::Io(io::Error::from(io::ErrorKind::InvalidInput)))?;
                if id == 0 {
                    return Err(IpcError::Io(io::Error::from(io::ErrorKind::InvalidInput)));
                }
                Ok(Self::IoSurfaceId(id))
            }
            SurfaceHandleKind::DmaBuf => {
                let fd =
                    fd.ok_or_else(|| IpcError::Io(io::Error::from(io::ErrorKind::InvalidInput)))?;
                Ok(Self::DmaBuf(fd))
            }
            SurfaceHandleKind::ShmSurface => {
                let fd =
                    fd.ok_or_else(|| IpcError::Io(io::Error::from(io::ErrorKind::InvalidInput)))?;
                if meta.byte_len == 0 || meta.bytes_per_row == 0 {
                    return Err(IpcError::Io(io::Error::from(io::ErrorKind::InvalidInput)));
                }
                Ok(Self::ShmSurface {
                    fd,
                    byte_len: usize::try_from(meta.byte_len).unwrap_or(0),
                    bytes_per_row: usize::try_from(meta.bytes_per_row).unwrap_or(0),
                })
            }
            SurfaceHandleKind::D3d12Shared => {
                if fd.is_some() || meta.id_or_handle == 0 {
                    return Err(IpcError::Io(io::Error::from(io::ErrorKind::InvalidInput)));
                }
                Ok(Self::D3d12Shared {
                    handle: meta.id_or_handle,
                    luid: meta.luid,
                })
            }
        }
    }
}

/// Fixed-size wire descriptor paired with an optional `SCM_RIGHTS` descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SurfaceHandleMeta {
    /// Handle kind.
    pub kind: SurfaceHandleKind,
    /// `IOSurfaceID` (zero-extended) or D3D12 handle value; `0` for fd kinds.
    pub id_or_handle: u64,
    /// Pixel buffer byte length (used by [`SurfaceHandleKind::ShmSurface`]).
    pub byte_len: u32,
    /// Row stride in bytes (used by [`SurfaceHandleKind::ShmSurface`]).
    pub bytes_per_row: u32,
    /// Adapter LUID (used by [`SurfaceHandleKind::D3d12Shared`]).
    pub luid: [u8; 8],
}

impl SurfaceHandleMeta {
    /// Encodes metadata into a fixed 24-byte little-endian buffer (`[kind, 0,0,0, pad..]`).
    #[must_use]
    pub fn encode(self) -> [u8; SURFACE_HANDLE_META_BYTES] {
        let mut out = [0_u8; SURFACE_HANDLE_META_BYTES];
        out[0] = self.kind as u8;
        if self.kind == SurfaceHandleKind::D3d12Shared {
            out[8..16].copy_from_slice(&self.id_or_handle.to_le_bytes());
            out[16..24].copy_from_slice(&self.luid);
        } else {
            out[4..8].copy_from_slice(&self.byte_len.to_le_bytes());
            out[8..16].copy_from_slice(&self.id_or_handle.to_le_bytes());
            out[16..20].copy_from_slice(&self.bytes_per_row.to_le_bytes());
        }
        out
    }

    /// Decodes and validates a 24-byte metadata frame.
    ///
    /// # Errors
    /// Returns [`IpcError::Io`] (`InvalidData`) on wrong length, unknown tag, or non-zero padding.
    pub fn decode(bytes: &[u8]) -> Result<Self, IpcError> {
        if bytes.len() != SURFACE_HANDLE_META_BYTES {
            return Err(IpcError::Io(io::Error::from(io::ErrorKind::InvalidData)));
        }
        let kind = SurfaceHandleKind::from_u8(bytes[0])
            .ok_or_else(|| IpcError::Io(io::Error::from(io::ErrorKind::InvalidData)))?;
        if bytes[1] != 0 || bytes[2] != 0 || bytes[3] != 0 {
            return Err(IpcError::Io(io::Error::from(io::ErrorKind::InvalidData)));
        }
        let id_or_handle = u64::from_le_bytes([
            bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
        ]);
        if kind == SurfaceHandleKind::D3d12Shared {
            if bytes[4..8] != [0, 0, 0, 0] || id_or_handle == 0 {
                return Err(IpcError::Io(io::Error::from(io::ErrorKind::InvalidData)));
            }
            let mut luid = [0_u8; 8];
            luid.copy_from_slice(&bytes[16..24]);
            return Ok(Self {
                kind,
                id_or_handle,
                byte_len: 0,
                bytes_per_row: 0,
                luid,
            });
        }
        if bytes[20..24] != [0, 0, 0, 0] {
            return Err(IpcError::Io(io::Error::from(io::ErrorKind::InvalidData)));
        }
        let byte_len = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        let bytes_per_row = u32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        if kind == SurfaceHandleKind::IoSurfaceId
            && (id_or_handle == 0 || id_or_handle > u64::from(u32::MAX))
        {
            return Err(IpcError::Io(io::Error::from(io::ErrorKind::InvalidData)));
        }
        if kind == SurfaceHandleKind::ShmSurface && (byte_len == 0 || bytes_per_row == 0) {
            return Err(IpcError::Io(io::Error::from(io::ErrorKind::InvalidData)));
        }
        Ok(Self {
            kind,
            id_or_handle,
            byte_len,
            bytes_per_row,
            luid: [0; 8],
        })
    }
}

/// Move-only GPU timeline fence handle.
#[derive(Debug)]
pub enum GpuFenceHandle {
    /// Brokered fence ID tracked with monotonic `u64` values inside the GPU service.
    SharedEvent {
        /// Non-zero fence resource ID.
        fence_id: u64,
    },
    /// Linux `sync_file` / timeline semaphore descriptor transferred via `SCM_RIGHTS`.
    SyncFile(OwnedFd),
    /// Portable shared-memory descriptor carrying a monotonic `u64` timeline value.
    ShmTimeline(OwnedFd),
    /// Windows Direct3D 12 shared `ID3D12Fence` handle paired with adapter LUID.
    D3d12Fence {
        /// Opaque NT handle value.
        handle: u64,
        /// Adapter `LUID` bytes.
        luid: [u8; 8],
    },
}

/// Monotonic timeline fence wait/signal value pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimelinePoint {
    /// Non-zero fence resource identifier.
    pub fence_id: u64,
    /// Monotonic counter value.
    pub value: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn surface_handle_meta_round_trips_and_rejects_corrupt_frames()
    -> Result<(), Box<dyn std::error::Error>> {
        let iosurf = SharedSurfaceHandle::IoSurfaceId(42);
        let meta = iosurf.metadata()?;
        let decoded = SurfaceHandleMeta::decode(&meta.encode())?;
        assert_eq!(decoded, meta);
        assert!(SharedSurfaceHandle::from_metadata(decoded, None).is_ok());

        let d3d = SharedSurfaceHandle::D3d12Shared {
            handle: 0xDEAD_BEEF,
            luid: [1, 2, 3, 4, 5, 6, 7, 8],
        };
        let d3d_meta = d3d.metadata()?;
        assert_eq!(SurfaceHandleMeta::decode(&d3d_meta.encode())?, d3d_meta);

        // Zero IDs, bad discriminants, and wrong lengths fail closed.
        assert!(SharedSurfaceHandle::IoSurfaceId(0).metadata().is_err());
        assert!(SurfaceHandleMeta::decode(&[0; 23]).is_err());
        let mut bad = meta.encode();
        bad[0] = 99;
        assert!(SurfaceHandleMeta::decode(&bad).is_err());
        let mut bad_pad = meta.encode();
        bad_pad[1] = 1;
        assert!(SurfaceHandleMeta::decode(&bad_pad).is_err());

        // fd-backed handle rejects missing fd.
        let shm_meta = SurfaceHandleMeta {
            kind: SurfaceHandleKind::ShmSurface,
            id_or_handle: 0,
            byte_len: 1024,
            bytes_per_row: 64,
            luid: [0; 8],
        };
        assert_eq!(SurfaceHandleMeta::decode(&shm_meta.encode())?, shm_meta);
        assert!(SharedSurfaceHandle::from_metadata(shm_meta, None).is_err());
        Ok(())
    }
}
