//! Linux kernel syscall enforcement for namespaces, Landlock, and seccomp-BPF.
//!
//! Single-operation `unsafe` wrappers with explicit `// SAFETY:` proofs.
//!
//! Spec: Aux Engine SPEC §4 (OS sandboxes; Linux namespaces, seccomp-BPF, Landlock).

use std::fs;
use std::io;
use std::sync::Mutex;

use super::seccomp::{LinuxArch, SockFilter, build_filter};
use super::status::{LinuxSandboxStatus, NamespaceMode};
use crate::{LandlockScope, Namespace, SandboxError, SandboxProfile, linux_restrictions};

/// `unshare(2)` namespace flags (`include/uapi/linux/sched.h`).
const CLONE_NEWNS: i32 = 0x0002_0000;
const CLONE_NEWIPC: i32 = 0x0800_0000;
const CLONE_NEWUSER: i32 = 0x1000_0000;
const CLONE_NEWPID: i32 = 0x2000_0000;
const CLONE_NEWNET: i32 = 0x4000_0000;

/// `prctl(2)` options (`include/uapi/linux/prctl.h`).
const PR_SET_PDEATHSIG: i32 = 1;
const PR_SET_DUMPABLE: i32 = 4;
const PR_SET_NO_NEW_PRIVS: i32 = 38;
const SIGKILL: u64 = 9;
const EINTR: i32 = 4;

/// Landlock syscall numbers (identical on x86-64 and aarch64).
const SYS_LANDLOCK_CREATE_RULESET: i64 = 444;
const SYS_LANDLOCK_RESTRICT_SELF: i64 = 446;
const LANDLOCK_CREATE_RULESET_VERSION: u32 = 1;

/// `seccomp(2)` syscall number and mode flag.
#[cfg(target_arch = "x86_64")]
const SYS_SECCOMP: i64 = 317;
#[cfg(target_arch = "aarch64")]
const SYS_SECCOMP: i64 = 277;
const SECCOMP_SET_MODE_FILTER: usize = 1;

/// Landlock filesystem access masks per ABI version (`include/uapi/linux/landlock.h`).
const LANDLOCK_FS_ABI1_MASK: u64 = 0x1FFF;
const LANDLOCK_FS_REFER: u64 = 1 << 13;
const LANDLOCK_FS_TRUNCATE: u64 = 1 << 14;
const LANDLOCK_FS_IOCTL_DEV: u64 = 1 << 15;

/// `mmap(2)` / `mprotect(2)` constants for negative self-test probing.
const PROT_READ: i32 = 0x1;
const PROT_WRITE: i32 = 0x2;
const PROT_EXEC: i32 = 0x4;
const MAP_PRIVATE: i32 = 0x02;
const MAP_ANONYMOUS: i32 = 0x20;
const PAGE_BYTES: usize = 4096;

/// `ptrace(PTRACE_SEIZE, 0, 0, 0)` fails with `ESRCH` when unsandboxed (never
/// attaches to any process) and `EPERM` when blocked by seccomp-BPF.
const PTRACE_SEIZE: i32 = 0x4206;

#[repr(C)]
struct LandlockRulesetAttr {
    handled_access_fs: u64,
}

#[repr(C)]
struct SockFprog {
    len: u16,
    filter: *const SockFilter,
}

static LAST_STATUS: Mutex<Option<LinuxSandboxStatus>> = Mutex::new(None);

#[cfg(target_os = "linux")]
// SAFETY: Standard Linux libc entry points provided by glibc/musl. Each wrapper
// below upholds the exact syscall precondition and inspects return values.
#[allow(unsafe_code)]
unsafe extern "C" {
    fn prctl(option: i32, arg2: u64, arg3: u64, arg4: u64, arg5: u64) -> i32;
    fn unshare(flags: i32) -> i32;
    safe fn geteuid() -> u32;
    safe fn getegid() -> u32;
    fn close(fd: i32) -> i32;
    fn syscall(number: i64, ...) -> i64;
    fn ptrace(request: i32, pid: i32, addr: usize, data: usize) -> i64;
    fn mmap(
        addr: *mut core::ffi::c_void,
        length: usize,
        prot: i32,
        flags: i32,
        fd: i32,
        offset: i64,
    ) -> *mut core::ffi::c_void;
    fn mprotect(addr: *mut core::ffi::c_void, len: usize, prot: i32) -> i32;
    fn munmap(addr: *mut core::ffi::c_void, length: usize) -> i32;
}

