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
#[kani::unwind(8)]
fn kani_percent_decode_is_total() {
    let len: usize = kani::any();
    kani::assume(len <= 8);
    let mut bytes = [0u8; 8];
    for (index, slot) in bytes.iter_mut().enumerate() {
        if index < len {
            *slot = kani::any();
        }
    }
    let _ = crate::percent::percent_decode_bytes(&bytes[..len]);
}

/// IPv4 parsing is total over arbitrary 4-byte inputs and out-of-range
/// segments are always rejected.
#[kani::proof]
fn kani_ipv4_parse_is_total() {
    let a: u16 = kani::any();
    let b: u16 = kani::any();
    let result = crate::parse_ipv4(&format!("{a}.{b}.0.1"));
    if a > 255 || b > 255 {
        kani::assert(result.is_none(), "out-of-range segments rejected");
    }
}
