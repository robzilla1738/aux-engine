//! Strict W^X publication of a finished leaf.
//!
//! On Apple Silicon the mapping is `MAP_JIT`. This thread may write the page
//! only while `pthread_jit_write_protect_np(0)` is in effect, and may execute
//! it only after the instruction cache is invalidated and write protection is
//! restored. Other hosts return [`CodegenError::JitUnavailable`].

use crate::error::CodegenError;
use crate::{CompiledCode, check_args};

/// A set of straight-line leaves that share a calling convention and inputs.
///
/// Spec: Aux Engine §4 and §14. All leaves are published in one W^X
/// transition. Only compiler-produced code is accepted, and no executable
/// address escapes the owner. A loop retains this handle across backedges.
pub struct PublishedLeaves {
    #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
    page: macos::Page,
    #[cfg(not(all(target_arch = "aarch64", target_os = "macos")))]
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
    /// Rejects empty or misaligned code, inconsistent arities and unavailable JIT mappings.
    pub fn publish(leaves: &[CompiledCode]) -> Result<Self, CodegenError> {
        let first = leaves.first().ok_or(CodegenError::TruncatedCode)?;
        let mut offsets = Vec::with_capacity(leaves.len());
        let mut bytes = Vec::new();
        for leaf in leaves {
            check_args(first.arg_count(), usize::from(leaf.arg_count()))?;
            if leaf.bytes().is_empty() || !leaf.bytes().len().is_multiple_of(4) {
                return Err(CodegenError::TruncatedCode);
            }
            offsets.push(bytes.len());
            bytes.extend_from_slice(leaf.bytes());
        }
        #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
        {
            Ok(Self {
                page: macos::Page::from_code(&bytes)?,
                offsets,
                arg_count: first.arg_count(),
            })
        }
        #[cfg(not(all(target_arch = "aarch64", target_os = "macos")))]
        Err(CodegenError::JitUnavailable)
    }

    /// Calls each leaf in publication order, reusing the immutable mapping.
    ///
    /// # Errors
    /// Rejects a mismatched argument count before calling any leaf.
    pub fn execute(&self, args: &[u64]) -> Result<Vec<u64>, CodegenError> {
        check_args(self.arg_count, args.len())?;
        #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
        {
            Ok(self
                .offsets
                .iter()
                .map(|&offset| self.page.invoke(offset, args))
                .collect())
        }
        #[cfg(not(all(target_arch = "aarch64", target_os = "macos")))]
        match self.unavailable {}
    }

    /// Calls the first leaf without allocating a result vector. A published
    /// batch is nonempty, and its first instruction is always at offset zero.
    ///
    /// # Errors
    /// Rejects a mismatched argument count before entering executable memory.
    pub fn execute_first(&self, args: &[u64]) -> Result<u64, CodegenError> {
        check_args(self.arg_count, args.len())?;
        #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
        {
            Ok(self.page.invoke(0, args))
        }
        #[cfg(not(all(target_arch = "aarch64", target_os = "macos")))]
        match self.unavailable {}
    }

    /// Number of executable leaves in this mapping.
    #[must_use]
    pub fn leaf_count(&self) -> usize {
        self.offsets.len()
    }
}

/// Runs `bytes` on the host when a JIT page can be published.
pub(crate) fn execute(bytes: &[u8], args: &[u64]) -> Result<u64, CodegenError> {
    #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
    {
        Ok(macos::Page::from_code(bytes)?.invoke(0, args))
    }
    #[cfg(not(all(target_arch = "aarch64", target_os = "macos")))]
    {
        let _ = (bytes, args);
        Err(CodegenError::JitUnavailable)
    }
}

#[cfg(all(target_arch = "aarch64", target_os = "macos"))]
mod macos {
    use std::ffi::c_void;
    use std::ptr::NonNull;
    use std::sync::{Mutex, PoisonError};

    use super::CodegenError;

