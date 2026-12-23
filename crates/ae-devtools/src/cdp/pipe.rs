//! `\0`-delimited CDP pipe transport (Chromium `--remote-debugging-pipe`:
//! inherited fd 3 read, fd 4 write on Unix).
//!
//! Adopts inherited descriptors 3 (read) and 4 (write) through
//! `ae_ipc::inherited_devtools_pipe`, keeping this crate free of `unsafe`.
//!
//! Spec: Chrome `DevTools` Protocol `--remote-debugging-pipe` framing.

use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};

use super::transport::CdpServerState;
use crate::{PARSE_ERROR, json, rpc_error};

/// Maximum allowed single CDP pipe frame size (64 MiB).
pub const MAX_PIPE_MESSAGE_BYTES: usize = 64 * 1024 * 1024;

/// Serves `\0`-delimited CDP JSON-RPC messages over `reader` and `writer` until
/// EOF, `stop` flipping `true`, or `Browser.close`.
///
/// # Errors
/// Returns an I/O error on read/write failure or if a frame exceeds [`MAX_PIPE_MESSAGE_BYTES`].
pub fn serve_pipe<R: Read, W: Write>(
    mut reader: R,
    mut writer: W,
    state: &mut CdpServerState,
    stop: &AtomicBool,
) -> io::Result<()> {
    let mut chunk = [0u8; 8192];
    let mut pending = Vec::new();
    while !stop.load(Ordering::Acquire) {
        let n = reader.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        let mut slice = &chunk[..n];
        while let Some(nul_pos) = slice.iter().position(|&b| b == 0) {
            if pending.len().saturating_add(nul_pos) > MAX_PIPE_MESSAGE_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "CDP pipe message exceeds limit",
                ));
            }
            pending.extend_from_slice(&slice[..nul_pos]);
            let frame = std::mem::take(&mut pending);
            slice = &slice[nul_pos + 1..];
            if frame.is_empty() {
                continue;
            }
            let close = process_frame(&frame, &mut writer, state)?;
            if close {
                stop.store(true, Ordering::Release);
                return Ok(());
            }
        }
        if pending.len().saturating_add(slice.len()) > MAX_PIPE_MESSAGE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "CDP pipe message exceeds limit",
            ));
        }
        pending.extend_from_slice(slice);
    }
    Ok(())
}

/// Adopts the inherited Unix CDP pipe descriptors (`fd 3` read, `fd 4` write)
/// and runs [`serve_pipe`].
///
/// # Errors
/// Returns an I/O error if descriptor 3 or 4 is not open, on unsupported
/// platforms, or on transport failure.
pub fn serve_inherited_pipe(state: &mut CdpServerState, stop: &AtomicBool) -> io::Result<()> {
    #[cfg(unix)]
    {
        // Launchers pass fds 3/4 as pipes or socket pairs; Linux refuses to
        // reopen a socket through `/dev/fd`, so the descriptors are adopted
        // directly (once per process) instead of reopened by path.
        let (read_fd, write_fd) = ae_ipc::inherited_devtools_pipe()
            .map_err(|err| io::Error::new(io::ErrorKind::NotFound, err.to_string()))?;
        let reader = std::fs::File::from(read_fd);
        let writer = std::fs::File::from(write_fd);
        serve_pipe(reader, writer, state, stop)
    }
    #[cfg(not(unix))]
    {
        let _ = (state, stop);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "--remote-debugging-pipe is only supported on Unix (fd 3/4)",
        ))
    }
}

fn process_frame<W: Write>(
    frame: &[u8],
    writer: &mut W,
    state: &mut CdpServerState,
) -> io::Result<bool> {
    let Ok(text) = std::str::from_utf8(frame) else {
        let err = json::stringify(&rpc_error(
            json::Json::Null,
            PARSE_ERROR,
            "CDP pipe frame is not valid UTF-8",
        ));
        write_pipe_message(writer, &err)?;
        writer.flush()?;
        return Ok(false);
    };
    let result = state.dispatch_message(None, text);
    for ev in result.events {
        write_pipe_message(writer, &ev)?;
    }
    write_pipe_message(writer, &result.response)?;
    for ev in result.late_events {
        write_pipe_message(writer, &ev)?;
    }
    writer.flush()?;
    Ok(result.should_close_browser)
}

fn write_pipe_message<W: Write>(writer: &mut W, message: &str) -> io::Result<()> {
    writer.write_all(message.as_bytes())?;
    writer.write_all(&[0])
}
