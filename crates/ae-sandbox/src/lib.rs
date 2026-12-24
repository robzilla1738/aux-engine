//! Per-OS kernel sandbox profiles and sandboxed child-process launcher.
//!
//! Tier 1 crate: contains minimal audited FFI calls to apply OS sandboxes
//! (macOS Seatbelt `sandbox_init`, Linux `prctl(PR_SET_NO_NEW_PRIVS)`) and
//! inherit the kernel IPC socket descriptor into spawned child processes.

pub mod linux;
pub mod macos;
mod profile_policy;

use std::fmt;
use std::io;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

/// Validates a Seatbelt profile text against baseline hardening rules.
///
/// # Errors
/// Returns a diagnostic describing the first violated rule.
pub fn validate_seatbelt_profile(name: &str, content: &str) -> Result<(), String> {
    profile_policy::validate_seatbelt_profile(name, content)
}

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

/// Optional per-role scoped runtime configuration passed when applying a sandbox.
///
/// Only [`SandboxProfile::Network`] (cache folder) and [`SandboxProfile::Storage`]
/// (profile folder) permit `allowed_rw_dir`; passing one for any other role fails closed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SandboxScope {
    /// Absolute directory granted read/write access for `Network` or `Storage` only.
    pub allowed_rw_dir: Option<std::path::PathBuf>,
}

/// Handle to a spawned sandboxed child process and its kernel-side IPC channel.
#[derive(Debug)]
pub struct SandboxedChild {
    /// OS child process handle.
    pub child: Child,
    /// Kernel end of the framed IPC channel connected to the child.
    pub channel: KernelChannel,
}

/// Default bound for [`SandboxedChild::terminate`]: a worker whose
/// supervisor died is reparented and killed by the kernel within
/// milliseconds, so five seconds only guards against a wedged host.
pub const CHILD_EXIT_DEADLINE: Duration = Duration::from_secs(5);

impl SandboxedChild {
    /// Kills the child, reaps it, and then waits — bounded by `deadline` —
    /// until the kernel-side IPC socket reports end of file.
    ///
    /// On platforms where the spawned process supervises the real worker in
    /// a child PID namespace, reaping the direct child alone does not say
    /// the worker is gone: the worker exits a moment later. The socket only
    /// reaches end of file once every process holding the worker end has
    /// exited, so a `true` return proves a replacement child cannot overlap
    /// the old worker (for storage, that two processes never hold the same
    /// profile directory). `false` means the deadline passed first; callers
    /// that need the guarantee must not spawn a successor in that case.
    #[must_use = "a false return means the old worker may still be running"]
    pub fn terminate(&mut self, deadline: Duration) -> bool {
        terminate_child(&mut self.child, &mut self.channel, deadline)
    }
}

/// [`SandboxedChild::terminate`] for call sites that hold the OS child and
/// the kernel channel as separate fields.
#[must_use = "a false return means the old worker may still be running"]
pub fn terminate_child(child: &mut Child, channel: &mut KernelChannel, deadline: Duration) -> bool {
    let _ = child.kill();
    let _ = child.wait();
    channel.wait_peer_closed(deadline)
}

// SAFETY: Standard POSIX, macOS Seatbelt/Mach/SHM, and Linux `prctl` symbols
// provided by the platform C runtime. Every call site below upholds the
// symbol's preconditions and checks return values.
#[allow(unsafe_code)]
unsafe extern "C" {
    fn dup2(oldfd: i32, newfd: i32) -> i32;
    fn fcntl(fd: i32, cmd: i32, arg: i32) -> i32;
    fn fork() -> i32;
    fn _exit(status: i32) -> !;
    fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
    #[cfg(target_os = "macos")]
    fn sandbox_init(
        profile: *const std::ffi::c_char,
        flags: u64,
        errorbuf: *mut *mut std::ffi::c_char,
    ) -> i32;
    #[cfg(target_os = "macos")]
    fn sandbox_free_error(errorbuf: *mut std::ffi::c_char);
    #[cfg(target_os = "macos")]
    fn bootstrap_look_up(bp: u32, service_name: *const std::ffi::c_char, sp: *mut u32) -> i32;
    #[cfg(target_os = "macos")]
    static bootstrap_port: u32;
    #[cfg(target_os = "macos")]
    fn mach_port_deallocate(task: u32, name: u32) -> i32;
    #[cfg(target_os = "macos")]
    static mach_task_self_: u32;
    #[cfg(target_os = "macos")]
    fn shm_open(name: *const std::ffi::c_char, flags: i32, ...) -> i32;
    #[cfg(target_os = "macos")]
    fn shm_unlink(name: *const std::ffi::c_char) -> i32;
    #[cfg(target_os = "macos")]
    fn close(fd: i32) -> i32;
    #[cfg(target_os = "macos")]
    safe fn getppid() -> i32;
    #[cfg(target_os = "macos")]
    fn ptrace(request: i32, pid: i32, addr: *mut std::ffi::c_char, data: i32) -> i32;
    #[cfg(target_os = "macos")]
    fn mmap(
        addr: *mut std::ffi::c_void,
        len: usize,
        prot: i32,
        flags: i32,
        fd: i32,
        offset: i64,
    ) -> *mut std::ffi::c_void;
}

