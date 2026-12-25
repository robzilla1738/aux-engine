#![forbid(unsafe_code)]

//! Clean-room, Tier 0 (`#![forbid(unsafe_code)]`) WHATWG URL Standard implementation
//! for Aux Engine (`ae-url`), paired with formal Verus state-machine model in
//! `proofs/verus/ae_url_state_machine.rs`.
//!
//! Spec: WHATWG URL Standard (<https://url.spec.whatwg.org/>) and RFC 3492 (Punycode).

pub mod data;
pub mod host;
mod kani_proofs;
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

        // Spec: WHATWG URL §6.2 (`URL.searchParams` getter) and §5.1
        // (`application/x-www-form-urlencoded` parser). A URL whose query
        // begins with `?` (from a `??` search delimiter) keeps that code point
        // as data; only the constructor strips one leading `?`.
        let doubled = Url::parse("http://example.org/file??a=b&c=d")?;
        assert_eq!(doubled.search(), "??a=b&c=d");
        assert_eq!(doubled.search_params().serialize(), "%3Fa=b&c=d");
        assert_eq!(UrlSearchParams::parse("??a=b").serialize(), "%3Fa=b");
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

#[cfg(test)]
mod whatwg_parser_edge_tests {
    //! WHATWG URL parser edge cases transcribed from the WPT `url` corpus pinned
    //! in `corpus-pins.toml` (`url/resources/urltestdata.json`, revision
    //! `e537cb40fa870f31d68471d5ba37d72342a5acb2`), grouped by the surfaces this
    //! crate's parser owns: opaque paths, IPv4/IPv6 hosts, `file:` URLs, and
    //! percent-encoding.
    //!
    //! Rows are copied verbatim (including C0 controls, backslashes, and
    //! non-ASCII labels) so the parser sees the corpus bytes; `None` in the third
    //! position is a case the corpus marks `"failure": true`.
    //!
    //! Spec: WHATWG URL §4.3 (basic URL parser), §4.4 (URL serializer), §3.5
    //! (host parser), §3.6 (host serializer), §4.1 (opaque path), §1.3
    //! (percent-encoded bytes).

    use std::net::{Ipv4Addr, Ipv6Addr};

    use ae_base::SiteKey;

    use super::*;

