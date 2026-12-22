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

/// Explicit CLI flag required to open `http://` or `https://` web content
/// on platforms where the OS kernel sandbox is not enforced yet (Linux until HOST-05).
pub const ALLOW_UNSANDBOXED_WEB_FLAG: &str = "--allow-unsandboxed-web";

/// Whether the OS kernel sandbox enforces filesystem and network isolation on this platform.
///
/// macOS applies a deny-by-default Seatbelt profile; Linux currently applies
/// `PR_SET_NO_NEW_PRIVS` only (namespaces, seccomp-BPF, and Landlock land in HOST-05).
#[must_use]
pub const fn is_sandbox_enforced() -> bool {
    cfg!(target_os = "macos")
}

/// Deny-by-default Seatbelt profile for every sandboxed child.
///
/// The allow list is exactly `sysctl-read`, `ipc-posix-shm*`, and `mach-lookup`;
/// filesystem, network, and process-exec remain denied. A later profile may
/// narrow that allow list; it must not widen it.
pub const STRICT_SEATBELT_PROFILE: &str = "\
(version 1)
(deny default)
(allow sysctl-read)
(allow ipc-posix-shm*)
(allow mach-lookup)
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

/// Linux sandbox policy staged per process profile (not yet enforced).
///
/// Only `PR_SET_NO_NEW_PRIVS` is applied today by [`apply_current_process_sandbox`]
/// (irreversible, no pointers). The restriction record below is staged for
/// HOST-05 (user, mount, network, and PID namespace isolation plus seccomp-BPF
/// and Landlock filesystem scope); none of those restrictions are enforced on
/// Linux yet. Profiles that broker a resource keep the host namespace for
/// exactly that resource and deny everything else.
///
/// Spec: Aux Engine SPEC §4 (OS sandboxes; Linux namespaces, seccomp-BPF,
/// Landlock; Wayland as the Linux display protocol).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeccompFilter {
    /// Tightest filter: no direct socket, display, or GPU syscalls.
    Strict,
    /// May open outbound sockets on behalf of the kernel network service.
    NetworkBroker,
    /// May submit GPU/display work through the brokered display socket.
    DisplayBroker,
}

/// Landlock filesystem scope staged for one sandboxed profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LandlockScope {
    /// No filesystem access beyond the inherited IPC descriptor.
    NoFilesystem,
    /// Read/write confined to the partition directories handed over IPC.
    PartitionReadWrite,
}

/// One Linux namespace kind a sandboxed profile is isolated in.
///
/// Profiles that broker a resource keep the host namespace for exactly
/// that resource (the network broker shares [`Namespace::Network`]) and
/// isolate everything else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Namespace {
    /// User namespace (`CLONE_NEWUSER`).
    User,
    /// Mount namespace (`CLONE_NEWNS`).
    Mount,
    /// Network namespace (`CLONE_NEWNET`); absent for the network broker.
    Network,
    /// PID namespace (`CLONE_NEWPID`).
    Pid,
}

/// The Linux restriction record staged for one [`SandboxProfile`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinuxRestrictions {
    /// Namespaces the profile is isolated in; all others stay shared.
    pub isolated_namespaces: &'static [Namespace],
    /// The seccomp-BPF filter staged after `PR_SET_NO_NEW_PRIVS`.
    pub seccomp: SeccompFilter,
    /// The Landlock filesystem scope staged after `PR_SET_NO_NEW_PRIVS`.
    pub landlock: LandlockScope,
    /// The profile may talk to the Wayland compositor socket.
    pub allow_wayland_display: bool,
}

/// Every namespace: full isolation for renderers, decoders, storage, GPU,
/// and extension hosts.
const ALL_NAMESPACES: &[Namespace] = &[
    Namespace::User,
    Namespace::Mount,
    Namespace::Network,
    Namespace::Pid,
];

/// Every namespace except the network one: the network broker keeps host
/// sockets and isolates the rest.
const NONET_NAMESPACES: &[Namespace] = &[Namespace::User, Namespace::Mount, Namespace::Pid];

