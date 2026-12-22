#![no_main]
#![forbid(unsafe_code)]

//! Totality target for RFC 6265bis `Set-Cookie` and cookie-date parsing.

use libfuzzer_sys::fuzz_target;

const NOW_UNIX: u64 = 1_700_000_000;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let _ = ae_net::cookie_date::parse_cookie_date(&text);
    let _ = ae_net::cookies::parse_set_cookie(&text, "example.com", "/a/b", true, NOW_UNIX);
    let _ = ae_net::cookies::parse_set_cookie(&text, "example.com", "/a/b", false, NOW_UNIX);
    let _ = ae_net::cookies::default_path(&text);
    let _ = ae_net::cookies::domain_matches(&text, "example.com");
    let _ = ae_net::cookies::path_matches(&text, "/a");
});
