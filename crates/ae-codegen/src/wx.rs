//! Strict W^X publication of finished native leaves across macOS `arm64`,
//! Linux `arm64`, and Linux `x86-64`.
//!
//! - On macOS `arm64`, the mapping uses `MAP_JIT`; this thread writes only
//!   while `pthread_jit_write_protect_np(0)` is active, flushes the instruction
//!   cache via `__clear_cache`, and restores `pthread_jit_write_protect_np(1)`
//!   before entering the page.
//! - On Linux `arm64` and Linux `x86-64`, the mapping is allocated with
//!   `PROT_READ | PROT_WRITE` (never `PROT_WRITE | PROT_EXEC` simultaneously),
//!   populated, flushed via `__clear_cache` on `aarch64`, and transitioned to
//!   `PROT_READ | PROT_EXEC` via `mprotect`.
//! - Other hosts or cross-compiled foreign-ISA buffers return
//!   [`CodegenError::JitUnavailable`].

use crate::error::CodegenError;
use crate::{CompiledCode, TargetArch, check_args};

/// Padding byte placed between `x86-64` leaves (`INT3`) so fallthrough traps
/// and every subsequent entry point is 16-byte aligned.
const X86_64_INT3: u8 = 0xCC;

/// A set of straight-line leaves that share a calling convention and inputs.
///
/// Spec: Aux Engine §4 and §14. All leaves are published in one W^X
/// transition. Only compiler-produced code for the host ISA is accepted, and no
/// executable address escapes the owner. A loop retains this handle across
/// backedges.
pub struct PublishedLeaves {
    #[cfg(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(
            target_os = "linux",
            any(target_arch = "aarch64", target_arch = "x86_64")
        )
    ))]
    page: unix::Page,
    #[cfg(not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(
            target_os = "linux",
            any(target_arch = "aarch64", target_arch = "x86_64")
        )
    )))]
    unavailable: std::convert::Infallible,
    offsets: Vec<usize>,
    arg_count: u8,
}

impl std::fmt::Debug for PublishedLeaves {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PublishedLeaves")
            .field("leaves", &self.leaf_count())
            .field("arg_count", &self.arg_count)
            .finish_non_exhaustive()
    }
}

impl PublishedLeaves {
    /// Publishes the complete batch or returns an error without exposing any leaf.
    ///
    /// # Errors
    /// Rejects empty or misaligned code, inconsistent arities, foreign-ISA code,
    /// and unavailable JIT mappings.
    pub fn publish(leaves: &[CompiledCode]) -> Result<Self, CodegenError> {
        let first = leaves.first().ok_or(CodegenError::TruncatedCode)?;
        let target = first.target();
        let mut offsets = Vec::with_capacity(leaves.len());
        let mut bytes = Vec::new();
        for leaf in leaves {
            if leaf.target() != target {
                return Err(CodegenError::JitUnavailable);
            }
            check_args(first.arg_count(), usize::from(leaf.arg_count()))?;
            validate_leaf_bytes(target, leaf.bytes())?;
            if target == TargetArch::X86_64 && !bytes.is_empty() {
                let pad = (16 - (bytes.len() % 16)) % 16;
                bytes.resize(bytes.len() + pad, X86_64_INT3);
            }
            offsets.push(bytes.len());
            bytes.extend_from_slice(leaf.bytes());
        }
        if Some(target) != TargetArch::HOST {
            return Err(CodegenError::JitUnavailable);
        }
        #[cfg(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(
                target_os = "linux",
                any(target_arch = "aarch64", target_arch = "x86_64")
            )
        ))]
        {
            Ok(Self {
                page: unix::Page::from_code(target, &bytes)?,
                offsets,
                arg_count: first.arg_count(),
            })
        }
        #[cfg(not(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(
                target_os = "linux",
                any(target_arch = "aarch64", target_arch = "x86_64")
            )
        )))]
        {
            let _ = (offsets, bytes);
            Err(CodegenError::JitUnavailable)
        }
    }

    /// Calls each leaf in publication order, reusing the immutable mapping.
    ///
    /// # Errors
    /// Rejects a mismatched argument count before calling any leaf.
    pub fn execute(&self, args: &[u64]) -> Result<Vec<u64>, CodegenError> {
        check_args(self.arg_count, args.len())?;
        #[cfg(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(
                target_os = "linux",
                any(target_arch = "aarch64", target_arch = "x86_64")
            )
        ))]
        {
            Ok(self
                .offsets
                .iter()
                .map(|&offset| self.page.invoke(offset, args))
                .collect())
        }
        #[cfg(not(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(
                target_os = "linux",
                any(target_arch = "aarch64", target_arch = "x86_64")
            )
        )))]
        match self.unavailable {}
    }

    /// Calls the first leaf without allocating a result vector.
    ///
    /// # Errors
    /// Rejects a mismatched argument count before entering executable memory.
    pub fn execute_first(&self, args: &[u64]) -> Result<u64, CodegenError> {
        check_args(self.arg_count, args.len())?;
        #[cfg(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(
                target_os = "linux",
                any(target_arch = "aarch64", target_arch = "x86_64")
            )
        ))]
        {
            Ok(self.page.invoke(0, args))
        }
        #[cfg(not(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(
                target_os = "linux",
                any(target_arch = "aarch64", target_arch = "x86_64")
            )
        )))]
        match self.unavailable {}
    }

    /// Number of executable leaves in this mapping.
    #[must_use]
    pub fn leaf_count(&self) -> usize {
        self.offsets.len()
    }
}

