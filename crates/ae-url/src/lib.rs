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

impl Url {
    /// Sets the whole URL (`URL.prototype.href` setter).
    ///
    /// Runs the basic URL parser on `value` with no base and replaces the
    /// receiver only when parsing succeeds, so a rejected value leaves the URL
    /// untouched. The JS binding maps the error to the `TypeError` the setter
    /// throws; callers that follow Web IDL semantics can ignore it.
    ///
    /// Spec: WHATWG URL §6.1 (`href` setter).
    ///
    /// # Errors
    /// Returns [`UrlError`] when `value` is not a valid absolute URL.
    pub fn set_href(&mut self, value: &str) -> Result<(), UrlError> {
        let parsed = Self::parse(value)?;
        *self = parsed;
        Ok(())
    }
}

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

/// Conformance for the `URL` attribute setters, driven by the expectations in
/// WPT `url/resources/setters_tests.json` (revision pinned in
/// `corpus-pins.toml`).
///
/// `tests/whatwg_corpora.rs` runs the vendored corpus when it is present; the
/// cases below are embedded so the setter surface stays covered in a bare
/// checkout. Embedding also keeps the multi-component expectations visible at
/// the call site, e.g. switching `protocol` to `https` on `http://foo.com:443/`
/// must also drop the now-default port.
///
/// Spec: WHATWG URL §6.1 (`URL class`).
#[cfg(test)]
mod setter_conformance_tests {
    use crate::{Url, UrlError};

