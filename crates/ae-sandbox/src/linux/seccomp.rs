//! Pure-Rust Linux seccomp-BPF filter builders for x86-64 and ARM64.
//!
//! Zero unsafe code: constructs validated classic BPF (`struct sock_filter`)
//! arrays matching the Linux kernel ABI for both `AUDIT_ARCH_X86_64` and
//! `AUDIT_ARCH_AARCH64`.
//!
//! Spec: Aux Engine SPEC §4 (OS sandboxes; Linux seccomp-BPF allowlist).

use crate::SeccompFilter;

/// Classic BPF instruction (`struct sock_filter`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub struct SockFilter {
    /// BPF opcode (`BPF_LD`, `BPF_JMP`, `BPF_RET`, ...).
    pub code: u16,
    /// Jump offset when condition is true.
    pub jt: u8,
    /// Jump offset when condition is false.
    pub jf: u8,
    /// Immediate operand.
    pub k: u32,
}

const BPF_LD: u16 = 0x00;
#[cfg(test)]
const BPF_ALU: u16 = 0x04;
const BPF_JMP: u16 = 0x05;
const BPF_RET: u16 = 0x06;
const BPF_W: u16 = 0x00;
const BPF_ABS: u16 = 0x20;
#[cfg(test)]
const BPF_AND: u16 = 0x50;
const BPF_JEQ: u16 = 0x10;
const BPF_JSET: u16 = 0x40;
const BPF_K: u16 = 0x00;

/// Linux `seccomp_data` offsets.
const OFFSET_NR: u32 = 0;
const OFFSET_ARCH: u32 = 4;
/// Offset of `args[0]` low 32 bits (little-endian: `flags` for `clone`).
const OFFSET_ARG0_LO: u32 = 16;
/// Offset of `args[0]` high 32 bits (little-endian).
const OFFSET_ARG0_HI: u32 = OFFSET_ARG0_LO + 4;
/// Offset of `args[2]` low 32 bits (little-endian: `prot` for `mmap` and `mprotect`).
const OFFSET_ARG2_LO: u32 = 16 + 2 * 8;
/// Offset of `args[2]` high 32 bits (little-endian).
const OFFSET_ARG2_HI: u32 = OFFSET_ARG2_LO + 4;

/// `AUDIT_ARCH_X86_64` (`EM_X86_64 | __AUDIT_ARCH_64BIT | __AUDIT_ARCH_LE`).
pub const AUDIT_ARCH_X86_64: u32 = 0xC000_003E;
/// `AUDIT_ARCH_AARCH64` (`EM_AARCH64 | __AUDIT_ARCH_64BIT | __AUDIT_ARCH_LE`).
pub const AUDIT_ARCH_AARCH64: u32 = 0xC000_00B7;

/// Return action: allow syscall.
pub const SECCOMP_RET_ALLOW: u32 = 0x7FFF_0000;
/// Return action: fail syscall with errno in low 16 bits.
pub const SECCOMP_RET_ERRNO: u32 = 0x0005_0000;
/// Return action: kill the offending process immediately.
pub const SECCOMP_RET_KILL_PROCESS: u32 = 0x8000_0000;

/// `EPERM` on Linux (x86-64 and ARM64).
pub const ERRNO_EPERM: u32 = 1;
/// `EACCES` on Linux (x86-64 and ARM64).
pub const ERRNO_EACCES: u32 = 13;
/// `ENOSYS` on Linux (x86-64 and ARM64); makes glibc fall back from `clone3` to `clone`.
pub const ERRNO_ENOSYS: u32 = 38;
/// `PROT_EXEC` bit for `mmap` / `mprotect` `prot` flags.
pub const PROT_EXEC: u32 = 0x4;
/// `AF_UNIX` socket domain, the only family the display broker may create.
const AF_UNIX: u32 = 1;
/// `prctl(2)` option that sets the parent-death signal.
const PR_SET_PDEATHSIG: u32 = 1;
/// `clone(2)` flags required for in-process threads (e.g., GC marker threads).
const CLONE_VM: u32 = 0x0000_0100;
const CLONE_THREAD: u32 = 0x0001_0000;
/// `clone(2)` namespace flags forbidden inside a sandboxed process (incl. `CLONE_NEWTIME`).
const FORBIDDEN_CLONE_FLAGS: u32 = 0x7E02_0080;