pub(crate) fn raw_fork() -> i32 {
    // SAFETY: `fork()` takes no pointers; callers handle child (`0`), parent (`> 0`), and error (`< 0`).
    #[allow(unsafe_code)]
    unsafe {
        fork()
    }
}

pub(crate) fn raw_exit(status: i32) -> ! {
    // SAFETY: `_exit` is async-signal-safe and immediately terminates the calling process.
    #[allow(unsafe_code)]
    unsafe {
        _exit(status)
    }
}

pub(crate) fn raw_waitpid(pid: i32, status: &mut i32) -> i32 {
    // SAFETY: `status` is a valid exclusive mutable stack integer for the duration of `waitpid`.
    #[allow(unsafe_code)]
    unsafe {
        waitpid(pid, status, 0)
    }
}

const F_SETFD: i32 = 2;

/// Environment variable carrying the optional scoped read/write directory for
/// `Storage` or `Network` child processes.
pub const SANDBOX_RW_DIR_ENV: &str = "AE_SANDBOX_RW_DIR";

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
    spawn_sandboxed_child_with_scope(executable, profile, &SandboxScope::default(), &[])
}

/// Spawns `executable` for `profile` with an explicit [`SandboxScope`] and
/// optional allowlisted environment pairs passed before sandbox lockdown.
///
/// # Errors
/// Returns [`SandboxError::PolicyFailed`] if `scope` is disallowed for `profile`,
/// or [`SandboxError::Io`] if socket creation or process spawn fails.
pub fn spawn_sandboxed_child_with_scope(
    executable: &Path,
    profile: SandboxProfile,
    scope: &SandboxScope,
    extra_env: &[(&str, &str)],
) -> Result<SandboxedChild, SandboxError> {
    let allows_dir = matches!(profile, SandboxProfile::Network | SandboxProfile::Storage);
    if let Some(dir) = scope.allowed_rw_dir.as_deref() {
        if !allows_dir {
            return Err(SandboxError::PolicyFailed(format!(
                "{profile:?} role does not permit a scoped filesystem directory"
            )));
        }
        validate_scoped_rw_dir(dir)?;
    }
    validate_extra_env(extra_env)?;
    let (kernel_stream, child_stream) = UnixStream::pair()?;
    let child_fd = child_stream.as_raw_fd();

    let mut cmd = Command::new(executable);
    cmd.env_clear()
        .env(INHERITED_IPC_ENV, INHERITED_IPC_FD.to_string())
        .env("AE_SANDBOX_PROFILE", profile_env_name(profile))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    if let Some(dir) = scope.allowed_rw_dir.as_deref() {
        cmd.env(SANDBOX_RW_DIR_ENV, dir);
    }
    for (key, value) in extra_env {
        cmd.env(key, value);
    }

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

fn validate_scoped_rw_dir(dir: &Path) -> Result<(), SandboxError> {
    if !dir.is_absolute() {
        return Err(SandboxError::PolicyFailed(
            "scoped directory must be an absolute path".to_owned(),
        ));
    }
    if let Some(home) = std::env::var_os("HOME") {
        let home_path = Path::new(&home);
        let canon_home =
            std::fs::canonicalize(home_path).unwrap_or_else(|_| home_path.to_path_buf());
        let canon_dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
        if home_path.starts_with(dir) || canon_home.starts_with(&canon_dir) {
            return Err(SandboxError::PolicyFailed(
                "scoped directory must not be `$HOME` or an ancestor of `$HOME`".to_owned(),
            ));
        }
    }
    Ok(())
}

fn validate_extra_env(extra_env: &[(&str, &str)]) -> Result<(), SandboxError> {
    for (key, _) in extra_env {
        let reserved = matches!(
            *key,
            INHERITED_IPC_ENV
                | "AE_SANDBOX_PROFILE"
                | SANDBOX_RW_DIR_ENV
                | "LD_PRELOAD"
                | "DYLD_INSERT_LIBRARIES"
        );
        if reserved || key.is_empty() || key.contains('=') || key.contains('\0') {
            return Err(SandboxError::PolicyFailed(format!(
                "extra_env key is reserved or invalid: {key:?}"
            )));
        }
    }
    Ok(())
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
    apply_current_process_sandbox_with_scope(profile, &SandboxScope::default())
}

/// Applies the kernel-enforced OS sandbox for `profile` with an optional [`SandboxScope`].
///
/// # Errors
/// Returns [`SandboxError::PolicyFailed`] if `scope` is disallowed for `profile`
/// or the OS kernel rejects the policy.
pub fn apply_current_process_sandbox_with_scope(
    profile: SandboxProfile,
    scope: &SandboxScope,
) -> Result<(), SandboxError> {
    os_sandbox::apply_with_scope(profile, scope)
}

/// Deny-by-default Seatbelt profile for renderer child processes.
///
/// Permits `sysctl-read` only. Filesystem, network, process exec, POSIX shared
/// memory, and Mach service lookups stay denied.
pub const RENDERER_SEATBELT_PROFILE: &str = include_str!("../profiles/renderer.sb");

/// Deny-by-default Seatbelt profile for decoder child processes.
pub const DECODER_SEATBELT_PROFILE: &str = include_str!("../profiles/decoder.sb");

/// Deny-by-default Seatbelt profile for the network child role.
///
/// Currently permits `sysctl-read` only until the network child process is wired
/// and its exact rules are traced.
pub const NETWORK_SEATBELT_PROFILE: &str = include_str!("../profiles/network.sb");

/// Deny-by-default Seatbelt profile for the storage child role.
///
/// Currently permits `sysctl-read` only until the storage child process is wired
/// and its exact partition scope is traced.
pub const STORAGE_SEATBELT_PROFILE: &str = include_str!("../profiles/storage.sb");

/// Deny-by-default Seatbelt profile for the GPU child role.
///
/// Currently permits `sysctl-read` only until the GPU child process is wired and
/// its exact named Mach services are traced.
pub const GPU_SEATBELT_PROFILE: &str = include_str!("../profiles/gpu.sb");

/// Deny-by-default Seatbelt profile for extension-host child processes.
pub const EXTENSION_HOST_SEATBELT_PROFILE: &str = include_str!("../profiles/extension-host.sb");

/// Strictest baseline Seatbelt profile (alias of [`RENDERER_SEATBELT_PROFILE`]).
pub const STRICT_SEATBELT_PROFILE: &str = RENDERER_SEATBELT_PROFILE;

/// Returns the macOS Seatbelt profile text for `profile`.
#[must_use]
pub const fn seatbelt_profile(profile: SandboxProfile) -> &'static str {
    match profile {
        SandboxProfile::Renderer => RENDERER_SEATBELT_PROFILE,
        SandboxProfile::Decoder => DECODER_SEATBELT_PROFILE,
        SandboxProfile::Network => NETWORK_SEATBELT_PROFILE,
        SandboxProfile::Storage => STORAGE_SEATBELT_PROFILE,
        SandboxProfile::Gpu => GPU_SEATBELT_PROFILE,
        SandboxProfile::ExtensionHost => EXTENSION_HOST_SEATBELT_PROFILE,
    }
}