    // SAFETY: libSystem on Apple Silicon exports these symbols. `sysconf` reports
    // the page size. `mmap` with `MAP_JIT` is the anonymous mapping the kernel will
    // let this process execute. `pthread_jit_write_protect_np` toggles this thread
    // between writing and executing that mapping. `sys_icache_invalidate` publishes
    // the written instruction bytes. `munmap` releases the same region.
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
        fn pthread_jit_write_protect_np(enabled: i32);
        fn sys_icache_invalidate(start: *mut c_void, len: usize);
    }

    const SC_PAGESIZE: i32 = 29;
    const MAP_PRIVATE: i32 = 0x0002;
    const MAP_ANON: i32 = 0x1000;
    const MAP_JIT: i32 = 0x0800;
    const PROT_READ: i32 = 1;
    const PROT_WRITE: i32 = 2;
    const PROT_EXEC: i32 = 4;

    type Leaf = extern "C" fn(u64, u64, u64, u64, u64, u64, u64, u64) -> u64;

    const _: () = assert!(std::mem::size_of::<Leaf>() == std::mem::size_of::<*mut u8>());

    static JIT_LOCK: Mutex<()> = Mutex::new(());

    pub(super) struct Page {
        ptr: NonNull<u8>,
        len: usize,
    }

    impl Page {
        pub(super) fn from_code(bytes: &[u8]) -> Result<Self, CodegenError> {
            if bytes.is_empty() || !bytes.len().is_multiple_of(4) {
                return Err(CodegenError::TruncatedCode);
            }
            let _lock = JIT_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
            let mut page = Self::map(bytes.len())?;
            page.publish(bytes);
            Ok(page)
        }

        fn map(code_len: usize) -> Result<Self, CodegenError> {
            let page = page_size()?;
            let len = align_len(code_len, page)?;
            // SAFETY: The hint is null, the length is a positive multiple of the
            // host page size, and the flags request a private anonymous MAP_JIT
            // region. The file descriptor is -1 and the offset is 0, which is the
            // anonymous-mapping contract. On success this pointer and length are
            // owned by `Page` and released exactly once in `Drop`.
            #[allow(unsafe_code)]
            let raw = unsafe {
                mmap(
                    std::ptr::null_mut(),
                    len,
                    PROT_READ | PROT_WRITE | PROT_EXEC,
                    MAP_PRIVATE | MAP_ANON | MAP_JIT,
                    -1,
                    0,
                )
            };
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

        fn publish(&mut self, bytes: &[u8]) {
            let writer = WriteGuard::open(self);
            writer.store(bytes);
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
            // SAFETY: Only the first byte of a complete emitted leaf can be
            // selected. Offsets are private, aligned, and recorded immediately
            // before appending each nonempty leaf to the published buffer.
            // The page is thread-local and borrowed throughout the call. Write
            // protection is back on, so the page is executable and not writable on
            // this thread, and the instruction cache was invalidated for the copied
            // prefix. The emitter produces a straight-line AAPCS64 leaf that uses
            // only x0–x15, sp, and caller-saved doubles d30–d31, and ends in `ret`.
            // It does not clobber callee-saved x19–x28 or d8–d15. The integer
            // result is in x0, which matches `Leaf`.
            #[allow(unsafe_code)]
            unsafe {
                std::mem::transmute::<*mut u8, Leaf>(entry)
            }
        }
    }

    impl Drop for Page {
        fn drop(&mut self) {
            // SAFETY: `ptr` and `len` are the exact pair returned by the `mmap` in
            // `Page::map`. `Drop` runs once. The page is neither Send nor Sync,
            // callers borrow it, and no function pointer escapes `invoke`.
            #[allow(unsafe_code)]
            unsafe {
                let _ = munmap(self.ptr.as_ptr().cast::<c_void>(), self.len);
            }
        }
    }

    struct WriteGuard<'a> {
        page: &'a mut Page,
    }

    impl<'a> WriteGuard<'a> {
        fn open(page: &'a mut Page) -> Self {
            // SAFETY: The caller holds `JIT_LOCK`, so this thread is the only one
            // toggling JIT write protection. Disabling it makes the current MAP_JIT
            // page writable and not executable until `Drop` turns protection back on.
            #[allow(unsafe_code)]
            unsafe {
                pthread_jit_write_protect_np(0);
            }
            Self { page }
        }

        fn store(&self, bytes: &[u8]) {
            let dest = self.page.ptr.as_ptr();
            // SAFETY: `dest` points at the mapped page, whose length is at least
            // `bytes.len()`, and write protection is off. `bytes` is a live Rust
            // slice in a different allocation, so the ranges do not overlap.
            #[allow(unsafe_code)]
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), dest, bytes.len());
            }
            // SAFETY: `dest` and `bytes.len()` describe the prefix just written.
            // Invalidating that range publishes those instruction bytes before
            // execution is re-enabled.
            #[allow(unsafe_code)]
            unsafe {
                sys_icache_invalidate(dest.cast::<c_void>(), bytes.len());
            }
        }
    }

    impl Drop for WriteGuard<'_> {
        fn drop(&mut self) {
            // SAFETY: This pairs with the matching disable in `open` on the same
            // thread and the same MAP_JIT page, which is still mapped. Restoring
            // protection makes the page executable and rejects further stores
            // before any instruction is fetched.
            #[allow(unsafe_code)]
            unsafe {
                pthread_jit_write_protect_np(1);
            }
        }
    }

    fn page_size() -> Result<usize, CodegenError> {
        // SAFETY: `_SC_PAGESIZE` takes no pointer and returns a process-wide
        // constant. The result is checked before it is used as an allocation size.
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
    use crate::{CodegenError, CompileOptions, Function, Opcode, PublishedLeaves, compile};

    #[test]
    fn rejects_empty_and_mixed_arity_batches() -> Result<(), CodegenError> {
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
            Err(CodegenError::JitUnavailable)
                if !cfg!(all(target_arch = "aarch64", target_os = "macos")) =>
            {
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

    #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
    #[test]
    fn multi_page_offsets_survive_an_independent_mapping_drop() -> Result<(), CodegenError> {
        let mut identity = Function::new(1)?;
        identity.set_return(identity.arg(0)?)?;
        let mut double = Function::new(1)?;
        let input = double.arg(0)?;
        let sum = double.binary(Opcode::Add, input, input)?;
        double.set_return(sum)?;

        // Even a one-instruction leaf needs four bytes. Alternating sizes
        // forces the offsets across multiple 16 KiB Apple Silicon pages.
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

    #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
    #[test]
    fn cpu_executes_emitted_add() -> Result<(), crate::error::CodegenError> {
        use crate::arm64::{PInst, encode};
        let bytes = encode(&[
            PInst::AddReg {
                dest: 0,
                left: 0,
                right: 1,
            },
            PInst::Ret,
        ])?;
        assert_eq!(super::execute(&bytes, &[20, 22])?, 42);
        Ok(())
    }
}