/// Maximum classic BPF program length accepted by Linux (`BPF_MAXINSNS`).
pub const MAX_BPF_INSNS: usize = 4096;

/// Target Linux CPU architecture for syscall numbering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinuxArch {
    /// Linux x86-64 (`AUDIT_ARCH_X86_64`).
    X86_64,
    /// Linux ARM64 (`AUDIT_ARCH_AARCH64`).
    Aarch64,
}

impl LinuxArch {
    /// Returns the compile-time target architecture when building on supported Linux hosts.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    #[must_use]
    pub const fn current() -> Self {
        Self::X86_64
    }

    /// Returns the compile-time target architecture when building on supported Linux hosts.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[must_use]
    pub const fn current() -> Self {
        Self::Aarch64
    }

    /// Returns the `AUDIT_ARCH_*` constant matching this architecture.
    #[must_use]
    pub const fn audit_arch(self) -> u32 {
        match self {
            Self::X86_64 => AUDIT_ARCH_X86_64,
            Self::Aarch64 => AUDIT_ARCH_AARCH64,
        }
    }
}

/// Architecture-specific Linux syscall numbers used in the allowlist and explicit errno denials.
#[derive(Debug, Clone, Copy)]
struct SyscallTable {
    allow_always: &'static [u32],
    allow_network: &'static [u32],
    allow_fs: &'static [u32],
    allow_display: &'static [u32],
    deny_eacces: &'static [u32],
    deny_eperm: &'static [u32],
    mmap: u32,
    mprotect: u32,
    clone: u32,
    clone3: u32,
    socket: u32,
    socketpair: u32,
    prctl: u32,
}

/// Verified Linux x86-64 ABI syscall numbers (`arch/x86/entry/syscalls/syscall_64.tbl`).
const X86_64_TABLE: SyscallTable = SyscallTable {
    allow_always: &[
        0,   // read
        1,   // write
        3,   // close
        5,   // fstat
        7,   // poll
        8,   // lseek
        11,  // munmap
        12,  // brk
        13,  // rt_sigaction
        14,  // rt_sigprocmask
        15,  // rt_sigreturn
        16,  // ioctl (restricted later per role; kept minimal for tty/fd checks)
        17,  // pread64
        18,  // pwrite64
        19,  // readv
        20,  // writev
        23,  // select
        24,  // sched_yield
        25,  // mremap
        28,  // madvise
        32,  // dup
        33,  // dup2
        35,  // nanosleep
        39,  // getpid
        44,  // sendto (inherited IPC socket fd)
        45,  // recvfrom (MSG_PEEK / recv on inherited IPC socket fd)
        46,  // sendmsg
        47,  // recvmsg
        51,  // getsockname
        52,  // getpeername
        54,  // setsockopt
        55,  // getsockopt
        60,  // exit
        63,  // uname
        72,  // fcntl
        73,  // flock
        74,  // fsync
        75,  // fdatasync
        77,  // ftruncate
        96,  // gettimeofday
        99,  // sysinfo
        102, // getuid
        104, // getgid
        107, // geteuid
        108, // getegid
        110, // getppid
        131, // sigaltstack
        157, // prctl
        158, // arch_prctl
        186, // gettid
        202, // futex
        203, // sched_setaffinity
        204, // sched_getaffinity
        213, // epoll_create
        217, // getdents64
        218, // set_tid_address
        228, // clock_gettime
        229, // clock_getres
        230, // clock_nanosleep
        231, // exit_group
        232, // epoll_wait
        233, // epoll_ctl
        234, // tgkill
        270, // pselect6
        271, // ppoll
        273, // set_robust_list
        274, // get_robust_list
        281, // epoll_pwait
        290, // eventfd2
        291, // epoll_create1
        292, // dup3
        293, // pipe2
        302, // prlimit64
        318, // getrandom
        319, // memfd_create
        332, // statx
        334, // rseq
        449, // futex_waitv
    ],
    allow_network: &[
        41,  // socket
        42,  // connect
        43,  // accept
        48,  // shutdown
        49,  // bind
        50,  // listen
        53,  // socketpair
        288, // accept4
    ],
    allow_fs: &[
        2,   // open
        4,   // stat
        6,   // lstat
        21,  // access
        78,  // getdents
        79,  // getcwd
        82,  // rename
        83,  // mkdir
        84,  // rmdir
        87,  // unlink
        89,  // readlink
        257, // openat
        258, // mkdirat
        262, // newfstatat
        263, // unlinkat
        264, // renameat
        267, // readlinkat
        269, // faccessat
        316, // renameat2
        437, // openat2
        439, // faccessat2
    ],
    allow_display: &[
        42, // connect
        48, // shutdown
    ],
    deny_eacces: &[
        2,   // open
        4,   // stat
        6,   // lstat
        21,  // access
        79,  // getcwd (denies host cwd leak cleanly without SIGSYS on canonicalize)
        82,  // rename
        83,  // mkdir
        84,  // rmdir
        87,  // unlink
        89,  // readlink
        257, // openat
        258, // mkdirat
        262, // newfstatat
        263, // unlinkat
        264, // renameat
        267, // readlinkat
        269, // faccessat
        316, // renameat2
        437, // openat2
        439, // faccessat2
    ],
    deny_eperm: &[
        41,  // socket
        42,  // connect
        43,  // accept
        49,  // bind
        50,  // listen
        53,  // socketpair
        57,  // fork
        58,  // vfork
        59,  // execve
        101, // ptrace
        272, // unshare
        288, // accept4
        308, // setns
        310, // process_vm_readv
        311, // process_vm_writev
        322, // execveat
    ],
    mmap: 9,
    mprotect: 10,
    clone: 56,
    clone3: 435,
    socket: 41,
    socketpair: 53,
    prctl: 157,
};

