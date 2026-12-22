#![no_main]
#![forbid(unsafe_code)]

//! Totality target for DNS wire responses, PAC/SOCKS5 proxy responses, WebSocket, and SSE.

use ae_net::realtime::{SseParser, WsDecoder};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = ae_net::dns::parse_response(data, 0x1234);
    let _ = ae_net::proxy::socks5_method_selected(data);
    let _ = ae_net::proxy::socks5_connect_reply(data);

    let mut ws = WsDecoder::default();
    let _ = ws.push(data);

    let mut sse = SseParser::default();
    let _ = sse.push(data);

    let text = String::from_utf8_lossy(data);
    let _ = ae_net::proxy::parse_pac_result(&text);
});
