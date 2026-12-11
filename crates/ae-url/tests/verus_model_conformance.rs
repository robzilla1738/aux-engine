//! Executable extraction bridge for `proofs/verus/ae_url_state_machine.rs`.
//!
//! Spec: WHATWG URL §4.3 (basic URL parser) & SPEC.md §5 (Verus URL proof).
//!
//! The Verus model proves its four lemmas over an abstract state machine.
//! This binary anchors the same obligations to shipped code in two halves:
//!
//! 1. **Model half** (`model::`): a line-for-line Rust mirror of the Verus
//!    spec functions (`transition`, `reconsume_rank`, `normalize_port`,
//!    `url_structural_invariant`). Exhaustive enumeration over the full
//!    finite input space machine-checks `lemma_reconsume_strictly_decreases_rank`
//!    and `lemma_port_normalization_invariant` in Rust, so the lemmas hold
//!    even before the Verus toolchain is provisioned in CI.
//! 2. **Implementation half**: the real `ae_url::Url` parser is driven over
//!    an adversarial corpus (totality: never panics), and every accepted URL
//!    is checked against `url_structural_invariant` plus port-normalization
//!    agreement with [`ae_url::parser::default_port`].
//!
//! If the mirror and `proofs/verus/ae_url_state_machine.rs` ever disagree,
//! this test is the arbiter that must be updated first; the Verus file header
//! points back here.

use std::error::Error;

use ae_url::Url;
use ae_url::parser::{default_port, is_special_scheme};

type TestResult = Result<(), Box<dyn Error>>;

/// Line-for-line mirror of the Verus model in
/// `proofs/verus/ae_url_state_machine.rs`. Keep in sync on any change.
mod model {
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub(crate) enum State {
        SchemeStart,
        Scheme,
        NoScheme,
        SpecialRelativeOrAuthority,
        PathOrAuthority,
        Relative,
        RelativeSlash,
        SpecialAuthoritySlashes,
        SpecialAuthorityIgnoreSlashes,
        Authority,
        Host,
        Hostname,
        Port,
        File,
        FileSlash,
        FileHost,
        PathStart,
        Path,
        OpaquePath,
        Query,
        Fragment,
    }

    pub(crate) const ALL_STATES: [State; 21] = [
        State::SchemeStart,
        State::Scheme,
        State::NoScheme,
        State::SpecialRelativeOrAuthority,
        State::PathOrAuthority,
        State::Relative,
        State::RelativeSlash,
        State::SpecialAuthoritySlashes,
        State::SpecialAuthorityIgnoreSlashes,
        State::Authority,
        State::Host,
        State::Hostname,
        State::Port,
        State::File,
        State::FileSlash,
        State::FileHost,
        State::PathStart,
        State::Path,
        State::OpaquePath,
        State::Query,
        State::Fragment,
    ];

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub(crate) enum SchemeKind {
        Unset,
        Http,
        Https,
        Ws,
        Wss,
        Ftp,
        File,
        Other,
    }

    pub(crate) const ALL_SCHEMES: [SchemeKind; 8] = [
        SchemeKind::Unset,
        SchemeKind::Http,
        SchemeKind::Https,
        SchemeKind::Ws,
        SchemeKind::Wss,
        SchemeKind::Ftp,
        SchemeKind::File,
        SchemeKind::Other,
    ];

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub(crate) enum InputClass {
        AsciiAlpha,
        AsciiDigit,
        SchemeSymbol,
        Colon,
        Slash,
        Backslash,
        AtSign,
        Question,
        Hash,
        LBracket,
        RBracket,
        Other,
        Eof,
    }

    pub(crate) const ALL_TOKENS: [InputClass; 13] = [
        InputClass::AsciiAlpha,
        InputClass::AsciiDigit,
        InputClass::SchemeSymbol,
        InputClass::Colon,
        InputClass::Slash,
        InputClass::Backslash,
        InputClass::AtSign,
        InputClass::Question,
        InputClass::Hash,
        InputClass::LBracket,
        InputClass::RBracket,
        InputClass::Other,
        InputClass::Eof,
    ];

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub(crate) enum Outcome {
        Advance(State),
        Reconsume(State),
        RewindToNoScheme,
        RewindAuthorityToHost,
        Accept,
        Reject,
    }

