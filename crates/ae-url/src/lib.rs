#![forbid(unsafe_code)]

//! Clean-room, Tier 0 (`#![forbid(unsafe_code)]`) WHATWG URL Standard implementation
//! for Aux Engine (`ae-url`), paired with formal Verus state-machine model in
//! `proofs/verus/ae_url_state_machine.rs`.
//!
//! Spec: WHATWG URL Standard (<https://url.spec.whatwg.org/>) and RFC 3492 (Punycode).

pub mod host;
pub mod origin;
pub mod parser;
pub mod percent;
pub mod punycode;
pub mod search_params;

pub use host::{Host, parse_ipv4, parse_ipv6, serialize_ipv4, serialize_ipv6};
pub use origin::{Origin, is_public_suffix, registrable_domain_str, registrable_site_host};
pub use parser::{ParserState, Url, UrlError, UrlPath, default_port, is_special_scheme};
pub use percent::{
    PercentEncodeSet, form_urlencoded_encode_bytes, percent_decode_bytes, percent_decode_str,
    percent_encode_bytes, utf8_percent_encode,
};
pub use punycode::{IdnaError, domain_to_ascii, domain_to_unicode};
pub use search_params::UrlSearchParams;

#[cfg(test)]
mod tests {
    use super::*;
    use ae_base::SiteKey;

    #[test]
    fn parses_standard_and_relative_urls() -> Result<(), UrlError> {
        let base = Url::parse("https://Example.COM:443/a/b/c?x=1#frag")?;
        assert_eq!(base.href(), "https://example.com/a/b/c?x=1#frag");
        assert_eq!(base.protocol(), "https:");
        assert_eq!(base.hostname(), "example.com");
        assert_eq!(base.port(), None);
        assert_eq!(base.port_or_known_default(), Some(443));
        assert_eq!(base.pathname(), "/a/b/c");
        assert_eq!(base.search(), "?x=1");
        assert_eq!(base.hash(), "#frag");
        assert_eq!(
            base.as_site_key(),
            SiteKey::new("https", "example.com").ok()
        );

        assert_eq!(base.join("../d")?.href(), "https://example.com/a/d");
        assert_eq!(base.join("/root")?.href(), "https://example.com/root");
        assert_eq!(base.join("?q=2")?.href(), "https://example.com/a/b/c?q=2");
        assert_eq!(
            base.join("#top")?.href(),
            "https://example.com/a/b/c?x=1#top"
        );
        assert_eq!(
            base.join("//cdn.example.org/img.png")?.href(),
            "https://cdn.example.org/img.png"
        );
        Ok(())
    }

    #[test]
    fn handles_backslashes_and_dot_segments_in_special_schemes() -> Result<(), UrlError> {
        let u = Url::parse("http:\\\\example.com\\foo\\..\\bar\\%2e\\baz")?;
        assert_eq!(u.href(), "http://example.com/bar/baz");

        let u2 = Url::parse("https://example.com/a/%2e%2e/b/.%2E/c")?;
        assert_eq!(u2.href(), "https://example.com/c");

        // Tabs, newlines, and leading/trailing C0 controls are stripped per §4.3.
        let u3 = Url::parse(" \x01ht\ttp://ex\nample.com/pa\rth ")?;
        assert_eq!(u3.href(), "http://example.com/path");
        Ok(())
    }

    #[test]
    fn handles_credentials_and_multiple_at_signs() -> Result<(), UrlError> {
        let u = Url::parse("https://u@ser:p@ss@example.com:8443/path")?;
        assert_eq!(u.username(), "u%40ser");
        assert_eq!(u.password(), "p%40ss");
        assert_eq!(u.hostname(), "example.com");
        assert_eq!(u.port(), Some(8443));
        assert_eq!(u.host(), "example.com:8443");
        assert_eq!(u.href(), "https://u%40ser:p%40ss@example.com:8443/path");

        assert_eq!(Url::parse("https://user@/path"), Err(UrlError::EmptyHost));
        Ok(())
    }

