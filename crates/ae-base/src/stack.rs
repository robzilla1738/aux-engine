//! Native stack budget shared by every recursive engine component.
//!
//! Untrusted input decides how deeply the script parser, the bytecode
//! compiler, the regular-expression engine, and calls between script and native
//! code nest. Each of those paths asks [`exhausted`] before it goes one level
//! deeper and reports an ordinary error, which script sees as a `RangeError`,
//! instead of running into the guard page and ending the process.
//!
//! Safe Rust cannot ask the operating system where the current stack ends, so
//! the budget is measured from the highest address seen on the thread and the
//! size the thread was created with. A thread nobody declared is assumed to
//! have the two-mebibyte stack [`std::thread::spawn`] gives it. A quarter of
//! every stack is held back for native code that runs between two checks, such
//! as a layout pass that a script getter forces, and for the frames above the
//! first check.

use core::cell::Cell;

/// Wording script engines use when recursion runs out of stack.
pub const EXHAUSTED_MESSAGE: &str = "Maximum call stack size exceeded";

/// Stack size to request for a thread that runs page script.
pub const PAGE_THREAD_BYTES: usize = 8 * MIB;

const MIB: usize = 1024 * 1024;

/// `std::thread` default when neither `Builder::stack_size` nor
/// `RUST_MIN_STACK` says otherwise.
const DEFAULT_THREAD_BYTES: usize = 2 * MIB;

/// Address range of one thread's stack. Stacks grow towards lower addresses on
/// every supported target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Bounds {
    /// Highest address observed so far.
    top: usize,
    /// Lowest address recursion may reach.
    floor: usize,
    /// Size of the whole stack.
    size: usize,
}

impl Bounds {
    const fn new(size: usize) -> Self {
        Self {
            top: 0,
            floor: 0,
            size,
        }
    }

    /// Accounts for a frame at `here` and returns the bytes left above the floor.
    fn remaining_at(&mut self, here: usize) -> usize {
        if here > self.top {
            self.top = here;
            self.floor = here.saturating_sub(self.size - self.size / 4);
        }
        here.saturating_sub(self.floor)
    }
}

thread_local! {
    static BOUNDS: Cell<Bounds> = const { Cell::new(Bounds::new(DEFAULT_THREAD_BYTES)) };
}

/// Records that the current thread was created with a stack of `bytes`.
pub fn declare_thread(bytes: usize) {
    BOUNDS.set(Bounds::new(bytes));
    let _ = remaining();
}

/// Records the stack size of the process's main thread.
///
/// Call this first thing in `main`, before a sandbox denies the read of the
/// limit that Linux applies to the main stack.
pub fn declare_main_thread() {
    declare_thread(main_thread_bytes());
}

/// Bytes the current thread may still use before [`exhausted`] reports true.
#[must_use]
#[inline]
pub fn remaining() -> usize {
    let marker = 0_u8;
    let here = core::ptr::from_ref(core::hint::black_box(&marker)).addr();
    let mut bounds = BOUNDS.get();
    let top = bounds.top;
    let left = bounds.remaining_at(here);
    if bounds.top != top {
        BOUNDS.set(bounds);
    }
    left
}

/// Whether the current thread has no stack left for another level of recursion.
#[must_use]
#[inline]
pub fn exhausted() -> bool {
    remaining() == 0
}

#[cfg(target_os = "linux")]
fn main_thread_bytes() -> usize {
    std::fs::read_to_string("/proc/self/limits")
        .ok()
        .and_then(|limits| soft_stack_limit(&limits))
        .map_or(PAGE_THREAD_BYTES, |bytes| bytes.min(PAGE_THREAD_BYTES))
}

#[cfg(not(target_os = "linux"))]
const fn main_thread_bytes() -> usize {
    if cfg!(any(target_os = "ios", target_os = "windows")) {
        MIB
    } else {
        PAGE_THREAD_BYTES
    }
}

/// Reads the soft stack limit out of `/proc/self/limits`. `None` stands for a
/// missing or unlimited entry.
#[cfg(any(target_os = "linux", test))]
fn soft_stack_limit(limits: &str) -> Option<usize> {
    limits
        .lines()
        .find_map(|line| line.strip_prefix("Max stack size"))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_shrinks_with_the_frame_address_and_ends_at_zero() {
        let mut bounds = Bounds::new(4 * MIB);
        assert_eq!(bounds.remaining_at(100 * MIB), 3 * MIB);
        assert_eq!(bounds.remaining_at(98 * MIB), MIB);
        assert_eq!(bounds.remaining_at(97 * MIB), 0);
        assert_eq!(bounds.remaining_at(96 * MIB), 0);
    }

    #[test]
    fn a_shallower_frame_moves_the_budget_up() {
        let mut bounds = Bounds::new(4 * MIB);
        let _ = bounds.remaining_at(100 * MIB);
        assert_eq!(bounds.remaining_at(101 * MIB), 3 * MIB);
        assert_eq!(bounds.remaining_at(98 * MIB), 0);
    }

    #[test]
    fn a_stack_near_address_zero_does_not_wrap() {
        let mut bounds = Bounds::new(4 * MIB);
        assert_eq!(bounds.remaining_at(MIB), MIB);
        assert_eq!(bounds.remaining_at(0), 0);
    }

    #[test]
    fn a_declared_size_applies_to_its_own_thread_only() {
        let declared = std::thread::spawn(|| {
            declare_thread(64 * MIB);
            BOUNDS.get().size
        })
        .join();
        assert!(matches!(declared, Ok(size) if size == 64 * MIB));
        let undeclared = std::thread::spawn(|| BOUNDS.get().size).join();
        assert!(matches!(undeclared, Ok(size) if size == DEFAULT_THREAD_BYTES));
    }

    #[test]
    fn soft_stack_limit_reads_the_proc_table() {
        let table = "Limit                     Soft Limit           Hard Limit           Units     \n\
                     Max data size             unlimited            unlimited            bytes     \n\
                     Max stack size            8388608              unlimited            bytes     \n";
        assert_eq!(soft_stack_limit(table), Some(8 * MIB));
        assert_eq!(
            soft_stack_limit("Max stack size  unlimited  unlimited  bytes"),
            None
        );
        assert_eq!(soft_stack_limit(""), None);
    }
}