    pub(crate) fn is_special(s: SchemeKind) -> bool {
        matches!(
            s,
            SchemeKind::Http
                | SchemeKind::Https
                | SchemeKind::Ws
                | SchemeKind::Wss
                | SchemeKind::Ftp
                | SchemeKind::File
        )
    }

    pub(crate) fn default_port(s: SchemeKind) -> Option<u16> {
        match s {
            SchemeKind::Ftp => Some(21),
            SchemeKind::Http | SchemeKind::Ws => Some(80),
            SchemeKind::Https | SchemeKind::Wss => Some(443),
            _ => None,
        }
    }

    pub(crate) fn normalize_port(scheme: SchemeKind, parsed: u16) -> Option<u16> {
        if default_port(scheme) == Some(parsed) {
            None
        } else {
            Some(parsed)
        }
    }

    pub(crate) fn reconsume_rank(s: State) -> u32 {
        match s {
            State::SchemeStart => 20,
            State::Scheme => 19,
            State::NoScheme => 18,
            State::SpecialRelativeOrAuthority => 17,
            State::PathOrAuthority => 16,
            State::Relative => 15,
            State::RelativeSlash => 14,
            State::SpecialAuthoritySlashes => 13,
            State::SpecialAuthorityIgnoreSlashes => 12,
            State::Authority => 11,
            State::Host => 10,
            State::Hostname => 9,
            State::Port => 8,
            State::File => 7,
            State::FileSlash => 6,
            State::FileHost => 5,
            State::PathStart => 4,
            State::Path => 3,
            State::OpaquePath => 2,
            State::Query => 1,
            State::Fragment => 0,
        }
    }

    /// Packed form of the six boolean flags of the Verus `transition`
    /// function. Field names match the Verus parameter names one for one;
    /// packing avoids `clippy::fn_params_excessive_bools` without changing
    /// the mirror's meaning.
    #[allow(clippy::struct_excessive_bools)]
    #[derive(Clone, Copy)]
    pub(crate) struct Flags {
        pub(crate) has_base: bool,
        pub(crate) base_opaque: bool,
        pub(crate) base_is_file: bool,
        pub(crate) buffer_empty: bool,
        pub(crate) at_sign_seen: bool,
        pub(crate) inside_brackets: bool,
    }

    /// Shared terminator logic for the `Authority` state: identical outcomes
    /// by construction, factored so the mirror keeps a single copy.
    fn authority_terminator(at_sign_seen: bool, buffer_empty: bool) -> Outcome {
        if at_sign_seen && buffer_empty {
            Outcome::Reject
        } else {
            Outcome::RewindAuthorityToHost
        }
    }

