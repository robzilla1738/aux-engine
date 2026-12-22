#![no_main]
#![forbid(unsafe_code)]

//! Totality target for HTTP/3 varints, frames, settings, static QPACK, and WebTransport framing.

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = ae_net::h3::read_varint(data);
    let _ = ae_net::h3::H3Frame::parse_all(data);
    let _ = ae_net::h3::parse_h3_settings(data);
    let _ = ae_net::h3::qpack_decode(data);
    let _ = ae_net::webtransport::parse_wt_datagram(data);
    let _ = ae_net::webtransport::parse_wt_stream_preamble(data);
    let _ = ae_net::webtransport::parse_capsules(data);
});