/// Returns the Linux restriction record staged for `profile`.
///
/// Only the network broker keeps the host network namespace, only the GPU
/// process may reach the Wayland compositor socket, and only the storage
/// process gets a filesystem scope (its partition directories). Every other
/// profile is fully namespaced with a strict seccomp filter and no
/// filesystem.
#[must_use]
pub const fn linux_restrictions(profile: SandboxProfile) -> LinuxRestrictions {
    match profile {
        SandboxProfile::Renderer | SandboxProfile::Decoder | SandboxProfile::ExtensionHost => {
            LinuxRestrictions {
                isolated_namespaces: ALL_NAMESPACES,
                seccomp: SeccompFilter::Strict,
                landlock: LandlockScope::NoFilesystem,
                allow_wayland_display: false,
            }
        }
        SandboxProfile::Network => LinuxRestrictions {
            isolated_namespaces: NONET_NAMESPACES,
            seccomp: SeccompFilter::NetworkBroker,
            landlock: LandlockScope::NoFilesystem,
            allow_wayland_display: false,
        },
        SandboxProfile::Storage => LinuxRestrictions {
            isolated_namespaces: ALL_NAMESPACES,
            seccomp: SeccompFilter::Strict,
            landlock: LandlockScope::PartitionReadWrite,
            allow_wayland_display: false,
        },
        SandboxProfile::Gpu => LinuxRestrictions {
            isolated_namespaces: ALL_NAMESPACES,
            seccomp: SeccompFilter::DisplayBroker,
            landlock: LandlockScope::NoFilesystem,
            allow_wayland_display: true,
        },
    }
}

/// The display server the current session offers to embedders.
///
/// Linux embeds through Wayland (`WAYLAND_DISPLAY`); X11 (`DISPLAY` without
/// Wayland) is reported so the shell can refuse it loudly instead of
/// silently mispainting. macOS uses its native layer path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DisplayServer {
    /// macOS native compositing (`CALayer`/`IOSurface` host surface).
    MacOS,
    /// Wayland compositor socket name from `WAYLAND_DISPLAY`, if present.
    Wayland {
        /// Socket name from `WAYLAND_DISPLAY` (`None` means the default).
        socket: Option<String>,
    },
    /// X11 only (no Wayland socket); the shell must not paint here silently.
    X11,
    /// No display server; headed shells fall back to headless rendering.
    Headless,
}

/// Reports the display server the current session offers.
///
/// Reads `WAYLAND_DISPLAY` and `DISPLAY` only; it never contacts a socket.
#[must_use]
pub fn display_server() -> DisplayServer {
    #[cfg(target_os = "macos")]
    {
        DisplayServer::MacOS
    }
    #[cfg(not(target_os = "macos"))]
    {
        let wayland = std::env::var("WAYLAND_DISPLAY")
            .ok()
            .filter(|value| !value.is_empty());
        if std::env::var("WAYLAND_SOCKET").is_ok_and(|value| !value.is_empty()) || wayland.is_some()
        {
            return DisplayServer::Wayland { socket: wayland };
        }
        let x11 = std::env::var("DISPLAY")
            .ok()
            .filter(|value| !value.is_empty());
        if x11.is_some() {
            return DisplayServer::X11;
        }
        DisplayServer::Headless
    }
}

/// Candidate Wayland socket paths for `wayland_display` under `runtime_dir`.
///
/// Pure helper behind [`wayland_socket_candidates`]: `XDG_RUNTIME_DIR` layouts
/// put the compositor socket directly under the runtime directory.
#[must_use]
pub fn wayland_candidates_from(
    wayland_display: Option<&str>,
    runtime_dir: Option<&str>,
) -> Vec<std::path::PathBuf> {
    let display = wayland_display
        .filter(|value| !value.is_empty())
        .unwrap_or("wayland-0");
    if display.starts_with('/') {
        return vec![std::path::PathBuf::from(display)];
    }
    runtime_dir
        .filter(|dir| !dir.is_empty())
        .map(|dir| std::path::PathBuf::from(dir).join(display))
        .into_iter()
        .collect()
}