    pub(crate) fn transition(
        state: State,
        token: InputClass,
        scheme: SchemeKind,
        flags: Flags,
    ) -> Outcome {
        use InputClass as T;
        use Outcome as O;
        use State as S;
        let Flags {
            has_base,
            base_opaque,
            base_is_file,
            buffer_empty,
            at_sign_seen,
            ..
        } = flags;
        match state {
            S::SchemeStart => match token {
                T::AsciiAlpha => O::Advance(S::Scheme),
                _ => O::Reconsume(S::NoScheme),
            },
            S::Scheme => match token {
                T::AsciiAlpha | T::AsciiDigit | T::SchemeSymbol => O::Advance(S::Scheme),
                T::Colon => {
                    if scheme == SchemeKind::File {
                        O::Advance(S::File)
                    } else if is_special(scheme) {
                        O::Advance(S::SpecialAuthoritySlashes)
                    } else {
                        O::Advance(S::OpaquePath)
                    }
                }
                _ => O::RewindToNoScheme,
            },
            S::NoScheme => {
                if !has_base || (base_opaque && token != T::Hash) {
                    O::Reject
                } else if base_opaque {
                    O::Advance(S::Fragment)
                } else if !base_is_file {
                    O::Reconsume(S::Relative)
                } else {
                    O::Reconsume(S::File)
                }
            }
            S::SpecialRelativeOrAuthority => O::Reconsume(S::Relative),
            S::PathOrAuthority => match token {
                T::Slash => O::Advance(S::Authority),
                _ => O::Reconsume(S::Path),
            },
            S::Relative => match token {
                T::Slash => O::Advance(S::RelativeSlash),
                T::Backslash if is_special(scheme) => O::Advance(S::RelativeSlash),
                T::Question => O::Advance(S::Query),
                T::Hash => O::Advance(S::Fragment),
                T::Eof => O::Accept,
                _ => O::Reconsume(S::Path),
            },
            S::RelativeSlash => match token {
                T::Slash | T::Backslash if is_special(scheme) => {
                    O::Advance(S::SpecialAuthorityIgnoreSlashes)
                }
                T::Slash => O::Advance(S::Authority),
                _ => O::Reconsume(S::Path),
            },
            S::SpecialAuthoritySlashes => O::Reconsume(S::SpecialAuthorityIgnoreSlashes),
            S::SpecialAuthorityIgnoreSlashes => match token {
                T::Slash | T::Backslash => O::Advance(S::SpecialAuthorityIgnoreSlashes),
                _ => O::Reconsume(S::Authority),
            },
            S::Authority => match token {
                T::Eof | T::Slash | T::Question | T::Hash => {
                    authority_terminator(at_sign_seen, buffer_empty)
                }
                T::Backslash if is_special(scheme) => {
                    authority_terminator(at_sign_seen, buffer_empty)
                }
                _ => O::Advance(S::Authority),
            },
            state => transition_authority_states(state, token, scheme, flags),
        }
    }

    /// Middle third of the mirrored `transition`: host/port/file states.
    /// Split from `transition` only to satisfy `clippy::too_many_lines`;
    /// the arm order matches the Verus source exactly.
    fn transition_authority_states(
        state: State,
        token: InputClass,
        scheme: SchemeKind,
        flags: Flags,
    ) -> Outcome {
        use InputClass as T;
        use Outcome as O;
        use State as S;
        let Flags {
            buffer_empty,
            inside_brackets,
            ..
        } = flags;
        match state {
            S::Host | S::Hostname => match token {
                T::Colon if !inside_brackets => {
                    if buffer_empty {
                        O::Reject
                    } else {
                        O::Advance(S::Port)
                    }
                }
                T::Eof | T::Slash | T::Question | T::Hash => {
                    if is_special(scheme) && buffer_empty {
                        O::Reject
                    } else {
                        O::Reconsume(S::PathStart)
                    }
                }
                T::Backslash if is_special(scheme) => {
                    if buffer_empty {
                        O::Reject
                    } else {
                        O::Reconsume(S::PathStart)
                    }
                }
                _ => O::Advance(state),
            },
            S::Port => match token {
                T::AsciiDigit => O::Advance(S::Port),
                T::Eof | T::Slash | T::Question | T::Hash => O::Reconsume(S::PathStart),
                T::Backslash if is_special(scheme) => O::Reconsume(S::PathStart),
                _ => O::Reject,
            },
            S::File => match token {
                T::Slash | T::Backslash => O::Advance(S::FileSlash),
                T::Eof => O::Accept,
                _ => O::Reconsume(S::Path),
            },
            S::FileSlash => match token {
                T::Slash | T::Backslash => O::Advance(S::FileHost),
                _ => O::Reconsume(S::Path),
            },
            S::FileHost => match token {
                T::Eof | T::Slash | T::Backslash | T::Question | T::Hash => {
                    O::Reconsume(S::PathStart)
                }
                _ => O::Advance(S::FileHost),
            },
            state => transition_path_states(state, token, scheme),
        }
    }