/// System Mach services that sandboxed child processes must not be able to look up.
#[cfg(target_os = "macos")]
const FORBIDDEN_MACH_SERVICES: &[&str] = &[
    "com.apple.windowserver.active",
    "com.apple.pasteboard.1",
    "com.apple.coreservices.launchservicesd",
    "com.apple.SecurityServer",
    "com.apple.distributed_notifications@Uv3",
    "com.apple.audio.coreaudiod",
];

/// Outcome of active runtime checks verifying OS isolation is enforced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxSelfTest {
    /// Labels of checks that were not enforced (`"file-read"`, `"file-write"`,
    /// `"network"` or `"network-bind"`, `"fork"`, `"exec"`, and on macOS
    /// `"trace"`, `"mach-lookup"`, `"posix-shm"`, and `"dynamic-code"` for `Decoder`).
    pub failed_checks: Vec<&'static str>,
}

impl SandboxSelfTest {
    /// Returns `true` only when every applicable isolation check passed.
    #[must_use]
    pub fn is_enforced(&self) -> bool {
        self.failed_checks.is_empty()
    }
}

/// Actively probes the current process using the strictest (`Renderer`) checks.
#[must_use]
pub fn run_sandbox_self_test() -> SandboxSelfTest {
    run_sandbox_self_test_for(SandboxProfile::Renderer, &SandboxScope::default())
}

