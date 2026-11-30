//! Length-framed Unix domain socket IPC channels carrying `ae-ipc-schema` messages.
//!
//! Tier 1 crate: permits a single audited `unsafe` block to adopt the validated
//! inherited file descriptor passed by `ae-sandbox`.

use std::fmt;
use std::io::{self, Read, Write};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;

use ae_ipc_schema::{
    KernelToRenderer, MAX_MESSAGE_BYTES, RendererToKernel, WireError, decode_kernel_message,
    decode_renderer_message, encode_kernel_message, encode_renderer_message,
};

/// Environment variable naming the inherited IPC socket descriptor in child processes.
pub const INHERITED_IPC_ENV: &str = "AE_IPC_FD";

/// Fixed file descriptor index reserved for the child side of the kernel IPC channel.
pub const INHERITED_IPC_FD: i32 = 3;

/// Errors returned by framed IPC channel operations.
#[derive(Debug)]
pub enum IpcError {
    /// Underlying socket I/O error.
    Io(io::Error),
    /// Schema encode/decode or validation failure.
    Wire(WireError),
    /// Inherited IPC environment variable was missing or invalid.
    InvalidInheritedFd,
}

impl fmt::Display for IpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "IPC I/O error: {err}"),
            Self::Wire(err) => write!(f, "IPC wire error: {err}"),
            Self::InvalidInheritedFd => f.write_str("missing or invalid inherited IPC descriptor"),
        }
    }
}

impl std::error::Error for IpcError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Wire(err) => Some(err),
            Self::InvalidInheritedFd => None,
        }
    }
}

impl From<io::Error> for IpcError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<WireError> for IpcError {
    fn from(err: WireError) -> Self {
        Self::Wire(err)
    }
}

/// Kernel endpoint communicating with a single sandboxed renderer process.
#[derive(Debug)]
pub struct KernelChannel {
    stream: UnixStream,
}

/// Renderer endpoint communicating with the trusted browser kernel.
#[derive(Debug)]
pub struct RendererChannel {
    stream: UnixStream,
}

/// Creates a connected `(KernelChannel, RendererChannel)` pair over a Unix socket pair.
///
/// # Errors
/// Returns [`IpcError::Io`] if the OS refuses to create a socket pair.
pub fn channel_pair() -> Result<(KernelChannel, RendererChannel), IpcError> {
    let (kernel_stream, renderer_stream) = UnixStream::pair()?;
    Ok((
        KernelChannel {
            stream: kernel_stream,
        },
        RendererChannel {
            stream: renderer_stream,
        },
    ))
}

impl KernelChannel {
    /// Wraps an already-connected Unix stream as the kernel side.
    #[must_use]
    pub const fn from_stream(stream: UnixStream) -> Self {
        Self { stream }
    }

    /// Sends a typed [`KernelToRenderer`] message.
    ///
    /// # Errors
    /// Returns [`IpcError`] on encoding or socket write failure.
    pub fn send(&mut self, msg: &KernelToRenderer) -> Result<(), IpcError> {
        let payload = encode_kernel_message(msg)?;
        write_frame(&mut self.stream, &payload)
    }

    /// Receives and validates the next [`RendererToKernel`] message.
    ///
    /// # Errors
    /// Returns [`IpcError`] on EOF, oversized frame, or malformed wire payload.
    pub fn recv(&mut self) -> Result<RendererToKernel, IpcError> {
        let payload = read_frame(&mut self.stream)?;
        Ok(decode_renderer_message(&payload)?)
    }
}

impl RendererChannel {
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

        // SAFETY: `ae-sandbox::spawn_sandboxed_child` duplicates the child end of the
        // `UnixStream::pair` onto `INHERITED_IPC_FD` (`3`) via `dup2` before `exec`, and
        // `from_inherited_env` is called once at renderer startup so this `OwnedFd` takes
        // sole ownership of that open socket descriptor.
        #[allow(unsafe_code)]
        let owned = unsafe { OwnedFd::from_raw_fd(fd) };

        let stream = UnixStream::from(owned);
        Ok(Self { stream })
    }

    /// Sends a typed [`RendererToKernel`] message.
    ///
    /// # Errors
    /// Returns [`IpcError`] on encoding or socket write failure.
    pub fn send(&mut self, msg: &RendererToKernel) -> Result<(), IpcError> {
        let payload = encode_renderer_message(msg)?;
        write_frame(&mut self.stream, &payload)
    }

    /// Receives and validates the next [`KernelToRenderer`] message.
    ///
    /// # Errors
    /// Returns [`IpcError`] on EOF, oversized frame, or malformed wire payload.
    pub fn recv(&mut self) -> Result<KernelToRenderer, IpcError> {
        let payload = read_frame(&mut self.stream)?;
        Ok(decode_kernel_message(&payload)?)
    }
}

fn write_frame(stream: &mut UnixStream, payload: &[u8]) -> Result<(), IpcError> {
    if payload.len() > MAX_MESSAGE_BYTES {
        return Err(IpcError::Wire(WireError::FrameTooLarge));
    }
    let len = u32::try_from(payload.len()).map_err(|_| IpcError::Wire(WireError::FrameTooLarge))?;
    stream.write_all(&len.to_le_bytes())?;
    stream.write_all(payload)?;
    stream.flush()?;
    Ok(())
}

fn read_frame(stream: &mut UnixStream) -> Result<Vec<u8>, IpcError> {
    let mut header = [0_u8; 4];
    stream.read_exact(&mut header)?;
    let len = u32::from_le_bytes(header) as usize;
    if len > MAX_MESSAGE_BYTES {
        return Err(IpcError::Wire(WireError::FrameTooLarge));
    }
    let mut payload = vec![0_u8; len];
    stream.read_exact(&mut payload)?;
    Ok(payload)
}

#[cfg(test)]
mod tests {
    use ae_ipc_schema::PROTOCOL_VERSION;

    use super::*;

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
}