/// Verified Linux ARM64 ABI syscall numbers (`include/uapi/asm-generic/unistd.h`).
const AARCH64_TABLE: SyscallTable = SyscallTable {
    allow_always: &[
        19,  // eventfd2
        20,  // epoll_create1
        21,  // epoll_ctl
        22,  // epoll_pwait
        23,  // dup
        24,  // dup3
        25,  // fcntl
        29,  // ioctl
        32,  // flock
        46,  // ftruncate
        57,  // close
        59,  // pipe2
        61,  // getdents64
        62,  // lseek
        63,  // read
        64,  // write
        65,  // readv
        66,  // writev
        67,  // pread64
        68,  // pwrite64
        72,  // pselect6
        73,  // ppoll
        80,  // fstat
        82,  // fsync
        83,  // fdatasync
        93,  // exit
        94,  // exit_group
        96,  // set_tid_address
        98,  // futex
        99,  // set_robust_list
        100, // get_robust_list
        101, // nanosleep
        113, // clock_gettime
        114, // clock_getres
        115, // clock_nanosleep
        122, // sched_setaffinity
        123, // sched_getaffinity
        124, // sched_yield
        131, // tgkill
        132, // sigaltstack
        134, // rt_sigaction
        135, // rt_sigprocmask
        139, // rt_sigreturn
        160, // uname
        167, // prctl
        169, // gettimeofday
        172, // getpid
        173, // getppid
        174, // getuid
        175, // geteuid
        176, // getgid
        177, // getegid
        178, // gettid
        179, // sysinfo
        204, // getsockname
        205, // getpeername
        206, // sendto (inherited IPC socket fd)
        207, // recvfrom (MSG_PEEK / recv on inherited IPC socket fd)
        208, // setsockopt
        209, // getsockopt
        211, // sendmsg
        212, // recvmsg
        214, // brk
        215, // munmap
        216, // mremap
        233, // madvise
        261, // prlimit64
        278, // getrandom
        279, // memfd_create
        291, // statx
        293, // rseq
        449, // futex_waitv
    ],
    allow_network: &[
        198, // socket
        199, // socketpair
        200, // bind
        201, // listen
        202, // accept
        203, // connect
        210, // shutdown
        242, // accept4
    ],
    allow_fs: &[
        17,  // getcwd
        34,  // mkdirat
        35,  // unlinkat
        38,  // renameat
        48,  // faccessat
        56,  // openat
        78,  // readlinkat
        79,  // newfstatat
        276, // renameat2
        437, // openat2
        439, // faccessat2
    ],
    allow_display: &[
        203, // connect
        210, // shutdown
    ],
    deny_eacces: &[
        17,  // getcwd (denies host cwd leak cleanly without SIGSYS on canonicalize)
        34,  // mkdirat
        35,  // unlinkat
        38,  // renameat
        48,  // faccessat
        56,  // openat
        78,  // readlinkat
        79,  // newfstatat
        276, // renameat2
        437, // openat2
        439, // faccessat2
    ],
    deny_eperm: &[
        97,  // unshare
        117, // ptrace
        198, // socket
        199, // socketpair
        200, // bind
        201, // listen
        202, // accept
        203, // connect
        221, // execve
        242, // accept4
        268, // setns
        270, // process_vm_readv
        271, // process_vm_writev
        281, // execveat
    ],
    mmap: 222,
    mprotect: 226,
    clone: 220,
    clone3: 435,
    socket: 198,
    socketpair: 199,
    prctl: 167,
};