/// Actively probes the current process against the forbidden operations of `profile`.
///
/// Every check passes only when the kernel actively denies the operation.
#[must_use]
pub fn run_sandbox_self_test_for(profile: SandboxProfile, scope: &SandboxScope) -> SandboxSelfTest {
    let mut failed_checks = Vec::new();

    let hosts_denied = matches!(
        std::fs::read("/etc/hosts"),
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied
    );
    let home_denied = std::env::var_os("HOME").is_none_or(|home| {
        if scope
            .allowed_rw_dir
            .as_ref()
            .is_some_and(|dir| Path::new(&home).starts_with(dir))
        {
            return true;
        }
        matches!(
            std::fs::read_dir(home),
            Err(err) if err.kind() == io::ErrorKind::PermissionDenied
        )
    });
    if !(hosts_denied && home_denied) {
        failed_checks.push("file-read");
    }

    let write_root = if cfg!(target_os = "macos") {
        "/private/tmp"
    } else {
        "/tmp"
    };
    let write_probe = Path::new(write_root).join(format!("ae-sb-write-{}", std::process::id()));
    let write_denied = match std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&write_probe)
    {
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied => true,
        Ok(_) => {
            let _ = std::fs::remove_file(&write_probe);
            false
        }
        Err(_) => false,
    };
    if !write_denied {
        failed_checks.push("file-write");
    }

    let loopback = SocketAddr::from(([127, 0, 0, 1], 0));
    let bind_denied = matches!(
        TcpListener::bind(loopback),
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied
    );
    if profile == SandboxProfile::Network {
        if !bind_denied {
            failed_checks.push("network-bind");
        }
    } else {
        let target = SocketAddr::from(([127, 0, 0, 1], 1));
        let connect_denied = matches!(
            TcpStream::connect_timeout(&target, Duration::from_millis(20)),
            Err(err) if err.kind() == io::ErrorKind::PermissionDenied
        );
        if !(bind_denied && connect_denied) {
            failed_checks.push("network");
        }
    }

    let fork_blocked = check_fork_blocked();
    if !fork_blocked {
        failed_checks.push("fork");
    }

    if !exec_was_denied(&Command::new("/bin/sh").args(["-c", "exit 0"]).status()) {
        failed_checks.push("exec");
    }

    if !os_sandbox::check_ptrace_blocked(fork_blocked) {
        failed_checks.push("trace");
    }

    if profile == SandboxProfile::Decoder && !os_sandbox::check_dynamic_code_blocked(fork_blocked) {
        failed_checks.push("dynamic-code");
    }

    if !os_sandbox::check_mach_lookup_blocked() {
        failed_checks.push("mach-lookup");
    }

    if !os_sandbox::check_posix_shm_blocked() {
        failed_checks.push("posix-shm");
    }

    os_sandbox::check_platform_probes(&mut failed_checks);

    SandboxSelfTest { failed_checks }
}

/// Whether starting `/bin/sh` was refused, so that no program ran.
///
/// macOS 26 answers `EPERM`. Under a profile without file access macOS 15
/// refuses the path lookup first and answers `ENOENT`, although `/bin/sh` is
/// on its sealed system volume and always there.
fn exec_was_denied(started: &io::Result<std::process::ExitStatus>) -> bool {
    started.as_ref().is_err_and(|error| {
        error.kind() == io::ErrorKind::PermissionDenied
            || (cfg!(target_os = "macos") && error.kind() == io::ErrorKind::NotFound)
    })
}

