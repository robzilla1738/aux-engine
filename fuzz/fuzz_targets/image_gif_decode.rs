#![no_main]
#![forbid(unsafe_code)]

//! Totality target for GIF87a/GIF89a decoding via `ae_codec::decode_image` (magic-guided).

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        let _ = ae_codec::decode_image(data);
        return;
    }
    let mut buf = Vec::with_capacity(6 + data.len());
    buf.extend_from_slice(b"GIF89a");
    buf.extend_from_slice(data);
    let _ = ae_codec::decode_image(&buf);
});