/// Returns a clone of the most recent [`LinuxSandboxStatus`] recorded by [`apply`].
#[must_use]
pub(crate) fn current_status() -> Option<LinuxSandboxStatus> {
    LAST_STATUS.lock().ok().and_then(|guard| guard.clone())
}

fn record_status(status: LinuxSandboxStatus) {
    if let Ok(mut guard) = LAST_STATUS.lock() {
        *guard = Some(status);
    }
}

fn namespace_flags(namespaces: &[Namespace]) -> i32 {
    let mut flags = 0_i32;
    for ns in namespaces {
        flags |= match ns {
            Namespace::User => CLONE_NEWUSER,
            Namespace::Mount => CLONE_NEWNS,
            Namespace::Network => CLONE_NEWNET,
            Namespace::Pid => CLONE_NEWPID,
            Namespace::Ipc => CLONE_NEWIPC,
        };
    }
    flags
}

fn write_id_maps(uid: u32, gid: u32) -> io::Result<()> {
    fs::write("/proc/self/setgroups", "deny\n")?;
    fs::write("/proc/self/uid_map", format!("{uid} {uid} 1\n"))?;
    fs::write("/proc/self/gid_map", format!("{gid} {gid} 1\n"))?;
    Ok(())
}

fn landlock_fs_mask(abi: u32) -> u64 {
    let mut mask = LANDLOCK_FS_ABI1_MASK;
    if abi >= 2 {
        mask |= LANDLOCK_FS_REFER;
    }
    if abi >= 3 {
        mask |= LANDLOCK_FS_TRUNCATE;
    }
    if abi >= 5 {
        mask |= LANDLOCK_FS_IOCTL_DEV;
    }
    mask
}

fn landlock_abi_version() -> u32 {
    // SAFETY: `landlock_create_ruleset(NULL, 0, LANDLOCK_CREATE_RULESET_VERSION)`
    // reads no memory and returns the supported ABI version or `-1` with errno.
    #[allow(unsafe_code)]
    let rc = unsafe {
        syscall(
            SYS_LANDLOCK_CREATE_RULESET,
            core::ptr::null::<LandlockRulesetAttr>(),
            0_usize,
            LANDLOCK_CREATE_RULESET_VERSION,
        )
    };
    if rc > 0 {
        u32::try_from(rc).unwrap_or(0)
    } else {
        0
    }
}

fn apply_landlock_deny_all(abi: u32) -> Result<(), SandboxError> {
    if abi == 0 {
        return Err(SandboxError::PolicyFailed(
            "kernel does not support Landlock".to_owned(),
        ));
    }
    let attr = LandlockRulesetAttr {
        handled_access_fs: landlock_fs_mask(abi),
    };
    // SAFETY: `attr` is a valid initialized `landlock_ruleset_attr` living for the
    // duration of the syscall and its exact byte size is passed.
    #[allow(unsafe_code)]
    let ruleset_fd = unsafe {
        syscall(
            SYS_LANDLOCK_CREATE_RULESET,
            &raw const attr,
            core::mem::size_of::<LandlockRulesetAttr>(),
            0_u32,
        )
    };
    if ruleset_fd < 0 {
        return Err(SandboxError::PolicyFailed(format!(
            "landlock_create_ruleset failed: {}",
            io::Error::last_os_error()
        )));
    }
    let Ok(fd) = i32::try_from(ruleset_fd) else {
        return Err(SandboxError::PolicyFailed(
            "landlock_create_ruleset returned out-of-range fd".to_owned(),
        ));
    };
    // SAFETY: `fd` is a valid open Landlock ruleset descriptor and `flags == 0`.
    #[allow(unsafe_code)]
    let restrict_rc = unsafe { syscall(SYS_LANDLOCK_RESTRICT_SELF, fd, 0_u32) };
    let restrict_err = io::Error::last_os_error();
    // SAFETY: `fd` is owned exclusively by this function and closed exactly once.
    #[allow(unsafe_code)]
    let _ = unsafe { close(fd) };
    if restrict_rc != 0 {
        return Err(SandboxError::PolicyFailed(format!(
            "landlock_restrict_self failed: {restrict_err}"
        )));
    }
    Ok(())
}