pub(crate) fn validate_leaf_bytes(target: TargetArch, bytes: &[u8]) -> Result<(), CodegenError> {
    if bytes.is_empty() {
        return Err(CodegenError::TruncatedCode);
    }
    if target == TargetArch::Arm64 && !bytes.len().is_multiple_of(4) {
        return Err(CodegenError::TruncatedCode);
    }
    Ok(())
}

/// Runs `bytes` for `target` on the host when a strict W^X JIT page can be published.
pub(crate) fn execute(target: TargetArch, bytes: &[u8], args: &[u64]) -> Result<u64, CodegenError> {
    validate_leaf_bytes(target, bytes)?;
    if Some(target) != TargetArch::HOST {
        return Err(CodegenError::JitUnavailable);
    }
    #[cfg(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(
            target_os = "linux",
            any(target_arch = "aarch64", target_arch = "x86_64")
        )
    ))]
    {
        Ok(unix::Page::from_code(target, bytes)?.invoke(0, args))
    }
    #[cfg(not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(
            target_os = "linux",
            any(target_arch = "aarch64", target_arch = "x86_64")
        )
    )))]
    {
        let _ = args;
        Err(CodegenError::JitUnavailable)
    }
}

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(
        target_os = "linux",
        any(target_arch = "aarch64", target_arch = "x86_64")
    )
))]
mod unix {
    use std::ffi::c_void;
    use std::ptr::NonNull;
    #[cfg(target_os = "macos")]
    use std::sync::{Mutex, PoisonError};

    use super::{CodegenError, TargetArch, validate_leaf_bytes};

    // SAFETY: The host C runtime (`libSystem` on macOS, `libc` + `libgcc`/`compiler_rt`
    // on Linux) exports these POSIX virtual-memory and cache-maintenance functions
    // with the exact C signatures below.
    #[allow(unsafe_code)]
    unsafe extern "C" {
        fn sysconf(name: i32) -> i64;
        fn mmap(
            addr: *mut c_void,
            len: usize,
            prot: i32,
            flags: i32,
            fd: i32,
            offset: i64,
        ) -> *mut c_void;
        fn munmap(addr: *mut c_void, len: usize) -> i32;
        #[cfg(target_os = "macos")]
        fn pthread_jit_write_protect_np(enabled: i32);
        #[cfg(target_os = "linux")]
        fn mprotect(addr: *mut c_void, len: usize, prot: i32) -> i32;
        #[cfg(target_arch = "aarch64")]
        fn __clear_cache(start: *mut c_void, end: *mut c_void);
    }

    #[cfg(target_os = "macos")]
    const SC_PAGESIZE: i32 = 29;
    #[cfg(target_os = "linux")]
    const SC_PAGESIZE: i32 = 30;

    const PROT_READ: i32 = 1;
    const PROT_WRITE: i32 = 2;
    const PROT_EXEC: i32 = 4;
    const MAP_PRIVATE: i32 = 0x0002;

