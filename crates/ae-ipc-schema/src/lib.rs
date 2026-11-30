#![forbid(unsafe_code)]

//! Versioned, bounds-checked, total binary wire protocol shared between
//! `ae-kernel` and sandboxed child processes.

use std::fmt;

use ae_base::{CapabilityToken, ProcessId, SiteKey, StoragePartitionId};

/// Wire protocol version checked on every frame header.
pub const PROTOCOL_VERSION: u16 = 1;

/// Maximum serialized message frame length accepted over control channels (1 MiB).
pub const MAX_MESSAGE_BYTES: usize = 1024 * 1024;

/// Maximum UTF-8 byte length of a single string field on the control channel.
pub const MAX_STRING_BYTES: usize = 4096;

const HEADER_BYTES: usize = 3; // u16 version + u8 tag

/// Messages sent from the trusted browser kernel to a sandboxed renderer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KernelToRenderer {
    /// First handshake message establishing process identity and protocol version.
    InitRenderer {
        process_id: ProcessId,
        protocol_version: u16,
    },
    /// Specializes a pre-warmed spare renderer for exactly one site and partition.
    AssignSite {
        partition_id: StoragePartitionId,
        site: SiteKey,
        capability_token: CapabilityToken,
    },
    /// Liveness probe echoed back with the same nonce.
    Ping { nonce: u64 },
    /// Requests clean renderer exit.
    Shutdown,
}

/// Messages sent from a sandboxed renderer to the browser kernel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RendererToKernel {
    /// Confirms OS sandbox activation before any untrusted content is accepted.
    RendererReady {
        process_id: ProcessId,
        sandbox_enforced: bool,
    },
    /// Confirms the renderer locked itself to the assigned site.
    SiteAssigned { site: SiteKey },
    /// Liveness response matching a kernel `Ping`.
    Pong { nonce: u64 },
    /// Confirms orderly shutdown.
    ShuttingDown,
}

/// Total error taxonomy for wire encoding and decoding.
///
/// Wire inputs are canonical byte-for-byte serializations: a decoded message must re-encode to
/// exactly the accepted input. Normalizable domain text such as uppercase site schemes/hosts is
/// therefore rejected at the decoder boundary rather than silently rewritten.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireError {
    /// Frame exceeded `MAX_MESSAGE_BYTES`.
    FrameTooLarge,
    /// String field exceeded `MAX_STRING_BYTES` or `u16::MAX`.
    StringTooLong,
    /// Input ended before all required fields were read.
    UnexpectedEof,
    /// Header protocol version did not match `PROTOCOL_VERSION`.
    UnsupportedVersion(u16),
    /// Discriminant tag is not defined in the schema.
    UnknownTag(u8),
    /// String bytes were not valid UTF-8.
    InvalidUtf8,
    /// Decoded domain value failed invariant validation (for example zero capability or bad site).
    InvalidDomainValue,
    /// Unconsumed trailing bytes remained after decoding a message.
    TrailingBytes,
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FrameTooLarge => f.write_str("IPC frame exceeds MAX_MESSAGE_BYTES"),
            Self::StringTooLong => f.write_str("IPC string exceeds MAX_STRING_BYTES"),
            Self::UnexpectedEof => f.write_str("unexpected end of IPC frame"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported IPC protocol version {v}"),
            Self::UnknownTag(tag) => write!(f, "unknown IPC message tag {tag}"),
            Self::InvalidUtf8 => f.write_str("invalid UTF-8 in IPC string"),
            Self::InvalidDomainValue => f.write_str("IPC field failed domain validation"),
            Self::TrailingBytes => f.write_str("unexpected trailing bytes in IPC frame"),
        }
    }
}

impl std::error::Error for WireError {}

/// Encodes a [`KernelToRenderer`] message into a bounded binary payload.
///
/// # Errors
/// Returns [`WireError`] if any field exceeds wire bounds.
pub fn encode_kernel_message(msg: &KernelToRenderer) -> Result<Vec<u8>, WireError> {
    let mut out = Vec::with_capacity(64);
    out.extend_from_slice(&PROTOCOL_VERSION.to_le_bytes());

    match msg {
        KernelToRenderer::InitRenderer {
            process_id,
            protocol_version,
        } => {
            out.push(1);
            out.extend_from_slice(&process_id.raw().to_le_bytes());
            out.extend_from_slice(&protocol_version.to_le_bytes());
        }
        KernelToRenderer::AssignSite {
            partition_id,
            site,
            capability_token,
        } => {
            out.push(2);
            out.extend_from_slice(&partition_id.raw().to_le_bytes());
            write_str(&mut out, site.scheme())?;
            write_str(&mut out, site.host())?;
            out.extend_from_slice(&capability_token.raw().to_le_bytes());
        }
        KernelToRenderer::Ping { nonce } => {
            out.push(3);
            out.extend_from_slice(&nonce.to_le_bytes());
        }
        KernelToRenderer::Shutdown => {
            out.push(4);
        }
    }

    if out.len() > MAX_MESSAGE_BYTES {
        return Err(WireError::FrameTooLarge);
    }
    Ok(out)
}