    /// Second half of the mirrored `transition`: path-family states. Split
    /// from `transition` only to satisfy `clippy::too_many_lines`; the
    /// arm order matches the Verus source exactly.
    fn transition_path_states(state: State, token: InputClass, scheme: SchemeKind) -> Outcome {
        use InputClass as T;
        use Outcome as O;
        use State as S;
        match state {
            S::PathStart => match token {
                T::Slash => O::Advance(S::Path),
                T::Backslash if is_special(scheme) => O::Advance(S::Path),
                T::Question if !is_special(scheme) => O::Advance(S::Query),
                T::Hash if !is_special(scheme) => O::Advance(S::Fragment),
                T::Eof => O::Accept,
                _ => O::Reconsume(S::Path),
            },
            S::Path => match token {
                T::Question => O::Advance(S::Query),
                T::Hash => O::Advance(S::Fragment),
                T::Eof => O::Accept,
                _ => O::Advance(S::Path),
            },
            S::OpaquePath => match token {
                T::Question => O::Advance(S::Query),
                T::Hash => O::Advance(S::Fragment),
                T::Eof => O::Accept,
                _ => O::Advance(S::OpaquePath),
            },
            S::Query => match token {
                T::Hash => O::Advance(S::Fragment),
                T::Eof => O::Accept,
                _ => O::Advance(S::Query),
            },
            S::Fragment => match token {
                T::Eof => O::Accept,
                _ => O::Advance(S::Fragment),
            },
            _ => unreachable!("transition routes only path-family states here"),
        }
    }
}

/// Executable `lemma_reconsume_strictly_decreases_rank`: exhaustive over all
/// 21 states × 13 token classes × 8 scheme kinds × 64 flag combinations.
#[test]
fn model_reconsume_rank_strictly_decreases() {
    use model::{ALL_SCHEMES, ALL_STATES, ALL_TOKENS, Outcome};
    let mut reconsume_cases: u64 = 0;
    for &state in &ALL_STATES {
        for &token in &ALL_TOKENS {
            for &scheme in &ALL_SCHEMES {
                for bits in 0..64_u8 {
                    let flags = model::Flags {
                        has_base: bits & 1 != 0,
                        base_opaque: bits & 2 != 0,
                        base_is_file: bits & 4 != 0,
                        buffer_empty: bits & 8 != 0,
                        at_sign_seen: bits & 16 != 0,
                        inside_brackets: bits & 32 != 0,
                    };
                    let outcome = model::transition(state, token, scheme, flags);
                    if let Outcome::Reconsume(next) = outcome {
                        assert!(
                            model::reconsume_rank(next) < model::reconsume_rank(state),
                            "rank must decrease on {state:?} --{token:?}--> {next:?}"
                        );
                        reconsume_cases += 1;
                    }
                }
            }
        }
    }
    assert!(
        reconsume_cases > 1_000,
        "expected thousands of reconsume transitions, saw {reconsume_cases}"
    );
}

/// Executable `lemma_port_normalization_invariant`: no normalized port ever
/// equals the scheme default, over the full `u16` port domain × 8 schemes.
#[test]
fn model_port_normalization_never_keeps_default() {
    use model::{ALL_SCHEMES, SchemeKind};
    for &scheme in &ALL_SCHEMES {
        for parsed in 0..=u16::MAX {
            let normalized = model::normalize_port(scheme, parsed);
            if let Some(port) = normalized {
                assert_ne!(
                    Some(port),
                    model::default_port(scheme),
                    "scheme {scheme:?} kept its default port"
                );
            }
            // Default ports normalize to `None`; every other port is kept.
            if model::default_port(scheme) == Some(parsed) {
                assert_eq!(normalized, None, "default must be dropped");
            } else {
                assert_eq!(normalized, Some(parsed), "non-default must be kept");
            }
        }
        if scheme == SchemeKind::Other || scheme == SchemeKind::Unset {
            assert_eq!(model::default_port(scheme), None);
        }
    }
}