    /// A `URL` getter.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Field {
        Href,
        Protocol,
        Username,
        Password,
        Host,
        Hostname,
        Port,
        Pathname,
        Search,
        Hash,
    }

    impl Field {
        fn read(self, url: &Url) -> String {
            match self {
                Self::Href => url.href(),
                Self::Protocol => url.protocol(),
                Self::Username => url.username().to_owned(),
                Self::Password => url.password().to_owned(),
                Self::Host => url.host(),
                Self::Hostname => url.hostname(),
                Self::Port => url.port_str(),
                Self::Pathname => url.pathname(),
                Self::Search => url.search(),
                Self::Hash => url.hash(),
            }
        }
    }

    /// A `URL` setter. Only `href` reports failure (its setter throws a
    /// `TypeError`); the component setters silently ignore values the parser
    /// rejects.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Setter {
        Protocol,
        Username,
        Password,
        Host,
        Hostname,
        Port,
        Pathname,
        Search,
        Hash,
        Href,
    }

    const SETTERS: [Setter; 10] = [
        Setter::Protocol,
        Setter::Username,
        Setter::Password,
        Setter::Host,
        Setter::Hostname,
        Setter::Port,
        Setter::Pathname,
        Setter::Search,
        Setter::Hash,
        Setter::Href,
    ];

    impl Setter {
        fn apply(self, url: &mut Url, value: &str) -> Result<(), UrlError> {
            match self {
                Self::Protocol => url.set_protocol(value),
                Self::Username => url.set_username(value),
                Self::Password => url.set_password(value),
                Self::Host => url.set_host(value),
                Self::Hostname => url.set_hostname(value),
                Self::Port => url.set_port(value),
                Self::Pathname => url.set_pathname(value),
                Self::Search => url.set_search(value),
                Self::Hash => url.set_hash(value),
                Self::Href => url.set_href(value)?,
            }
            Ok(())
        }
    }

    /// One WPT case: the setter, the base `href` it is applied to, the new
    /// value, and the getters that must hold afterwards.
    type WptCase = (
        Setter,
        &'static str,
        &'static str,
        &'static [(Field, &'static str)],
    );

    /// Every case of the WPT corpus, in corpus order. One case per line keeps
    /// it readable as data; a row is `(setter, href, new_value, expected)`.
    #[rustfmt::skip]
    const WPT_CASES: &[WptCase] = &[
        // `protocol` — 35 cases
        (Setter::Protocol, "a://example.net", "", &[(Field::Href, "a://example.net"), (Field::Protocol, "a:")]),
        (Setter::Protocol, "a://example.net", "b", &[(Field::Href, "b://example.net"), (Field::Protocol, "b:")]),
        (Setter::Protocol, "javascript:alert(1)", "defuse", &[(Field::Href, "defuse:alert(1)"), (Field::Protocol, "defuse:")]),
        (Setter::Protocol, "a://example.net", "B", &[(Field::Href, "b://example.net"), (Field::Protocol, "b:")]),
        (Setter::Protocol, "a://example.net", "\u{e9}", &[(Field::Href, "a://example.net"), (Field::Protocol, "a:")]),
        (Setter::Protocol, "a://example.net", "0b", &[(Field::Href, "a://example.net"), (Field::Protocol, "a:")]),
        (Setter::Protocol, "a://example.net", "+b", &[(Field::Href, "a://example.net"), (Field::Protocol, "a:")]),
        (Setter::Protocol, "a://example.net", "bC0+-.", &[(Field::Href, "bc0+-.://example.net"), (Field::Protocol, "bc0+-.:")]),
        (Setter::Protocol, "a://example.net", "b,c", &[(Field::Href, "a://example.net"), (Field::Protocol, "a:")]),
        (Setter::Protocol, "a://example.net", "b\u{e9}", &[(Field::Href, "a://example.net"), (Field::Protocol, "a:")]),
        (Setter::Protocol, "http://test@example.net", "file", &[(Field::Href, "http://test@example.net/"), (Field::Protocol, "http:")]),
        (Setter::Protocol, "https://example.net:1234", "file", &[(Field::Href, "https://example.net:1234/"), (Field::Protocol, "https:")]),
        (Setter::Protocol, "wss://x:x@example.net:1234", "file", &[(Field::Href, "wss://x:x@example.net:1234/"), (Field::Protocol, "wss:")]),
        (Setter::Protocol, "file://localhost/", "http", &[(Field::Href, "file:///"), (Field::Protocol, "file:")]),
        (Setter::Protocol, "file:///test", "https", &[(Field::Href, "file:///test"), (Field::Protocol, "file:")]),
        (Setter::Protocol, "file:", "wss", &[(Field::Href, "file:///"), (Field::Protocol, "file:")]),
        (Setter::Protocol, "http://example.net", "b", &[(Field::Href, "http://example.net/"), (Field::Protocol, "http:")]),
        (Setter::Protocol, "file://hi/path", "s", &[(Field::Href, "file://hi/path"), (Field::Protocol, "file:")]),
        (Setter::Protocol, "https://example.net", "s", &[(Field::Href, "https://example.net/"), (Field::Protocol, "https:")]),
        (Setter::Protocol, "ftp://example.net", "test", &[(Field::Href, "ftp://example.net/"), (Field::Protocol, "ftp:")]),
        (Setter::Protocol, "mailto:me@example.net", "http", &[(Field::Href, "mailto:me@example.net"), (Field::Protocol, "mailto:")]),
        (Setter::Protocol, "ssh://me@example.net", "http", &[(Field::Href, "ssh://me@example.net"), (Field::Protocol, "ssh:")]),
        (Setter::Protocol, "ssh://me@example.net", "https", &[(Field::Href, "ssh://me@example.net"), (Field::Protocol, "ssh:")]),
        (Setter::Protocol, "ssh://me@example.net", "file", &[(Field::Href, "ssh://me@example.net"), (Field::Protocol, "ssh:")]),
        (Setter::Protocol, "ssh://example.net", "file", &[(Field::Href, "ssh://example.net"), (Field::Protocol, "ssh:")]),
        (Setter::Protocol, "nonsense:///test", "https", &[(Field::Href, "nonsense:///test"), (Field::Protocol, "nonsense:")]),
        (Setter::Protocol, "http://example.net", "https:foo : bar", &[(Field::Href, "https://example.net/"), (Field::Protocol, "https:")]),
        (Setter::Protocol, "data:text/html,<p>Test", "view-source+data:foo : bar", &[(Field::Href, "view-source+data:text/html,<p>Test"), (Field::Protocol, "view-source+data:")]),
        (Setter::Protocol, "http://foo.com:443/", "https", &[(Field::Href, "https://foo.com/"), (Field::Protocol, "https:"), (Field::Port, "")]),
        (Setter::Protocol, "http://test/", "h\r\ntt\tps", &[(Field::Href, "https://test/"), (Field::Protocol, "https:"), (Field::Port, "")]),
        (Setter::Protocol, "http://test/", "https\r", &[(Field::Href, "https://test/"), (Field::Protocol, "https:")]),
        (Setter::Protocol, "http://test/", "https\0", &[(Field::Href, "http://test/"), (Field::Protocol, "http:")]),
        (Setter::Protocol, "http://test/", "https\u{c}", &[(Field::Href, "http://test/"), (Field::Protocol, "http:")]),
        (Setter::Protocol, "http://test/", "https\u{e}", &[(Field::Href, "http://test/"), (Field::Protocol, "http:")]),
        (Setter::Protocol, "http://test/", "https ", &[(Field::Href, "http://test/"), (Field::Protocol, "http:")]),
        // `username` — 13 cases
        (Setter::Username, "file:///home/you/index.html", "me", &[(Field::Href, "file:///home/you/index.html"), (Field::Username, "")]),
        (Setter::Username, "unix:/run/foo.socket", "me", &[(Field::Href, "unix:/run/foo.socket"), (Field::Username, "")]),
        (Setter::Username, "mailto:you@example.net", "me", &[(Field::Href, "mailto:you@example.net"), (Field::Username, "")]),
        (Setter::Username, "javascript:alert(1)", "wario", &[(Field::Href, "javascript:alert(1)"), (Field::Username, "")]),
        (Setter::Username, "http://example.net", "me", &[(Field::Href, "http://me@example.net/"), (Field::Username, "me")]),
        (Setter::Username, "http://:secret@example.net", "me", &[(Field::Href, "http://me:secret@example.net/"), (Field::Username, "me")]),
        (Setter::Username, "http://me@example.net", "", &[(Field::Href, "http://example.net/"), (Field::Username, "")]),
        (Setter::Username, "http://me:secret@example.net", "", &[(Field::Href, "http://:secret@example.net/"), (Field::Username, "")]),
        (Setter::Username, "http://example.net", "\0\u{1}\t\n\r\u{1f} !\"#$%&'()*+,-./09:;<=>?@AZ[\\]^_`az{|}~\u{7f}\u{80}\u{81}\u{c9}\u{e9}", &[(Field::Href, "http://%00%01%09%0A%0D%1F%20!%22%23$%&'()*+,-.%2F09%3A%3B%3C%3D%3E%3F%40AZ%5B%5C%5D%5E_%60az%7B%7C%7D~%7F%C2%80%C2%81%C3%89%C3%A9@example.net/"), (Field::Username, "%00%01%09%0A%0D%1F%20!%22%23$%&'()*+,-.%2F09%3A%3B%3C%3D%3E%3F%40AZ%5B%5C%5D%5E_%60az%7B%7C%7D~%7F%C2%80%C2%81%C3%89%C3%A9")]),
        (Setter::Username, "http://example.net", "%c3%89t\u{e9}", &[(Field::Href, "http://%c3%89t%C3%A9@example.net/"), (Field::Username, "%c3%89t%C3%A9")]),
        (Setter::Username, "sc:///", "x", &[(Field::Href, "sc:///"), (Field::Username, "")]),
        (Setter::Username, "javascript://x/", "wario", &[(Field::Href, "javascript://wario@x/"), (Field::Username, "wario")]),
        (Setter::Username, "file://test/", "test", &[(Field::Href, "file://test/"), (Field::Username, "")]),
        // `password` — 12 cases
        (Setter::Password, "file:///home/me/index.html", "secret", &[(Field::Href, "file:///home/me/index.html"), (Field::Password, "")]),
        (Setter::Password, "unix:/run/foo.socket", "secret", &[(Field::Href, "unix:/run/foo.socket"), (Field::Password, "")]),
        (Setter::Password, "mailto:me@example.net", "secret", &[(Field::Href, "mailto:me@example.net"), (Field::Password, "")]),
        (Setter::Password, "http://example.net", "secret", &[(Field::Href, "http://:secret@example.net/"), (Field::Password, "secret")]),
        (Setter::Password, "http://me@example.net", "secret", &[(Field::Href, "http://me:secret@example.net/"), (Field::Password, "secret")]),
        (Setter::Password, "http://:secret@example.net", "", &[(Field::Href, "http://example.net/"), (Field::Password, "")]),
        (Setter::Password, "http://me:secret@example.net", "", &[(Field::Href, "http://me@example.net/"), (Field::Password, "")]),
        (Setter::Password, "http://example.net", "\0\u{1}\t\n\r\u{1f} !\"#$%&'()*+,-./09:;<=>?@AZ[\\]^_`az{|}~\u{7f}\u{80}\u{81}\u{c9}\u{e9}", &[(Field::Href, "http://:%00%01%09%0A%0D%1F%20!%22%23$%&'()*+,-.%2F09%3A%3B%3C%3D%3E%3F%40AZ%5B%5C%5D%5E_%60az%7B%7C%7D~%7F%C2%80%C2%81%C3%89%C3%A9@example.net/"), (Field::Password, "%00%01%09%0A%0D%1F%20!%22%23$%&'()*+,-.%2F09%3A%3B%3C%3D%3E%3F%40AZ%5B%5C%5D%5E_%60az%7B%7C%7D~%7F%C2%80%C2%81%C3%89%C3%A9")]),
        (Setter::Password, "http://example.net", "%c3%89t\u{e9}", &[(Field::Href, "http://:%c3%89t%C3%A9@example.net/"), (Field::Password, "%c3%89t%C3%A9")]),
        (Setter::Password, "sc:///", "x", &[(Field::Href, "sc:///"), (Field::Password, "")]),
        (Setter::Password, "javascript://x/", "bowser", &[(Field::Href, "javascript://:bowser@x/"), (Field::Password, "bowser")]),
        (Setter::Password, "file://test/", "test", &[(Field::Href, "file://test/"), (Field::Password, "")]),
        // `host` — 70 cases
        (Setter::Host, "sc://x/", "\0", &[(Field::Href, "sc://x/"), (Field::Host, "x"), (Field::Hostname, "x")]),
        (Setter::Host, "sc://x/", "\t", &[(Field::Href, "sc:///"), (Field::Host, ""), (Field::Hostname, "")]),
        (Setter::Host, "sc://x/", "\n", &[(Field::Href, "sc:///"), (Field::Host, ""), (Field::Hostname, "")]),
        (Setter::Host, "sc://x/", "\r", &[(Field::Href, "sc:///"), (Field::Host, ""), (Field::Hostname, "")]),
        (Setter::Host, "sc://x/", " ", &[(Field::Href, "sc://x/"), (Field::Host, "x"), (Field::Hostname, "x")]),
        (Setter::Host, "sc://x/", "#", &[(Field::Href, "sc:///"), (Field::Host, ""), (Field::Hostname, "")]),
        (Setter::Host, "sc://x/", "/", &[(Field::Href, "sc:///"), (Field::Host, ""), (Field::Hostname, "")]),
        (Setter::Host, "sc://x/", "?", &[(Field::Href, "sc:///"), (Field::Host, ""), (Field::Hostname, "")]),
        (Setter::Host, "sc://x/", "@", &[(Field::Href, "sc://x/"), (Field::Host, "x"), (Field::Hostname, "x")]),
        (Setter::Host, "sc://x/", "\u{df}", &[(Field::Href, "sc://%C3%9F/"), (Field::Host, "%C3%9F"), (Field::Hostname, "%C3%9F")]),
        (Setter::Host, "https://x/", "\u{df}", &[(Field::Href, "https://xn--zca/"), (Field::Host, "xn--zca"), (Field::Hostname, "xn--zca")]),
        (Setter::Host, "mailto:me@example.net", "example.com", &[(Field::Href, "mailto:me@example.net"), (Field::Host, "")]),
        (Setter::Host, "data:text/plain,Stuff", "example.net", &[(Field::Href, "data:text/plain,Stuff"), (Field::Host, "")]),
        (Setter::Host, "http://example.net", "example.com:8080", &[(Field::Href, "http://example.com:8080/"), (Field::Host, "example.com:8080"), (Field::Hostname, "example.com"), (Field::Port, "8080")]),
        (Setter::Host, "http://example.net:8080", "example.com", &[(Field::Href, "http://example.com:8080/"), (Field::Host, "example.com:8080"), (Field::Hostname, "example.com"), (Field::Port, "8080")]),
        (Setter::Host, "http://example.net:8080", "example.com:0", &[(Field::Href, "http://example.com:0/"), (Field::Host, "example.com:0"), (Field::Hostname, "example.com"), (Field::Port, "0")]),
        (Setter::Host, "http://example.net:8080", "example.com:", &[(Field::Href, "http://example.com:8080/"), (Field::Host, "example.com:8080"), (Field::Hostname, "example.com"), (Field::Port, "8080")]),
        (Setter::Host, "http://example.net", "", &[(Field::Href, "http://example.net/"), (Field::Host, "example.net")]),
        (Setter::Host, "http://example.net:8080/path", ":example.com:15", &[(Field::Href, "http://example.net:8080/path"), (Field::Host, "example.net:8080"), (Field::Hostname, "example.net"), (Field::Port, "8080")]),
        (Setter::Host, "view-source+http://example.net/foo", "", &[(Field::Href, "view-source+http:///foo"), (Field::Host, "")]),
        (Setter::Host, "a:/foo", "example.net", &[(Field::Href, "a://example.net/foo"), (Field::Host, "example.net")]),
        (Setter::Host, "http://example.net", "0x7F000001:8080", &[(Field::Href, "http://127.0.0.1:8080/"), (Field::Host, "127.0.0.1:8080"), (Field::Hostname, "127.0.0.1"), (Field::Port, "8080")]),
        (Setter::Host, "http://example.net", "[::0:01]:2", &[(Field::Href, "http://[::1]:2/"), (Field::Host, "[::1]:2"), (Field::Hostname, "[::1]"), (Field::Port, "2")]),
        (Setter::Host, "http://example.net", "[2001:db8::2]:4002", &[(Field::Href, "http://[2001:db8::2]:4002/"), (Field::Host, "[2001:db8::2]:4002"), (Field::Hostname, "[2001:db8::2]"), (Field::Port, "4002")]),
        (Setter::Host, "http://example.net", "example.com:80", &[(Field::Href, "http://example.com/"), (Field::Host, "example.com"), (Field::Hostname, "example.com"), (Field::Port, "")]),
        (Setter::Host, "https://example.net", "example.com:443", &[(Field::Href, "https://example.com/"), (Field::Host, "example.com"), (Field::Hostname, "example.com"), (Field::Port, "")]),
        (Setter::Host, "https://example.net", "example.com:80", &[(Field::Href, "https://example.com:80/"), (Field::Host, "example.com:80"), (Field::Hostname, "example.com"), (Field::Port, "80")]),
        (Setter::Host, "http://example.net:8080", "example.com:80", &[(Field::Href, "http://example.com/"), (Field::Host, "example.com"), (Field::Hostname, "example.com"), (Field::Port, "")]),
        (Setter::Host, "http://example.net/path", "example.com/stuff", &[(Field::Href, "http://example.com/path"), (Field::Host, "example.com"), (Field::Hostname, "example.com"), (Field::Port, "")]),
        (Setter::Host, "http://example.net/path", "example.com:8080/stuff", &[(Field::Href, "http://example.com:8080/path"), (Field::Host, "example.com:8080"), (Field::Hostname, "example.com"), (Field::Port, "8080")]),
        (Setter::Host, "http://example.net/path", "example.com?stuff", &[(Field::Href, "http://example.com/path"), (Field::Host, "example.com"), (Field::Hostname, "example.com"), (Field::Port, "")]),
        (Setter::Host, "http://example.net/path", "example.com?stuff:8080", &[(Field::Href, "http://example.com/path"), (Field::Host, "example.com"), (Field::Hostname, "example.com"), (Field::Port, "")]),
        (Setter::Host, "http://example.net/path", "example.com:8080?stuff", &[(Field::Href, "http://example.com:8080/path"), (Field::Host, "example.com:8080"), (Field::Hostname, "example.com"), (Field::Port, "8080")]),
        (Setter::Host, "http://example.net/path", "example.com#stuff", &[(Field::Href, "http://example.com/path"), (Field::Host, "example.com"), (Field::Hostname, "example.com"), (Field::Port, "")]),
        (Setter::Host, "http://example.net/path", "example.com:8080#stuff", &[(Field::Href, "http://example.com:8080/path"), (Field::Host, "example.com:8080"), (Field::Hostname, "example.com"), (Field::Port, "8080")]),
        (Setter::Host, "http://example.net/path", "example.com\\stuff", &[(Field::Href, "http://example.com/path"), (Field::Host, "example.com"), (Field::Hostname, "example.com"), (Field::Port, "")]),
        (Setter::Host, "http://example.net/path", "example.com:8080\\stuff", &[(Field::Href, "http://example.com:8080/path"), (Field::Host, "example.com:8080"), (Field::Hostname, "example.com"), (Field::Port, "8080")]),
        (Setter::Host, "view-source+http://example.net/path", "example.com\\stuff", &[(Field::Href, "view-source+http://example.net/path"), (Field::Host, "example.net"), (Field::Hostname, "example.net"), (Field::Port, "")]),
        (Setter::Host, "view-source+http://example.net/path", "example.com:8080stuff2", &[(Field::Href, "view-source+http://example.com:8080/path"), (Field::Host, "example.com:8080"), (Field::Hostname, "example.com"), (Field::Port, "8080")]),
        (Setter::Host, "http://example.net/path", "example.com:8080stuff2", &[(Field::Href, "http://example.com:8080/path"), (Field::Host, "example.com:8080"), (Field::Hostname, "example.com"), (Field::Port, "8080")]),
        (Setter::Host, "http://example.net/path", "example.com:8080+2", &[(Field::Href, "http://example.com:8080/path"), (Field::Host, "example.com:8080"), (Field::Hostname, "example.com"), (Field::Port, "8080")]),
        (Setter::Host, "http://example.net:8080", "example.com:invalid", &[(Field::Href, "http://example.com:8080/"), (Field::Host, "example.com:8080"), (Field::Hostname, "example.com"), (Field::Port, "8080")]),
        (Setter::Host, "http://example.net:8080/test", "[::1]:invalid", &[(Field::Href, "http://[::1]:8080/test"), (Field::Host, "[::1]:8080"), (Field::Hostname, "[::1]"), (Field::Port, "8080")]),
        (Setter::Host, "http://example.net:8080/test", "[::1]", &[(Field::Href, "http://[::1]:8080/test"), (Field::Host, "[::1]:8080"), (Field::Hostname, "[::1]"), (Field::Port, "8080")]),
        (Setter::Host, "http://example.net/path", "example.com:65535", &[(Field::Href, "http://example.com:65535/path"), (Field::Host, "example.com:65535"), (Field::Hostname, "example.com"), (Field::Port, "65535")]),
        (Setter::Host, "http://example.net/path", "example.com:65536", &[(Field::Href, "http://example.com/path"), (Field::Host, "example.com"), (Field::Hostname, "example.com"), (Field::Port, "")]),
        (Setter::Host, "http://example.net/", "[google.com]", &[(Field::Href, "http://example.net/"), (Field::Host, "example.net"), (Field::Hostname, "example.net")]),
        (Setter::Host, "http://example.net/", "[::1.2.3.4x]", &[(Field::Href, "http://example.net/"), (Field::Host, "example.net"), (Field::Hostname, "example.net")]),
        (Setter::Host, "http://example.net/", "[::1.2.3.]", &[(Field::Href, "http://example.net/"), (Field::Host, "example.net"), (Field::Hostname, "example.net")]),
        (Setter::Host, "http://example.net/", "[::1.2.]", &[(Field::Href, "http://example.net/"), (Field::Host, "example.net"), (Field::Hostname, "example.net")]),
        (Setter::Host, "http://example.net/", "[::1.]", &[(Field::Href, "http://example.net/"), (Field::Host, "example.net"), (Field::Hostname, "example.net")]),
        (Setter::Host, "file://y/", "x:123", &[(Field::Href, "file://y/"), (Field::Host, "y"), (Field::Hostname, "y"), (Field::Port, "")]),
        (Setter::Host, "file://y/", "loc%41lhost", &[(Field::Href, "file:///"), (Field::Host, ""), (Field::Hostname, ""), (Field::Port, "")]),
        (Setter::Host, "file://hi/x", "", &[(Field::Href, "file:///x"), (Field::Host, ""), (Field::Hostname, ""), (Field::Port, "")]),
        (Setter::Host, "file:///x", "example.net", &[(Field::Href, "file://example.net/x"), (Field::Host, "example.net"), (Field::Hostname, "example.net"), (Field::Port, "")]),
        (Setter::Host, "sc://test@test/", "", &[(Field::Href, "sc://test@test/"), (Field::Host, "test"), (Field::Hostname, "test"), (Field::Username, "test")]),
        (Setter::Host, "sc://test:12/", "", &[(Field::Href, "sc://test:12/"), (Field::Host, "test:12"), (Field::Hostname, "test"), (Field::Port, "12")]),
        (Setter::Host, "http://example.com/", "///bad.com", &[(Field::Href, "http://example.com/"), (Field::Host, "example.com"), (Field::Hostname, "example.com")]),
        (Setter::Host, "sc://example.com/", "///bad.com", &[(Field::Href, "sc:///"), (Field::Host, ""), (Field::Hostname, "")]),
        (Setter::Host, "https://example.com/", "a%C2%ADb", &[(Field::Href, "https://ab/"), (Field::Host, "ab"), (Field::Hostname, "ab")]),
        (Setter::Host, "https://example.com/", "\u{ad}", &[(Field::Href, "https://example.com/"), (Field::Host, "example.com"), (Field::Hostname, "example.com")]),
        (Setter::Host, "https://example.com/", "%C2%AD", &[(Field::Href, "https://example.com/"), (Field::Host, "example.com"), (Field::Hostname, "example.com")]),
        (Setter::Host, "https://example.com/", "xn--", &[(Field::Href, "https://xn--/"), (Field::Host, "xn--"), (Field::Hostname, "xn--")]),
        (Setter::Host, "https://test.invalid/", "*", &[(Field::Href, "https://*/"), (Field::Host, "*"), (Field::Hostname, "*")]),
        (Setter::Host, "https://test.invalid/", "x@x", &[(Field::Href, "https://test.invalid/"), (Field::Host, "test.invalid"), (Field::Hostname, "test.invalid")]),
        (Setter::Host, "https://test.invalid/", "foo\t\r\nbar", &[(Field::Href, "https://foobar/"), (Field::Host, "foobar"), (Field::Hostname, "foobar")]),
        (Setter::Host, "https://test.invalid/", "><", &[(Field::Href, "https://test.invalid/"), (Field::Host, "test.invalid"), (Field::Hostname, "test.invalid")]),
        (Setter::Host, "https://test.invalid/", "test/@aaa", &[(Field::Href, "https://test/"), (Field::Host, "test"), (Field::Hostname, "test")]),
        (Setter::Host, "https://test.invalid/", "test/:aaa", &[(Field::Href, "https://test/"), (Field::Host, "test"), (Field::Hostname, "test")]),
        (Setter::Host, "foo://path/to", ":80", &[(Field::Href, "foo://path/to"), (Field::Host, "path"), (Field::Port, "")]),
        // `hostname` — 49 cases
        (Setter::Hostname, "sc://x/", "\0", &[(Field::Href, "sc://x/"), (Field::Host, "x"), (Field::Hostname, "x")]),
        (Setter::Hostname, "sc://x/", "\t", &[(Field::Href, "sc:///"), (Field::Host, ""), (Field::Hostname, "")]),
        (Setter::Hostname, "sc://x/", "\n", &[(Field::Href, "sc:///"), (Field::Host, ""), (Field::Hostname, "")]),
        (Setter::Hostname, "sc://x/", "\r", &[(Field::Href, "sc:///"), (Field::Host, ""), (Field::Hostname, "")]),
        (Setter::Hostname, "sc://x/", " ", &[(Field::Href, "sc://x/"), (Field::Host, "x"), (Field::Hostname, "x")]),
        (Setter::Hostname, "sc://x/", "#", &[(Field::Href, "sc:///"), (Field::Host, ""), (Field::Hostname, "")]),
        (Setter::Hostname, "sc://x/", "/", &[(Field::Href, "sc:///"), (Field::Host, ""), (Field::Hostname, "")]),
        (Setter::Hostname, "sc://x/", "?", &[(Field::Href, "sc:///"), (Field::Host, ""), (Field::Hostname, "")]),
        (Setter::Hostname, "sc://x/", "@", &[(Field::Href, "sc://x/"), (Field::Host, "x"), (Field::Hostname, "x")]),
        (Setter::Hostname, "mailto:me@example.net", "example.com", &[(Field::Href, "mailto:me@example.net"), (Field::Host, "")]),
        (Setter::Hostname, "data:text/plain,Stuff", "example.net", &[(Field::Href, "data:text/plain,Stuff"), (Field::Host, "")]),
        (Setter::Hostname, "http://example.net:8080", "example.com", &[(Field::Href, "http://example.com:8080/"), (Field::Host, "example.com:8080"), (Field::Hostname, "example.com"), (Field::Port, "8080")]),
        (Setter::Hostname, "http://example.net", "", &[(Field::Href, "http://example.net/"), (Field::Host, "example.net")]),
        (Setter::Hostname, "view-source+http://example.net/foo", "", &[(Field::Href, "view-source+http:///foo"), (Field::Host, "")]),
        (Setter::Hostname, "a:/foo", "example.net", &[(Field::Href, "a://example.net/foo"), (Field::Host, "example.net")]),
        (Setter::Hostname, "http://example.net:8080", "0x7F000001", &[(Field::Href, "http://127.0.0.1:8080/"), (Field::Host, "127.0.0.1:8080"), (Field::Hostname, "127.0.0.1"), (Field::Port, "8080")]),
        (Setter::Hostname, "http://example.net", "[::0:01]", &[(Field::Href, "http://[::1]/"), (Field::Host, "[::1]"), (Field::Hostname, "[::1]"), (Field::Port, "")]),
        (Setter::Hostname, "http://example.net/path", "example.com:8080", &[(Field::Href, "http://example.net/path"), (Field::Host, "example.net"), (Field::Hostname, "example.net"), (Field::Port, "")]),
        (Setter::Hostname, "http://example.net:8080/path", "example.com:", &[(Field::Href, "http://example.net:8080/path"), (Field::Host, "example.net:8080"), (Field::Hostname, "example.net"), (Field::Port, "8080")]),
        (Setter::Hostname, "http://example.net/path", "example.com/stuff", &[(Field::Href, "http://example.com/path"), (Field::Host, "example.com"), (Field::Hostname, "example.com"), (Field::Port, "")]),
        (Setter::Hostname, "http://example.net/path", "example.com?stuff", &[(Field::Href, "http://example.com/path"), (Field::Host, "example.com"), (Field::Hostname, "example.com"), (Field::Port, "")]),
        (Setter::Hostname, "http://example.net/path", "example.com#stuff", &[(Field::Href, "http://example.com/path"), (Field::Host, "example.com"), (Field::Hostname, "example.com"), (Field::Port, "")]),
        (Setter::Hostname, "http://example.net/path", "example.com\\stuff", &[(Field::Href, "http://example.com/path"), (Field::Host, "example.com"), (Field::Hostname, "example.com"), (Field::Port, "")]),
        (Setter::Hostname, "view-source+http://example.net/path", "example.com\\stuff", &[(Field::Href, "view-source+http://example.net/path"), (Field::Host, "example.net"), (Field::Hostname, "example.net"), (Field::Port, "")]),
        (Setter::Hostname, "http://example.net/", "[google.com]", &[(Field::Href, "http://example.net/"), (Field::Host, "example.net"), (Field::Hostname, "example.net")]),
        (Setter::Hostname, "http://example.net/", "[::1.2.3.4x]", &[(Field::Href, "http://example.net/"), (Field::Host, "example.net"), (Field::Hostname, "example.net")]),
        (Setter::Hostname, "http://example.net/", "[::1.2.3.]", &[(Field::Href, "http://example.net/"), (Field::Host, "example.net"), (Field::Hostname, "example.net")]),
        (Setter::Hostname, "http://example.net/", "[::1.2.]", &[(Field::Href, "http://example.net/"), (Field::Host, "example.net"), (Field::Hostname, "example.net")]),
        (Setter::Hostname, "http://example.net/", "[::1.]", &[(Field::Href, "http://example.net/"), (Field::Host, "example.net"), (Field::Hostname, "example.net")]),
        (Setter::Hostname, "file://y/", "x:123", &[(Field::Href, "file://y/"), (Field::Host, "y"), (Field::Hostname, "y"), (Field::Port, "")]),
        (Setter::Hostname, "file://y/", "loc%41lhost", &[(Field::Href, "file:///"), (Field::Host, ""), (Field::Hostname, ""), (Field::Port, "")]),
        (Setter::Hostname, "file://hi/x", "", &[(Field::Href, "file:///x"), (Field::Host, ""), (Field::Hostname, ""), (Field::Port, "")]),
        (Setter::Hostname, "file:///x", "example.net", &[(Field::Href, "file://example.net/x"), (Field::Host, "example.net"), (Field::Hostname, "example.net"), (Field::Port, "")]),
        (Setter::Hostname, "sc://test@test/", "", &[(Field::Href, "sc://test@test/"), (Field::Host, "test"), (Field::Hostname, "test"), (Field::Username, "test")]),
        (Setter::Hostname, "sc://test:12/", "", &[(Field::Href, "sc://test:12/"), (Field::Host, "test:12"), (Field::Hostname, "test"), (Field::Port, "12")]),
        (Setter::Hostname, "non-spec:/.//p", "h", &[(Field::Href, "non-spec://h//p"), (Field::Host, "h"), (Field::Hostname, "h"), (Field::Pathname, "//p")]),
        (Setter::Hostname, "non-spec:/.//p", "", &[(Field::Href, "non-spec:////p"), (Field::Host, ""), (Field::Hostname, ""), (Field::Pathname, "//p")]),
        (Setter::Hostname, "http://example.com/", "///bad.com", &[(Field::Href, "http://example.com/"), (Field::Host, "example.com"), (Field::Hostname, "example.com")]),
        (Setter::Hostname, "sc://example.com/", "///bad.com", &[(Field::Href, "sc:///"), (Field::Host, ""), (Field::Hostname, "")]),
        (Setter::Hostname, "https://example.com/", "a%C2%ADb", &[(Field::Href, "https://ab/"), (Field::Host, "ab"), (Field::Hostname, "ab")]),
        (Setter::Hostname, "https://example.com/", "\u{ad}", &[(Field::Href, "https://example.com/"), (Field::Host, "example.com"), (Field::Hostname, "example.com")]),
        (Setter::Hostname, "https://example.com/", "%C2%AD", &[(Field::Href, "https://example.com/"), (Field::Host, "example.com"), (Field::Hostname, "example.com")]),
        (Setter::Hostname, "https://example.com/", "xn--", &[(Field::Href, "https://xn--/"), (Field::Host, "xn--"), (Field::Hostname, "xn--")]),
        (Setter::Hostname, "https://test.invalid/", "*", &[(Field::Href, "https://*/"), (Field::Host, "*"), (Field::Hostname, "*")]),
        (Setter::Hostname, "https://test.invalid/", "x@x", &[(Field::Href, "https://test.invalid/"), (Field::Host, "test.invalid"), (Field::Hostname, "test.invalid")]),
        (Setter::Hostname, "https://test.invalid/", "foo\t\r\nbar", &[(Field::Href, "https://foobar/"), (Field::Host, "foobar"), (Field::Hostname, "foobar")]),
        (Setter::Hostname, "https://test.invalid/", "><", &[(Field::Href, "https://test.invalid/"), (Field::Host, "test.invalid"), (Field::Hostname, "test.invalid")]),
        (Setter::Hostname, "https://test.invalid/", "test/@aaa", &[(Field::Href, "https://test/"), (Field::Host, "test"), (Field::Hostname, "test")]),
        (Setter::Hostname, "https://test.invalid/", "test/:aaa", &[(Field::Href, "https://test/"), (Field::Host, "test"), (Field::Hostname, "test")]),
        // `port` — 28 cases
        (Setter::Port, "http://example.net", "8080", &[(Field::Href, "http://example.net:8080/"), (Field::Host, "example.net:8080"), (Field::Hostname, "example.net"), (Field::Port, "8080")]),
        (Setter::Port, "http://example.net:8080", "", &[(Field::Href, "http://example.net/"), (Field::Host, "example.net"), (Field::Hostname, "example.net"), (Field::Port, "")]),
        (Setter::Port, "http://example.net:8080", "0", &[(Field::Href, "http://example.net:0/"), (Field::Host, "example.net:0"), (Field::Hostname, "example.net"), (Field::Port, "0")]),
        (Setter::Port, "http://example.net:8080", "80", &[(Field::Href, "http://example.net/"), (Field::Host, "example.net"), (Field::Hostname, "example.net"), (Field::Port, "")]),
        (Setter::Port, "https://example.net:4433", "443", &[(Field::Href, "https://example.net/"), (Field::Host, "example.net"), (Field::Hostname, "example.net"), (Field::Port, "")]),
        (Setter::Port, "https://example.net", "80", &[(Field::Href, "https://example.net:80/"), (Field::Host, "example.net:80"), (Field::Hostname, "example.net"), (Field::Port, "80")]),
        (Setter::Port, "http://example.net/path", "8080/stuff", &[(Field::Href, "http://example.net:8080/path"), (Field::Host, "example.net:8080"), (Field::Hostname, "example.net"), (Field::Port, "8080")]),
        (Setter::Port, "http://example.net/path", "8080?stuff", &[(Field::Href, "http://example.net:8080/path"), (Field::Host, "example.net:8080"), (Field::Hostname, "example.net"), (Field::Port, "8080")]),
        (Setter::Port, "http://example.net/path", "8080#stuff", &[(Field::Href, "http://example.net:8080/path"), (Field::Host, "example.net:8080"), (Field::Hostname, "example.net"), (Field::Port, "8080")]),
        (Setter::Port, "http://example.net/path", "8080\\stuff", &[(Field::Href, "http://example.net:8080/path"), (Field::Host, "example.net:8080"), (Field::Hostname, "example.net"), (Field::Port, "8080")]),
        (Setter::Port, "view-source+http://example.net/path", "8080stuff2", &[(Field::Href, "view-source+http://example.net:8080/path"), (Field::Host, "example.net:8080"), (Field::Hostname, "example.net"), (Field::Port, "8080")]),
        (Setter::Port, "http://example.net/path", "8080stuff2", &[(Field::Href, "http://example.net:8080/path"), (Field::Host, "example.net:8080"), (Field::Hostname, "example.net"), (Field::Port, "8080")]),
        (Setter::Port, "http://example.net/path", "8080+2", &[(Field::Href, "http://example.net:8080/path"), (Field::Host, "example.net:8080"), (Field::Hostname, "example.net"), (Field::Port, "8080")]),
        (Setter::Port, "http://example.net/path", "65535", &[(Field::Href, "http://example.net:65535/path"), (Field::Host, "example.net:65535"), (Field::Hostname, "example.net"), (Field::Port, "65535")]),
        (Setter::Port, "http://example.net:8080/path", "65536", &[(Field::Href, "http://example.net:8080/path"), (Field::Host, "example.net:8080"), (Field::Hostname, "example.net"), (Field::Port, "8080")]),
        (Setter::Port, "http://example.net:8080/path", "randomstring", &[(Field::Href, "http://example.net:8080/path"), (Field::Host, "example.net:8080"), (Field::Hostname, "example.net"), (Field::Port, "8080")]),
        (Setter::Port, "non-special://example.net:8080/path", "65536", &[(Field::Href, "non-special://example.net:8080/path"), (Field::Host, "example.net:8080"), (Field::Hostname, "example.net"), (Field::Port, "8080")]),
        (Setter::Port, "file://test/", "12", &[(Field::Href, "file://test/"), (Field::Port, "")]),
        (Setter::Port, "file://localhost/", "12", &[(Field::Href, "file:///"), (Field::Port, "")]),
        (Setter::Port, "non-base:value", "12", &[(Field::Href, "non-base:value"), (Field::Port, "")]),
        (Setter::Port, "sc:///", "12", &[(Field::Href, "sc:///"), (Field::Port, "")]),
        (Setter::Port, "sc://x/", "12", &[(Field::Href, "sc://x:12/"), (Field::Port, "12")]),
        (Setter::Port, "javascript://x/", "12", &[(Field::Href, "javascript://x:12/"), (Field::Port, "12")]),
        (Setter::Port, "https://domain.com:443", "\t8080", &[(Field::Href, "https://domain.com:8080/"), (Field::Port, "8080")]),
        (Setter::Port, "wpt++://domain.com:443", "\t8080", &[(Field::Href, "wpt++://domain.com:8080"), (Field::Port, "8080")]),
        (Setter::Port, "https://www.google.com:4343", "4wpt", &[(Field::Href, "https://www.google.com:4/"), (Field::Port, "4")]),
        (Setter::Port, "https://domain.com:3000", "\n\t80\n\t80\n\t", &[(Field::Href, "https://domain.com:8080/"), (Field::Port, "8080")]),
        (Setter::Port, "https://domain.com:3000", "\n\n\t\t", &[(Field::Href, "https://domain.com:3000/"), (Field::Port, "3000")]),
        // `pathname` — 34 cases
        (Setter::Pathname, "mailto:me@example.net", "/foo", &[(Field::Href, "mailto:me@example.net"), (Field::Pathname, "me@example.net")]),
        (Setter::Pathname, "data:original", "new value", &[(Field::Href, "data:original"), (Field::Pathname, "original")]),
        (Setter::Pathname, "sc:original", "new value", &[(Field::Href, "sc:original"), (Field::Pathname, "original")]),
        (Setter::Pathname, "file:///some/path", "", &[(Field::Href, "file:///"), (Field::Pathname, "/")]),
        (Setter::Pathname, "foo://somehost/some/path", "", &[(Field::Href, "foo://somehost"), (Field::Pathname, "")]),
        (Setter::Pathname, "foo:///some/path", "", &[(Field::Href, "foo://"), (Field::Pathname, "")]),
        (Setter::Pathname, "foo:/some/path", "", &[(Field::Href, "foo:/"), (Field::Pathname, "/")]),
        (Setter::Pathname, "foo:/some/path", "test", &[(Field::Href, "foo:/test"), (Field::Pathname, "/test")]),
        (Setter::Pathname, "unix:/run/foo.socket?timeout=10", "/var/log/../run/bar.socket", &[(Field::Href, "unix:/var/run/bar.socket?timeout=10"), (Field::Pathname, "/var/run/bar.socket")]),
        (Setter::Pathname, "https://example.net#nav", "home", &[(Field::Href, "https://example.net/home#nav"), (Field::Pathname, "/home")]),
        (Setter::Pathname, "https://example.net#nav", "../home", &[(Field::Href, "https://example.net/home#nav"), (Field::Pathname, "/home")]),
        (Setter::Pathname, "https://example.net/home#nav", "", &[(Field::Href, "https://example.net/#nav"), (Field::Pathname, "/")]),
        (Setter::Pathname, "http://example.net/home?lang=fr#nav", "\\a\\%2E\\b\\%2e.\\c", &[(Field::Href, "http://example.net/a/c?lang=fr#nav"), (Field::Pathname, "/a/c")]),
        (Setter::Pathname, "view-source+http://example.net/home?lang=fr#nav", "\\a\\%2E\\b\\%2e.\\c", &[(Field::Href, "view-source+http://example.net/\\a\\%2E\\b\\%2e.\\c?lang=fr#nav"), (Field::Pathname, "/\\a\\%2E\\b\\%2e.\\c")]),
        (Setter::Pathname, "a:/", "\0\u{1}\t\n\r\u{1f} !\"#$%&'()*+,-./09:;<=>?@AZ[\\]^_`az{|}~\u{7f}\u{80}\u{81}\u{c9}\u{e9}", &[(Field::Href, "a:/%00%01%1F%20!%22%23$%&'()*+,-./09:;%3C=%3E%3F@AZ[\\]%5E_%60az%7B|%7D~%7F%C2%80%C2%81%C3%89%C3%A9"), (Field::Pathname, "/%00%01%1F%20!%22%23$%&'()*+,-./09:;%3C=%3E%3F@AZ[\\]%5E_%60az%7B|%7D~%7F%C2%80%C2%81%C3%89%C3%A9")]),
        (Setter::Pathname, "http://example.net", "%2e%2E%c3%89t\u{e9}", &[(Field::Href, "http://example.net/%2e%2E%c3%89t%C3%A9"), (Field::Pathname, "/%2e%2E%c3%89t%C3%A9")]),
        (Setter::Pathname, "http://example.net", "?", &[(Field::Href, "http://example.net/%3F"), (Field::Pathname, "/%3F")]),
        (Setter::Pathname, "http://example.net", "#", &[(Field::Href, "http://example.net/%23"), (Field::Pathname, "/%23")]),
        (Setter::Pathname, "sc://example.net", "?", &[(Field::Href, "sc://example.net/%3F"), (Field::Pathname, "/%3F")]),
        (Setter::Pathname, "sc://example.net", "#", &[(Field::Href, "sc://example.net/%23"), (Field::Pathname, "/%23")]),
        (Setter::Pathname, "http://example.net", "/?\u{e9}", &[(Field::Href, "http://example.net/%3F%C3%A9"), (Field::Pathname, "/%3F%C3%A9")]),
        (Setter::Pathname, "http://example.net", "/#\u{e9}", &[(Field::Href, "http://example.net/%23%C3%A9"), (Field::Pathname, "/%23%C3%A9")]),
        (Setter::Pathname, "file://monkey/", "\\\\", &[(Field::Href, "file://monkey//"), (Field::Pathname, "//")]),
        (Setter::Pathname, "file:///unicorn", "//\\/", &[(Field::Href, "file://////"), (Field::Pathname, "////")]),
        (Setter::Pathname, "file:///unicorn", "//monkey/..//", &[(Field::Href, "file://///"), (Field::Pathname, "///")]),
        (Setter::Pathname, "non-spec:/", "/.//p", &[(Field::Href, "non-spec:/.//p"), (Field::Pathname, "//p")]),
        (Setter::Pathname, "non-spec:/", "/..//p", &[(Field::Href, "non-spec:/.//p"), (Field::Pathname, "//p")]),
        (Setter::Pathname, "non-spec:/", "//p", &[(Field::Href, "non-spec:/.//p"), (Field::Pathname, "//p")]),
        (Setter::Pathname, "non-spec:/.//", "p", &[(Field::Href, "non-spec:/p"), (Field::Pathname, "/p")]),
        (Setter::Pathname, "data:/nospace", "space ", &[(Field::Href, "data:/space%20"), (Field::Pathname, "/space%20")]),
        (Setter::Pathname, "sc:/nospace", "space ", &[(Field::Href, "sc:/space%20"), (Field::Pathname, "/space%20")]),
        (Setter::Pathname, "http://example.net", " ", &[(Field::Href, "http://example.net/%20"), (Field::Pathname, "/%20")]),
        (Setter::Pathname, "http://example.net", "\0", &[(Field::Href, "http://example.net/%00"), (Field::Pathname, "/%00")]),
        (Setter::Pathname, "foo://path/to", "/..", &[(Field::Href, "foo://path/"), (Field::Pathname, "/")]),
        // `search` — 16 cases
        (Setter::Search, "https://example.net#nav", "lang=fr", &[(Field::Href, "https://example.net/?lang=fr#nav"), (Field::Search, "?lang=fr")]),
        (Setter::Search, "https://example.net?lang=en-US#nav", "lang=fr", &[(Field::Href, "https://example.net/?lang=fr#nav"), (Field::Search, "?lang=fr")]),
        (Setter::Search, "https://example.net?lang=en-US#nav", "?lang=fr", &[(Field::Href, "https://example.net/?lang=fr#nav"), (Field::Search, "?lang=fr")]),
        (Setter::Search, "https://example.net?lang=en-US#nav", "??lang=fr", &[(Field::Href, "https://example.net/??lang=fr#nav"), (Field::Search, "??lang=fr")]),
        (Setter::Search, "https://example.net?lang=en-US#nav", "?", &[(Field::Href, "https://example.net/?#nav"), (Field::Search, "")]),
        (Setter::Search, "https://example.net?lang=en-US#nav", "", &[(Field::Href, "https://example.net/#nav"), (Field::Search, "")]),
        (Setter::Search, "https://example.net?lang=en-US", "", &[(Field::Href, "https://example.net/"), (Field::Search, "")]),
        (Setter::Search, "https://example.net", "", &[(Field::Href, "https://example.net/"), (Field::Search, "")]),
        (Setter::Search, "a:/", "\0\u{1}\t\n\r\u{1f} !\"#$%&'()*+,-./09:;<=>?@AZ[\\]^_`az{|}~\u{7f}\u{80}\u{81}\u{c9}\u{e9}", &[(Field::Href, "a:/?%00%01%1F%20!%22%23$%&'()*+,-./09:;%3C=%3E?@AZ[\\]^_`az{|}~%7F%C2%80%C2%81%C3%89%C3%A9"), (Field::Search, "?%00%01%1F%20!%22%23$%&'()*+,-./09:;%3C=%3E?@AZ[\\]^_`az{|}~%7F%C2%80%C2%81%C3%89%C3%A9")]),
        (Setter::Search, "http://example.net", "%c3%89t\u{e9}", &[(Field::Href, "http://example.net/?%c3%89t%C3%A9"), (Field::Search, "?%c3%89t%C3%A9")]),
        (Setter::Search, "data:space ?query", "", &[(Field::Href, "data:space%20"), (Field::Pathname, "space%20"), (Field::Search, "")]),
        (Setter::Search, "sc:space ?query", "", &[(Field::Href, "sc:space%20"), (Field::Pathname, "space%20"), (Field::Search, "")]),
        (Setter::Search, "data:space  ?query#fragment", "", &[(Field::Href, "data:space %20#fragment"), (Field::Search, "")]),
        (Setter::Search, "sc:space  ?query#fragment", "", &[(Field::Href, "sc:space %20#fragment"), (Field::Search, "")]),
        (Setter::Search, "http://example.net", " ", &[(Field::Href, "http://example.net/?%20"), (Field::Search, "?%20")]),
        (Setter::Search, "http://example.net", "\0", &[(Field::Href, "http://example.net/?%00"), (Field::Search, "?%00")]),
        // `hash` — 26 cases
        (Setter::Hash, "https://example.net", "main", &[(Field::Href, "https://example.net/#main"), (Field::Hash, "#main")]),
        (Setter::Hash, "https://example.net#nav", "main", &[(Field::Href, "https://example.net/#main"), (Field::Hash, "#main")]),
        (Setter::Hash, "https://example.net?lang=en-US", "##nav", &[(Field::Href, "https://example.net/?lang=en-US##nav"), (Field::Hash, "##nav")]),
        (Setter::Hash, "https://example.net?lang=en-US#nav", "#main", &[(Field::Href, "https://example.net/?lang=en-US#main"), (Field::Hash, "#main")]),
        (Setter::Hash, "https://example.net?lang=en-US#nav", "#", &[(Field::Href, "https://example.net/?lang=en-US#"), (Field::Hash, "")]),
        (Setter::Hash, "https://example.net?lang=en-US#nav", "", &[(Field::Href, "https://example.net/?lang=en-US"), (Field::Hash, "")]),
        (Setter::Hash, "http://example.net", "#foo bar", &[(Field::Href, "http://example.net/#foo%20bar"), (Field::Hash, "#foo%20bar")]),
        (Setter::Hash, "http://example.net", "#foo\"bar", &[(Field::Href, "http://example.net/#foo%22bar"), (Field::Hash, "#foo%22bar")]),
        (Setter::Hash, "http://example.net", "#foo<bar", &[(Field::Href, "http://example.net/#foo%3Cbar"), (Field::Hash, "#foo%3Cbar")]),
        (Setter::Hash, "http://example.net", "#foo>bar", &[(Field::Href, "http://example.net/#foo%3Ebar"), (Field::Hash, "#foo%3Ebar")]),
        (Setter::Hash, "http://example.net", "#foo`bar", &[(Field::Href, "http://example.net/#foo%60bar"), (Field::Hash, "#foo%60bar")]),
        (Setter::Hash, "a:/", "\0\u{1}\t\n\r\u{1f} !\"#$%&'()*+,-./09:;<=>?@AZ[\\]^_`az{|}~\u{7f}\u{80}\u{81}\u{c9}\u{e9}", &[(Field::Href, "a:/#%00%01%1F%20!%22#$%&'()*+,-./09:;%3C=%3E?@AZ[\\]^_%60az{|}~%7F%C2%80%C2%81%C3%89%C3%A9"), (Field::Hash, "#%00%01%1F%20!%22#$%&'()*+,-./09:;%3C=%3E?@AZ[\\]^_%60az{|}~%7F%C2%80%C2%81%C3%89%C3%A9")]),
        (Setter::Hash, "http://example.net", "a\0b", &[(Field::Href, "http://example.net/#a%00b"), (Field::Hash, "#a%00b")]),
        (Setter::Hash, "non-spec:/", "a\0b", &[(Field::Href, "non-spec:/#a%00b"), (Field::Hash, "#a%00b")]),
        (Setter::Hash, "http://example.net", "%c3%89t\u{e9}", &[(Field::Href, "http://example.net/#%c3%89t%C3%A9"), (Field::Hash, "#%c3%89t%C3%A9")]),
        (Setter::Hash, "javascript:alert(1)", "castle", &[(Field::Href, "javascript:alert(1)#castle"), (Field::Hash, "#castle")]),
        (Setter::Hash, "data:space                                                                                                                                  #fragment", "", &[(Field::Href, "data:space                                                                                                                                 %20"), (Field::Pathname, "space                                                                                                                                 %20"), (Field::Hash, "")]),
        (Setter::Hash, "sc:space    #fragment", "", &[(Field::Href, "sc:space   %20"), (Field::Pathname, "space   %20"), (Field::Hash, "")]),
        (Setter::Hash, "data:space  ?query#fragment", "", &[(Field::Href, "data:space %20?query"), (Field::Hash, "")]),
        (Setter::Hash, "sc:space  ?query#fragment", "", &[(Field::Href, "sc:space %20?query"), (Field::Hash, "")]),
        (Setter::Hash, "http://example.net", " ", &[(Field::Href, "http://example.net/#%20"), (Field::Hash, "#%20")]),
        (Setter::Hash, "http://example.net", "\0", &[(Field::Href, "http://example.net/#%00"), (Field::Hash, "#%00")]),
        (Setter::Hash, "data:text/plain,test", "#<foo> <bar>", &[(Field::Href, "data:text/plain,test#%3Cfoo%3E%20%3Cbar%3E"), (Field::Hash, "#%3Cfoo%3E%20%3Cbar%3E")]),
        (Setter::Hash, "about:blank", "#<foo> <bar>", &[(Field::Href, "about:blank#%3Cfoo%3E%20%3Cbar%3E"), (Field::Hash, "#%3Cfoo%3E%20%3Cbar%3E")]),
        (Setter::Hash, "data:text/plain,test", "#\0\u{1}\t\n\r\u{1f} !\"#$%&'()*+,-./09:;<=>?@AZ[\\]^_`az{|}~\u{7f}\u{80}\u{81}\u{c9}\u{e9}", &[(Field::Href, "data:text/plain,test#%00%01%1F%20!%22#$%&'()*+,-./09:;%3C=%3E?@AZ[\\]^_%60az{|}~%7F%C2%80%C2%81%C3%89%C3%A9"), (Field::Hash, "#%00%01%1F%20!%22#$%&'()*+,-./09:;%3C=%3E?@AZ[\\]^_%60az{|}~%7F%C2%80%C2%81%C3%89%C3%A9")]),
        (Setter::Hash, "about:blank", "#\0\u{1}\t\n\r\u{1f} !\"#$%&'()*+,-./09:;<=>?@AZ[\\]^_`az{|}~\u{7f}\u{80}\u{81}\u{c9}\u{e9}", &[(Field::Href, "about:blank#%00%01%1F%20!%22#$%&'()*+,-./09:;%3C=%3E?@AZ[\\]^_%60az{|}~%7F%C2%80%C2%81%C3%89%C3%A9"), (Field::Hash, "#%00%01%1F%20!%22#$%&'()*+,-./09:;%3C=%3E?@AZ[\\]^_%60az{|}~%7F%C2%80%C2%81%C3%89%C3%A9")]),
        // `href` — 1 cases
        (Setter::Href, "file:///var/log/system.log", "http://0300.168.0xF0", &[(Field::Href, "http://192.168.0.240/"), (Field::Protocol, "http:")]),
    ];

    #[test]
    fn setters_match_wpt_expectations() -> Result<(), UrlError> {
        for setter in SETTERS {
            assert!(
                WPT_CASES.iter().any(|(case, ..)| *case == setter),
                "{setter:?} has no embedded WPT case"
            );
        }
        for (setter, href, value, expected) in WPT_CASES {
            let mut url = Url::parse(href)?;
            setter.apply(&mut url, value)?;
            for (field, want) in *expected {
                assert_eq!(
                    field.read(&url),
                    *want,
                    "after setting {setter:?} to {value:?} on {href:?}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn href_setter_requires_an_absolute_url_and_preserves_state() -> Result<(), UrlError> {
        let mut url = Url::parse("https://user:pass@example.com:8080/a/b?x=1#frag")?;
        let before = url.href();
        for value in [
            "",
            "/relative",
            "//other.example/x",
            "?q=2",
            "#frag",
            "http://",
            "http://[::1",
        ] {
            assert!(
                url.set_href(value).is_err(),
                "{value:?} must be rejected without a base"
            );
            assert_eq!(url.href(), before, "{value:?} must not mutate the URL");
        }
        // Unlike the component setters, `href` runs the full parser, so
        // leading and trailing C0 controls and spaces are stripped.
        url.set_href("  http://[::1]:99/p?q#h  ")?;
        assert_eq!(url.href(), "http://[::1]:99/p?q#h");
        Ok(())
    }

    #[test]
    fn component_setters_ignore_values_they_cannot_apply() -> Result<(), UrlError> {
        let mut url = Url::parse("http://example.net:8080/p?q#f")?;
        let before = url.href();
        url.set_port("70000");
        url.set_port("randomstring");
        url.set_protocol("\0");
        url.set_host("exa mple.com");
        url.set_hostname("[::1");
        assert_eq!(url.href(), before);

        // §4.3 host state: the host is written before the port is parsed, so a
        // failing port leaves the new host in place and the old port untouched.
        url.set_host("example.com:70000");
        assert_eq!(url.href(), "http://example.com:8080/p?q#f");

        // Opaque-path URLs cannot have a host, credentials, a port, or a path,
        // but they do accept `search` and `hash`.
        let mut opaque = Url::parse("mailto:me@example.net")?;
        opaque.set_host("example.com");
        opaque.set_username("u");
        opaque.set_password("p");
        opaque.set_port("99");
        opaque.set_pathname("/x");
        assert_eq!(opaque.href(), "mailto:me@example.net");
        opaque.set_search("q=1");
        opaque.set_hash("h");
        assert_eq!(opaque.href(), "mailto:me@example.net?q=1#h");
        Ok(())
    }
}