/// Candidate Wayland socket paths from the live process environment.
///
/// Reads `WAYLAND_DISPLAY` and `XDG_RUNTIME_DIR` only; it never contacts a
/// socket. Empty when no runtime directory is set and the display is not an
/// absolute path.
#[must_use]
pub fn wayland_socket_candidates() -> Vec<std::path::PathBuf> {
    let display = std::env::var("WAYLAND_DISPLAY").ok();
    let runtime = std::env::var("XDG_RUNTIME_DIR").ok();
    wayland_candidates_from(display.as_deref(), runtime.as_deref())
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
        // Deny-by-default stays the first rule; the allow list is exactly the
        // three named capabilities: `sysctl` reads, the POSIX shm namespace the
        // sealed frame ring needs, and the Mach lookups that shm and the IPC
        // channel resolve through.
        assert_eq!(
            allows,
            [
                "(allow sysctl-read)",
                "(allow ipc-posix-shm*)",
                "(allow mach-lookup)"
            ]
        );
        assert!(STRICT_SEATBELT_PROFILE.contains("(deny default)"));
        assert!(!STRICT_SEATBELT_PROFILE.contains("file-read"));
        assert!(!STRICT_SEATBELT_PROFILE.contains("file-write"));
        assert!(!STRICT_SEATBELT_PROFILE.contains("network"));
        assert!(!STRICT_SEATBELT_PROFILE.contains("process-exec"));
    }

    #[test]
    fn renderer_is_fully_namespaced_with_strict_seccomp() {
        let restrictions = super::linux_restrictions(super::SandboxProfile::Renderer);
        assert_eq!(
            restrictions.isolated_namespaces,
            super::ALL_NAMESPACES,
            "renderer must isolate every namespace"
        );
        assert!(
            restrictions
                .isolated_namespaces
                .contains(&super::Namespace::Network)
        );
        assert_eq!(restrictions.seccomp, super::SeccompFilter::Strict);
        assert_eq!(restrictions.landlock, super::LandlockScope::NoFilesystem);
        assert!(!restrictions.allow_wayland_display);
    }

    #[test]
    fn only_the_network_broker_keeps_host_network() {
        for profile in [
            super::SandboxProfile::Renderer,
            super::SandboxProfile::Decoder,
            super::SandboxProfile::Storage,
            super::SandboxProfile::Gpu,
            super::SandboxProfile::ExtensionHost,
        ] {
            assert!(
                super::linux_restrictions(profile)
                    .isolated_namespaces
                    .contains(&super::Namespace::Network),
                "{profile:?} must not keep host network"
            );
        }
        let network = super::linux_restrictions(super::SandboxProfile::Network);
        assert!(
            !network
                .isolated_namespaces
                .contains(&super::Namespace::Network)
        );
        assert_eq!(
            network.isolated_namespaces,
            super::NONET_NAMESPACES,
            "network broker isolates everything but the network"
        );
        assert_eq!(network.seccomp, super::SeccompFilter::NetworkBroker);
        assert!(!network.allow_wayland_display);
    }

    #[test]
    fn only_gpu_and_storage_get_display_or_filesystem() {
        let gpu = super::linux_restrictions(super::SandboxProfile::Gpu);
        assert!(gpu.allow_wayland_display);
        assert_eq!(gpu.seccomp, super::SeccompFilter::DisplayBroker);
        let storage = super::linux_restrictions(super::SandboxProfile::Storage);
        assert_eq!(storage.landlock, super::LandlockScope::PartitionReadWrite);
        assert!(!storage.allow_wayland_display);
        for profile in [
            super::SandboxProfile::Renderer,
            super::SandboxProfile::Decoder,
            super::SandboxProfile::Network,
            super::SandboxProfile::ExtensionHost,
        ] {
            let restrictions = super::linux_restrictions(profile);
            assert!(!restrictions.allow_wayland_display, "{profile:?}");
            assert_eq!(
                restrictions.landlock,
                super::LandlockScope::NoFilesystem,
                "{profile:?}"
            );
        }
    }

    #[test]
    fn wayland_candidates_follow_the_runtime_dir_layout() {
        let candidates = super::wayland_candidates_from(Some("wayland-1"), Some("/run/user/1000"));
        assert_eq!(
            candidates,
            vec![std::path::PathBuf::from("/run/user/1000/wayland-1")]
        );
        let absolute =
            super::wayland_candidates_from(Some("/tmp/wayland-0"), Some("/run/user/1000"));
        assert_eq!(absolute, vec![std::path::PathBuf::from("/tmp/wayland-0")]);
        let fallback = super::wayland_candidates_from(None, Some("/run/user/1000"));
        assert_eq!(
            fallback,
            vec![std::path::PathBuf::from("/run/user/1000/wayland-0")]
        );
        assert!(
            super::wayland_candidates_from(None, None).is_empty(),
            "no runtime dir means no candidates"
        );
    }

    #[test]
    fn display_server_report_never_panics() {
        let _ = super::display_server();
        let _ = super::wayland_socket_candidates();
    }

    #[test]
    fn platform_sandbox_enforcement_matches_current_backend() {
        assert_eq!(super::is_sandbox_enforced(), cfg!(target_os = "macos"));
    }
}
