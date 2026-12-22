#![no_main]
#![forbid(unsafe_code)]

//! Totality target for HTTP/2 frame decoding, connection state machine, and priorities.

use ae_net::h2::{CLIENT_PREFACE, ExtensiblePriority, H2Connection, H2FrameDecoder, H2Role};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let mut decoder = H2FrameDecoder::new(16_384);
    let _ = decoder.push(data);

    let mut client = H2Connection::new(H2Role::Client);
    let _ = client.receive(data);

    let mut server = H2Connection::new(H2Role::Server);
    let _ = server.receive(CLIENT_PREFACE);
    let _ = server.receive(data);

    let text = String::from_utf8_lossy(data);
    let _ = ExtensiblePriority::parse(&text);
});
