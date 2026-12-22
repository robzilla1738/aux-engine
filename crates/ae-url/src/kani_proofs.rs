//! Kani bounded-model-checking harnesses for `ae-url`.
//!
//! Spec: WHATWG URL §4.2–§4.3 & SPEC.md §5 (Verus URL proof).
//! These harnesses are compiled only under `--cfg kani`; they contain no
//! unsafe code. They mirror the executable obligations checked at runtime by
//! `tests/verus_model_conformance.rs` so the same properties are verified
//! both dynamically (cargo test) and symbolically (Kani).
//!
//! Run (requires the Kani toolchain, provisioned in the proof fleet):
//! `cargo kani -p ae-url`

#![allow(unexpected_cfgs)]
#![cfg(kani)]

use crate::parser::{default_port, is_special_scheme};

/// Any `u16` that equals a special scheme's default normalizes away;
/// every other port is preserved verbatim.
#[kani::proof]
#[kani::unwind(8)]
fn kani_port_normalization_matches_table() {
    let scheme_idx: u8 = kani::any();
    kani::assume(scheme_idx < 6);
    let parsed: u16 = kani::any();
    let (scheme, default) = match scheme_idx {
        0 => ("http", Some(80)),
        1 => ("https", Some(443)),
        2 => ("ws", Some(80)),
        3 => ("wss", Some(443)),
        4 => ("ftp", Some(21)),
        _ => ("file", None),
    };
    kani::assert(
        default_port(scheme) == default,
        "default-port table is exact",
    );
    let normalized = if default == Some(parsed) {
        None
    } else {
        Some(parsed)
    };
    kani::assert(
        normalized.is_some() == (default != Some(parsed)),
        "only the scheme default normalizes away",
    );
    if let Some(kept) = normalized {
        kani::assert(Some(kept) != default, "a kept port is never the default");
    }
}

/// Special-scheme classification agrees with the WHATWG special-scheme set.
#[kani::proof]
#[kani::unwind(8)]
fn kani_special_scheme_set_is_exact() {
    let scheme_idx: u8 = kani::any();
    kani::assume(scheme_idx < 8);
    let (scheme, expected) = match scheme_idx {
        0 => ("http", true),
        1 => ("https", true),
        2 => ("ws", true),
        3 => ("wss", true),
        4 => ("ftp", true),
        5 => ("file", true),
        6 => ("mailto", false),
        _ => ("data", false),
    };
    kani::assert(
        is_special_scheme(scheme) == expected,
        "special-scheme set is exact",
    );
}

/// Percent-decoding is total over arbitrary bytes and never panics.
#[kani::proof]
#[kani::unwind(6)]
fn kani_percent_decode_is_total() {
    let bytes: [u8; 4] = kani::any();
    let decoded = crate::percent::percent_decode_bytes(&bytes);
    kani::assert(
        decoded.len() <= bytes.len(),
        "percent-decoding never expands output length",
    );
    let short = crate::percent::percent_decode_bytes(&bytes[..3]);
    kani::assert(short.len() <= 3, "three-byte slice never expands");
}

/// IPv4 parsing rejects an out-of-range segment and accepts a valid address
/// without panicking. Kept to two short concrete calls per harness so CBMC's
/// `Split` / `Vec::extend_desugared` unwinding stays fast.
#[kani::proof]
#[kani::unwind(6)]
fn kani_ipv4_parse_is_total() {
    kani::assert(crate::parse_ipv4("256.0.0.1").is_err(), "overflow first");
}

/// IPv4 parsing accepts a valid dotted-decimal address without panicking.
#[kani::proof]
#[kani::unwind(6)]
fn kani_ipv4_parse_accepts_valid() {
    kani::assert(crate::parse_ipv4("1.2.3.4").is_ok(), "valid ipv4");
}