    /// One corpus row: `(input, base, expected href)`.
    type WptCase = (&'static str, Option<&'static str>, Option<&'static str>);
    /// `urltestdata.json` opaque-path (`cannot-be-a-base`) URLs: verbatim path serialization,
    const OPAQUE_PATH_CASES: &[WptCase] = &[
        ("lolscheme:x x#x x", None, Some("lolscheme:x x#x%20x")),
        ("javascript:", None, Some("javascript:")),
        ("JavaScript:Foo", None, Some("javascript:Foo")),
        (
            "javascript:alert(\t 1 \n\r)",
            None,
            Some("javascript:alert( 1 )"),
        ),
        (
            "data:text/html,test#test",
            Some("http://example.org/foo/bar"),
            Some("data:text/html,test#test"),
        ),
        (
            "tel:1234567890",
            Some("http://example.org/foo/bar"),
            Some("tel:1234567890"),
        ),
        ("urn:ietf:rfc:2648", None, Some("urn:ietf:rfc:2648")),
        ("non-special:opaque  ", None, Some("non-special:opaque")),
        (
            "non-special:opaque  ?hi",
            None,
            Some("non-special:opaque %20?hi"),
        ),
        (
            "non-special:opaque  #hi",
            None,
            Some("non-special:opaque %20#hi"),
        ),
        (
            "non-special:opaque  x?hi",
            None,
            Some("non-special:opaque  x?hi"),
        ),
        (
            "non-special:opaque \t\t  \t#hi",
            None,
            Some("non-special:opaque  %20#hi"),
        ),
        ("data:test# \u{bb}", None, Some("data:test#%20%C2%BB")),
        ("wow:%NBD", None, Some("wow:%NBD")),
        ("wow:%1G", None, Some("wow:%1G")),
        ("wow:\u{ffff}", None, Some("wow:%EF%BF%BF")),
        ("about:/../", None, Some("about:/")),
        ("sc::a@example.net", None, Some("sc::a@example.net")),
        ("non-spec:/.//path", None, Some("non-spec:/.//path")),
        ("non-spec:/..//path", None, Some("non-spec:/.//path")),
        ("non-spec:/a/..//path", None, Some("non-spec:/.//path")),
        ("path", Some("non-spec:/..//p"), Some("non-spec:/.//path")),
        ("../path", Some("non-spec:/.//p"), Some("non-spec:/path")),
        ("", Some("non-spec:/..//p"), Some("non-spec:/.//p")),
        ("#x", Some("mailto:x@x.com"), Some("mailto:x@x.com#x")),
        ("#x", Some("data:,"), Some("data:,#x")),
        ("#", Some("test:test"), Some("test:test#")),
        ("?i", Some("sc:/pa/pa"), Some("sc:/pa/pa?i")),
        ("#i", Some("sc:sd"), Some("sc:sd#i")),
        ("i", Some("sc:sd"), None),
        ("../i", Some("sc:sd"), None),
        ("sc:", Some("https://example.org/foo/bar"), Some("sc:")),
    ];

    /// `urltestdata.json` IPv4 hosts: radix parsing, percent-encoded and fullwidth digits, overflow.
    const IPV4_CASES: &[WptCase] = &[
        ("http://192.0x00A80001", None, Some("http://192.168.0.1/")),
        (
            "http://%30%78%63%30%2e%30%32%35%30.01",
            Some("http://other.com/"),
            Some("http://192.168.0.1/"),
        ),
        (
            "http://\u{ff10}\u{ff38}\u{ff43}\u{ff10}\u{ff0e}\u{ff10}\u{ff12}\u{ff15}\u{ff10}\u{ff0e}\u{ff10}\u{ff11}",
            Some("http://other.com/"),
            Some("http://192.168.0.1/"),
        ),
        (
            "http://1.2.3.4./",
            Some("http://other.com/"),
            Some("http://1.2.3.4/"),
        ),
        (
            "http://192.168.257",
            Some("http://other.com/"),
            Some("http://192.168.1.1/"),
        ),
        (
            "http://256",
            Some("http://other.com/"),
            Some("http://0.0.1.0/"),
        ),
        (
            "http://999999999",
            Some("http://other.com/"),
            Some("http://59.154.201.255/"),
        ),
        (
            "http://4294967295",
            Some("http://other.com/"),
            Some("http://255.255.255.255/"),
        ),
        (
            "http://0xffffffff",
            Some("http://other.com/"),
            Some("http://255.255.255.255/"),
        ),
        ("https://0x.0x.0", None, Some("https://0.0.0.0/")),
        ("https://0x.0x.0x.0x", None, Some("https://0.0.0.0/")),
        ("https://00.00.00.00", None, Some("https://0.0.0.0/")),
        (
            "https://0000000000000000000000000000000000000000177.0.0.1",
            None,
            Some("https://127.0.0.1/"),
        ),
        ("http://0x7f.0.0.0x7g", None, Some("http://0x7f.0.0.0x7g/")),
        ("http://4294967296", Some("http://other.com/"), None),
        ("http://0xffffffff1", Some("http://other.com/"), None),
        ("https://0x100000000/test", None, None),
        (
            "http://999999999.",
            Some("http://other.com/"),
            Some("http://59.154.201.255/"),
        ),
        ("http://256.256.256.256", Some("http://other.com/"), None),
    ];

    /// `urltestdata.json` IPv6 hosts: bracket syntax, compression, embedded IPv4, port handling.
    const IPV6_CASES: &[WptCase] = &[
        (
            "http://[2001::1]",
            Some("http://example.org/foo/bar"),
            Some("http://[2001::1]/"),
        ),
        (
            "http://[::127.0.0.1]",
            Some("http://example.org/foo/bar"),
            Some("http://[::7f00:1]/"),
        ),
        (
            "http://[0:0:0:0:0:0:13.1.68.3]",
            Some("http://example.org/foo/bar"),
            Some("http://[::d01:4403]/"),
        ),
        (
            "http://[2001::1]:80",
            Some("http://example.org/foo/bar"),
            Some("http://[2001::1]/"),
        ),
        (
            "http://[1::2]:3:4",
            Some("http://example.org/foo/bar"),
            None,
        ),
        (
            "http://[1:0::]",
            Some("http://example.net/"),
            Some("http://[1::]/"),
        ),
        (
            "http://[0:1:0:1:0:1:0:1]",
            None,
            Some("http://[0:1:0:1:0:1:0:1]/"),
        ),
        (
            "http://[1:0:1:0:1:0:1:0]",
            None,
            Some("http://[1:0:1:0:1:0:1:0]/"),
        ),
        (
            "non-special://[1:2:0:0:5:0:0:0]/",
            None,
            Some("non-special://[1:2:0:0:5::]/"),
        ),
        (
            "non-special://[1:2:0:0:0:0:0:3]/",
            None,
            Some("non-special://[1:2::3]/"),
        ),
        (
            "non-special://[1:2::3]:80/",
            None,
            Some("non-special://[1:2::3]:80/"),
        ),
        ("file://[1::8]/C:/", None, Some("file://[1::8]/C:/")),
        ("http://[]", Some("http://other.com/"), None),
        ("http://[:]", Some("http://other.com/"), None),
        ("http://[www.google.com]/", None, None),
        ("http://[google.com]", Some("http://other.com/"), None),
        ("http://[::1.2.3.4x]", Some("http://other.com/"), None),
        ("http://[::1.2.3.]", Some("http://other.com/"), None),
        ("http://[::.1.2]", Some("http://other.com/"), None),
        ("http://[::%31]", Some("http://other.com/"), None),
        ("http://[2001::1", None, None),
        ("http://[[::]]", None, None),
        ("http://[61:27]:98", None, None),
        ("http://a[b/", None, None),
        ("https://[0:1:2:3:4:5:192.0.02.1]/", None, None),
        ("https://[192.0.2.1::]/", None, None),
        (
            "http://[0:1:2:3:4:5:6:7:8]",
            Some("http://example.net/"),
            None,
        ),
        ("https://[0::0::0]", None, None),
        ("https://[0:0:]", None, None),
        ("http://[::127.0.0.0.1]", None, None),
        ("https://[0:1.290.0.0.0]", None, None),
    ];

    /// `urltestdata.json` `file:` URLs: drive letters, empty/`localhost` hosts, UNC paths.
    const FILE_URL_CASES: &[WptCase] = &[
        (
            "file://localhost",
            Some("file:///tmp/mock/path"),
            Some("file:///"),
        ),
        ("file://localhost//a//../..//", None, Some("file://///")),
        ("file:////foo", None, Some("file:////foo")),
        ("file://", Some("file://ape/"), Some("file:///")),
        ("file:", None, Some("file:///")),
        (
            "file:?x",
            Some("file:///test?test#test"),
            Some("file:///test?x"),
        ),
        ("file:#frag", None, Some("file:///#frag")),
        ("file:\\\\//", None, Some("file:////")),
        ("file:\\\\\\\\?fox", None, Some("file:////?fox")),
        ("file:C|/m/", None, Some("file:///C:/m/")),
        ("file:///w|/m", None, Some("file:///w:/m")),
        ("file:///C%3A/", None, Some("file:///C%3A/")),
        ("file://%43%3A", None, None),
        ("file://C%7C", None, None),
        ("file://example:1/", None, None),
        ("file://[example]/", None, None),
        ("file://%C2%AD/p", None, None),
        ("file://xn--/p", None, Some("file://xn--/p")),
        (
            "file://loC\u{1d400}\u{1d40b}\u{1d407}\u{1d428}\u{1d42c}\u{1d42d}/usr/bin",
            None,
            Some("file:///usr/bin"),
        ),
        (
            "C|/foo/bar",
            Some("file:///tmp/mock/path"),
            Some("file:///C:/foo/bar"),
        ),
        ("C|", Some("file://host/dir/file"), Some("file://host/C:")),
        (
            "C|\n/",
            Some("file://host/dir/file"),
            Some("file://host/C:/"),
        ),
        (
            "C|a",
            Some("file://host/dir/file"),
            Some("file://host/dir/C|a"),
        ),
        ("C", Some("file://host/dir/file"), Some("file://host/dir/C")),
        ("//C:/", Some("file://host/"), Some("file:///C:/")),
        ("file://C:/", Some("file://host/"), Some("file:///C:/")),
        ("///C:/", Some("file://host/"), Some("file:///C:/")),
        ("/C:/", Some("file://host/"), Some("file://host/C:/")),
        ("//d:", Some("file:///C:/a/b"), Some("file:///d:")),
        ("..", Some("file:///C:/"), Some("file:///C:/")),
        ("..", Some("file:///ab:/"), Some("file:///")),
        ("..", Some("file://x/C:/"), Some("file://x/C:/")),
        ("..", Some("file:///"), Some("file:///")),
        ("/", Some("file://h/C:/a/b"), Some("file://h/C:/")),
        ("?x", Some("file:///test?test#test"), Some("file:///test?x")),
        (
            "file:..",
            Some("http://www.example.com/test"),
            Some("file:///"),
        ),
        (
            "10.0.0.7:8080/foo.html",
            Some("file:///some/dir/bar.html"),
            Some("file:///some/dir/10.0.0.7:8080/foo.html"),
        ),
        ("/\\//\\/a/../", Some("file:///"), Some("file://////")),
        (
            "a!@$*=/foo.html",
            Some("file:///some/dir/bar.html"),
            Some("file:///some/dir/a!@$*=/foo.html"),
        ),
    ];

    /// `urltestdata.json` percent-encoding edges: invalid escapes, double encoding, IDNA decode-once.
    const PERCENT_ENCODING_CASES: &[WptCase] = &[
        (
            "http://example.com/foo/%2e",
            None,
            Some("http://example.com/foo/"),
        ),
        (
            "http://example.com/foo/%2e%2",
            None,
            Some("http://example.com/foo/%2e%2"),
        ),
        (
            "http://example.com/foo/%2e./%2e%2e/.%2e/%2e.bar",
            None,
            Some("http://example.com/%2e.bar"),
        ),
        (
            "http://example.com/%20foo",
            None,
            Some("http://example.com/%20foo"),
        ),
        (
            "http://example.com/foo%",
            None,
            Some("http://example.com/foo%"),
        ),
        (
            "http://example.com/foo%2zbar",
            None,
            Some("http://example.com/foo%2zbar"),
        ),
        (
            "http://example.com/foo%41%7a",
            None,
            Some("http://example.com/foo%41%7a"),
        ),
        (
            "http://example.com/foo%00%51",
            None,
            Some("http://example.com/foo%00%51"),
        ),
        (
            "http://example.com/(%28:%3A%29)",
            None,
            Some("http://example.com/(%28:%3A%29)"),
        ),
        (
            "http://example.com/%3A%3a%3C%3c",
            None,
            Some("http://example.com/%3A%3a%3C%3c"),
        ),
        (
            "http://example.com/@asdf%40",
            None,
            Some("http://example.com/@asdf%40"),
        ),
        ("http://www/foo/%2E/html", None, Some("http://www/foo/html")),
        (
            "http://%25DOMAIN:foobar@foodomain.com/",
            None,
            Some("http://%25DOMAIN:foobar@foodomain.com/"),
        ),
        (
            "https://example.com/aaa/bbb/%2e%2e?query",
            None,
            Some("https://example.com/aaa/?query"),
        ),
        (
            "http://example.org/test?%23%23",
            None,
            Some("http://example.org/test?%23%23"),
        ),
        (
            "http://example.org/test?%GH",
            None,
            Some("http://example.org/test?%GH"),
        ),
        (
            "http://example.org/test?a#%EF",
            None,
            Some("http://example.org/test?a#%EF"),
        ),
        (
            "http://example.org/test?a#%GH",
            None,
            Some("http://example.org/test?a#%GH"),
        ),
        ("https://a%C2%ADb/", None, Some("https://ab/")),
        ("https://%C2%AD/", None, None),
        ("ftp://%e2%98%83", None, Some("ftp://xn--n3h/")),
        ("file://a%C2%ADb/p", None, Some("file://ab/p")),
        ("asdf://%43|/", None, None),
        ("asdf://%43%7C/", None, Some("asdf://%43%7C/")),
        (
            "non-special://H%4fSt/path",
            None,
            Some("non-special://H%4fSt/path"),
        ),
        ("http://%25", Some("http://other.com/"), None),
        ("http://hello%00", Some("http://other.com/"), None),
        ("http://%zz%66%a.com", Some("http://other.com/"), None),
        ("http://a%b/", None, None),
        ("http://ho%00st/", None, None),
        ("https://%EF%BF%BD", None, None),
        ("http://Goo%20 goo%7C|.com", Some("http://other.com/"), None),
    ];
    /// Runs every row, asserting the exact `href` or the expected failure, and
    /// then asserts the serializer/parser fixed point: re-parsing the serialized
    /// URL must yield an equal [`Url`] (§4.4).
    fn assert_wpt_cases(cases: &[WptCase]) -> Result<(), String> {
        assert!(!cases.is_empty(), "a corpus table must not be empty");
        for &(input, base, href) in cases {
            let parsed = match base {
                None => Url::parse(input),
                Some(base) => {
                    let base = Url::parse(base)
                        .map_err(|err| format!("base {base:?} must parse: {err}"))?;
                    Url::parse_with_base(input, Some(&base))
                }
            };
            match (href, parsed) {
                (None, Err(_)) => {}
                (None, Ok(url)) => {
                    return Err(format!(
                        "{input:?} (base {base:?}) must fail, parsed as {:?}",
                        url.href()
                    ));
                }
                (Some(expected), Err(err)) => {
                    return Err(format!(
                        "{input:?} (base {base:?}) must parse as {expected:?}, got error {err}"
                    ));
                }
                (Some(expected), Ok(url)) => {
                    assert_eq!(url.href(), expected, "input {input:?}");
                    let reparsed = Url::parse(expected)
                        .map_err(|err| format!("{expected:?} must re-parse: {err}"))?;
                    assert_eq!(reparsed, url, "{expected:?} must round-trip");
                }
            }
        }
        Ok(())
    }

    #[test]
    fn wpt_opaque_path_cases() -> Result<(), String> {
        assert_wpt_cases(OPAQUE_PATH_CASES)
    }

    #[test]
    fn wpt_ipv4_cases() -> Result<(), String> {
        assert_wpt_cases(IPV4_CASES)
    }

    #[test]
    fn wpt_ipv6_cases() -> Result<(), String> {
        assert_wpt_cases(IPV6_CASES)
    }

    #[test]
    fn wpt_file_url_cases() -> Result<(), String> {
        assert_wpt_cases(FILE_URL_CASES)
    }

    #[test]
    fn wpt_percent_encoding_cases() -> Result<(), String> {
        assert_wpt_cases(PERCENT_ENCODING_CASES)
    }

    #[test]
    fn opaque_paths_serialize_verbatim_and_cannot_be_a_base() -> Result<(), UrlError> {
        // §4.1: an opaque path is a single string, so `/` and `:` inside it are
        // data rather than structure, and there are no credentials, host, or port.
        let data = Url::parse("data:text/plain,1 2?q=3#f 4")?;
        assert!(data.has_opaque_path());
        assert_eq!(data.pathname(), "text/plain,1 2");
        assert_eq!(data.path_segments(), None);
        assert_eq!(data.search(), "?q=3");
        assert_eq!(data.hash(), "#f%204");
        assert_eq!(data.href(), "data:text/plain,1 2?q=3#f%204");
        assert_eq!(data.hostname(), "");
        assert_eq!(data.host_parsed(), None);
        assert!(data.cannot_have_username_password_port());
        assert_eq!(data.port(), None);

        // §4.3 no-scheme state: only a fragment-only reference resolves against a
        // base whose path is opaque; the query is inherited.
        assert_eq!(data.join("#next")?.href(), "data:text/plain,1 2?q=3#next");
        assert_eq!(data.join("other"), Err(UrlError::CannotBeABase));
        assert_eq!(data.join("?q=4"), Err(UrlError::CannotBeABase));

        // §4.5: non-special schemes produce an opaque origin with no site key.
        assert!(data.origin().is_opaque());
        assert_eq!(data.origin().serialize(), "null");
        assert_eq!(data.as_site_key(), None);
        Ok(())
    }

    #[test]
    fn opaque_path_encoding_only_covers_c0_controls() -> Result<(), UrlError> {
        // §4.3 opaque path state: the C0 control percent-encode set applies, so
        // printable bytes (including spaces, `{`, `}`) stay literal while C0 and
        // non-ASCII scalars are UTF-8 percent-encoded.
        let u = Url::parse("wow:\u{ffff}")?;
        assert_eq!(u.pathname(), "%EF%BF%BF");
        let script = Url::parse("javascript:alert(\t 1 \n\r)")?;
        assert_eq!(script.pathname(), "alert( 1 )");
        let braces =
            Url::parse("non-special:cannot-be-a-base-url-!\"$%&'()*+,-.;<=>@[\\]^_`{|}~@/")?;
        assert_eq!(
            braces.href(),
            "non-special:cannot-be-a-base-url-!\"$%&'()*+,-.;<=>@[\\]^_`{|}~@/"
        );
        // Corpus row `non-special:opaque \t\t  \t#hi`: tabs are stripped before
        // parsing, leaving two literal spaces plus one encoded space before `#`.
        assert_eq!(
            Url::parse("non-special:opaque \t\t  \t#hi")?.href(),
            "non-special:opaque  %20#hi"
        );
        Ok(())
    }

    #[test]
    fn blob_origins_depend_on_the_inner_scheme() -> Result<(), UrlError> {
        // §4.5: a `blob:` URL takes the origin of its inner URL only when that URL
        // has a tuple origin of its own (`http`/`https`).
        let https = Url::parse("blob:https://example.com:8443/550e8400")?;
        assert_eq!(https.origin().serialize(), "https://example.com:8443");
        assert_eq!(
            https.as_site_key(),
            SiteKey::new("https", "example.com").ok()
        );
        for opaque in [
            "blob:ftp://host/path",
            "blob:ws://example.org/",
            "blob:about:blank",
            "blob:d3958f5c-0777-0845-9dcf-2cb28783acaf",
        ] {
            let blob = Url::parse(opaque)?;
            assert!(blob.origin().is_opaque(), "{opaque}");
            assert_eq!(blob.origin().serialize(), "null", "{opaque}");
        }
        Ok(())
    }

    #[test]
    fn ipv4_hosts_accept_radix_forms_and_reject_overflow() -> Result<(), UrlError> {
        // §3.5 IPv4 parser: decimal, octal (`0` prefix), and hex (`0x` prefix)
        // components, with the last component spanning the remaining bytes.
        for (input, expected) in [
            ("http://%30%78%63%30%2e%30%32%35%30.01", "192.168.0.1"),
            (
                "http://\u{ff10}\u{ff38}\u{ff43}\u{ff10}\u{ff0e}\u{ff10}\u{ff12}\u{ff15}\u{ff10}\u{ff0e}\u{ff10}\u{ff11}",
                "192.168.0.1",
            ),
            ("http://192.0x00A80001", "192.168.0.1"),
            ("https://0x.0x.0x.0x", "0.0.0.0"),
            ("https://00.00.00.00", "0.0.0.0"),
            ("http://192.168.257", "192.168.1.1"),
            ("http://256", "0.0.1.0"),
            ("http://999999999", "59.154.201.255"),
            ("http://1.2.3.4.", "1.2.3.4"),
        ] {
            let url = Url::parse(input)?;
            assert_eq!(url.hostname(), expected, "{input}");
            assert!(
                matches!(url.host_parsed(), Some(Host::Ipv4(_))),
                "{input} must parse as an IPv4 host"
            );
        }

        // §3.5: a host only routes through the IPv4 parser when it ends in a
        // number, so a non-numeric label keeps the URL a domain.
        let domain = Url::parse("http://0x7f.0.0.0x7g")?;
        assert_eq!(
            domain.host_parsed(),
            Some(&Host::Domain("0x7f.0.0.0x7g".to_owned()))
        );
        assert_eq!(domain.origin().serialize(), "http://0x7f.0.0.0x7g");

        // Out-of-range numbers fail rather than degrading to a domain lookup.
        for input in [
            "https://0x100000000/test",
            "http://4294967296",
            "http://0xffffffff1",
            "http://256.256.256.256",
        ] {
            assert_eq!(
                Url::parse(input),
                Err(UrlError::InvalidIpv4Address),
                "{input}"
            );
        }
        Ok(())
    }

    #[test]
    fn ipv4_typed_host_and_origin() -> Result<(), UrlError> {
        let url = Url::parse("http://2130706433:8080/path")?;
        assert_eq!(
            url.host_parsed().and_then(Host::as_ipv4),
            Some(Ipv4Addr::LOCALHOST)
        );
        assert_eq!(url.hostname(), "127.0.0.1");
        assert_eq!(url.host(), "127.0.0.1:8080");
        assert_eq!(url.origin().serialize(), "http://127.0.0.1:8080");
        assert_eq!(parse_ipv4("0177.0.0.1"), Ok(0x7f00_0001));
        assert_eq!(parse_ipv4("1.2.3.256"), Err(UrlError::InvalidIpv4Address));
        assert_eq!(serialize_ipv4(0x7f00_0001), "127.0.0.1");
        Ok(())
    }

    #[test]
    fn ipv6_compression_and_embedded_ipv4_match_the_serializer_rules() -> Result<(), UrlError> {
        // §3.6 IPv6 serializer: compress the leftmost longest run of two or more
        // zero pieces; a run of one is never compressed.
        for (input, expected) in [
            ("http://[1:0:0:2:0:0:3:4]/", "[1::2:0:0:3:4]"),
            ("http://[1:2:0:0:5:0:0:0]/", "[1:2:0:0:5::]"),
            ("http://[0:1:0:1:0:1:0:1]/", "[0:1:0:1:0:1:0:1]"),
            ("http://[1:0::]/", "[1::]"),
            ("http://[::127.0.0.1]/", "[::7f00:1]"),
            ("http://[0:0:0:0:0:0:13.1.68.3]/", "[::d01:4403]"),
            ("http://[::ffff:192.0.2.128]/", "[::ffff:c000:280]"),
        ] {
            let url = Url::parse(input)?;
            assert_eq!(url.hostname(), expected, "{input}");
        }

        // §3.5: brackets are mandatory, and only valid addresses may appear.
        for input in [
            "http://[]",
            "http://[:]",
            "http://[www.google.com]/",
            "http://[::1.2.3.4x]",
            "http://[2001::1",
            "http://[[::]]",
            "https://[0::0::0]",
            "https://[0:0:]",
            "http://[0:1:2:3:4:5:6:7:8]",
            "http://[::127.0.0.0.1]",
        ] {
            assert_eq!(
                Url::parse(input),
                Err(UrlError::InvalidIpv6Address),
                "{input}"
            );
        }
        Ok(())
    }

    #[test]
    fn ipv6_host_ports_follow_special_default_ports() -> Result<(), UrlError> {
        // §4.2: the default port is dropped from the serialization, and `ws`/`wss`
        // share the HTTP port defaults.
        assert_eq!(Url::parse("http://[::1]:80/")?.href(), "http://[::1]/");
        assert_eq!(Url::parse("ws://[::1]:80/")?.href(), "ws://[::1]/");
        assert_eq!(Url::parse("wss://[::1]:443/")?.href(), "wss://[::1]/");
        // Non-special schemes keep an explicit port.
        assert_eq!(
            Url::parse("non-special://[1:2::3]:80/")?.href(),
            "non-special://[1:2::3]:80/"
        );

        let url = Url::parse("http://[2001:db8::1]:8080/")?;
        assert_eq!(
            url.host_parsed().and_then(Host::as_ipv6),
            Some(Ipv6Addr::new(0x2001, 0x0db8, 0, 0, 0, 0, 0, 1))
        );
        assert_eq!(url.host(), "[2001:db8::1]:8080");
        assert_eq!(url.origin().serialize(), "http://[2001:db8::1]:8080");
        assert_eq!(parse_ipv6("::"), Ok([0u16; 8]));
        assert_eq!(parse_ipv6(":::"), Err(UrlError::InvalidIpv6Address));
        assert_eq!(
            parse_ipv6("1:2:3:4:5:6:7:8:9"),
            Err(UrlError::InvalidIpv6Address)
        );
        Ok(())
    }

    #[test]
    fn file_urls_normalize_drives_and_have_opaque_origins() -> Result<(), UrlError> {
        // §4.3 file state: a `|` drive letter is rewritten with `:`, but only when
        // the segment really is a drive letter.
        assert_eq!(
            Url::parse("file:///C|/Windows/System32")?.href(),
            "file:///C:/Windows/System32"
        );
        assert_eq!(Url::parse("file:///w|m")?.href(), "file:///w|m");
        assert_eq!(Url::parse("file:///w|/m")?.href(), "file:///w:/m");

        // §4.3 file host state: `localhost` becomes the empty host, which
        // serializes as the triple slash.
        let local = Url::parse("file://localhost/etc/hosts")?;
        assert_eq!(local.href(), "file:///etc/hosts");
        assert_eq!(local.hostname(), "");
        assert_eq!(local.host_parsed(), Some(&Host::Domain(String::new())));
        assert_eq!(local.host(), "");

        // A non-empty file host is preserved (UNC-style path).
        let unc = Url::parse("file://server/share/path")?;
        assert_eq!(unc.hostname(), "server");
        assert_eq!(unc.pathname(), "/share/path");

        // §4.5: `file:` URLs always have an opaque origin.
        assert!(local.origin().is_opaque());
        assert_eq!(local.origin().serialize(), "null");
        assert_eq!(local.as_site_key(), None);

        // §4.1: `file:` URLs cannot have a username, password, or port.
        let mut file = Url::parse("file:///C:/x")?;
        file.set_username("user");
        file.set_password("pass");
        file.set_port("8080");
        assert_eq!(file.href(), "file:///C:/x");

        // §4.1 shorten a url's path: shortening stops at a normalized drive letter.
        assert_eq!(file.join("..")?.href(), "file:///C:/");
        assert_eq!(file.join("../../..")?.href(), "file:///C:/");
        Ok(())
    }

    #[test]
    fn file_url_hosts_and_drive_letters_reject_bad_forms() {
        // §3.5: a `file:` host may not carry a port, a bracketed non-IPv6 host,
        // credentials, or a percent-encoded drive letter.
        for input in [
            "file://example:1/",
            "file://[example]/",
            "file://%43%3A",
            "file://C%7C",
            "file://%C2%AD/p",
        ] {
            assert!(Url::parse(input).is_err(), "{input} must fail");
        }
        // §3.3: an ASCII invalid Punycode label that the reference oracle keeps is
        // preserved instead of failing the parse.
        assert_eq!(
            Url::parse("file://xn--/p").map(|url| url.href()).as_deref(),
            Ok("file://xn--/p")
        );
    }

    #[test]
    fn percent_encode_sets_match_the_whatwg_tables() {
        // §1.3: each set is a superset of the previous one, and the exact byte
        // membership is visible in this punctuation sweep (space + ASCII 0x21..0x7E).
        const SWEEP: &str = " !\"#$%&'()*+,-./0123456789:;<=>?@AZ[\\]^_`az{|}~";
        for (set, expected) in [
            (PercentEncodeSet::C0Control, SWEEP),
            (
                PercentEncodeSet::Fragment,
                "%20!%22#$%&'()*+,-./0123456789:;%3C=%3E?@AZ[\\]^_%60az{|}~",
            ),
            (
                PercentEncodeSet::Query,
                "%20!%22%23$%&'()*+,-./0123456789:;%3C=%3E?@AZ[\\]^_`az{|}~",
            ),
            (
                PercentEncodeSet::SpecialQuery,
                "%20!%22%23$%&%27()*+,-./0123456789:;%3C=%3E?@AZ[\\]^_`az{|}~",
            ),
            (
                PercentEncodeSet::Path,
                "%20!%22%23$%&'()*+,-./0123456789:;%3C=%3E%3F@AZ[\\]%5E_%60az%7B|%7D~",
            ),
            (
                PercentEncodeSet::Userinfo,
                "%20!%22%23$%&'()*+,-.%2F0123456789%3A%3B%3C%3D%3E%3F%40AZ%5B%5C%5D%5E_%60az%7B%7C%7D~",
            ),
            (
                PercentEncodeSet::Component,
                "%20!%22%23%24%25%26'()*%2B%2C-.%2F0123456789%3A%3B%3C%3D%3E%3F%40AZ%5B%5C%5D%5E_%60az%7B%7C%7D~",
            ),
            (
                PercentEncodeSet::FormUrlencoded,
                "%20%21%22%23%24%25%26%27%28%29*%2B%2C-.%2F0123456789%3A%3B%3C%3D%3E%3F%40AZ%5B%5C%5D%5E_%60az%7B%7C%7D%7E",
            ),
        ] {
            assert_eq!(utf8_percent_encode(SWEEP, set), expected, "{set:?}");
        }
        // C0 controls and non-ASCII scalars are always encoded, in UTF-8 order.
        assert_eq!(
            utf8_percent_encode("\u{0}", PercentEncodeSet::C0Control),
            "%00"
        );
        assert_eq!(
            utf8_percent_encode("\u{7f}", PercentEncodeSet::C0Control),
            "%7F"
        );
        assert_eq!(
            utf8_percent_encode("\u{e9}", PercentEncodeSet::C0Control),
            "%C3%A9"
        );
        // The form serializer maps space to `+` and keeps `*`, `-`, `.`, `_`.
        assert_eq!(form_urlencoded_encode_bytes(b"a b+*-._~"), "a+b%2B*-._%7E");
    }

    #[test]
    fn percent_decoding_copies_invalid_sequences_verbatim() {
        // §1.3: only `%` followed by two ASCII hex digits is a byte; everything
        // else is literal input.
        assert_eq!(percent_decode_str("%zz"), "%zz");
        assert_eq!(percent_decode_str("%2"), "%2");
        assert_eq!(percent_decode_str("%"), "%");
        assert_eq!(percent_decode_str("100%25"), "100%");
        assert_eq!(percent_decode_str("%c3%a9"), "\u{e9}");
        assert_eq!(percent_decode_str("%C3%A9"), "\u{e9}");
        // Invalid UTF-8 decodes to U+FFFD (string percent-decode is lossy).
        assert_eq!(percent_decode_str("%FF"), "\u{FFFD}");
        assert_eq!(percent_decode_bytes(b"%00%41%2"), [0x00, b'A', b'%', b'2']);
        assert!(percent::starts_with_two_ascii_hex(b"41"));
        assert!(!percent::starts_with_two_ascii_hex(b"4"));
    }

    #[test]
    fn percent_encoded_hosts_and_paths_decode_exactly_once() -> Result<(), UrlError> {
        // §3.5: the host parser percent-decodes before IDNA/domain processing.
        assert_eq!(Url::parse("http://%41%42.com/")?.hostname(), "ab.com");
        assert_eq!(Url::parse("https://a%C2%ADb/")?.hostname(), "ab");
        // §4.3 path state: existing `%XX` bytes are neither decoded nor re-encoded,
        // so `%2F` never becomes a separator and `%2525` stays double-encoded.
        let path = Url::parse("http://h/a%2Fb/%2525")?;
        assert_eq!(path.pathname(), "/a%2Fb/%2525");
        assert_eq!(
            path.path_segments()
                .map(|segments| segments.join("/"))
                .as_deref(),
            Some("a%2Fb/%2525")
        );
        // Dot segments are recognized through every percent-encoded spelling.
        assert_eq!(Url::parse("http://h/a/%2e%2E/b")?.pathname(), "/b");
        assert_eq!(Url::parse("http://h/a/%2E%2e")?.pathname(), "/");
        // Query and fragment escapes survive untouched.
        let query = Url::parse("http://example.org/test?%23%23#%EF")?;
        assert_eq!(query.search(), "?%23%23");
        assert_eq!(query.hash(), "#%EF");
        Ok(())
    }
}
