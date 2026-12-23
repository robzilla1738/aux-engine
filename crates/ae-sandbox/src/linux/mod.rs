//! Linux OS sandbox implementation: namespaces, non-dumpable, Landlock, and seccomp-BPF.
//!
//! Portable policy, BPF bytecode generation, and status reporting live in
//! [`seccomp`] and [`status`] so unit tests run on macOS as well as Linux.
//! Kernel syscalls live in `sys` (compiled on Linux only).
//!
//! Spec: Aux Engine SPEC §4 (OS sandboxes; Linux namespaces, seccomp-BPF, Landlock).

pub mod seccomp;
pub mod status;

#[cfg(target_os = "linux")]
mod sys;

#[cfg(target_os = "linux")]
pub(crate) use sys::{
    apply, check_mprotect_exec_blocked, check_parent_death_signal_locked, check_ptrace_blocked,
    current_status,
};