    #[cfg(target_os = "macos")]
    const MAP_ANON_FLAGS: i32 = MAP_PRIVATE | 0x1000 | 0x0800;
    #[cfg(target_os = "macos")]
    const INIT_PROT: i32 = PROT_READ | PROT_WRITE | PROT_EXEC;

    #[cfg(target_os = "linux")]
    const MAP_ANON_FLAGS: i32 = MAP_PRIVATE | 0x0020;
    #[cfg(target_os = "linux")]
    const INIT_PROT: i32 = PROT_READ | PROT_WRITE;

    type Leaf = extern "C" fn(u64, u64, u64, u64, u64, u64, u64, u64) -> u64;

    const _: () = assert!(std::mem::size_of::<Leaf>() == std::mem::size_of::<*mut u8>());

    #[cfg(target_os = "macos")]
    static JIT_LOCK: Mutex<()> = Mutex::new(());

    pub(super) struct Page {
        ptr: NonNull<u8>,
        len: usize,
    }

    impl Page {
        pub(super) fn from_code(target: TargetArch, bytes: &[u8]) -> Result<Self, CodegenError> {
            validate_leaf_bytes(target, bytes)?;
            #[cfg(target_os = "macos")]
            let _lock = JIT_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
            let mut page = Self::map(bytes.len())?;
            page.publish(bytes)?;
            Ok(page)
        }

        fn map(code_len: usize) -> Result<Self, CodegenError> {
            let page = page_size()?;
            let len = align_len(code_len, page)?;
            // SAFETY: The address hint is null, `len` is a positive page-aligned
            // byte count, `fd` is `-1`, and `offset` is `0` for an anonymous
            // private mapping. On Linux `INIT_PROT` is `PROT_READ | PROT_WRITE`
            // (never simultaneously writable and executable); on macOS `MAP_JIT`
            // enforces per-thread W^X. `Drop` unmaps `(ptr, len)` exactly once.
            #[allow(unsafe_code)]
            let raw = unsafe { mmap(std::ptr::null_mut(), len, INIT_PROT, MAP_ANON_FLAGS, -1, 0) };
            if map_failed(raw) {
                return Err(CodegenError::Jit {
                    op: "mmap",
                    errno: errno(),
                });
            }
            let Some(ptr) = NonNull::new(raw.cast::<u8>()) else {
                return Err(CodegenError::Jit {
                    op: "mmap",
                    errno: errno(),
                });
            };
            Ok(Self { ptr, len })
        }

        #[cfg_attr(target_os = "macos", allow(clippy::unnecessary_wraps))]
        fn publish(&mut self, bytes: &[u8]) -> Result<(), CodegenError> {
            let dest = self.ptr.as_ptr();
            #[cfg(target_os = "macos")]
            {
                let _guard = MacWriteGuard::open();
                copy_bytes(bytes, dest);
                flush_icache(dest, bytes.len());
                Ok(())
            }
            #[cfg(target_os = "linux")]
            {
                copy_bytes(bytes, dest);
                #[cfg(target_arch = "aarch64")]
                flush_icache(dest, bytes.len());
                make_rx(dest, self.len)
            }
        }

        pub(super) fn invoke(&self, offset: usize, args: &[u64]) -> u64 {
            let mut regs = [0_u64; 8];
            for (slot, value) in regs.iter_mut().zip(args.iter().copied()) {
                *slot = value;
            }
            let leaf = self.leaf(offset);
            leaf(
                regs[0], regs[1], regs[2], regs[3], regs[4], regs[5], regs[6], regs[7],
            )
        }

        fn leaf(&self, offset: usize) -> Leaf {
            let entry = self.ptr.as_ptr().wrapping_add(offset);
            // SAFETY: `offset` points to the start of a validated, compiler-emitted
            // host-ISA leaf (`AAPCS64` on `aarch64`, System V AMD64 on `x86_64`)
            // inside an immutable `PROT_READ | PROT_EXEC` mapping whose instruction
            // cache has been synchronized. All callee-saved registers and stack
            // invariants are preserved by the emitter, and the `u64` return value
            // sits in `x0` / `rax`, matching `Leaf`.
            #[allow(unsafe_code)]
            unsafe {
                std::mem::transmute::<*mut u8, Leaf>(entry)
            }
        }
    }