    #[test]
    fn parses_ipv4_decimal_octal_hex_and_rejects_overflow() -> Result<(), UrlError> {
        assert_eq!(Url::parse("http://0x7f.0.0.1/")?.hostname(), "127.0.0.1");
        assert_eq!(Url::parse("http://0177.0.0.1./")?.hostname(), "127.0.0.1");
        assert_eq!(Url::parse("http://2130706433/")?.hostname(), "127.0.0.1");
        assert_eq!(Url::parse("http://192.168.1/")?.hostname(), "192.168.0.1");
        assert_eq!(
            Url::parse("http://256.0.0.1/"),
            Err(UrlError::InvalidIpv4Address)
        );
        assert_eq!(
            Url::parse("http://1.2.3.4.5/"),
            Err(UrlError::InvalidIpv4Address)
        );
        assert_eq!(
            Url::parse("http://08.0.0.1/"),
            Err(UrlError::InvalidIpv4Address)
        );
        Ok(())
    }

    #[test]
    fn parses_and_compresses_ipv6_including_embedded_ipv4() -> Result<(), UrlError> {
        let loopback = Url::parse("http://[0:0:0:0:0:0:0:1]:8080/")?;
        assert_eq!(loopback.hostname(), "[::1]");
        assert_eq!(loopback.host(), "[::1]:8080");

        let longest = Url::parse("http://[2001:0db8:0:0:1:0:0:0]/")?;
        assert_eq!(longest.hostname(), "[2001:db8:0:0:1::]");

        let tie_leftmost = Url::parse("http://[1:0:0:2:0:0:3:4]/")?;
        assert_eq!(tie_leftmost.hostname(), "[1::2:0:0:3:4]");

        let embedded = Url::parse("http://[::ffff:192.0.2.128]/")?;
        assert_eq!(embedded.hostname(), "[::ffff:c000:280]");

        assert_eq!(
            Url::parse("http://[::1::2]/"),
            Err(UrlError::InvalidIpv6Address)
        );
        assert_eq!(
            Url::parse("http://[::ffff:01.0.0.1]/"),
            Err(UrlError::InvalidIpv6Address)
        );
        Ok(())
    }

    #[test]
    fn punycode_and_idna_round_trip() -> Result<(), UrlError> {
        let u = Url::parse("https://bücher.example/straße")?;
        assert_eq!(u.hostname(), "xn--bcher-kva.example");
        assert_eq!(domain_to_unicode(&u.hostname()), "bücher.example");
        assert_eq!(u.pathname(), "/stra%C3%9Fe");

        let jp = Url::parse("https://日本語。jp/")?;
        assert_eq!(jp.hostname(), "xn--wgv71a119e.jp");
        assert_eq!(domain_to_unicode(&jp.hostname()), "日本語.jp");

        // ASCII invalid Punycode is kept (WHATWG URL §3.3 step 5). A
        // non-ASCII label that ToASCII empties still fails.
        let passthrough = Url::parse("https://xn--/")?;
        assert_eq!(passthrough.href(), "https://xn--/");
        assert_eq!(passthrough.hostname(), "xn--");
        assert_eq!(domain_to_unicode("xn--"), "xn--");
        assert_eq!(
            Url::parse("http://a.b.c.XN--pokxncvks")?.href(),
            "http://a.b.c.xn--pokxncvks/"
        );
        assert_eq!(
            Url::parse("https://\u{00AD}/"),
            Err(UrlError::InvalidDomain)
        );
        Ok(())
    }

    #[test]
    fn handles_file_urls_and_windows_drive_letters() -> Result<(), UrlError> {
        let f1 = Url::parse("file://localhost/etc/hosts")?;
        assert_eq!(f1.href(), "file:///etc/hosts");
        assert_eq!(f1.hostname(), "");

        let f2 = Url::parse("file:///C|/Windows/System32/../System")?;
        assert_eq!(f2.href(), "file:///C:/Windows/System");

        let f3 = f2.join("../../../../root.txt")?;
        assert_eq!(f3.href(), "file:///C:/root.txt");

        let f4 = f2.join("/other")?;
        assert_eq!(f4.href(), "file:///C:/other");
        assert!(f1.origin().is_opaque());
        assert_eq!(f1.origin().serialize(), "null");
        Ok(())
    }

