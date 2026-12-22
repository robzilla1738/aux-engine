#![no_main]
#![forbid(unsafe_code)]

//! Totality target for HTTP/1.1 request/response head parsing and chunked decoding.

use std::io::Cursor;

use libfuzzer_sys::fuzz_target;

const MAX_BODY_BYTES: u64 = 1024 * 1024;

fuzz_target!(|data: &[u8]| {
    let _ = ae_net::http1::parse_request_head(data);
    if let Ok(Some((head, _))) = ae_net::http1::parse_response_head(data) {
        let _ = ae_net::http1::response_body_framing(&head);
    }

    let mut chunked_whole = ae_net::http1::ChunkedDecoder::new();
    let _ = chunked_whole.push(data, true);

    let mut chunked_stream = ae_net::http1::ChunkedDecoder::new();
    for chunk in data.chunks(3) {
        if chunked_stream.push(chunk, false).is_err() {
            break;
        }
    }
    let _ = chunked_stream.push(&[], true);

    let mut reader = ae_net::http1::Http1Reader::new(Cursor::new(data));
    let _ = ae_net::http1::read_response_from(&mut reader, "GET", MAX_BODY_BYTES);
});
