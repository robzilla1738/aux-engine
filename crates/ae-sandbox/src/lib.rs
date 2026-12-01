//! Per-OS kernel sandbox profiles and sandboxed child-process launcher.
//!
//! Tier 1 crate: contains minimal audited FFI calls to apply OS sandboxes
//! (macOS Seatbelt `sandbox_init`, Linux `prctl(PR_SET_NO_NEW_PRIVS)`) and
//! inherit the kernel IPC socket descriptor into spawned child processes.

use std::fmt;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};

use ae_ipc::{INHERITED_IPC_ENV, INHERITED_IPC_FD, KernelChannel};

/// Process trust role determining the kernel sandbox policy applied at startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxProfile {
    /// Strictest sandbox: zero filesystem, network, GPU, or display-server access.
    Renderer,
    /// Strictest sandbox for per-site image, font, media, and PDF decoders.
    Decoder,
    /// Sandboxed network process permitted socket access only.
    Network,
    /// Sandboxed storage process scoped to partition directories.
    Storage,
    /// Sandboxed GPU process.
    Gpu,
    /// Sandboxed per-extension host process.
    ExtensionHost,
}

/// Errors produced when spawning a child process or applying an OS sandbox.
#[derive(Debug)]
pub enum SandboxError {
    /// OS spawn or descriptor setup failure.
    Io(io::Error),
    /// Kernel refused to apply the sandbox policy.
    PolicyFailed(String),
}

impl fmt::Display for SandboxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "sandbox I/O error: {err}"),
            Self::PolicyFailed(msg) => write!(f, "sandbox policy failed: {msg}"),
        }
    }
}

impl std::error::Error for SandboxError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::PolicyFailed(_) => None,
        }
    }
}

impl From<io::Error> for SandboxError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

/// Handle to a spawned sandboxed child process and its kernel-side IPC channel.
#[derive(Debug)]
pub struct SandboxedChild {
    /// OS child process handle.
    pub child: Child,
    /// Kernel end of the framed IPC channel connected to the child.
    pub channel: KernelChannel,
}

// SAFETY: Standard POSIX `dup2` and `fcntl` symbols from the C runtime on Unix targets.
#[allow(unsafe_code)]
unsafe extern "C" {
    fn dup2(oldfd: i32, newfd: i32) -> i32;
    fn fcntl(fd: i32, cmd: i32, arg: i32) -> i32;
}

const F_SETFD: i32 = 2;

/// Spawns `executable` with a fresh Unix socket pair inherited on [`INHERITED_IPC_FD`].
///
/// The child process MUST call [`apply_current_process_sandbox`] immediately at startup
/// before decoding any untrusted input.
///
/// # Errors
/// Returns [`SandboxError::Io`] if socket creation or process spawn fails.
pub fn spawn_sandboxed_child(
    executable: &Path,
    profile: SandboxProfile,
) -> Result<SandboxedChild, SandboxError> {
    let (kernel_stream, child_stream) = UnixStream::pair()?;
    let child_fd = child_stream.as_raw_fd();

    let mut cmd = Command::new(executable);
    cmd.env_clear()
        .env(INHERITED_IPC_ENV, INHERITED_IPC_FD.to_string())
        .env("AE_SANDBOX_PROFILE", profile_env_name(profile))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());

    // SAFETY: The closure runs in the forked child immediately before `exec` and performs
    // only async-signal-safe syscalls (`dup2` / `fcntl`) to bind `child_fd` onto
    // `INHERITED_IPC_FD` (`3`) without `FD_CLOEXEC`. `child_stream` stays alive until
    // after `cmd.spawn()` returns so `child_fd` remains valid across the fork.
    #[allow(unsafe_code)]
    unsafe {
        cmd.pre_exec(move || install_inherited_fd(child_fd));
    }

    let child = cmd.spawn()?;
    drop(child_stream);

    Ok(SandboxedChild {
        child,
        channel: KernelChannel::from_stream(kernel_stream),
    })
}

fn install_inherited_fd(child_fd: i32) -> io::Result<()> {
    if child_fd == INHERITED_IPC_FD {
        // SAFETY: `fcntl(F_SETFD, 0)` is async-signal-safe and clears `FD_CLOEXEC`
        // on the live socket descriptor inherited by the child.
        #[allow(unsafe_code)]
        let rc = unsafe { fcntl(child_fd, F_SETFD, 0) };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
        return Ok(());
    }

    // SAFETY: `dup2` is async-signal-safe and atomically duplicates `child_fd` onto
    // `INHERITED_IPC_FD` with `FD_CLOEXEC` cleared.
    #[allow(unsafe_code)]
    let rc = unsafe { dup2(child_fd, INHERITED_IPC_FD) };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Applies the kernel-enforced OS sandbox to the current process.
///
/// Must be called once at child startup before any untrusted input is read.
///
/// # Errors
/// Returns [`SandboxError::PolicyFailed`] if the OS kernel rejects the policy.
pub fn apply_current_process_sandbox(profile: SandboxProfile) -> Result<(), SandboxError> {
    os_sandbox::apply(profile)
}

/// Deny-by-default Seatbelt profile for every sandboxed child.
///
/// The only allow is `sysctl-read`. Filesystem, network, Mach lookup, and exec
/// stay denied. A later profile may remove that allow; it must not add one.
pub const STRICT_SEATBELT_PROFILE: &str = "\
(version 1)
(deny default)
(allow sysctl-read)
";

const fn profile_env_name(profile: SandboxProfile) -> &'static str {
    match profile {
        SandboxProfile::Renderer => "renderer",
        SandboxProfile::Decoder => "decoder",
        SandboxProfile::Network => "network",
        SandboxProfile::Storage => "storage",
        SandboxProfile::Gpu => "gpu",
        SandboxProfile::ExtensionHost => "extension-host",
    }
}

