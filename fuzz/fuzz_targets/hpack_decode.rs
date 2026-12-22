#![no_main]
#![forbid(unsafe_code)]

//! Totality target for HPACK header block and Huffman decoding.

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    for max_size in [0_usize, 128, 4096] {
        let mut decoder = ae_net::hpack::HpackDecoder::new(max_size);
        let _ = decoder.decode(data);
    }
    let _ = ae_net::hpack_huffman::huffman_decode(data);
});