const fn table_for(arch: LinuxArch) -> &'static SyscallTable {
    match arch {
        LinuxArch::X86_64 => &X86_64_TABLE,
        LinuxArch::Aarch64 => &AARCH64_TABLE,
    }
}

const fn stmt(code: u16, k: u32) -> SockFilter {
    SockFilter {
        code,
        jt: 0,
        jf: 0,
        k,
    }
}

const fn jump(code: u16, k: u32, jt: u8, jf: u8) -> SockFilter {
    SockFilter { code, jt, jf, k }
}

/// Builds the seccomp-BPF allowlist program for `(arch, filter, allow_fs)`.
///
/// The generated program:
/// 1. Verifies `seccomp_data.arch` matches `arch` (killing on mismatch).
/// 2. Rejects `mmap`/`mprotect` with `PROT_EXEC` set, and `prctl` of the
///    parent-death signal (`EPERM`).
/// 3. Denies forbidden filesystem syscalls (`EACCES`) when `!allow_fs`.
/// 4. Denies `socket`/`connect`/`bind`/`fork`/`vfork`/`clone`/`clone3`/`execve`/`execveat`/`ptrace`/`unshare`/`setns` (`EPERM`) unless explicitly permitted by `filter`.
/// 5. Permits `socket`/`socketpair` for [`SeccompFilter::DisplayBroker`] only when `domain == AF_UNIX` (`EPERM` otherwise).
/// 6. Allows only the enumerated safe baseline syscalls (plus role-specific network/display/fs sets).
/// 7. Kills the process on any unlisted syscall (`SECCOMP_RET_KILL_PROCESS`).
#[must_use]
pub fn build_filter(arch: LinuxArch, filter: SeccompFilter, allow_fs: bool) -> Vec<SockFilter> {
    let table = table_for(arch);
    let mut allowed: Vec<u32> = Vec::with_capacity(table.allow_always.len() + 32);
    for &nr in table.allow_always {
        // Keep openat/newfstatat strictly gated on `allow_fs` even on x86-64.
        if !allow_fs && table.deny_eacces.contains(&nr) {
            continue;
        }
        if !allowed.contains(&nr) {
            allowed.push(nr);
        }
    }
    if allow_fs {
        for &nr in table.allow_fs {
            if !allowed.contains(&nr) {
                allowed.push(nr);
            }
        }
    }
    let extra_role: &[u32] = match filter {
        SeccompFilter::Strict => &[],
        SeccompFilter::NetworkBroker => table.allow_network,
        SeccompFilter::DisplayBroker => table.allow_display,
    };
    for &nr in extra_role {
        if !allowed.contains(&nr) {
            allowed.push(nr);
        }
    }
    allowed.sort_unstable();

    let mut prog = Vec::with_capacity(allowed.len() * 2 + 64);

    // 1. Validate architecture.
    prog.push(stmt(BPF_LD | BPF_W | BPF_ABS, OFFSET_ARCH));
    prog.push(jump(BPF_JMP | BPF_JEQ | BPF_K, arch.audit_arch(), 1, 0));
    prog.push(stmt(BPF_RET | BPF_K, SECCOMP_RET_KILL_PROCESS));

    // 2. Load syscall number into accumulator.
    prog.push(stmt(BPF_LD | BPF_W | BPF_ABS, OFFSET_NR));

    // 3. Allow `mmap` and `mprotect` only when `PROT_EXEC` is clear in `args[2]`.
    for prot_syscall in [table.mmap, table.mprotect] {
        // If nr != prot_syscall, skip the 7-instruction check block.
        prog.push(jump(BPF_JMP | BPF_JEQ | BPF_K, prot_syscall, 0, 7));
        prog.push(stmt(BPF_LD | BPF_W | BPF_ABS, OFFSET_ARG2_HI));
        prog.push(jump(BPF_JMP | BPF_JEQ | BPF_K, 0, 1, 0));
        prog.push(stmt(BPF_RET | BPF_K, SECCOMP_RET_ERRNO | ERRNO_EPERM));
        prog.push(stmt(BPF_LD | BPF_W | BPF_ABS, OFFSET_ARG2_LO));
        prog.push(jump(BPF_JMP | BPF_JSET | BPF_K, PROT_EXEC, 0, 1));
        prog.push(stmt(BPF_RET | BPF_K, SECCOMP_RET_ERRNO | ERRNO_EPERM));
        prog.push(stmt(BPF_RET | BPF_K, SECCOMP_RET_ALLOW));
    }

    // `prctl`, except the option that would let a worker survive the process
    // that supervises it. The option is an `int`, so only its low half counts.
    prog.push(jump(BPF_JMP | BPF_JEQ | BPF_K, table.prctl, 0, 4));
    prog.push(stmt(BPF_LD | BPF_W | BPF_ABS, OFFSET_ARG0_LO));
    prog.push(jump(BPF_JMP | BPF_JEQ | BPF_K, PR_SET_PDEATHSIG, 0, 1));
    prog.push(stmt(BPF_RET | BPF_K, SECCOMP_RET_ERRNO | ERRNO_EPERM));
    prog.push(stmt(BPF_RET | BPF_K, SECCOMP_RET_ALLOW));

    // 3b. Return ENOSYS for `clone3` so pthread falls back to `clone`, whose `flags`
    // register can be verified without pointer dereferencing. Allow `clone` only for
    // in-process threads (`CLONE_THREAD | CLONE_VM`, zero `CLONE_NEW*` bits, hi32 == 0).
    prog.push(jump(BPF_JMP | BPF_JEQ | BPF_K, table.clone3, 0, 1));
    prog.push(stmt(BPF_RET | BPF_K, SECCOMP_RET_ERRNO | ERRNO_ENOSYS));

    prog.push(jump(BPF_JMP | BPF_JEQ | BPF_K, table.clone, 0, 11));
    prog.push(stmt(BPF_LD | BPF_W | BPF_ABS, OFFSET_ARG0_HI));
    prog.push(jump(BPF_JMP | BPF_JEQ | BPF_K, 0, 1, 0));
    prog.push(stmt(BPF_RET | BPF_K, SECCOMP_RET_ERRNO | ERRNO_EPERM));
    prog.push(stmt(BPF_LD | BPF_W | BPF_ABS, OFFSET_ARG0_LO));
    prog.push(jump(
        BPF_JMP | BPF_JSET | BPF_K,
        FORBIDDEN_CLONE_FLAGS,
        0,
        1,
    ));
    prog.push(stmt(BPF_RET | BPF_K, SECCOMP_RET_ERRNO | ERRNO_EPERM));
    prog.push(jump(BPF_JMP | BPF_JSET | BPF_K, CLONE_THREAD, 1, 0));
    prog.push(stmt(BPF_RET | BPF_K, SECCOMP_RET_ERRNO | ERRNO_EPERM));
    prog.push(jump(BPF_JMP | BPF_JSET | BPF_K, CLONE_VM, 1, 0));
    prog.push(stmt(BPF_RET | BPF_K, SECCOMP_RET_ERRNO | ERRNO_EPERM));
    prog.push(stmt(BPF_RET | BPF_K, SECCOMP_RET_ALLOW));

    // 3c. The display broker speaks only to the compositor's `AF_UNIX` socket, so the
    // address family is checked here instead of allowing `socket` outright.
    if filter == SeccompFilter::DisplayBroker {
        for socket_syscall in [table.socket, table.socketpair] {
            prog.push(jump(BPF_JMP | BPF_JEQ | BPF_K, socket_syscall, 0, 6));
            prog.push(stmt(BPF_LD | BPF_W | BPF_ABS, OFFSET_ARG0_HI));
            prog.push(jump(BPF_JMP | BPF_JEQ | BPF_K, 0, 0, 3));
            prog.push(stmt(BPF_LD | BPF_W | BPF_ABS, OFFSET_ARG0_LO));
            prog.push(jump(BPF_JMP | BPF_JEQ | BPF_K, AF_UNIX, 0, 1));
            prog.push(stmt(BPF_RET | BPF_K, SECCOMP_RET_ALLOW));
            prog.push(stmt(BPF_RET | BPF_K, SECCOMP_RET_ERRNO | ERRNO_EPERM));
        }
    }

    // 4. Explicit `EACCES` denials for filesystem syscalls when `!allow_fs`.
    if !allow_fs {
        for &nr in table.deny_eacces {
            prog.push(jump(BPF_JMP | BPF_JEQ | BPF_K, nr, 0, 1));
            prog.push(stmt(BPF_RET | BPF_K, SECCOMP_RET_ERRNO | ERRNO_EACCES));
        }
    }

    // 5. Explicit `EPERM` denials for network/process/ptrace syscalls not permitted by role.
    for &nr in table.deny_eperm {
        if allowed.contains(&nr) {
            continue;
        }
        prog.push(jump(BPF_JMP | BPF_JEQ | BPF_K, nr, 0, 1));
        prog.push(stmt(BPF_RET | BPF_K, SECCOMP_RET_ERRNO | ERRNO_EPERM));
    }

    // 6. Strict allowlist.
    for nr in allowed {
        prog.push(jump(BPF_JMP | BPF_JEQ | BPF_K, nr, 0, 1));
        prog.push(stmt(BPF_RET | BPF_K, SECCOMP_RET_ALLOW));
    }

    // 7. Default action: kill process on any unlisted syscall.
    prog.push(stmt(BPF_RET | BPF_K, SECCOMP_RET_KILL_PROCESS));
    prog
}

