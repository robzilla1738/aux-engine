#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = ae_codec::decode_image(data);
    let _ = ae_codec::decode_animation(data);
});
