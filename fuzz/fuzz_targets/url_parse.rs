#![no_main]
#![forbid(unsafe_code)]

//! Totality target for the WHATWG URL parser (`ae-url`).
//!
//! `Url::parse` and `Url::parse_with_base` are the two shipped entry points
//! for untrusted URL input (navigation, Fetch, WebSocket, `href`/`src`
//! reflection, `URL` constructor). The contract is totality: arbitrary bytes
//! — including unpaired surrogates, NUL, C0 controls, tab/newline stripping,
//! `@`-heavy authorities, bracket confusion, and adversarial ports — must
//! produce `Ok` or `UrlError`, never a panic, hang, or unbounded allocation.
//!
//! On success the target additionally asserts the Verus structural
//! invariants (`proofs/verus/ae_url_state_machine.rs`): special non-`file`
//! URLs carry a non-empty host, accepted ports are never the scheme default,
//! and `file:` URLs keep empty credentials and no port.

use libfuzzer_sys::fuzz_target;

fn check_invariants(url: &ae_url::Url, input: &str) {
    if url.is_special() && url.scheme() != "file" {
        assert!(
            !url.host().is_empty(),
            "empty host for special URL from {input:?}"
        );
    }
    if !url.port_str().is_empty() {
        let port: u16 = url.port_str().parse().expect("port parses as u16");
        assert_ne!(
            Some(port),
            ae_url::parser::default_port(url.scheme()),
            "default port retained for {input:?}"
        );
    }
    if url.scheme() == "file" {
        assert!(
            !url.includes_credentials(),
            "file URL with credentials from {input:?}"
        );
        assert!(
            url.port_str().is_empty(),
            "file URL with port from {input:?}"
        );
    }
}

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let input = text.as_ref();

    // Absolute parse plus the `href`-setter path (parse-then-replace).
    if let Ok(url) = ae_url::Url::parse(input) {
        check_invariants(&url, input);
        let mut slot = url;
        let _ = slot.set_href(input);
    }

    // Relative resolution against representative http and file bases.
    if let Ok(base) = ae_url::Url::parse("http://base.example/dir/page?x#y") {
        if let Ok(url) = ae_url::Url::parse_with_base(input, Some(&base)) {
            check_invariants(&url, input);
        }
    }
    if let Ok(base) = ae_url::Url::parse("file:///base/dir/") {
        if let Ok(url) = ae_url::Url::parse_with_base(input, Some(&base)) {
            check_invariants(&url, input);
        }
    }

    // Individual setters (WPT `href` setter table surface).
    if let Ok(mut url) = ae_url::Url::parse("http://h/") {
        let _ = url.set_host(input);
        let _ = url.set_hostname(input);
        let _ = url.set_pathname(input);
        let _ = url.set_search(input);
        let _ = url.set_hash(input);
        let _ = url.set_protocol(input);
        let _ = url.set_port(input);
    }
});
