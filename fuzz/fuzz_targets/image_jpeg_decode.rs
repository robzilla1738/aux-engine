#![no_main]
#![forbid(unsafe_code)]

//! Totality target for JPEG decoding via `ae_codec::decode_image` (magic-guided).

use libfuzzer_sys::fuzz_target;

const JPEG_MAGIC: &[u8] = b"\xFF\xD8\xFF";

fuzz_target!(|data: &[u8]| {
    let mut buf = Vec::with_capacity(JPEG_MAGIC.len() + data.len());
    if !data.starts_with(JPEG_MAGIC) {
        buf.extend_from_slice(JPEG_MAGIC);
    }
    buf.extend_from_slice(data);
    let _ = ae_codec::decode_image(&buf);
});