fn apply_seccomp(filter: &[SockFilter]) -> Result<(), SandboxError> {
    let Ok(len) = u16::try_from(filter.len()) else {
        return Err(SandboxError::PolicyFailed(
            "seccomp filter exceeds u16 instruction count".to_owned(),
        ));
    };
    let prog = SockFprog {
        len,
        filter: filter.as_ptr(),
    };
    // SAFETY: `prog` points to `filter`, which remains live and immutable for the
    // duration of the `seccomp(SECCOMP_SET_MODE_FILTER, 0, &prog)` syscall.
    #[allow(unsafe_code)]
    let rc = unsafe {
        syscall(
            SYS_SECCOMP,
            SECCOMP_SET_MODE_FILTER,
            0_usize,
            &raw const prog,
        )
    };
    if rc != 0 {
        return Err(SandboxError::PolicyFailed(format!(
            "seccomp(SECCOMP_SET_MODE_FILTER) failed: {}",
            io::Error::last_os_error()
        )));
    }
    Ok(())
}

fn prctl_checked(option: i32, arg2: u64, label: &str) -> Result<(), SandboxError> {
    // SAFETY: Every caller passes a pointer-free scalar `prctl(2)` option with trailing zeros.
    #[allow(unsafe_code)]
    let rc = unsafe { prctl(option, arg2, 0, 0, 0) };
    if rc != 0 {
        return Err(SandboxError::PolicyFailed(format!(
            "{label} failed: {}",
            io::Error::last_os_error()
        )));
    }
    Ok(())
}

/// Forks into the newly unshared PID namespace so the continuing process is
/// PID 1 inside that namespace (`active_pid_ns == pid_ns_for_children`), which
/// allows `clone(CLONE_THREAD)` for in-process GC marker threads.
///
/// The parent process waits and forwards the child's exit status; `PR_SET_PDEATHSIG`
/// ensures killing the parent terminates the child immediately.
fn enter_pid_namespace() -> Result<(), SandboxError> {
    let pid = crate::raw_fork();
    if pid < 0 {
        return Err(SandboxError::PolicyFailed(format!(
            "fork into PID namespace failed: {}",
            io::Error::last_os_error()
        )));
    }
    if pid == 0 {
        return prctl_checked(PR_SET_PDEATHSIG, SIGKILL, "prctl(PR_SET_PDEATHSIG)");
    }
    let mut status = 0_i32;
    loop {
        let rc = crate::raw_waitpid(pid, &mut status);
        if rc >= 0 {
            break;
        }
        if io::Error::last_os_error().raw_os_error() != Some(EINTR) {
            crate::raw_exit(1);
        }
    }
    let sig = status & 0x7f;
    let code = if sig == 0 {
        (status >> 8) & 0xff
    } else {
        128 + sig
    };
    crate::raw_exit(code);
}

