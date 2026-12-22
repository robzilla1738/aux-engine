#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(Some(gm)) = ae_codec::extract_gain_map(data)
        && let Ok(base) = ae_codec::decode_image(data)
    {
        let _ = ae_codec::apply_gain_map(&base, &gm, 1.0);
    }
});