/// Decodes a [`KernelToRenderer`] message with total bounds and invariant validation.
///
/// # Errors
/// Returns [`WireError`] on any malformed, truncated, or oversized input.
pub fn decode_kernel_message(bytes: &[u8]) -> Result<KernelToRenderer, WireError> {
    let (tag, mut reader) = Reader::begin(bytes)?;
    let msg = match tag {
        1 => {
            let process_id = ProcessId::new(reader.read_u64()?);
            let protocol_version = reader.read_u16()?;
            KernelToRenderer::InitRenderer {
                process_id,
                protocol_version,
            }
        }
        2 => {
            let partition_id = StoragePartitionId::new(reader.read_u64()?);
            let scheme = reader.read_str()?;
            let host = reader.read_str()?;
            let site = decode_canonical_site(scheme, host)?;
            let capability_token =
                CapabilityToken::new(reader.read_u64()?).ok_or(WireError::InvalidDomainValue)?;
            KernelToRenderer::AssignSite {
                partition_id,
                site,
                capability_token,
            }
        }
        3 => KernelToRenderer::Ping {
            nonce: reader.read_u64()?,
        },
        4 => KernelToRenderer::Shutdown,
        other => return Err(WireError::UnknownTag(other)),
    };
    reader.finish()?;
    Ok(msg)
}

/// Encodes a [`RendererToKernel`] message into a bounded binary payload.
///
/// # Errors
/// Returns [`WireError`] if any field exceeds wire bounds.
pub fn encode_renderer_message(msg: &RendererToKernel) -> Result<Vec<u8>, WireError> {
    let mut out = Vec::with_capacity(64);
    out.extend_from_slice(&PROTOCOL_VERSION.to_le_bytes());

    match msg {
        RendererToKernel::RendererReady {
            process_id,
            sandbox_enforced,
        } => {
            out.push(1);
            out.extend_from_slice(&process_id.raw().to_le_bytes());
            out.push(u8::from(*sandbox_enforced));
        }
        RendererToKernel::SiteAssigned { site } => {
            out.push(2);
            write_str(&mut out, site.scheme())?;
            write_str(&mut out, site.host())?;
        }
        RendererToKernel::Pong { nonce } => {
            out.push(3);
            out.extend_from_slice(&nonce.to_le_bytes());
        }
        RendererToKernel::ShuttingDown => {
            out.push(4);
        }
    }

    if out.len() > MAX_MESSAGE_BYTES {
        return Err(WireError::FrameTooLarge);
    }
    Ok(out)
}

/// Decodes a [`RendererToKernel`] message with total bounds and invariant validation.
///
/// # Errors
/// Returns [`WireError`] on any malformed, truncated, or oversized input.
pub fn decode_renderer_message(bytes: &[u8]) -> Result<RendererToKernel, WireError> {
    let (tag, mut reader) = Reader::begin(bytes)?;
    let msg = match tag {
        1 => {
            let process_id = ProcessId::new(reader.read_u64()?);
            let sandbox_enforced = reader.read_bool()?;
            RendererToKernel::RendererReady {
                process_id,
                sandbox_enforced,
            }
        }
        2 => {
            let scheme = reader.read_str()?;
            let host = reader.read_str()?;
            let site = decode_canonical_site(scheme, host)?;
            RendererToKernel::SiteAssigned { site }
        }
        3 => RendererToKernel::Pong {
            nonce: reader.read_u64()?,
        },
        4 => RendererToKernel::ShuttingDown,
        other => return Err(WireError::UnknownTag(other)),
    };
    reader.finish()?;
    Ok(msg)
}

fn decode_canonical_site(scheme: &str, host: &str) -> Result<SiteKey, WireError> {
    let site = SiteKey::new(scheme, host).map_err(|_| WireError::InvalidDomainValue)?;
    if site.scheme() != scheme || site.host() != host {
        return Err(WireError::InvalidDomainValue);
    }
    Ok(site)
}

fn write_str(out: &mut Vec<u8>, value: &str) -> Result<(), WireError> {
    if value.len() > MAX_STRING_BYTES {
        return Err(WireError::StringTooLong);
    }
    let len = u16::try_from(value.len()).map_err(|_| WireError::StringTooLong)?;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(value.as_bytes());
    Ok(())
}

