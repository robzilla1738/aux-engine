//! Strict W^X publication of a finished leaf.
//!
//! On Apple Silicon the mapping is `MAP_JIT`. This thread may write the page
//! only while `pthread_jit_write_protect_np(0)` is in effect, and may execute
//! it only after the instruction cache is invalidated and write protection is
//! restored. Other hosts return [`CodegenError::JitUnavailable`].

use crate::error::CodegenError;

/// Runs `bytes` on the host when a JIT page can be published.
pub(crate) fn execute(bytes: &[u8], args: &[u64]) -> Result<u64, CodegenError> {
    #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
    {
        macos::execute(bytes, args)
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

    pub(super) fn execute(bytes: &[u8], args: &[u64]) -> Result<u64, CodegenError> {
        if bytes.is_empty() || !bytes.len().is_multiple_of(4) {
            return Err(CodegenError::TruncatedCode);
        }
        let _lock = JIT_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let mut page = Page::map(bytes.len())?;
        page.publish(bytes);
        Ok(page.invoke(args))
    }

    struct Page {
        ptr: NonNull<u8>,
        len: usize,
    }

    impl Page {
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

        fn invoke(&self, args: &[u64]) -> u64 {
            let mut regs = [0_u64; 8];
            for (slot, value) in regs.iter_mut().zip(args.iter().copied()) {
                *slot = value;
            }
            let leaf = self.leaf();
            leaf(
                regs[0], regs[1], regs[2], regs[3], regs[4], regs[5], regs[6], regs[7],
            )
        }

        fn leaf(&self) -> Leaf {
            // SAFETY: `ptr` is the base of the MAP_JIT page just published. Write
            // protection is back on, so the page is executable and not writable on
            // this thread, and the instruction cache was invalidated for the copied
            // prefix. The emitter produces a straight-line AAPCS64 leaf that uses
            // only x0–x15, sp, and caller-saved doubles d30–d31, and ends in `ret`.
            // It does not clobber callee-saved x19–x28 or d8–d15. The integer
            // result is in x0, which matches `Leaf`.
            #[allow(unsafe_code)]
            unsafe {
                std::mem::transmute::<*mut u8, Leaf>(self.ptr.as_ptr())
            }
        }
    }

    impl Drop for Page {
        fn drop(&mut self) {
            // SAFETY: `ptr` and `len` are the exact pair returned by the `mmap` in
            // `Page::map`. `Drop` runs once. The JIT lock is held by `execute` for
            // the whole publication, call, and unmap, so no other thread still
            // treats this address as executable.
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
