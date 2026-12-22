#![no_main]
#![forbid(unsafe_code)]

//! Totality target for PDF document parsing, text extraction, display lists, and rendering.

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = ae_pdf::extract_text(data);
    let _ = ae_pdf::page_count(data);
    let _ = ae_pdf::page_display_list(data, 0);
    let _ = ae_pdf::render_page(data, 0, 1.0);
});