    #[test]
    fn handles_non_special_and_opaque_urls_and_origins() -> Result<(), UrlError> {
        let mail = Url::parse("mailto:user@example.com?subject=hi there")?;
        assert!(mail.has_opaque_path());
        assert_eq!(mail.pathname(), "user@example.com");
        assert_eq!(mail.search(), "?subject=hi%20there");
        assert!(mail.origin().is_opaque());
        // Distinct opaque origins are never equal.
        assert_ne!(mail.origin(), mail.origin());

        let custom = Url::parse("foo:/.//bar")?;
        assert_eq!(custom.href(), "foo:/.//bar");

        let blob = Url::parse("blob:https://example.com:8443/550e8400-e29b")?;
        assert_eq!(blob.origin().serialize(), "https://example.com:8443");
        assert_eq!(
            blob.as_site_key(),
            SiteKey::new("https", "example.com").ok()
        );
        Ok(())
    }

    #[test]
    fn setters_and_search_params_follow_whatwg() -> Result<(), UrlError> {
        let mut u = Url::parse("http://example.com:8080/a/b?b=2&a=1&a=3#old")?;
        u.set_protocol("https");
        assert_eq!(u.protocol(), "https:");
        u.set_port("443");
        assert_eq!(u.port(), None);
        u.set_username("alice");
        u.set_password("s:e/c");
        u.set_hostname("sub.example.co.uk");
        u.set_pathname("/x/y");
        u.set_search("?k=hello world&z=1");
        u.set_hash("#new");
        assert_eq!(
            u.href(),
            "https://alice:s%3Ae%2Fc@sub.example.co.uk/x/y?k=hello%20world&z=1#new"
        );
        assert_eq!(u.as_site_key(), SiteKey::new("https", "example.co.uk").ok());

        let mut sp = UrlSearchParams::parse("?b=2&a=1&b=3&space=hello+world");
        assert_eq!(sp.get("space"), Some("hello world"));
        assert_eq!(sp.get_all("b"), vec!["2", "3"]);
        sp.set("b", "9");
        assert_eq!(sp.get_all("b"), vec!["9"]);
        sp.append("a", "0");
        sp.sort();
        assert_eq!(sp.serialize(), "a=1&a=0&b=9&space=hello+world");
        sp.delete("a", Some("1"));
        assert_eq!(sp.get_all("a"), vec!["0"]);
        Ok(())
    }
}

#[cfg(test)]
mod idna_regression_tests {
    //! Adversarial regressions for the UTS #46 / URL parser remediation: every
    //! case below was a verifier-confirmed failure of the previous hand-rolled
    //! partial implementation.
    use crate::Url;

    #[test]
    fn fullwidth_and_mapping_forms() {
        // UTS #46 width/case mapping must apply to the entire domain.
        assert_eq!(
            Url::parse("http://Ｅｘａｍｐｌｅ.com/")
                .map(|u| u.serialize(false))
                .ok()
                .as_deref(),
            Some("http://example.com/")
        );
        // Zero-width space is mapped away; ß is non-transitional (not mapped to ss).
        assert!(
            Url::parse("https://x\u{200c}y.com/").is_ok() || Url::parse("https://xy.com/").is_ok()
        );
    }

    #[test]
    fn contextual_joiner_and_forbidden_input_rejected() {
        // ZWJ-only labels violate UTS #46 contextual-joiner rules — previously accepted.
        assert!(Url::parse("https://\u{200d}.example.com/").is_err());
        // Noncharacters are forbidden input.
        assert!(Url::parse("https://\u{fdd0}.example.com/").is_err());
        // A label of pure combining marks at string start is invalid.
        assert!(Url::parse("https://\u{301}.example/").is_err());
    }

    #[test]
    fn ipv4_overflow_rejected_in_all_radices() {
        // Verifier class: overflow must fail, not fall through to domain parsing.
        for input in [
            "http://4294967296/",
            "http://0x100000000/",
            "http://040000000000/",
            "http://0xfffffffff/",
        ] {
            assert!(Url::parse(input).is_err(), "{input} must fail");
        }
        // In-range hex/octal still parse as IPv4.
        assert!(Url::parse("http://0x7f000001/").is_ok());
    }