/// The Rust mirror agrees with the implementation's scheme tables.
#[test]
fn model_scheme_tables_agree_with_implementation() {
    let cases = [
        ("ftp", model::SchemeKind::Ftp, Some(21)),
        ("http", model::SchemeKind::Http, Some(80)),
        ("https", model::SchemeKind::Https, Some(443)),
        ("ws", model::SchemeKind::Ws, Some(80)),
        ("wss", model::SchemeKind::Wss, Some(443)),
        ("file", model::SchemeKind::File, None),
        ("mailto", model::SchemeKind::Other, None),
        ("data", model::SchemeKind::Other, None),
    ];
    for (name, kind, port) in cases {
        assert_eq!(model::is_special(kind), is_special_scheme(name));
        assert_eq!(model::default_port(kind), port);
        assert_eq!(default_port(name), port);
    }
}

fn adversarial_inputs() -> Vec<String> {
    let schemes = [
        "http",
        "https",
        "ws",
        "wss",
        "ftp",
        "file",
        "foo",
        "data",
        "javascript",
        "mailto",
        "tel",
        "blob",
        "about",
        "HTTP",
        "HtTp",
    ];
    let hosts = [
        "h",
        "example.com",
        "",
        "a:b",
        "user:pass@",
        "user@",
        ":pass@",
        "@",
        "[::1]",
        "[::1",
        "::1]",
        "xn--nxasmq6b",
        "ex ample.com",
        "example.com.",
        ".example.com",
        "256.256.256.256",
        "1.2.3.4",
        "%65xample.com",
        "h:80",
        "h:0",
        "h:65535",
        "h:65536",
        "h:99999",
        "h:abc",
        "h:",
        "h:/",
        "h:80:90",
    ];
    let tails = [
        "", "/", "//", "/p", "/p?q", "/p#f", "?q", "#f", "?q#f", "/a/./b", "/a/../b", "/a//b",
        "\\", "\\p", "/%2e", "/%2E", "/%41", "/%zz", "/a b", "/a%20b", ":\u{0}", "/\u{0}",
        "/\u{7f}", "/é", "/\u{1f}", "/\u{9f}",
    ];
    let mut inputs = Vec::new();
    for scheme in schemes {
        for host in hosts {
            for tail in tails {
                inputs.push(format!("{scheme}://{host}{tail}"));
            }
        }
    }
    // Relative-resolution stress plus tab/newline stripping and file quirks.
    let base_http = "http://base.example/dir/page?x#y";
    let base_file = "file:///base/dir/";
    let relatives = [
        "/abs",
        "rel",
        "../up",
        "//other/x",
        "?q",
        "#f",
        "",
        "http://override.example/",
        "C|/win",
        "C:/win",
        "\\\\host\\share",
        "/C|/win",
    ];
    for rel in relatives {
        inputs.push(format!("{base_http} <> {rel}"));
        inputs.push(format!("{base_file} <> {rel}"));
    }
    for wrap in [
        "\t http://tab.example/\n",
        "  https://space.example/  ",
        "\r\nftp://crlf.example/\r\n",
    ] {
        inputs.push(wrap.to_string());
    }
    inputs.push("file:///C:/win/path".to_string());
    inputs.push("file://host/share".to_string());
    inputs.push("file:////quad".to_string());
    inputs.push("mailto:user@example.com".to_string());
    inputs.push("data:text/plain,hi".to_string());
    inputs.push("non-special:opaque?q#f".to_string());
    inputs.push("http://h/p?q#f".to_string());
    inputs
}

