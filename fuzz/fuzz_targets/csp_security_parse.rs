#![no_main]
#![forbid(unsafe_code)]

//! Totality target for CSP, HSTS, COOP/COEP/CORP/DIP, and SRI header parsers.

use ae_net::security::{
    HstsStore, parse_coep, parse_coop, parse_corp, parse_csp, parse_csp_source_list, parse_dip,
    parse_integrity_metadata,
};
use libfuzzer_sys::fuzz_target;

const NOW_UNIX: u64 = 1_700_000_000;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let _ = parse_csp(&text);
    let _ = parse_csp_source_list(&text);
    let _ = parse_coop(&text);
    let _ = parse_coep(&text);
    let _ = parse_corp(&text);
    let _ = parse_dip(&text);
    let _ = parse_integrity_metadata(&text);

    let mut hsts = HstsStore::default();
    let _ = hsts.process_header("example.com", &text, NOW_UNIX);
});
