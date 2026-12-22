#![no_main]
#![forbid(unsafe_code)]

//! Totality target for BMP decoding via `ae_codec::decode_image` (magic-guided).

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let mut buf = Vec::with_capacity(2 + data.len());
    if !data.starts_with(b"BM") {
        buf.extend_from_slice(b"BM");
    }
    buf.extend_from_slice(data);
    let _ = ae_codec::decode_image(&buf);
});
