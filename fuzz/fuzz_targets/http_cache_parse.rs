#![no_main]
#![forbid(unsafe_code)]

//! Totality target for HTTP cache validators, headers, HTTP dates, and byte-range parsing.

use ae_net::cache::{CacheEntry, age_value, freshness_lifetime, parse_http_date, strong_validator};
use ae_net::headers::Headers;
use ae_net::range::{ContentRange, parse_multipart_byteranges, parse_range_header};
use libfuzzer_sys::fuzz_target;

const NOW_UNIX: u64 = 1_700_000_000;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let _ = parse_http_date(&text);
    let _ = parse_range_header(&text);
    let _ = ContentRange::parse(&text);
    let _ = parse_multipart_byteranges(&text, data);

    let mut headers = Headers::default();
    for line in text.lines().take(32) {
        if let Some((name, value)) = line.split_once(':') {
            let _ = headers.append_str(name.trim(), value.trim());
        }
    }
    let _ = headers.content_length();
    let _ = headers.transfer_codings();
    let _ = headers.connection_tokens();
    let _ = strong_validator(&headers);
    let _ = age_value(&headers);
    let _ = freshness_lifetime(&headers, 200, NOW_UNIX);
    let _ = CacheEntry::stale_while_revalidate_seconds(&headers);
});
