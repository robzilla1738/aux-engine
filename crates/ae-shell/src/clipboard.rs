//! Operating-system clipboard adapter (`#![forbid(unsafe_code)]`).
//!
//! On macOS, integrates with the real system pasteboard via `/usr/bin/pbcopy`
//! and `/usr/bin/pbpaste` so `Cmd+C`, `Cmd+V`, and `Cmd+X` share text
//! seamlessly with other macOS applications without adding any `unsafe` blocks
//! to `ae-appkit`.
//!
//! Automated tests may set `AUX_CLIPBOARD_FILE=<path>` (a scratch file inside
//! a disposable profile) or `AUX_CLIPBOARD_ISOLATED=1` (process-local memory)
//! so `Cmd+A`/`Cmd+C`/`Cmd+X`/`Cmd+V` exercise the full clipboard path without
//! ever overwriting the user's real macOS pasteboard.

#[cfg(target_os = "macos")]
use std::io::Write as _;
#[cfg(target_os = "macos")]
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};

/// Environment variable pointing to an isolated clipboard backing file for tests.
pub const CLIPBOARD_FILE_ENV: &str = "AUX_CLIPBOARD_FILE";

/// Environment variable enabling a process-local in-memory clipboard for tests.
pub const CLIPBOARD_ISOLATED_ENV: &str = "AUX_CLIPBOARD_ISOLATED";

/// Maximum clipboard text read or written: all that a page can hand over in one
/// message, so that what is cut from a page is never too large to keep.
const MAX_CLIPBOARD_BYTES: usize = ae_kernel::MAX_BULK_BYTES;

fn memory_clipboard() -> &'static Mutex<String> {
    static BUFFER: OnceLock<Mutex<String>> = OnceLock::new();
    BUFFER.get_or_init(|| Mutex::new(String::new()))
}

enum ClipboardMode {
    File(std::path::PathBuf),
    Memory,
    System,
}

fn active_mode() -> ClipboardMode {
    if let Some(path) = std::env::var_os(CLIPBOARD_FILE_ENV)
        && !path.is_empty()
    {
        return ClipboardMode::File(std::path::PathBuf::from(path));
    }
    if std::env::var(CLIPBOARD_ISOLATED_ENV)
        .is_ok_and(|val| matches!(val.trim(), "1" | "true" | "TRUE" | "yes"))
    {
        return ClipboardMode::Memory;
    }
    ClipboardMode::System
}

/// Copies `text` to the active clipboard (isolated test backing when configured,
/// otherwise the operating system pasteboard).
///
/// # Errors
/// Returns a typed error string when the payload exceeds the limit or the
/// backing store fails.
pub fn write_text(text: &str) -> Result<(), String> {
    if text.len() > MAX_CLIPBOARD_BYTES {
        return Err("clipboard payload exceeds the size limit".to_owned());
    }
    match active_mode() {
        ClipboardMode::File(path) => {
            if let Some(parent) = path.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent)
                    .map_err(|err| format!("isolated clipboard dir failed: {err}"))?;
            }
            std::fs::write(&path, text)
                .map_err(|err| format!("isolated clipboard write failed: {err}"))
        }
        ClipboardMode::Memory => {
            let mut guard = memory_clipboard()
                .lock()
                .map_err(|_| "isolated clipboard lock poisoned".to_owned())?;
            guard.clear();
            guard.push_str(text);
            Ok(())
        }
        ClipboardMode::System => write_system_clipboard(text),
    }
}

/// Reads plain UTF-8 text from the active clipboard (isolated test backing when
/// configured, otherwise the operating system pasteboard).
///
/// # Errors
/// Returns a typed error string when the backing store fails or the payload is
/// invalid UTF-8 / exceeds the limit.
pub fn read_text() -> Result<String, String> {
    match active_mode() {
        ClipboardMode::File(path) => {
            let bytes = match std::fs::read(&path) {
                Ok(bytes) => bytes,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(String::new()),
                Err(err) => return Err(format!("isolated clipboard read failed: {err}")),
            };
            if bytes.len() > MAX_CLIPBOARD_BYTES {
                return Err("clipboard content exceeds the size limit".to_owned());
            }
            String::from_utf8(bytes).map_err(|err| format!("clipboard not UTF-8: {err}"))
        }
        ClipboardMode::Memory => {
            let guard = memory_clipboard()
                .lock()
                .map_err(|_| "isolated clipboard lock poisoned".to_owned())?;
            Ok(guard.clone())
        }
        ClipboardMode::System => read_system_clipboard(),
    }
}

/// Writes to the process-local isolated clipboard buffer directly (unit tests).
///
/// # Errors
/// Returns an error if the payload exceeds the limit or the lock is poisoned.
pub fn write_isolated_memory(text: &str) -> Result<(), String> {
    if text.len() > MAX_CLIPBOARD_BYTES {
        return Err("clipboard payload exceeds the size limit".to_owned());
    }
    let mut guard = memory_clipboard()
        .lock()
        .map_err(|_| "isolated clipboard lock poisoned".to_owned())?;
    guard.clear();
    guard.push_str(text);
    Ok(())
}

/// Reads from the process-local isolated clipboard buffer directly (unit tests).
///
/// # Errors
/// Returns an error if the lock is poisoned.
pub fn read_isolated_memory() -> Result<String, String> {
    let guard = memory_clipboard()
        .lock()
        .map_err(|_| "isolated clipboard lock poisoned".to_owned())?;
    Ok(guard.clone())
}

#[cfg(target_os = "macos")]
fn write_system_clipboard(text: &str) -> Result<(), String> {
    let mut child = Command::new("/usr/bin/pbcopy")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("pbcopy launch failed: {error}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(text.as_bytes())
            .map_err(|error| format!("pbcopy write failed: {error}"))?;
    }
    let output = child
        .wait_with_output()
        .map_err(|error| format!("pbcopy wait failed: {error}"))?;
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        return Err(format!("pbcopy exited {}: {err}", output.status));
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn write_system_clipboard(text: &str) -> Result<(), String> {
    let _ = text;
    Err("OS clipboard unsupported on this platform".to_owned())
}

#[cfg(target_os = "macos")]
fn read_system_clipboard() -> Result<String, String> {
    let output = Command::new("/usr/bin/pbpaste")
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|error| format!("pbpaste launch failed: {error}"))?;
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        return Err(format!("pbpaste exited {}: {err}", output.status));
    }
    if output.stdout.len() > MAX_CLIPBOARD_BYTES {
        return Err("clipboard content exceeds the size limit".to_owned());
    }
    String::from_utf8(output.stdout).map_err(|error| format!("clipboard not UTF-8: {error}"))
}

#[cfg(not(target_os = "macos"))]
fn read_system_clipboard() -> Result<String, String> {
    Err("OS clipboard unsupported on this platform".to_owned())
}

#[cfg(test)]
mod tests {
    use super::{MAX_CLIPBOARD_BYTES, read_isolated_memory, write_isolated_memory};

    #[test]
    fn rejects_oversized_payload_without_spawning() {
        let big = "a".repeat(MAX_CLIPBOARD_BYTES + 1);
        assert!(super::write_text(&big).is_err());
    }

    #[test]
    fn isolated_memory_clipboard_round_trips_without_touching_os_pasteboard() -> Result<(), String>
    {
        write_isolated_memory("aux-isolated-clip-42")?;
        assert_eq!(read_isolated_memory()?, "aux-isolated-clip-42");
        write_isolated_memory("")?;
        assert_eq!(read_isolated_memory()?, "");
        Ok(())
    }
}