/// Evaluates a compiled classic BPF program against `(arch, nr, args)`.
///
/// Used by portable unit tests to prove allow/deny behavior for both x86-64
/// and ARM64 without needing a matching kernel.
///
/// # Errors
/// Returns a diagnostic if an instruction index or opcode is out of bounds.
#[cfg(test)]
pub fn eval_filter(
    prog: &[SockFilter],
    arch: u32,
    nr: u32,
    arg0: u64,
    arg2: u64,
) -> Result<u32, String> {
    let mut acc: u32 = 0;
    let mut pc: usize = 0;
    while pc < prog.len() {
        let insn = prog[pc];
        match insn.code {
            code if code == (BPF_LD | BPF_W | BPF_ABS) => {
                acc = match insn.k {
                    OFFSET_NR => nr,
                    OFFSET_ARCH => arch,
                    OFFSET_ARG0_LO => u32::try_from(arg0 & u64::from(u32::MAX))
                        .map_err(|_| "arg0 lo overflow".to_owned())?,
                    OFFSET_ARG0_HI => {
                        u32::try_from(arg0 >> 32).map_err(|_| "arg0 hi overflow".to_owned())?
                    }
                    OFFSET_ARG2_LO => u32::try_from(arg2 & u64::from(u32::MAX))
                        .map_err(|_| "arg2 lo overflow".to_owned())?,
                    OFFSET_ARG2_HI => {
                        u32::try_from(arg2 >> 32).map_err(|_| "arg2 hi overflow".to_owned())?
                    }
                    other => return Err(format!("unexpected BPF_ABS offset {other}")),
                };
                pc += 1;
            }
            code if code == (BPF_ALU | BPF_AND | BPF_K) => {
                acc &= insn.k;
                pc += 1;
            }
            code if code == (BPF_JMP | BPF_JEQ | BPF_K) => {
                let step = if acc == insn.k { insn.jt } else { insn.jf };
                pc += 1 + usize::from(step);
            }
            code if code == (BPF_JMP | BPF_JSET | BPF_K) => {
                let step = if (acc & insn.k) != 0 {
                    insn.jt
                } else {
                    insn.jf
                };
                pc += 1 + usize::from(step);
            }
            code if code == (BPF_RET | BPF_K) => return Ok(insn.k),
            other => return Err(format!("unsupported BPF opcode 0x{other:x}")),
        }
    }
    Err("BPF program terminated without BPF_RET".to_owned())
}

