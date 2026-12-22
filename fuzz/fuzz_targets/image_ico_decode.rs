#![no_main]
#![forbid(unsafe_code)]

//! Totality target for ICO/CUR decoding via `ae_codec::decode_image` (magic-guided).

use libfuzzer_sys::fuzz_target;

const ICO_HEADER: &[u8] = &[0, 0, 1, 0, 1, 0];

fuzz_target!(|data: &[u8]| {
    let is_ico = data.len() >= 6
        && data
            .get(..4)
            .is_some_and(|m| m == [0, 0, 1, 0] || m == [0, 0, 2, 0])
        && data.get(4..6) != Some([0, 0].as_slice());
    if is_ico {
        let _ = ae_codec::decode_image(data);
        return;
    }
    let mut buf = Vec::with_capacity(ICO_HEADER.len() + data.len());
    buf.extend_from_slice(ICO_HEADER);
    buf.extend_from_slice(data);
    let _ = ae_codec::decode_image(&buf);
});