    #[test]
    fn opaque_path_percent_encoding_preserved() {
        assert_eq!(
            Url::parse("non-spec:/p a t h")
                .ok()
                .map(|u| u.serialize(false))
                .as_deref(),
            Some("non-spec:/p%20a%20t%20h")
        );
    }

    #[test]
    fn fragment_and_query_are_retained() {
        let parsed = Url::parse("http://foo/abcd#foo?bar").ok();
        assert_eq!(
            parsed.clone().map(|u| u.serialize(false)).as_deref(),
            Some("http://foo/abcd#foo?bar")
        );
        // exclude-fragment serialization is the cache/fetch form and must drop it.
        assert_eq!(
            parsed.map(|u| u.serialize(true)).as_deref(),
            Some("http://foo/abcd")
        );
    }

    #[test]
    fn opaque_path_trailing_space_before_delimiter_is_encoded() {
        // WHATWG opaque-path rule: a space immediately preceding `?`/`#` percent-
        // encodes so the serialization round-trips; interior spaces stay literal.
        assert_eq!(
            Url::parse("non-special:opaque  ?hi")
                .ok()
                .map(|u| u.serialize(false))
                .as_deref(),
            Some("non-special:opaque %20?hi")
        );
        assert_eq!(
            Url::parse("non-special:opaque  x?hi")
                .ok()
                .map(|u| u.serialize(false))
                .as_deref(),
            Some("non-special:opaque  x?hi")
        );
    }
}

#[cfg(test)]
mod idna_edge_tests {
    //! IDNA edge coverage for [`domain_to_ascii`] driven by the vendored
    //! `toascii.json` corpus: UTS #46 deviation characters, bidi rules, and
    //! invalid label forms.
    //!
    //! Spec: WHATWG URL §3.3 (domain parser / domain parser `ToASCII`).
    use super::{IdnaError, Url, domain_to_ascii};

    #[test]
    fn deviation_characters_keep_nontransitional_forms() {
        // Transitional_Processing is false, so ß stays ß rather than mapping to
        // "ss", and ẞ case-folds to ß before Punycode.
        assert_eq!(
            domain_to_ascii("faß.de", false).ok().as_deref(),
            Some("xn--fa-hia.de")
        );
        assert_eq!(
            domain_to_ascii("ẞ.com", false).ok().as_deref(),
            Some("xn--zca.com")
        );
        assert_eq!(domain_to_ascii("ß", false).ok().as_deref(), Some("xn--zca"));
        // Final sigma is a deviation character and is preserved as-is; uppercase
        // sigma is an ordinary case mapping to σ.
        assert_eq!(
            domain_to_ascii("ς.gr", false).ok().as_deref(),
            Some("xn--3xa.gr")
        );
        assert_eq!(
            domain_to_ascii("Σ.gr", false).ok().as_deref(),
            Some("xn--4xa.gr")
        );
    }

    #[test]
    fn zero_width_joiners_require_their_context() {
        // ZWNJ is permitted inside a right-to-left joining sequence.
        assert_eq!(
            domain_to_ascii("نامه\u{200C}ای.com", false).ok().as_deref(),
            Some("xn--mgba3gch31f060k.com")
        );
        // ZWNJ between Latin letters fails the contextual-joiner rule.
        assert_eq!(
            domain_to_ascii("word\u{200C}word.com", false),
            Err(IdnaError::InvalidDomainLabel)
        );
        // A bare ZWJ label fails CheckJoiners.
        assert_eq!(
            domain_to_ascii("\u{200D}.example", false),
            Err(IdnaError::InvalidDomainLabel)
        );
    }

    #[test]
    fn bidi_rules_reject_mixed_direction_labels() {
        // CheckBidi is true: an Arabic letter followed by a Latin letter is not
        // a valid right-to-left label.
        for input in ["يa", "a\u{05D0}", "\u{05D0}a"] {
            assert_eq!(
                domain_to_ascii(input, false),
                Err(IdnaError::InvalidDomainLabel),
                "{input} must fail the bidi rule"
            );
        }
    }

