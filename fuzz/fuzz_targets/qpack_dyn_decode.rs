#![no_main]
#![forbid(unsafe_code)]

//! Totality target for QPACK dynamic table encoder/decoder instruction streams.

use ae_net::qpack_dyn::{QpackDecoderDyn, QpackEncoder, decode_insert_count};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let split = data.len() / 2;
    let (instructions, section) = data.split_at(split);

    let mut decoder = QpackDecoderDyn::new(4096);
    let _ = decoder.apply_encoder_instructions(instructions);
    let _ = decoder.decode_section(section);

    let mut encoder = QpackEncoder::new(4096);
    let _ = encoder.apply_decoder_instructions(instructions);

    if let Some((&a, rest)) = data.split_first() {
        let b = rest.first().copied().unwrap_or(0);
        let c = rest.get(1).copied().unwrap_or(0);
        let _ = decode_insert_count(u64::from(a), u64::from(b), u64::from(c));
    }
});