/// Applies Linux namespaces (with explicit fallback when unprivileged userns are
/// blocked), non-dumpable, `PR_SET_NO_NEW_PRIVS`, Landlock deny-all, and the
/// role's seccomp-BPF allowlist.
///
/// Must be called while the process is still single-threaded because
/// `enter_pid_namespace()` invokes `fork(2)` when `CLONE_NEWPID` is unshared.
/// There is a brief window between `fork(2)` and `prctl(PR_SET_PDEATHSIG)` if
/// the parent is killed simultaneously; the kernel IPC socket EOF handles it.
pub(crate) fn apply(profile: SandboxProfile) -> Result<(), SandboxError> {
    let restrictions = linux_restrictions(profile);
    let mut status =
        LinuxSandboxStatus::initial(profile, restrictions.landlock, restrictions.seccomp);

    // Capture caller IDs before entering a user namespace.
    let uid = geteuid();
    let gid = getegid();

    let flags = namespace_flags(restrictions.isolated_namespaces);
    // SAFETY: `unshare` accepts a bitmask of `CLONE_NEW*` flags and takes no pointers.
    #[allow(unsafe_code)]
    let unshare_rc = unsafe { unshare(flags) };
    if unshare_rc == 0 {
        if let Err(err) = write_id_maps(uid, gid) {
            record_status(status);
            return Err(SandboxError::PolicyFailed(format!(
                "failed to write namespace id maps: {err}"
            )));
        }
        if (flags & CLONE_NEWPID) != 0
            && let Err(err) = enter_pid_namespace()
        {
            record_status(status);
            return Err(err);
        }
        status.namespace_mode = NamespaceMode::Full;
        status.isolated_namespaces = restrictions.isolated_namespaces.to_vec();
    } else {
        let err = io::Error::last_os_error();
        status.namespace_mode = NamespaceMode::Fallback;
        status.fallback_reason = Some(format!("unshare(0x{flags:x}) denied: {err}"));
    }

    if let Err(err) = prctl_checked(PR_SET_DUMPABLE, 0, "prctl(PR_SET_DUMPABLE, 0)") {
        record_status(status);
        return Err(err);
    }
    status.non_dumpable = true;

    if let Err(err) = prctl_checked(PR_SET_NO_NEW_PRIVS, 1, "prctl(PR_SET_NO_NEW_PRIVS)") {
        record_status(status);
        return Err(err);
    }
    status.no_new_privs = true;

    let abi = landlock_abi_version();
    status.landlock.abi = abi;
    // Storage partition directories are not passed into `apply` yet, so fail
    // closed with deny-all Landlock until partition handles are wired.
    if let Err(err) = apply_landlock_deny_all(abi) {
        record_status(status);
        return Err(err);
    }
    status.landlock.enforced = true;

    let allow_fs = matches!(restrictions.landlock, LandlockScope::PartitionReadWrite);
    let filter = build_filter(LinuxArch::current(), restrictions.seccomp, allow_fs);
    if let Err(err) = apply_seccomp(&filter) {
        record_status(status);
        return Err(err);
    }
    status.seccomp.enforced = true;

    record_status(status);
    Ok(())
}

/// Probes whether `ptrace` is actively blocked with `EPERM`.
#[must_use]
pub(crate) fn check_ptrace_blocked() -> bool {
    // SAFETY: `PTRACE_SEIZE` with `pid == 0` never attaches to any process; it
    // returns `ESRCH` when unsandboxed and `EPERM` when blocked by seccomp-BPF.
    #[allow(unsafe_code)]
    let rc = unsafe { ptrace(PTRACE_SEIZE, 0, 0, 0) };
    rc < 0 && io::Error::last_os_error().kind() == io::ErrorKind::PermissionDenied
}

/// Probes whether `mprotect(..., PROT_READ | PROT_EXEC)` is actively blocked with `EPERM`.
#[must_use]
pub(crate) fn check_mprotect_exec_blocked() -> bool {
    // SAFETY: Requests one private anonymous RW page (no file descriptor, no aliasing).
    #[allow(unsafe_code)]
    let page = unsafe {
        mmap(
            core::ptr::null_mut(),
            PAGE_BYTES,
            PROT_READ | PROT_WRITE,
            MAP_PRIVATE | MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    if page.is_null() || core::ptr::eq(page, core::ptr::without_provenance_mut(usize::MAX)) {
        return false;
    }
    // SAFETY: `page` is a valid `PAGE_BYTES` anonymous mapping owned exclusively by this call.
    #[allow(unsafe_code)]
    let rc = unsafe { mprotect(page, PAGE_BYTES, PROT_READ | PROT_EXEC) };
    let denied = rc < 0 && io::Error::last_os_error().kind() == io::ErrorKind::PermissionDenied;
    // SAFETY: Releases the mapping allocated above exactly once.
    #[allow(unsafe_code)]
    let _ = unsafe { munmap(page, PAGE_BYTES) };
    denied
}
