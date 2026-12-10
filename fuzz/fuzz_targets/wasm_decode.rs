#![no_main]
#![forbid(unsafe_code)]

//! Totality target for the WebAssembly binary decoder.
//!
//! `Module::parse` is the single production entry point for turning untrusted
//! `.wasm` bytes into a validated module: LEB128 decoding, section layout, type
//! and function validation, and the GC/threads proposals all sit behind it.
//!
//! Bytes are fed unmodified — the decoder's contract is exactly total on
//! arbitrary byte sequences. A successful decode is followed by reading the
//! import/export tables so the accessors run on newly built indices.

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(module) = ae_wasm::Module::parse(data) {
        let _ = module.import_entries().len();
        let _ = module.export_entries().len();
        for export in module.export_entries() {
            let _ = module.exported_memory_limits(&export.name);
            let _ = module.exported_table_limits(&export.name);
        }
    }
});