struct Reader<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> Reader<'a> {
    fn begin(bytes: &'a [u8]) -> Result<(u8, Self), WireError> {
        if bytes.len() > MAX_MESSAGE_BYTES {
            return Err(WireError::FrameTooLarge);
        }
        if bytes.len() < HEADER_BYTES {
            return Err(WireError::UnexpectedEof);
        }
        let version = u16::from_le_bytes([bytes[0], bytes[1]]);
        if version != PROTOCOL_VERSION {
            return Err(WireError::UnsupportedVersion(version));
        }
        let tag = bytes[2];
        Ok((
            tag,
            Self {
                bytes,
                offset: HEADER_BYTES,
            },
        ))
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], WireError> {
        let end = self
            .offset
            .checked_add(len)
            .ok_or(WireError::UnexpectedEof)?;
        let slice = self
            .bytes
            .get(self.offset..end)
            .ok_or(WireError::UnexpectedEof)?;
        self.offset = end;
        Ok(slice)
    }

    fn read_bool(&mut self) -> Result<bool, WireError> {
        let b = self.take(1)?[0];
        match b {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(WireError::InvalidDomainValue),
        }
    }

    fn read_u16(&mut self) -> Result<u16, WireError> {
        let slice = self.take(2)?;
        Ok(u16::from_le_bytes([slice[0], slice[1]]))
    }

    fn read_u64(&mut self) -> Result<u64, WireError> {
        let slice = self.take(8)?;
        Ok(u64::from_le_bytes([
            slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
        ]))
    }

    fn read_str(&mut self) -> Result<&'a str, WireError> {
        let len = usize::from(self.read_u16()?);
        if len > MAX_STRING_BYTES {
            return Err(WireError::StringTooLong);
        }
        let raw = self.take(len)?;
        std::str::from_utf8(raw).map_err(|_| WireError::InvalidUtf8)
    }

    fn finish(self) -> Result<(), WireError> {
        if self.offset != self.bytes.len() {
            return Err(WireError::TrailingBytes);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kernel_messages_round_trip() -> Result<(), Box<dyn std::error::Error>> {
        let token =
            CapabilityToken::new(0xDEAD_BEEF_CAFE_BABE).ok_or(WireError::InvalidDomainValue)?;
        let samples = [
            KernelToRenderer::InitRenderer {
                process_id: ProcessId::new(7),
                protocol_version: PROTOCOL_VERSION,
            },
            KernelToRenderer::AssignSite {
                partition_id: StoragePartitionId::new(3),
                site: SiteKey::new("https", "example.org")?,
                capability_token: token,
            },
            KernelToRenderer::Ping { nonce: 99 },
            KernelToRenderer::Shutdown,
        ];

        for msg in samples {
            let encoded = encode_kernel_message(&msg)?;
            let decoded = decode_kernel_message(&encoded)?;
            assert_eq!(decoded, msg);
        }
        Ok(())
    }

    #[test]
    fn renderer_messages_round_trip() -> Result<(), Box<dyn std::error::Error>> {
        let samples = [
            RendererToKernel::RendererReady {
                process_id: ProcessId::new(7),
                sandbox_enforced: true,
            },
            RendererToKernel::SiteAssigned {
                site: SiteKey::new("https", "example.org")?,
            },
            RendererToKernel::Pong { nonce: 99 },
            RendererToKernel::ShuttingDown,
        ];

        for msg in samples {
            let encoded = encode_renderer_message(&msg)?;
            let decoded = decode_renderer_message(&encoded)?;
            assert_eq!(decoded, msg);
        }
        Ok(())
    }

    #[test]
    fn rejects_malformed_frames() {
        assert_eq!(decode_kernel_message(&[]), Err(WireError::UnexpectedEof));
        assert_eq!(
            decode_kernel_message(&[99, 0, 1]),
            Err(WireError::UnsupportedVersion(99))
        );
        assert_eq!(
            decode_kernel_message(&[1, 0, 250]),
            Err(WireError::UnknownTag(250))
        );
        assert_eq!(
            decode_kernel_message(&[1, 0, 4, 0xFF]),
            Err(WireError::TrailingBytes)
        );
        // Non-boolean byte for sandbox_enforced
        assert_eq!(
            decode_renderer_message(&[1, 0, 1, 1, 0, 0, 0, 0, 0, 0, 0, 2]),
            Err(WireError::InvalidDomainValue)
        );
    }

    #[test]
    fn rejects_noncanonical_site_wire_text() -> Result<(), Box<dyn std::error::Error>> {
        let canonical = SiteKey::new("https", "example.org")?;
        let msg = RendererToKernel::SiteAssigned { site: canonical };
        let mut encoded = encode_renderer_message(&msg)?;
        // Uppercase the leading host byte in the canonical frame. The domain type normalizes it,
        // but the wire contract requires byte-exact canonical input.
        let host_offset = 3 + 2 + 5 + 2;
        if let Some(byte) = encoded.get_mut(host_offset) {
            *byte = b'E';
        }
        assert_eq!(
            decode_renderer_message(&encoded),
            Err(WireError::InvalidDomainValue)
        );
        Ok(())
    }
}