#[cfg(test)]
mod tests {
    use super::{
        AF_UNIX, CLONE_THREAD, CLONE_VM, ERRNO_EACCES, ERRNO_ENOSYS, ERRNO_EPERM, LinuxArch,
        MAX_BPF_INSNS, PROT_EXEC, SECCOMP_RET_ALLOW, SECCOMP_RET_ERRNO, SECCOMP_RET_KILL_PROCESS,
        build_filter, eval_filter,
    };
    use crate::SeccompFilter;

    struct ArchCase {
        arch: LinuxArch,
        wrong_arch: u32,
        openat: u32,
        socket: u32,
        connect: u32,
        clone: u32,
        clone3: u32,
        execve: u32,
        ptrace: u32,
        mmap: u32,
        mprotect: u32,
        memfd: u32,
        close: u32,
        sendto: u32,
        recvfrom: u32,
        getcwd: u32,
    }

    fn verify_strict_case(case: &ArchCase) {
        let thread_flags = u64::from(CLONE_VM | CLONE_THREAD) | 0x003D_0E00;
        let prog = build_filter(case.arch, SeccompFilter::Strict, false);
        assert!(
            prog.len() < MAX_BPF_INSNS,
            "{:?} exceeded BPF_MAXINSNS",
            case.arch
        );

        let a = case.arch.audit_arch();
        assert_eq!(
            eval_filter(&prog, case.wrong_arch, case.memfd, 0, 0),
            Ok(SECCOMP_RET_KILL_PROCESS)
        );
        assert_eq!(
            eval_filter(&prog, a, case.openat, 0, 0),
            Ok(SECCOMP_RET_ERRNO | ERRNO_EACCES)
        );
        assert_eq!(
            eval_filter(&prog, a, case.getcwd, 0, 0),
            Ok(SECCOMP_RET_ERRNO | ERRNO_EACCES)
        );
        for blocked in [case.socket, case.connect, case.execve, case.ptrace] {
            assert_eq!(
                eval_filter(&prog, a, blocked, 0, 0),
                Ok(SECCOMP_RET_ERRNO | ERRNO_EPERM),
                "{:?} syscall {blocked} must return EPERM",
                case.arch
            );
        }
        // clone3 falls back via ENOSYS; clone allows only in-process threads without CLONE_NEW*.
        assert_eq!(
            eval_filter(&prog, a, case.clone3, 0, 0),
            Ok(SECCOMP_RET_ERRNO | ERRNO_ENOSYS)
        );
        for bad_flags in [17_u64, thread_flags | 0x1000_0000, thread_flags | (1 << 32)] {
            assert_eq!(
                eval_filter(&prog, a, case.clone, bad_flags, 0),
                Ok(SECCOMP_RET_ERRNO | ERRNO_EPERM)
            );
        }
        assert_eq!(
            eval_filter(&prog, a, case.clone, thread_flags, 0),
            Ok(SECCOMP_RET_ALLOW)
        );
        for prot_nr in [case.mmap, case.mprotect] {
            assert_eq!(
                eval_filter(&prog, a, prot_nr, 0, 0x3),
                Ok(SECCOMP_RET_ALLOW)
            );
            assert_eq!(
                eval_filter(&prog, a, prot_nr, 0, u64::from(PROT_EXEC) | 0x1),
                Ok(SECCOMP_RET_ERRNO | ERRNO_EPERM)
            );
            assert_eq!(
                eval_filter(&prog, a, prot_nr, 0, 1_u64 << 32),
                Ok(SECCOMP_RET_ERRNO | ERRNO_EPERM)
            );
        }
        for allowed in [case.memfd, case.close, case.sendto, case.recvfrom] {
            assert_eq!(eval_filter(&prog, a, allowed, 0, 0), Ok(SECCOMP_RET_ALLOW));
        }
        assert_eq!(
            eval_filter(&prog, a, 9999, 0, 0),
            Ok(SECCOMP_RET_KILL_PROCESS)
        );
    }