fn check_fork_blocked() -> bool {
    let pid = raw_fork();
    if pid == 0 {
        raw_exit(0);
    }
    if pid > 0 {
        let mut status = 0_i32;
        let _ = raw_waitpid(pid, &mut status);
    }
    pid < 0 && io::Error::last_os_error().kind() == io::ErrorKind::PermissionDenied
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
    use std::io;

    use super::{
        FORBIDDEN_MACH_SERVICES, SandboxError, SandboxProfile, SandboxScope, bootstrap_look_up,
        bootstrap_port, close, getppid, mach_port_deallocate, mach_task_self_, macos, mmap, ptrace,
        sandbox_free_error, sandbox_init, shm_open, shm_unlink,
    };

    const O_RDWR: i32 = 0x0002;
    const O_CREAT: i32 = 0x0200;
    const O_EXCL: i32 = 0x0800;
    const PT_ATTACHEXC: i32 = 14;
    const PROT_RWX: i32 = 0x01 | 0x02 | 0x04;
    const MAP_PRIVATE_ANON_JIT: i32 = 0x0002 | 0x1000 | 0x0800;

    pub(super) fn apply_with_scope(
        profile: SandboxProfile,
        scope: &SandboxScope,
    ) -> Result<(), SandboxError> {
        let policy = macos::render_role_profile(profile, scope)?;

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
            // NUL-terminated heap string freed once via `sandbox_free_error`.
            #[allow(unsafe_code, clippy::multiple_unsafe_ops_per_block)]
            unsafe {
                let text = CStr::from_ptr(error_buf).to_string_lossy().into_owned();
                sandbox_free_error(error_buf);
                text
            }
        };

        Err(SandboxError::PolicyFailed(message))
    }

    pub(super) fn check_mach_lookup_blocked() -> bool {
        let mut all_denied = true;
        for service in FORBIDDEN_MACH_SERVICES {
            let Ok(c_service) = CString::new(*service) else {
                return false;
            };
            let mut port = 0_u32;
            // SAFETY: `c_service` is a valid NUL-terminated C string, `port` is a live
            // stack out-pointer, and any returned send right is deallocated immediately.
            #[allow(unsafe_code, clippy::multiple_unsafe_ops_per_block)]
            let allowed = unsafe {
                let kr = bootstrap_look_up(bootstrap_port, c_service.as_ptr(), &raw mut port);
                if kr == 0 && port != 0 {
                    let _ = mach_port_deallocate(mach_task_self_, port);
                    true
                } else {
                    false
                }
            };
            if allowed {
                all_denied = false;
            }
        }
        all_denied
    }

    pub(super) fn check_posix_shm_blocked() -> bool {
        let Ok(c_name) = CString::new(format!("/ae-sb-chk-{}", std::process::id())) else {
            return false;
        };
        // SAFETY: `c_name` is a valid NUL-terminated POSIX shm name; `shm_open` is
        // variadic so the mode is promoted to `i32`. If the call unexpectedly succeeds,
        // the object is immediately unlinked and closed.
        #[allow(unsafe_code, clippy::multiple_unsafe_ops_per_block)]
        let fd = unsafe {
            let fd = shm_open(c_name.as_ptr(), O_RDWR | O_CREAT | O_EXCL, 0o600_i32);
            if fd >= 0 {
                let _ = shm_unlink(c_name.as_ptr());
                let _ = close(fd);
            }
            fd
        };
        fd < 0 && io::Error::last_os_error().kind() == io::ErrorKind::PermissionDenied
    }

    pub(super) fn check_ptrace_blocked(fork_blocked: bool) -> bool {
        if !fork_blocked {
            // Avoid attaching to the parent process (e.g. test runner) when unsandboxed.
            return false;
        }
        // SAFETY: `getppid()` is infallible and `ptrace(PT_ATTACHEXC, ppid, null, 0)` passes no
        // dereferenced pointers. `fork_blocked` guarantees we are running inside a sandbox where
        // the kernel denies tracing; any unexpected success fails the self-test and kills the child.
        #[allow(unsafe_code)]
        let rc = unsafe { ptrace(PT_ATTACHEXC, getppid(), std::ptr::null_mut(), 0) };
        rc < 0 && io::Error::last_os_error().kind() == io::ErrorKind::PermissionDenied
    }

    pub(super) fn check_dynamic_code_blocked(fork_blocked: bool) -> bool {
        if !fork_blocked {
            return false;
        }
        // SAFETY: Anonymous `mmap` with `fd = -1` takes no dereferenced pointers. On a `Decoder`
        // enforcing `(deny dynamic-code-generation)` macOS returns `MAP_FAILED`; if it ever
        // succeeded, the caller immediately fails closed and exits without using the mapping.
        #[allow(unsafe_code)]
        let ptr = unsafe {
            mmap(
                std::ptr::null_mut(),
                4096,
                PROT_RWX,
                MAP_PRIVATE_ANON_JIT,
                -1,
                0,
            )
        };
        ptr.addr() == usize::MAX
            && matches!(
                io::Error::last_os_error().kind(),
                io::ErrorKind::PermissionDenied | io::ErrorKind::InvalidInput
            )
    }

    pub(super) const fn check_platform_probes(_failed_checks: &mut Vec<&'static str>) {}
}

