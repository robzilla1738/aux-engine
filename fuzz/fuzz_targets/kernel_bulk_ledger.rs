#![no_main]
#![forbid(unsafe_code)]

//! Totality target for the kernel's bulk-answer ledger: streamed answers,
//! cancellation, view teardown, stall expiry, and accounting invariants.

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    ae_kernel::fuzz_bulk_ledger(data);
});