    #[test]
    fn strict_filter_validates_arch_and_blocks_probes_on_x86_64_and_aarch64() {
        verify_strict_case(&ArchCase {
            arch: LinuxArch::X86_64,
            wrong_arch: LinuxArch::Aarch64.audit_arch(),
            openat: 257,
            socket: 41,
            connect: 42,
            clone: 56,
            clone3: 435,
            execve: 59,
            ptrace: 101,
            mmap: 9,
            mprotect: 10,
            memfd: 319,
            close: 3,
            sendto: 44,
            recvfrom: 45,
            getcwd: 79,
        });
        verify_strict_case(&ArchCase {
            arch: LinuxArch::Aarch64,
            wrong_arch: LinuxArch::X86_64.audit_arch(),
            openat: 56,
            socket: 198,
            connect: 203,
            clone: 220,
            clone3: 435,
            execve: 221,
            ptrace: 117,
            mmap: 222,
            mprotect: 226,
            memfd: 279,
            close: 57,
            sendto: 206,
            recvfrom: 207,
            getcwd: 17,
        });
    }

    #[test]
    fn a_worker_cannot_change_its_parent_death_signal() {
        for (arch, prctl) in [(LinuxArch::X86_64, 157), (LinuxArch::Aarch64, 167)] {
            for filter in [
                SeccompFilter::Strict,
                SeccompFilter::NetworkBroker,
                SeccompFilter::DisplayBroker,
            ] {
                let prog = build_filter(arch, filter, false);
                let a = arch.audit_arch();
                // PR_SET_PDEATHSIG. The kernel reads the option as an `int`,
                // so the high half of the register must not matter.
                for option in [1, 1 | (7 << 32)] {
                    assert_eq!(
                        eval_filter(&prog, a, prctl, option, 0),
                        Ok(SECCOMP_RET_ERRNO | ERRNO_EPERM),
                        "{arch:?} {filter:?} option {option:#x}"
                    );
                }
                // PR_SET_NAME, which thread names use.
                assert_eq!(eval_filter(&prog, a, prctl, 15, 0), Ok(SECCOMP_RET_ALLOW));
            }
        }
    }

