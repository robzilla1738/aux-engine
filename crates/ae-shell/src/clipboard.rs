//! Operating-system clipboard adapter (`#![forbid(unsafe_code)]`).
//!
//! On macOS, integrates with the real system pasteboard via `/usr/bin/pbcopy`
//! and `/usr/bin/pbpaste` so `Cmd+C`, `Cmd+V`, and `Cmd+X` share text
//! seamlessly with other macOS applications without adding any `unsafe` blocks
//! to `ae-appkit`. Off macOS (or in unit tests), falls back cleanly or uses
//! an in-memory double.

#[cfg(target_os = "macos")]
use std::io::Write as _;
#[cfg(target_os = "macos")]
use std::process::{Command, Stdio};

/// Maximum clipboard text payload read or written (4 MiB).
const MAX_CLIPBOARD_BYTES: usize = 4 * 1024 * 1024;

/// Copies `text` to the operating system clipboard.
///
/// # Errors
/// Returns a typed error string when the payload exceeds the limit or the OS
/// pasteboard helper fails.
pub fn write_text(text: &str) -> Result<(), String> {
    if text.len() > MAX_CLIPBOARD_BYTES {
        return Err("clipboard payload exceeds 4 MiB limit".to_owned());
    }
    #[cfg(target_os = "macos")]
    {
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
    {
        let _ = text;
        Err("OS clipboard unsupported on this platform".to_owned())
    }
}

/// Reads plain UTF-8 text from the operating system clipboard.
///
/// # Errors
/// Returns a typed error string when the OS pasteboard helper fails or the
/// payload is invalid UTF-8 / exceeds the limit.
pub fn read_text() -> Result<String, String> {
    #[cfg(target_os = "macos")]
    {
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
            return Err("clipboard content exceeds 4 MiB limit".to_owned());
        }
        String::from_utf8(output.stdout).map_err(|error| format!("clipboard not UTF-8: {error}"))
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err("OS clipboard unsupported on this platform".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::MAX_CLIPBOARD_BYTES;

    #[test]
    fn rejects_oversized_payload_without_spawning() {
        let big = "a".repeat(MAX_CLIPBOARD_BYTES + 1);
        assert!(super::write_text(&big).is_err());
    }
}