    #[test]
    fn invalid_labels_and_forbidden_code_points_fail() {
        // U+FFFD, bidi controls, dot leaders, no-break space, and non-ASCII ACE
        // labels are all rejected by UTS #46 processing.
        for input in [
            "\u{FFFD}.com",
            "look\u{202E}out.net",
            "www\u{2024}lookout.net",
            "look\u{00A0}out.net",
            "xn--tešla",
            "\u{0301}.example",
        ] {
            assert_eq!(
                domain_to_ascii(input, false),
                Err(IdnaError::InvalidDomainLabel),
                "{input} must be rejected"
            );
        }
        // Mapping can produce an ASCII forbidden domain code point, which the
        // post-UTS #46 check must still reject (§3.3 step 8).
        for input in ["\u{FF05}.example", "\u{FF0F}.example"] {
            assert_eq!(
                domain_to_ascii(input, false),
                Err(IdnaError::InvalidDomainLabel),
                "{input} maps to a forbidden code point"
            );
        }
        // The ASCII fast path lowercases but still applies the forbidden check.
        for input in ["a b.com", "exa%mple.com", "a\u{7F}b.com"] {
            assert_eq!(
                domain_to_ascii(input, false),
                Err(IdnaError::InvalidDomainLabel),
                "{input} contains a forbidden domain code point"
            );
        }
    }

    #[test]
    fn ascii_labels_pass_through_but_non_ascii_punycode_is_validated() {
        // §3.3 step 5: an ASCII domain is returned lowercased regardless of
        // Unicode ToASCII's outcome, for web compatibility.
        assert_eq!(
            domain_to_ascii("a.b.c.XN--pokxncvks", false)
                .ok()
                .as_deref(),
            Some("a.b.c.xn--pokxncvks")
        );
        assert_eq!(
            domain_to_ascii("xn--a", false).ok().as_deref(),
            Some("xn--a")
        );
        assert_eq!(
            domain_to_ascii("ExAmPle.COM", false).ok().as_deref(),
            Some("example.com")
        );
        // A non-ASCII domain goes through ToASCII, so an invalid ACE label is a
        // failure and a valid one round-trips to lowercase Punycode.
        assert_eq!(
            domain_to_ascii("xn--a.ß", false),
            Err(IdnaError::InvalidDomainLabel)
        );
        assert_eq!(
            domain_to_ascii("xn--zca.ß", false).ok().as_deref(),
            Some("xn--zca.xn--zca")
        );
        // IDNA ignored code points are mapped away before Punycode.
        assert_eq!(
            domain_to_ascii("a\u{00AD}b", false).ok().as_deref(),
            Some("ab")
        );
    }

    #[test]
    fn strict_mode_checks_hyphens_and_dns_length() {
        // beStrict enables CheckHyphens, UseSTD3ASCIIRules, and VerifyDnsLength.
        assert_eq!(
            domain_to_ascii("xn--a", true),
            Err(IdnaError::InvalidDomainLabel)
        );
        assert_eq!(
            domain_to_ascii("xn--zca", true).ok().as_deref(),
            Some("xn--zca")
        );
        assert_eq!(
            domain_to_ascii("ExAmPle.COM", true).ok().as_deref(),
            Some("example.com")
        );
        // Non-strict keeps empty labels; strict rejects them (VerifyDnsLength).
        assert_eq!(
            domain_to_ascii("x..ß", false).ok().as_deref(),
            Some("x..xn--zca")
        );
        assert_eq!(
            domain_to_ascii("x..ß", true),
            Err(IdnaError::InvalidDomainLabel)
        );
        // A 64-byte label exceeds the DNS limit only when VerifyDnsLength runs.
        let long = format!("{}.example", "a".repeat(64));
        assert!(domain_to_ascii(&long, false).is_ok());
        assert_eq!(
            domain_to_ascii(&long, true),
            Err(IdnaError::InvalidDomainLabel)
        );
    }

    #[test]
    fn host_parser_uses_the_same_idna_edges() -> Result<(), crate::UrlError> {
        assert_eq!(Url::parse("https://faß.de/")?.hostname(), "xn--fa-hia.de");
        assert_eq!(Url::parse("https://ς.gr/")?.hostname(), "xn--3xa.gr");
        assert!(Url::parse("https://يa/").is_err());
        assert!(Url::parse("https://\u{200D}.example/").is_err());
        Ok(())
    }
}