    #[test]
    fn role_filters_grant_only_their_brokered_syscalls() {
        let net = build_filter(LinuxArch::X86_64, SeccompFilter::NetworkBroker, false);
        let a = LinuxArch::X86_64.audit_arch();
        assert_eq!(eval_filter(&net, a, 41, 0, 0), Ok(SECCOMP_RET_ALLOW)); // socket
        assert_eq!(eval_filter(&net, a, 42, 0, 0), Ok(SECCOMP_RET_ALLOW)); // connect
        assert_eq!(
            eval_filter(&net, a, 257, 0, 0),
            Ok(SECCOMP_RET_ERRNO | ERRNO_EACCES)
        );
        assert_eq!(
            eval_filter(&net, a, 59, 0, 0),
            Ok(SECCOMP_RET_ERRNO | ERRNO_EPERM)
        );

        for (arch, socket, socketpair, connect, bind) in [
            (LinuxArch::X86_64, 41, 53, 42, 49),
            (LinuxArch::Aarch64, 198, 199, 203, 200),
        ] {
            let gpu = build_filter(arch, SeccompFilter::DisplayBroker, false);
            let a = arch.audit_arch();
            for nr in [socket, socketpair] {
                assert_eq!(
                    eval_filter(&gpu, a, nr, u64::from(AF_UNIX), 0),
                    Ok(SECCOMP_RET_ALLOW)
                );
                // AF_UNSPEC, AF_INET, AF_INET6, AF_NETLINK, AF_PACKET, AF_VSOCK, dirty high bits.
                for domain in [0, 2, 10, 16, 17, 40, u64::from(AF_UNIX) | (1 << 32)] {
                    assert_eq!(
                        eval_filter(&gpu, a, nr, domain, 0),
                        Ok(SECCOMP_RET_ERRNO | ERRNO_EPERM),
                        "{arch:?} syscall {nr} domain {domain}"
                    );
                }
            }
            assert_eq!(eval_filter(&gpu, a, connect, 3, 0), Ok(SECCOMP_RET_ALLOW));
            assert_eq!(
                eval_filter(&gpu, a, bind, 3, 0),
                Ok(SECCOMP_RET_ERRNO | ERRNO_EPERM)
            );
        }

        let storage = build_filter(LinuxArch::X86_64, SeccompFilter::Strict, true);
        assert_eq!(eval_filter(&storage, a, 257, 0, 0), Ok(SECCOMP_RET_ALLOW)); // openat (confined by Landlock)
        assert_eq!(
            eval_filter(&storage, a, 42, 0, 0),
            Ok(SECCOMP_RET_ERRNO | ERRNO_EPERM)
        );
    }
}