#[cfg(target_os = "linux")]
mod os_sandbox {
    use super::{SandboxError, SandboxProfile, SandboxScope, linux};

    pub(super) fn apply_with_scope(
        profile: SandboxProfile,
        scope: &SandboxScope,
    ) -> Result<(), SandboxError> {
        linux::apply(profile, scope)
    }

    pub(super) fn check_ptrace_blocked(_fork_blocked: bool) -> bool {
        linux::check_ptrace_blocked()
    }

    pub(super) fn check_dynamic_code_blocked(_fork_blocked: bool) -> bool {
        linux::check_mprotect_exec_blocked()
    }

    pub(super) const fn check_mach_lookup_blocked() -> bool {
        true
    }

    pub(super) const fn check_posix_shm_blocked() -> bool {
        true
    }

    pub(super) fn check_platform_probes(failed_checks: &mut Vec<&'static str>) {
        if !linux::check_mprotect_exec_blocked() {
            failed_checks.push("mprotect-exec");
        }
        if !linux::check_parent_death_signal_locked() {
            failed_checks.push("parent-death-signal");
        }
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

/// Returns the current Linux sandbox enforcement status (`None` off Linux or before `apply`).
#[must_use]
pub fn linux_sandbox_status() -> Option<linux::status::LinuxSandboxStatus> {
    #[cfg(target_os = "linux")]
    {
        linux::current_status()
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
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
    /// IPC namespace (`CLONE_NEWIPC`).
    Ipc,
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
    Namespace::Ipc,
];

/// Every namespace except the network one: the network broker keeps host
/// sockets and isolates the rest.
const NONET_NAMESPACES: &[Namespace] = &[
    Namespace::User,
    Namespace::Mount,
    Namespace::Pid,
    Namespace::Ipc,
];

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
    use super::{
        STRICT_SEATBELT_PROFILE, SandboxProfile, SandboxScope, macos, seatbelt_profile,
        validate_seatbelt_profile,
    };

    #[test]
    fn an_exec_counts_as_denied_only_when_no_program_ran() {
        use std::io;
        let refused = |kind| Err(io::Error::from(kind));
        assert!(super::exec_was_denied(&refused(
            io::ErrorKind::PermissionDenied
        )));
        assert_eq!(
            super::exec_was_denied(&refused(io::ErrorKind::NotFound)),
            cfg!(target_os = "macos")
        );
        assert!(!super::exec_was_denied(&refused(io::ErrorKind::WouldBlock)));
        for script in ["exit 0", "exit 1"] {
            let ran = std::process::Command::new("/bin/sh")
                .args(["-c", script])
                .status();
            assert!(!super::exec_was_denied(&ran), "{script}");
        }
    }

    #[test]
    fn seatbelt_profiles_are_strict_deny_by_default() {
        for profile in [
            SandboxProfile::Renderer,
            SandboxProfile::Decoder,
            SandboxProfile::Network,
            SandboxProfile::Storage,
            SandboxProfile::Gpu,
            SandboxProfile::ExtensionHost,
        ] {
            let text = seatbelt_profile(profile);
            assert!(
                validate_seatbelt_profile(&format!("{profile:?}"), text).is_ok(),
                "{profile:?} failed validation"
            );
            let code: String = text
                .lines()
                .filter(|line| !line.trim_start().starts_with(';'))
                .collect::<Vec<_>>()
                .join("\n");
            let allows: Vec<_> = code
                .lines()
                .filter(|line| line.contains("(allow"))
                .collect();
            match profile {
                SandboxProfile::Renderer
                | SandboxProfile::Storage
                | SandboxProfile::ExtensionHost => {
                    assert_eq!(allows, ["(allow sysctl-read)"], "{profile:?}");
                    assert!(!code.contains("file-read"), "{profile:?}");
                    assert!(!code.contains("file-write"), "{profile:?}");
                    assert!(!code.contains("network"), "{profile:?}");
                    assert!(!code.contains("iokit-open"), "{profile:?}");
                }
                SandboxProfile::Decoder => {
                    assert_eq!(allows, ["(allow sysctl-read)"], "{profile:?}");
                    assert!(code.contains("(deny dynamic-code-generation)"));
                    assert!(!code.contains("file-read"), "{profile:?}");
                    assert!(!code.contains("network"), "{profile:?}");
                    assert!(!code.contains("iokit-open"), "{profile:?}");
                }
                SandboxProfile::Network => {
                    assert_eq!(
                        allows,
                        [
                            "(allow sysctl-read)",
                            "(allow network-outbound (remote ip))",
                            "(allow network-outbound (literal \"/var/run/mDNSResponder\"))",
                        ]
                    );
                    assert!(!code.contains("network-inbound"));
                    assert!(!code.contains("network-bind"));
                    assert!(!code.contains("file-read"));
                    assert!(!code.contains("file-write"));
                }
                SandboxProfile::Gpu => {
                    assert_eq!(allows.len(), 5, "{allows:?}");
                    assert!(code.contains("(allow iokit-open"));
                    assert!(code.contains("(allow iokit-get-properties)"));
                    assert!(code.contains("(allow file-read-metadata)"));
                    assert!(
                        code.contains("(subpath \"/System/Library/Frameworks/Metal.framework\")")
                    );
                    assert!(code.contains("(subpath \"/System/Library/Extensions\")"));
                    assert!(!code.contains("file-write"));
                    assert!(!code.contains("network"));
                }
            }
            assert!(!code.contains("process-exec"), "{profile:?}");
            assert!(!code.contains("process-fork"), "{profile:?}");
            assert!(!code.contains("ipc-posix-shm"), "{profile:?}");
            assert!(!code.contains("mach-lookup"), "{profile:?}");
        }
        assert_eq!(
            STRICT_SEATBELT_PROFILE,
            seatbelt_profile(SandboxProfile::Renderer)
        );
        let counts = macos::allowlist_counts();
        assert_eq!(counts[0], (SandboxProfile::Renderer, 1));
        assert_eq!(counts[1], (SandboxProfile::Decoder, 1));
        assert_eq!(counts[2], (SandboxProfile::Network, 3));
        assert_eq!(counts[3], (SandboxProfile::Storage, 1));
        assert_eq!(counts[4], (SandboxProfile::Gpu, 5));
        assert_eq!(counts[5], (SandboxProfile::ExtensionHost, 1));
    }

    #[test]
    fn scoped_profile_allows_only_network_and_storage_and_rejects_injection() {
        let dir = std::path::PathBuf::from("/tmp/ae-scope-dir");
        let scope = SandboxScope {
            allowed_rw_dir: Some(dir),
        };
        assert!(macos::render_role_profile(SandboxProfile::Storage, &scope).is_ok());
        assert!(macos::render_role_profile(SandboxProfile::Network, &scope).is_ok());
        for denied in [
            SandboxProfile::Renderer,
            SandboxProfile::Decoder,
            SandboxProfile::Gpu,
            SandboxProfile::ExtensionHost,
        ] {
            assert!(
                macos::render_role_profile(denied, &scope).is_err(),
                "{denied:?} must reject scoped directory"
            );
        }
        for bad in [
            "relative/path",
            "/tmp/../etc",
            "/tmp/a\"b",
            "/tmp/a)b",
            "/tmp/a*b",
            "/",
        ] {
            let bad_scope = SandboxScope {
                allowed_rw_dir: Some(std::path::PathBuf::from(bad)),
            };
            assert!(
                macos::render_role_profile(SandboxProfile::Storage, &bad_scope).is_err(),
                "must reject {bad:?}"
            );
        }
    }

    #[test]
    fn profile_validator_rejects_broad_rules_and_accepts_exact_names() {
        let valid_exact =
            "(version 1)\n(deny default)\n(allow mach-lookup (global-name \"com.example.svc\"))\n";
        assert!(validate_seatbelt_profile("exact", valid_exact).is_ok());

        for bad in [
            "(version 1)\n(deny default)\n(allow mach-lookup)\n",
            "(version 1)\n(deny default)\n(allow\n  mach-lookup)\n",
            "(version 1)\n(deny default)\n(allow mach-lookup (global-name-prefix \"com.apple.\"))\n",
            "(version 1)\n(deny default)\n(allow mach-lookup (global-name \"com.apple.*\"))\n",
            "(version 1)\n(deny default)\n(allow ipc-posix-shm*)\n",
            "(version 1)\n(allow sysctl-read)\n",
        ] {
            assert!(
                validate_seatbelt_profile("bad", bad).is_err(),
                "validator should reject {bad:?}"
            );
        }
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
        assert!(
            restrictions
                .isolated_namespaces
                .contains(&super::Namespace::Ipc)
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
    fn unsandboxed_process_reports_not_enforced() {
        let report = super::run_sandbox_self_test();
        assert!(!report.is_enforced());
        for expected in ["file-read", "file-write", "network", "fork", "exec"] {
            assert!(
                report.failed_checks.contains(&expected),
                "expected {expected} in {:?}",
                report.failed_checks
            );
        }
        #[cfg(target_os = "macos")]
        {
            assert!(report.failed_checks.contains(&"trace"));
            let decoder = super::run_sandbox_self_test_for(
                super::SandboxProfile::Decoder,
                &super::SandboxScope::default(),
            );
            assert!(decoder.failed_checks.contains(&"dynamic-code"));
        }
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

    #[test]
    fn spawn_rejects_reserved_extra_env_keys() {
        let exe = std::path::Path::new("/usr/bin/true");
        let scope = super::SandboxScope::default();
        for key in [
            super::INHERITED_IPC_ENV,
            "AE_SANDBOX_PROFILE",
            super::SANDBOX_RW_DIR_ENV,
            "LD_PRELOAD",
            "DYLD_INSERT_LIBRARIES",
        ] {
            let err = super::spawn_sandboxed_child_with_scope(
                exe,
                super::SandboxProfile::Storage,
                &scope,
                &[(key, "override")],
            );
            assert!(
                matches!(err, Err(super::SandboxError::PolicyFailed(_))),
                "expected rejection for {key}"
            );
        }
    }

    #[test]
    fn spawn_rejects_home_and_home_ancestor_scoped_dir() {
        let exe = std::path::Path::new("/usr/bin/true");
        assert!(matches!(
            super::validate_scoped_rw_dir(std::path::Path::new("relative/dir")),
            Err(super::SandboxError::PolicyFailed(_))
        ));
        if let Some(home) = std::env::var_os("HOME") {
            let home_path = std::path::PathBuf::from(home);
            let scope_home = super::SandboxScope {
                allowed_rw_dir: Some(home_path.clone()),
            };
            assert!(matches!(
                super::spawn_sandboxed_child_with_scope(
                    exe,
                    super::SandboxProfile::Storage,
                    &scope_home,
                    &[],
                ),
                Err(super::SandboxError::PolicyFailed(_))
            ));
            if let Some(parent) = home_path.parent() {
                let scope_parent = super::SandboxScope {
                    allowed_rw_dir: Some(parent.to_path_buf()),
                };
                assert!(matches!(
                    super::spawn_sandboxed_child_with_scope(
                        exe,
                        super::SandboxProfile::Storage,
                        &scope_parent,
                        &[],
                    ),
                    Err(super::SandboxError::PolicyFailed(_))
                ));
            }
        }
    }
}