    impl Drop for Page {
        fn drop(&mut self) {
            // SAFETY: `ptr` and `len` are the exact region returned by `mmap` in
            // `Page::map`. `Drop` executes once and no function pointer escapes `invoke`.
            #[allow(unsafe_code)]
            unsafe {
                let _ = munmap(self.ptr.as_ptr().cast::<c_void>(), self.len);
            }
        }
    }

    fn copy_bytes(bytes: &[u8], dest: *mut u8) {
        // SAFETY: `dest` points into the writable mapped `Page` of length
        // `>= bytes.len()`, and `bytes` is a disjoint Rust slice.
        #[allow(unsafe_code)]
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), dest, bytes.len());
        }
    }

    #[cfg(target_arch = "aarch64")]
    fn flush_icache(dest: *mut u8, len: usize) {
        let start = dest.cast::<c_void>();
        let end = dest.wrapping_add(len).cast::<c_void>();
        // SAFETY: `[start, end)` lies within the mapped `Page` and covers the
        // instruction bytes just written, synchronizing I-cache with D-cache on arm64.
        #[allow(unsafe_code)]
        unsafe {
            __clear_cache(start, end);
        }
    }

    #[cfg(target_os = "macos")]
    fn set_macos_write_protect(enabled: i32) {
        // SAFETY: Caller holds `JIT_LOCK` on macOS `aarch64`, toggling this
        // thread's `MAP_JIT` permission between write (`0`) and execute (`1`).
        #[allow(unsafe_code)]
        unsafe {
            pthread_jit_write_protect_np(enabled);
        }
    }

    #[cfg(target_os = "macos")]
    struct MacWriteGuard;

    #[cfg(target_os = "macos")]
    impl MacWriteGuard {
        fn open() -> Self {
            set_macos_write_protect(0);
            Self
        }
    }

    #[cfg(target_os = "macos")]
    impl Drop for MacWriteGuard {
        fn drop(&mut self) {
            set_macos_write_protect(1);
        }
    }

    #[cfg(target_os = "linux")]
    fn make_rx(dest: *mut u8, len: usize) -> Result<(), CodegenError> {
        // SAFETY: `dest` is page-aligned and `len` is the exact page-aligned
        // mapping size returned by `Page::map`. Transitioning from `RW` to `RX`
        // enforces strict W^X before any instruction fetch.
        #[allow(unsafe_code)]
        let rc = unsafe { mprotect(dest.cast::<c_void>(), len, PROT_READ | PROT_EXEC) };
        if rc != 0 {
            return Err(CodegenError::Jit {
                op: "mprotect",
                errno: errno(),
            });
        }
        Ok(())
    }

    fn page_size() -> Result<usize, CodegenError> {
        // SAFETY: `sysconf(SC_PAGESIZE)` takes no pointers and queries the
        // kernel page size constant; non-positive results are rejected below.
        #[allow(unsafe_code)]
        let raw = unsafe { sysconf(SC_PAGESIZE) };
        if raw <= 0 {
            return Err(CodegenError::Jit {
                op: "sysconf",
                errno: errno(),
            });
        }
        usize::try_from(raw).map_err(|_| CodegenError::Jit {
            op: "sysconf",
            errno: 0,
        })
    }

    fn align_len(len: usize, page: usize) -> Result<usize, CodegenError> {
        if page == 0 {
            return Err(CodegenError::Jit {
                op: "sysconf",
                errno: 0,
            });
        }
        let rem = len % page;
        if rem == 0 {
            return Ok(len);
        }
        len.checked_add(page - rem).ok_or(CodegenError::Jit {
            op: "sysconf",
            errno: 0,
        })
    }

    fn map_failed(ptr: *mut c_void) -> bool {
        ptr.is_null() || ptr.addr() == usize::MAX
    }

    fn errno() -> i32 {
        std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        CodegenError, CompileOptions, Function, Opcode, PublishedLeaves, TargetArch, compile,
        compile_for,
    };

    #[test]
    fn rejects_empty_mixed_arity_and_foreign_isa_batches() -> Result<(), CodegenError> {
        assert!(matches!(
            PublishedLeaves::publish(&[]),
            Err(CodegenError::TruncatedCode)
        ));
        let mut functions = Vec::new();
        for arity in [1, 2] {
            let mut func = Function::new(arity)?;
            func.set_return(func.arg(0)?)?;
            functions.push(compile(&func, &CompileOptions::default())?);
        }
        assert!(matches!(
            PublishedLeaves::publish(&functions),
            Err(CodegenError::ArgumentCount {
                expected: 1,
                actual: 2
            })
        ));

        let foreign = match TargetArch::HOST {
            Some(TargetArch::Arm64) => TargetArch::X86_64,
            _ => TargetArch::Arm64,
        };
        let mut f = Function::new(1)?;
        f.set_return(f.arg(0)?)?;
        let foreign_leaf = compile_for(foreign, &f, &CompileOptions::default())?;
        assert_eq!(
            PublishedLeaves::publish(&[foreign_leaf]).err(),
            Some(CodegenError::JitUnavailable)
        );
        Ok(())
    }

    #[test]
    fn published_batch_owns_leaf_bytes_and_preserves_output_order() -> Result<(), CodegenError> {
        let mut functions = Vec::new();
        for opcode in [Opcode::Sub, Opcode::Add, Opcode::Mul] {
            let mut func = Function::new(2)?;
            let value = func.binary(opcode, func.arg(0)?, func.arg(1)?)?;
            func.set_return(value)?;
            functions.push(compile(&func, &CompileOptions::default())?);
        }
        let code = match PublishedLeaves::publish(&functions) {
            Err(CodegenError::JitUnavailable) if !TargetArch::host_can_publish_wx() => {
                return Ok(());
            }
            result => result?,
        };
        drop(functions);
        assert_eq!(code.leaf_count(), 3);
        assert!(matches!(
            code.execute(&[1]),
            Err(CodegenError::ArgumentCount { .. })
        ));
        assert!(matches!(
            code.execute_first(&[1, 2, 3]),
            Err(CodegenError::ArgumentCount { .. })
        ));
        for value in 0_u64..256 {
            assert_eq!(code.execute_first(&[value, 7])?, value.wrapping_sub(7));
            assert_eq!(
                code.execute(&[value, 7])?,
                [value.wrapping_sub(7), value + 7, value * 7]
            );
        }
        Ok(())
    }

    #[test]
    fn multi_page_offsets_survive_an_independent_mapping_drop() -> Result<(), CodegenError> {
        if !TargetArch::host_can_publish_wx() {
            return Ok(());
        }
        let mut identity = Function::new(1)?;
        identity.set_return(identity.arg(0)?)?;
        let mut double = Function::new(1)?;
        let input = double.arg(0)?;
        let sum = double.binary(Opcode::Add, input, input)?;
        double.set_return(sum)?;

        let leaves = [
            compile(&identity, &CompileOptions::default())?,
            compile(&double, &CompileOptions::default())?,
        ];
        let batch = leaves
            .iter()
            .cycle()
            .take(8193)
            .cloned()
            .collect::<Vec<_>>();
        let retained = PublishedLeaves::publish(&batch)?;
        drop(batch);
        let other = PublishedLeaves::publish(&leaves)?;
        assert_eq!(other.execute(&[19])?, [19, 38]);
        drop(other);

        let results = retained.execute(&[21])?;
        assert_eq!(results.len(), 8193);
        for (index, result) in results.into_iter().enumerate() {
            assert_eq!(result, if index % 2 == 0 { 21 } else { 42 }, "leaf {index}");
        }
        Ok(())
    }

    #[cfg(all(target_arch = "aarch64", any(target_os = "macos", target_os = "linux")))]
    #[test]
    fn cpu_executes_emitted_add_arm64() -> Result<(), crate::error::CodegenError> {
        use crate::arm64::{PInst, encode};
        let bytes = encode(&[
            PInst::AddReg {
                dest: 0,
                left: 0,
                right: 1,
            },
            PInst::Ret,
        ])?;
        assert_eq!(super::execute(TargetArch::Arm64, &bytes, &[20, 22])?, 42);
        Ok(())
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux"))]
    #[test]
    fn cpu_executes_emitted_add_x86_64() -> Result<(), crate::error::CodegenError> {
        use crate::x86_64::{RAX, RDI, RSI, XInst, encode};
        let bytes = encode(&[
            XInst::MovRR { dst: RAX, src: RDI },
            XInst::AddRR {
                dst: RAX,
                right: RSI,
            },
            XInst::Ret,
        ])?;
        assert_eq!(super::execute(TargetArch::X86_64, &bytes, &[20, 22])?, 42);
        Ok(())
    }
}