#[cfg(target_os = "macos")]
mod os_sandbox {
    use std::ffi::{CStr, CString, c_char};

    use super::{SandboxError, SandboxProfile};

    // SAFETY: macOS Seatbelt symbols provided by `libSystem.B.dylib` on every macOS host.
    #[allow(unsafe_code)]
    unsafe extern "C" {
        fn sandbox_init(profile: *const c_char, flags: u64, errorbuf: *mut *mut c_char) -> i32;
        fn sandbox_free_error(errorbuf: *mut c_char);
    }

    pub(super) fn apply(profile: SandboxProfile) -> Result<(), SandboxError> {
        // Every profile uses the same deny-by-default policy. Extension hosts,
        // decoders, and renderers do not get a looser allow set.
        let policy = match profile {
            SandboxProfile::Renderer
            | SandboxProfile::Decoder
            | SandboxProfile::Network
            | SandboxProfile::Storage
            | SandboxProfile::Gpu
            | SandboxProfile::ExtensionHost => super::STRICT_SEATBELT_PROFILE,
        };

        let c_policy = CString::new(policy)
            .map_err(|_| SandboxError::PolicyFailed("interior NUL in Seatbelt profile".into()))?;
        let mut error_buf: *mut c_char = std::ptr::null_mut();

        // SAFETY: `c_policy` is a valid NUL-terminated C string and `error_buf` is a
        // valid stack out-pointer accepted by `sandbox_init`.
        #[allow(unsafe_code)]
        let rc = unsafe { sandbox_init(c_policy.as_ptr(), 0, &raw mut error_buf) };

        if rc == 0 {
            return Ok(());
        }

        let message = if error_buf.is_null() {
            format!("sandbox_init returned {rc}")
        } else {
            // SAFETY: On non-zero return, `sandbox_init` populates `error_buf` with a
            // NUL-terminated heap string freed via `sandbox_free_error`.
            #[allow(unsafe_code)]
            let text = unsafe { CStr::from_ptr(error_buf) }
                .to_string_lossy()
                .into_owned();
            // SAFETY: `error_buf` was allocated by `sandbox_init` and is freed once.
            #[allow(unsafe_code)]
            unsafe {
                sandbox_free_error(error_buf);
            }
            text
        };

        Err(SandboxError::PolicyFailed(message))
    }
}

#[cfg(target_os = "linux")]
mod os_sandbox {
    use std::io;

    use super::{SandboxError, SandboxProfile};

    const PR_SET_NO_NEW_PRIVS: i32 = 38;

    // SAFETY: Standard Linux `prctl` syscall wrapper in libc.
    #[allow(unsafe_code)]
    unsafe extern "C" {
        fn prctl(option: i32, arg2: u64, arg3: u64, arg4: u64, arg5: u64) -> i32;
    }

    pub(super) fn apply(_profile: SandboxProfile) -> Result<(), SandboxError> {
        // SAFETY: `PR_SET_NO_NEW_PRIVS` with `(1, 0, 0, 0)` takes no pointers and irreversibly
        // prevents privilege elevation prior to seccomp-BPF / Landlock filter installation.
        #[allow(unsafe_code)]
        let rc = unsafe { prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) };
        if rc != 0 {
            return Err(SandboxError::PolicyFailed(format!(
                "prctl(PR_SET_NO_NEW_PRIVS) failed: {}",
                io::Error::last_os_error()
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::STRICT_SEATBELT_PROFILE;

    #[test]
    fn seatbelt_profile_is_deny_by_default() {
        let allows: Vec<_> = STRICT_SEATBELT_PROFILE
            .lines()
            .filter(|line| line.contains("(allow"))
            .collect();
        assert_eq!(allows, ["(allow sysctl-read)"]);
        assert!(STRICT_SEATBELT_PROFILE.contains("(deny default)"));
        assert!(!STRICT_SEATBELT_PROFILE.contains("file-read"));
        assert!(!STRICT_SEATBELT_PROFILE.contains("file-write"));
        assert!(!STRICT_SEATBELT_PROFILE.contains("network"));
        assert!(!STRICT_SEATBELT_PROFILE.contains("mach-lookup"));
        assert!(!STRICT_SEATBELT_PROFILE.contains("process-exec"));
    }
}
