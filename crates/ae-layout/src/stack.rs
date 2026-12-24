//! Recursion over a document's nesting on a stack sized for it.

/// Nesting that any thread's stack holds.
const SHALLOW_LEVELS: usize = 64;
/// Stack for one more level of nesting, above [`BASE_STACK`].
const STACK_PER_LEVEL: usize = 16 << 10;
const BASE_STACK: usize = 8 << 20;

/// Runs `work`, which recurses `levels` deep, on the calling thread when that
/// is shallow and otherwise on a thread sized for it. `false` when it could not
/// run to its end.
pub fn run_nested(levels: usize, work: impl FnOnce() + Send) -> bool {
    run_nested_result(levels, work).is_some()
}

/// [`run_nested`] returning what `work` returned; `None` when the worker could
/// not start or panicked.
pub fn run_nested_result<R: Send>(levels: usize, work: impl FnOnce() -> R + Send) -> Option<R> {
    if levels <= SHALLOW_LEVELS {
        return Some(work());
    }
    let size = BASE_STACK.saturating_add(levels.saturating_mul(STACK_PER_LEVEL));
    std::thread::scope(|scope| {
        let worker = std::thread::Builder::new()
            .stack_size(size)
            .spawn_scoped(scope, work)
            .ok()?;
        match worker.join() {
            Ok(value) => Some(value),
            Err(payload) => std::panic::resume_unwind(payload),
        }
    })
}