/// Totality + structural invariants on the real parser: every input returns
/// `Ok` or `Err` (never panics), and every accepted URL satisfies the
/// Verus `url_structural_invariant`.
#[test]
fn implementation_totality_and_structural_invariants() -> TestResult {
    let inputs = adversarial_inputs();
    assert!(inputs.len() > 1_000, "corpus must be large");
    let base_http =
        Url::parse("http://base.example/dir/page?x#y").map_err(|e| format!("base: {e:?}"))?;
    let base_file = Url::parse("file:///base/dir/").map_err(|e| format!("file base: {e:?}"))?;
    let mut accepted: u64 = 0;
    for input in &inputs {
        let parsed = if let Some((base_tag, rel)) = input.split_once(" <> ") {
            let base = if base_tag.starts_with("file:") {
                &base_file
            } else {
                &base_http
            };
            Url::parse_with_base(rel, Some(base))
        } else {
            Url::parse(input)
        };
        let Ok(url) = parsed else { continue };
        accepted += 1;
        check_structural_invariant(&url, input)?;
    }
    assert!(
        accepted > 500,
        "expected hundreds of accepted URLs, got {accepted}"
    );
    Ok(())
}

fn check_structural_invariant(url: &Url, input: &str) -> TestResult {
    let ctx = || format!("input {input:?} -> {}", url.href());
    // Special non-file URLs have a non-empty host.
    if url.is_special() && url.scheme() != "file" {
        assert!(!url.host().is_empty(), "empty host: {}", ctx());
    }
    // Accepted ports are never the scheme default (canonical normalization).
    if !url.port_str().is_empty() {
        let port: u16 = url
            .port_str()
            .parse()
            .map_err(|e| format!("port parses as u16: {e}"))?;
        assert_ne!(
            Some(port),
            default_port(url.scheme()),
            "default port retained: {}",
            ctx()
        );
    }
    // `file:` URLs carry empty credentials and no port.
    if url.scheme() == "file" {
        assert!(
            !url.includes_credentials(),
            "file with credentials: {}",
            ctx()
        );
        assert!(url.port_str().is_empty(), "file with port: {}", ctx());
    }
    // `port_or_known_default` agrees with the default-port table.
    let expected_default = default_port(url.scheme());
    if url.port_str().is_empty() {
        assert_eq!(url.port_or_known_default(), expected_default, "{}", ctx());
    }
    Ok(())
}

/// Default ports are dropped; adjacent non-default ports are kept, per
/// scheme, through the real parser (executable `lemma_port_normalization_invariant`
/// + `lemma_special_host_non_empty`).
#[test]
fn implementation_port_normalization_per_scheme() -> TestResult {
    let cases = [
        ("http", 80),
        ("https", 443),
        ("ws", 80),
        ("wss", 443),
        ("ftp", 21),
    ];
    for (scheme, default) in cases {
        let dropped = Url::parse(&format!("{scheme}://h:{default}/"))
            .map_err(|e| format!("{scheme} with default port must parse: {e:?}"))?;
        assert!(
            dropped.port_str().is_empty(),
            "{scheme} kept default port {default}"
        );
        for other in [1, 79, 81, 4433, 8080, 65535] {
            if other == default {
                continue;
            }
            let kept = Url::parse(&format!("{scheme}://h:{other}/"))
                .map_err(|e| format!("{scheme} with port {other} must parse: {e:?}"))?;
            assert_eq!(kept.port_str(), other.to_string());
        }
        // Empty-host special URLs are rejected (host invariant, negative side).
        // Note `http:///path` is *accepted* with host "path": the third `/`
        // is consumed by the authority-slashes state, matching browsers.
        let triple = Url::parse(&format!("{scheme}:///path"))
            .map_err(|e| format!("{scheme}:///path must parse: {e:?}"))?;
        assert_eq!(triple.host(), "path");
        assert!(Url::parse(&format!("{scheme}://?q")).is_err());
        assert!(Url::parse(&format!("{scheme}://:80/")).is_err());
    }
    // Non-special schemes keep any explicit port, including 80.
    let custom = Url::parse("foo://h:80/").map_err(|e| format!("non-special parses: {e:?}"))?;
    assert_eq!(custom.port_str(), "80");
    Ok(())
}
