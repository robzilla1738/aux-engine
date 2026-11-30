//! Web network security policies: CORS, ORB, CSP, SRI, COOP/COEP/CORP/DIP,
//! Mixed Content, HSTS, and Fetch Metadata.
//!
//! Each type implements the corresponding standards algorithm operating on
//! structured inputs; no shell or ambient state is consulted.
//!
//! Spec: Fetch §4 (CORS), ORB (chromium.github.io/orb spec), CSP 3, SRI,
//! HTML §7.2.3 (COOP), Fetch Metadata (SECURE/SECURE-CONTEXT annexes).

use std::collections::HashSet;
use std::fmt;

use aws_lc_rs::digest;

use crate::headers::Headers;

/// Origin tuple used for policy decisions (scheme, host, port).
/// Port is normalized: `None` means the scheme default.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SecurityOrigin {
    /// URL scheme, lowercase.
    pub scheme: String,
    /// Registered host or opaque host string, lowercase.
    pub host: String,
    /// Explicit port after scheme-default normalization.
    pub port: Option<u16>,
}

impl SecurityOrigin {
    /// Creates an origin, normalizing default ports for http/https/ws/wss.
    #[must_use]
    pub fn new(scheme: &str, host: &str, port: Option<u16>) -> Self {
        let scheme = scheme.to_ascii_lowercase();
        let default = match scheme.as_str() {
            "http" | "ws" => Some(80),
            "https" | "wss" => Some(443),
            _ => None,
        };
        let port = if port == default { None } else { port };
        Self {
            scheme,
            host: host.to_ascii_lowercase(),
            port,
        }
    }

    /// Serializes as `scheme://host[:port]`.
    /// Spec: HTML §7.5 (serializing an origin) for tuple origins.
    #[must_use]
    pub fn serialize(&self) -> String {
        match self.port {
            Some(port) => format!("{}://{}:{port}", self.scheme, self.host),
            None => format!("{}://{}", self.scheme, self.host),
        }
    }

    /// Whether two origins are same-origin (exact tuple equality).
    /// Spec: HTML §7.5 same origin.
    #[must_use]
    pub fn same_origin(&self, other: &Self) -> bool {
        self == other
    }

    /// Whether hosts are same-site using registrable-domain comparison supplied
    /// by the caller (eTLD+1 resolution lives in ae-url/PSL integration).
    /// Spec: HTML §7.5 same site (schemeful same-site).
    #[must_use]
    pub fn same_site(&self, other: &Self, self_registrable: &str, other_registrable: &str) -> bool {
        self.scheme == other.scheme
            && self_registrable == other_registrable
            && !self_registrable.is_empty()
    }

    /// Potentially trustworthy origin per Secure Contexts §3.2.
    #[must_use]
    pub fn potentially_trustworthy(&self) -> bool {
        self.scheme == "https"
            || self.scheme == "wss"
            || self.host == "localhost"
            || self.host.ends_with(".localhost")
            || self.host == "127.0.0.1"
            || self.host == "::1"
    }
}

// ---------------------------------------------------------------------------
// Mixed Content — MIX2
// ---------------------------------------------------------------------------

/// Mixed content blocking decision.
/// Spec: MIX2 §5 (blockable) and §4.2 (optionally-blockable upgrade).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MixedContentDecision {
    Allowed,
    Upgraded,
    Blocked,
}

/// Blockable categories per MIX2.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MixedContentKind {
    /// Optionally-blockable content: images, audio, video.
    OptionallyBlockableMedia,
    /// All other subresource types are blockable.
    Blockable,
}

/// Evaluates mixed content for a subresource request.
///
/// Spec: MIX2 §4.3 — should fetching be blocked as mixed content.
#[must_use]
pub fn mixed_content_decision(
    origin_is_secure: bool,
    request_url_is_secure: bool,
    kind: MixedContentKind,
) -> MixedContentDecision {
    if !origin_is_secure || request_url_is_secure {
        MixedContentDecision::Allowed
    } else {
        match kind {
            MixedContentKind::Blockable => MixedContentDecision::Blocked,
            MixedContentKind::OptionallyBlockableMedia => MixedContentDecision::Upgraded,
        }
    }
}

// ---------------------------------------------------------------------------
// HSTS — RFC 6797
// ---------------------------------------------------------------------------

/// One HSTS entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HstsEntry {
    /// Host the policy applies to.
    pub host: String,
    /// Whether subdomains are included.
    pub include_subdomains: bool,
    /// Expiration as seconds since Unix epoch.
    pub expires_unix: u64,
}

/// In-memory partitioned HSTS host cache.
/// Spec: RFC 6797 §8.1 — UA host cache semantics.
#[derive(Debug, Default)]
pub struct HstsStore {
    entries: Vec<HstsEntry>,
}

/// Parse errors for HSTS headers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HstsError;

impl fmt::Display for HstsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid Strict-Transport-Security header")
    }
}
impl std::error::Error for HstsError {}

impl HstsStore {
    /// Parses `Strict-Transport-Security` per RFC 6797 §6.1 and records it.
    ///
    /// # Errors
    /// Returns [`HstsError`] if `max-age` is missing or malformed.
    pub fn process_header(
        &mut self,
        host: &str,
        value: &str,
        now_unix: u64,
    ) -> Result<(), HstsError> {
        let mut max_age: Option<u64> = None;
        let mut include_subdomains = false;
        for directive in value.split(';') {
            let directive = directive.trim();
            if let Some(v) = directive.to_ascii_lowercase().strip_prefix("max-age") {
                let v = v.trim_start_matches(['=', ' ', '\t']);
                max_age = Some(v.parse().map_err(|_| HstsError)?);
            } else if directive.eq_ignore_ascii_case("includesubdomains") {
                include_subdomains = true;
            }
        }
        let max_age = max_age.ok_or(HstsError)?;
        let host = host.to_ascii_lowercase();
        self.entries.retain(|e| e.host != host);
        if max_age > 0 {
            self.entries.push(HstsEntry {
                host,
                include_subdomains,
                expires_unix: now_unix.saturating_add(max_age),
            });
        }
        Ok(())
    }

    /// Whether HSTS requires HTTP→HTTPS upgrade for `host` at `now_unix`.
    /// Spec: RFC 6797 §8.3 — known HSTS host matching incl. superdomain rules.
    #[must_use]
    pub fn is_hsts_host(&self, host: &str, now_unix: u64) -> bool {
        let host = host.to_ascii_lowercase();
        self.entries.iter().any(|e| {
            e.expires_unix > now_unix
                && (e.host == host
                    || (e.include_subdomains && host.ends_with(&format!(".{}", e.host))))
        })
    }

    /// Rewrites an `http://` URL to `https://` when HSTS applies; caller passes the URL string.
    /// Spec: RFC 6797 §8.3 — case-insensitive scheme, handles userinfo, drops explicit port 80.
    #[must_use]
    pub fn upgrade_url(&self, url: &str, now_unix: u64) -> Option<String> {
        let prefix = url.get(..7)?;
        if !prefix.eq_ignore_ascii_case("http://") {
            return None;
        }
        let rest = url.get(7..)?;
        let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let authority = rest.get(..authority_end).unwrap_or_default();
        let suffix = rest.get(authority_end..).unwrap_or_default();
        let (userinfo_with_at, host_port) = match authority.rsplit_once('@') {
            Some((u, hp)) => (format!("{u}@"), hp),
            None => (String::new(), authority),
        };
        let (host, port) = if host_port.starts_with('[') {
            let close = host_port.find(']')?;
            let h = host_port.get(..=close)?;
            let after = host_port.get(close + 1..).unwrap_or_default();
            (h, after.strip_prefix(':'))
        } else {
            match host_port.rsplit_once(':') {
                Some((h, p)) => (h, Some(p)),
                None => (host_port, None),
            }
        };
        if self.is_hsts_host(host, now_unix) {
            let port_part = match port {
                None | Some("80") => String::new(),
                Some(p) => format!(":{p}"),
            };
            Some(format!(
                "https://{userinfo_with_at}{host}{port_part}{suffix}"
            ))
        } else {
            None
        }
    }
}

// ---------------------------------------------------------------------------
// CORS — Fetch §4
// ---------------------------------------------------------------------------

/// Result of a CORS check for a response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CorsDecision {
    /// Response may be exposed to the caller.
    Allowed,
    /// Response must be filtered as opaque (no-cors mode).
    Opaque,
    /// Network error must be returned.
    Denied,
}

/// CORS request mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CorsMode {
    SameOrigin,
    Cors,
    NoCors,
}

/// Implements the CORS check for a basic (non-preflight) response.
///
/// Spec: Fetch §4.9 — CORS check: ACAO `*` or exact serialized origin match;
/// credentials mode requires explicit origin (never `*` with credentials).
#[must_use]
pub fn cors_response_check(
    mode: CorsMode,
    request_origin: &SecurityOrigin,
    response_headers: &Headers,
    with_credentials: bool,
) -> CorsDecision {
    match mode {
        CorsMode::SameOrigin => CorsDecision::Denied,
        CorsMode::NoCors => CorsDecision::Opaque,
        CorsMode::Cors => {
            // Fetch §4.9 CORS check: there MUST be exactly one
            // `Access-Control-Allow-Origin` header, never multiple headers or
            // comma-separated origin lists.
            let acao_values = response_headers.get_all("access-control-allow-origin");
            if acao_values.len() != 1 {
                return CorsDecision::Denied;
            }
            let value = acao_values
                .first()
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .trim();
            if value.is_empty() || value.contains(',') {
                return CorsDecision::Denied;
            }
            if value == "*" && !with_credentials {
                return CorsDecision::Allowed;
            }
            if value == request_origin.serialize() {
                if with_credentials {
                    let acac = response_headers.get_all("access-control-allow-credentials");
                    if acac.len() == 1
                        && acac
                            .first()
                            .and_then(|v| v.as_str())
                            .is_some_and(|v| v.trim() == "true")
                    {
                        CorsDecision::Allowed
                    } else {
                        CorsDecision::Denied
                    }
                } else {
                    CorsDecision::Allowed
                }
            } else {
                CorsDecision::Denied
            }
        }
    }
}

/// Whether a method requires a CORS preflight (not a CORS-safelisted method).
/// Spec: Fetch §5.2 — safelist: GET, HEAD, POST.
#[must_use]
pub fn method_requires_preflight(method: &str) -> bool {
    !matches!(
        method.to_ascii_uppercase().as_str(),
        "GET" | "HEAD" | "POST"
    )
}

/// Whether a header name/value is CORS-safelisted for requests.
/// Spec: Fetch §5.1 — safelisted request-headers with value constraints.
#[must_use]
pub fn is_cors_safelisted_header(name: &str, value: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    match lower.as_str() {
        "accept" | "accept-language" | "content-language" => {
            value.bytes().all(|b| matches!(b, 0x20..=0x7E) && b != 0x7F)
        }
        "content-type" => {
            let mime = value
                .split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            matches!(
                mime.as_str(),
                "application/x-www-form-urlencoded" | "multipart/form-data" | "text/plain"
            )
        }
        "range" => value.starts_with("bytes=") && !value[6..].contains(','),
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Fetch Metadata — wd/github fetch-metadata
// ---------------------------------------------------------------------------

/// Parsed Fetch Metadata request headers.
/// Spec: Fetch Metadata §3 — Sec-Fetch-* headers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FetchMetadata {
    /// `Sec-Fetch-Site` value.
    pub site: FetchSite,
    /// `Sec-Fetch-Mode` value.
    pub mode: FetchMode,
    /// `Sec-Fetch-Dest` destination token.
    pub dest: FetchDest,
    /// Whether `Sec-Fetch-User: ?1` was present.
    pub user_activation: bool,
}

/// `Sec-Fetch-Site` tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchSite {
    CrossSite,
    SameOrigin,
    SameSite,
    None,
}

/// `Sec-Fetch-Mode` tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchMode {
    Navigate,
    Cors,
    NoCors,
    SameOrigin,
    Websocket,
}

/// `Sec-Fetch-Dest` tokens (subset needed for policy decisions).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchDest {
    Document,
    Iframe,
    Empty,
    Image,
    Script,
    Style,
    Other,
}

/// Computes `Sec-Fetch-Site` for a request.
///
/// Spec: Fetch Metadata §4.1 — direct user interaction yields `none`.
#[must_use]
pub fn compute_fetch_site(
    initiator: Option<&SecurityOrigin>,
    target: &SecurityOrigin,
    initiator_site: &str,
    target_site: &str,
) -> FetchSite {
    match initiator {
        None => FetchSite::None,
        Some(origin) if origin.same_origin(target) => FetchSite::SameOrigin,
        Some(origin) if origin.same_site(target, initiator_site, target_site) => {
            FetchSite::SameSite
        }
        _ => FetchSite::CrossSite,
    }
}

/// A resource-isolation policy decision, e.g. blocking cross-site non-navigational
/// loads without explicit opt-in. Mirrors the Fetch Metadata deployment guidance.
#[must_use]
pub fn fetch_metadata_allows(metadata: &FetchMetadata) -> bool {
    match metadata.site {
        FetchSite::SameOrigin | FetchSite::SameSite | FetchSite::None => true,
        FetchSite::CrossSite => {
            matches!(metadata.mode, FetchMode::Navigate) && metadata.dest == FetchDest::Document
        }
    }
}

// ---------------------------------------------------------------------------
// COOP / COEP / CORP / DIP — HTML + Fetch
// ---------------------------------------------------------------------------

/// Cross-Origin-Opener-Policy values. Spec: HTML §7.2.3.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Coop {
    UnsafeNone,
    SameOriginAllowPopups,
    SameOrigin,
}

/// Parses a `Cross-Origin-Opener-Policy` header value.
#[must_use]
pub fn parse_coop(value: &str) -> Coop {
    match value.trim().to_ascii_lowercase().as_str() {
        "same-origin" => Coop::SameOrigin,
        "same-origin-allow-popups" => Coop::SameOriginAllowPopups,
        _ => Coop::UnsafeNone,
    }
}

/// Cross-Origin-Embedder-Policy values. Spec: HTML §7.2.3.2.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Coep {
    UnsafeNone,
    RequireCorp,
    Credentialless,
}

/// Parses a `Cross-Origin-Embedder-Policy` header value.
#[must_use]
pub fn parse_coep(value: &str) -> Coep {
    match value.trim().to_ascii_lowercase().as_str() {
        "require-corp" => Coep::RequireCorp,
        "credentialless" => Coep::Credentialless,
        _ => Coep::UnsafeNone,
    }
}

/// Cross-Origin-Resource-Policy values. Spec: Fetch §4.8.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Corp {
    SameSite,
    SameOrigin,
    CrossOrigin,
}

/// Parses `Cross-Origin-Resource-Policy`.
#[must_use]
pub fn parse_corp(value: &str) -> Option<Corp> {
    match value.trim().to_ascii_lowercase().as_str() {
        "same-site" => Some(Corp::SameSite),
        "same-origin" => Some(Corp::SameOrigin),
        "cross-origin" => Some(Corp::CrossOrigin),
        _ => None,
    }
}

/// CORP check: whether a response may be embedded given COEP `require-corp`.
///
/// Spec: Fetch §4.8 — cross-origin resource policy check.
#[must_use]
pub fn corp_allows(corp: Option<Corp>, initiator_site_match: SiteRelation) -> bool {
    match corp {
        None | Some(Corp::CrossOrigin) => true,
        Some(Corp::SameSite) => !matches!(initiator_site_match, SiteRelation::CrossSite),
        Some(Corp::SameOrigin) => matches!(initiator_site_match, SiteRelation::SameOrigin),
    }
}

/// Relationship between initiator and target for CORP/DIP decisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SiteRelation {
    SameOrigin,
    SameSite,
    CrossSite,
}

/// Document-Isolation-Policy values. Spec: DIP draft §3.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dip {
    None,
    IsolateAndCredentialless,
    IsolateAndRequireCorp,
}

/// Parses `Document-Isolation-Policy`.
#[must_use]
pub fn parse_dip(value: &str) -> Dip {
    match value.trim().to_ascii_lowercase().as_str() {
        "isolate-and-credentialless" => Dip::IsolateAndCredentialless,
        "isolate-and-require-corp" => Dip::IsolateAndRequireCorp,
        _ => Dip::None,
    }
}

// ---------------------------------------------------------------------------
// SRI — W3C SRI
// ---------------------------------------------------------------------------

/// One parsed integrity token: algorithm + base64 digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntegrityToken {
    /// Hash algorithm (`sha256`/`sha384`/`sha512`).
    pub algorithm: String,
    /// Base64-encoded expected digest.
    pub digest_base64: String,
}

/// Parses an `integrity` attribute/metadata string.
/// Spec: SRI §3.3.3 — parse metadata (whitespace-separated tokens, options ignored).
#[must_use]
pub fn parse_integrity_metadata(metadata: &str) -> Vec<IntegrityToken> {
    metadata
        .split_whitespace()
        .filter_map(|token| {
            let (alg, rest) = token.split_once('-')?;
            if matches!(alg, "sha256" | "sha384" | "sha512") {
                Some(IntegrityToken {
                    algorithm: alg.to_owned(),
                    digest_base64: rest.split('?').next().unwrap_or_default().to_owned(),
                })
            } else {
                None
            }
        })
        .collect()
}

const BASE64_ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64_encode(data: &[u8]) -> String {
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(char::from(
            BASE64_ALPHABET[usize::try_from((n >> 18) & 63).unwrap_or(0)],
        ));
        out.push(char::from(
            BASE64_ALPHABET[usize::try_from((n >> 12) & 63).unwrap_or(0)],
        ));
        out.push(if chunk.len() > 1 {
            char::from(BASE64_ALPHABET[usize::try_from((n >> 6) & 63).unwrap_or(0)])
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            char::from(BASE64_ALPHABET[usize::try_from(n & 63).unwrap_or(0)])
        } else {
            '='
        });
    }
    out
}

/// Verifies content against parsed integrity metadata using strongest-algorithm
/// matching. Spec: SRI §3.3.5 — "Does resource match metadataList?"
#[must_use]
pub fn sri_matches(metadata: &[IntegrityToken], body: &[u8]) -> bool {
    if metadata.is_empty() {
        return true;
    }
    // Strongest algorithm first per spec prioritization sha512 > sha384 > sha256.
    for alg in ["sha512", "sha384", "sha256"] {
        let matching: Vec<&IntegrityToken> =
            metadata.iter().filter(|t| t.algorithm == alg).collect();
        if matching.is_empty() {
            continue;
        }
        let algorithm = match alg {
            "sha512" => &digest::SHA512,
            "sha384" => &digest::SHA384,
            _ => &digest::SHA256,
        };
        let actual = base64_encode(digest::digest(algorithm, body).as_ref());
        return matching.iter().any(|t| t.digest_base64 == actual);
    }
    false
}

// ---------------------------------------------------------------------------
// CSP — Content Security Policy Level 3
// ---------------------------------------------------------------------------

/// A parsed CSP source list for one directive.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CspSourceList {
    /// Whether `'none'` was specified.
    pub none: bool,
    /// Whether `'self'` was specified.
    pub self_: bool,
    /// Whether `'unsafe-inline'` was specified.
    pub unsafe_inline: bool,
    /// Whether `'unsafe-eval'` was specified.
    pub unsafe_eval: bool,
    /// Scheme sources like `https:`.
    pub schemes: HashSet<String>,
    /// Structured host sources preserving wildcard/port/path identity.
    /// (The previous flat-string form silently discarded `*.` wildcards,
    /// inverting exact/wildcard semantics.)
    pub hosts: Vec<CspHostSource>,
    /// Nonce sources `'nonce-...'`.
    pub nonces: HashSet<String>,
    /// Hash sources `'sha256-...'` etc.
    pub hashes: HashSet<String>,
}

/// One structured host-source: `[scheme://]host[:port][/path]` with wildcard
/// identity preserved. Spec: CSP3 §4.2 host-source grammar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CspHostSource {
    /// Optional explicit scheme (lowercase), e.g. `https` in `https://example.com`.
    pub scheme: Option<String>,
    /// Host without any `*.` wildcard prefix, lowercase.
    pub host: String,
    /// Whether the host part began with `*.`.
    pub wildcard: bool,
    /// Whether the host part is exactly `*` (matches any host).
    pub any_host: bool,
    /// Optional explicit port; `None` means unspecified (default-port matching).
    pub port: Option<u16>,
    /// Whether the port part was the wildcard `*`.
    pub any_port: bool,
    /// Path part (empty when unspecified, which matches everything).
    pub path: String,
}

/// CSP3 §6.7.2.9 scheme-part matching: asymmetric with secure-upgrade tolerance —
/// `http` matches `https`, `ws` matches `wss`/`http`/`https`, `wss` matches `https`.
#[must_use]
pub fn csp_scheme_matches(source_scheme: &str, url_scheme: &str) -> bool {
    let a = source_scheme.to_ascii_lowercase();
    let b = url_scheme.to_ascii_lowercase();
    a == b
        || (a == "http" && b == "https")
        || (a == "ws" && matches!(b.as_str(), "wss" | "http" | "https"))
        || (a == "wss" && b == "https")
}

/// CSP3 §6.7.2.10 host-part matching. `*.example.com` matches subdomains at any
/// depth but NOT the bare apex (the suffix includes the leading dot).
#[must_use]
pub fn csp_host_matches(pattern: &CspHostSource, host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    if pattern.any_host {
        return true;
    }
    if pattern.wildcard {
        let remaining = format!(".{}", pattern.host);
        return host.ends_with(&remaining);
    }
    pattern.host.eq_ignore_ascii_case(&host)
}

fn default_port(scheme: &str) -> Option<u16> {
    match scheme {
        "http" | "ws" => Some(80),
        "https" | "wss" => Some(443),
        _ => None,
    }
}

/// CSP3 §6.7.2.11 port-part matching: explicit ports compare numerically with
/// default-port normalization when the URL omits its port; unspecified source
/// ports match only URLs on default/implicit ports.
#[must_use]
pub fn csp_port_matches(source: &CspHostSource, url_scheme: &str, url_port: Option<u16>) -> bool {
    if source.any_port {
        return true;
    }
    match source.port {
        Some(port) => {
            let effective = url_port.or_else(|| default_port(url_scheme));
            effective == Some(port)
        }
        None => {
            // Unspecified source port matches only URLs at their scheme default
            // (including implicitly-defaulted ones).
            url_port.is_none() || url_port == default_port(url_scheme)
        }
    }
}

/// CSP3 §6.7.2.12 path-part matching: percent-decoded segment comparison; a
/// trailing-slash source path is a prefix match, otherwise exact segment count.
#[must_use]
pub fn csp_path_matches(source_path: &str, url_path: &str) -> bool {
    if source_path.is_empty() {
        return true;
    }
    if source_path == "/" && url_path.is_empty() {
        return true;
    }
    let exact = !source_path.ends_with('/');
    let mut pieces_a: Vec<&str> = source_path.split('/').collect();
    let pieces_b: Vec<&str> = url_path.split('/').collect();
    if pieces_a.len() > pieces_b.len() {
        return false;
    }
    if exact && pieces_a.len() != pieces_b.len() {
        return false;
    }
    if !exact {
        // Trailing slash makes the final piece the empty string; drop it.
        pieces_a.pop();
    }
    fn percent_decode(piece: &str) -> Vec<u8> {
        let bytes = piece.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0usize;
        while i < bytes.len() {
            if bytes.get(i) == Some(&b'%') && i.saturating_add(2) < bytes.len() {
                let hex = |b: u8| -> Option<u8> {
                    match b {
                        b'0'..=b'9' => Some(b - b'0'),
                        b'a'..=b'f' => Some(b - b'a' + 10),
                        b'A'..=b'F' => Some(b - b'A' + 10),
                        _ => None,
                    }
                };
                if let (Some(hi), Some(lo)) = (
                    bytes.get(i + 1).copied().and_then(hex),
                    bytes.get(i + 2).copied().and_then(hex),
                ) {
                    out.push(hi.saturating_mul(16).saturating_add(lo));
                    i += 3;
                    continue;
                }
            }
            out.push(bytes.get(i).copied().unwrap_or_default());
            i += 1;
        }
        out
    }
    pieces_a
        .iter()
        .zip(pieces_b.iter())
        .all(|(a, b)| percent_decode(a) == percent_decode(b))
}

/// Parses one directive value into a source list.
/// Spec: CSP3 §4.2 — source list grammar.
#[must_use]
pub fn parse_csp_source_list(value: &str) -> CspSourceList {
    let mut list = CspSourceList::default();
    for token in value.split_whitespace() {
        let lower = token.to_ascii_lowercase();
        match lower.as_str() {
            "'none'" => list.none = true,
            "'self'" => list.self_ = true,
            "'unsafe-inline'" => list.unsafe_inline = true,
            "'unsafe-eval'" => list.unsafe_eval = true,
            _ => {
                if let Some(nonce) = token
                    .strip_prefix("'nonce-")
                    .and_then(|n| n.strip_suffix('\''))
                {
                    list.nonces.insert(nonce.to_owned());
                } else if token.starts_with("'sha") && token.ends_with('\'') {
                    list.hashes.insert(token.trim_matches('\'').to_owned());
                } else if let Some(scheme) = lower.strip_suffix(':')
                    && !scheme.is_empty()
                    && scheme.as_bytes()[0].is_ascii_alphabetic()
                    && scheme
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
                {
                    list.schemes.insert(scheme.to_owned());
                } else {
                    // host-source grammar: [scheme-part "://"] host-part [":" port-part] [path-part]
                    // CSP3 §6.7.2.12: paths compare CASE-SENSITIVELY, while schemes
                    // and hosts are case-insensitive — so only the part before the
                    // first `/` may be lowercased.
                    let original = token;
                    let (scheme_part, rest_original) = match original.split_once("://") {
                        Some((sch, remainder)) => {
                            (Some(sch.to_ascii_lowercase()), remainder.to_owned())
                        }
                        None => (None, original.to_owned()),
                    };
                    let (hostport_original, path) = match rest_original.split_once('/') {
                        Some((hp, p)) => (hp.to_owned(), format!("/{p}")),
                        None => (rest_original.clone(), String::new()),
                    };
                    let hostport = hostport_original.to_ascii_lowercase();
                    // Handle bracketed IPv6 literals `[::1]` and `[::1]:8080`
                    // before splitting `:port` so portless IPv6 addresses are
                    // not split on internal colons.
                    let (hostpart, portpart) = if hostport.starts_with('[') {
                        let Some(close) = hostport.find(']') else {
                            continue;
                        };
                        let ipv6_host = hostport.get(..=close).unwrap_or_default().to_owned();
                        let after = hostport.get(close + 1..).unwrap_or_default();
                        if after.is_empty() {
                            (ipv6_host, None)
                        } else if let Some(pp) = after.strip_prefix(':') {
                            (ipv6_host, Some(pp.to_owned()))
                        } else {
                            continue;
                        }
                    } else {
                        match hostport.rsplit_once(':') {
                            Some((h, pp)) => (h.to_owned(), Some(pp.to_owned())),
                            None => (hostport.clone(), None),
                        }
                    };
                    let any_host = hostpart == "*";
                    // CSP3 §4.2: strip at most ONE leading `*.` and reject any
                    // remaining `*` in host labels (e.g. `*.*.example.com`).
                    let (wildcard, host) = if any_host {
                        (false, String::new())
                    } else if let Some(stripped) = hostpart.strip_prefix("*.") {
                        if stripped.is_empty()
                            || stripped.contains('*')
                            || stripped.starts_with('.')
                        {
                            continue;
                        }
                        (true, stripped.to_owned())
                    } else {
                        if hostpart.is_empty() || hostpart.contains('*') {
                            continue;
                        }
                        (false, hostpart.clone())
                    };
                    // CSP3: a port that does not fit the numeric port range can
                    // never match any real URL — but it must NOT degrade into an
                    // absent port (which would match default-port URLs). Such a
                    // source expression is invalid and dropped entirely.
                    let invalid_port = matches!(
                        portpart.as_deref(),
                        Some(digits) if digits != "*" && digits.parse::<u16>().is_err()
                    );
                    if !invalid_port {
                        let (port, any_port) = match portpart.as_deref() {
                            Some("*") => (None, true),
                            Some(digits) => (digits.parse::<u16>().ok(), false),
                            None => (None, false),
                        };
                        list.hosts.push(CspHostSource {
                            scheme: scheme_part,
                            host,
                            wildcard,
                            any_host,
                            port,
                            any_port,
                            path,
                        });
                    }
                }
            }
        }
    }
    list
}

/// A parsed Content-Security-Policy with per-directive source lists.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContentSecurityPolicy {
    /// Directive name → source list.
    pub directives: std::collections::BTreeMap<String, CspSourceList>,
    /// `upgrade-insecure-requests` present.
    pub upgrade_insecure_requests: bool,
    /// `block-all-mixed-content` present.
    pub block_all_mixed_content: bool,
}

/// Parses a `Content-Security-Policy` header.
/// Spec: CSP3 §4.1 — serialized policy grammar, first occurrence of a directive wins.
#[must_use]
pub fn parse_csp(header: &str) -> ContentSecurityPolicy {
    let mut policy = ContentSecurityPolicy::default();
    for directive in header.split(';') {
        let directive = directive.trim();
        if directive.is_empty() {
            continue;
        }
        let mut parts = directive.splitn(2, char::is_whitespace);
        let name = parts.next().unwrap_or_default().to_ascii_lowercase();
        let value = parts.next().unwrap_or_default().trim();
        match name.as_str() {
            "upgrade-insecure-requests" => policy.upgrade_insecure_requests = true,
            "block-all-mixed-content" => policy.block_all_mixed_content = true,
            _ => {
                policy
                    .directives
                    .entry(name)
                    .or_insert_with(|| parse_csp_source_list(value));
            }
        }
    }
    policy
}

/// Whether a URL is allowed by a source list for a protected resource.
///
/// Spec: CSP3 §6.7.2.8 — does url match source list. Scheme matching follows
/// §6.7.2.9 (secure upgrades tolerated), host §6.7.2.10 (wildcards exclude the
/// apex), port §6.7.2.11, path §6.7.2.12 (percent-decoded segments).
#[must_use]
pub fn csp_source_allows(
    list: &CspSourceList,
    origin: &SecurityOrigin,
    target: &SecurityOrigin,
    target_path: &str,
) -> bool {
    if list.none {
        return false;
    }
    if list.self_ && origin.same_origin(target) {
        return true;
    }
    if list
        .schemes
        .iter()
        .any(|scheme| csp_scheme_matches(scheme, &target.scheme))
    {
        return true;
    }
    list.hosts.iter().any(|source| {
        // CSP3 §6.7.2.9: when the source expression has no scheme-part, the
        // protected resource's origin scheme is used instead — a schemeless
        // `example.com` on an https page does NOT authorize `http://example.com`,
        // and `*` does not authorize custom schemes. Previously an absent source
        // scheme matched everything unconditionally.
        let scheme_ok = match source.scheme.as_deref() {
            Some(scheme) => csp_scheme_matches(scheme, &target.scheme),
            None => csp_scheme_matches(&origin.scheme, &target.scheme),
        };
        scheme_ok
            && csp_host_matches(source, &target.host)
            && csp_port_matches(source, &target.scheme, target.port)
            && csp_path_matches(&source.path, target_path)
    })
}

/// Effective directive resolution with `default-src` fallback.
/// Spec: CSP3 §6.6.1 — fallback chain for fetch directives.
#[must_use]
pub fn csp_directive_for<'a>(
    policy: &'a ContentSecurityPolicy,
    directive: &str,
) -> Option<&'a CspSourceList> {
    policy
        .directives
        .get(directive)
        .or_else(|| policy.directives.get("default-src"))
}

// ---------------------------------------------------------------------------
// ORB/CORB — opaque response blocking heuristics
// ---------------------------------------------------------------------------

/// Whether a no-cors cross-origin response must be blocked as a sensitive
/// document incorrectly labeled or sniffed.
///
/// Spec: ORB §4 — block JSON/HTML/XML `nosniff` responses and confirmed
/// JSON signatures delivered to media/image destinations.
#[must_use]
pub fn orb_blocks(
    content_type: Option<&str>,
    nosniff: bool,
    body_prefix: &[u8],
    status_ok: bool,
) -> bool {
    if !status_ok {
        return false;
    }
    let mime = content_type.map(|ct| {
        ct.split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
    });
    let mime_sensitive = mime.as_deref().is_some_and(|m| {
        matches!(
            m,
            "text/html"
                | "application/xhtml+xml"
                | "text/xml"
                | "application/xml"
                | "application/json"
                | "text/json"
        ) || m.ends_with("+json")
            || m.ends_with("+xml")
    });
    if mime_sensitive && (nosniff || content_type.is_none()) {
        return true;
    }
    // Sniffing fallback: JSON object/array prefix when unlabeled.
    if content_type.is_none() {
        let trimmed: Vec<u8> = body_prefix
            .iter()
            .copied()
            .filter(|b| !b" \t\r\n".contains(b))
            .take(1)
            .collect();
        return trimmed.first().is_some_and(|b| matches!(b, b'{' | b'['));
    }
    mime_sensitive && nosniff
}

#[cfg(test)]
mod tests {
    use super::*;

    fn origin(scheme: &str, host: &str) -> SecurityOrigin {
        SecurityOrigin::new(scheme, host, None)
    }

    #[test]
    fn origin_normalizes_default_port_and_serializes() {
        assert_eq!(
            SecurityOrigin::new("https", "EXAMPLE.com", Some(443)).serialize(),
            "https://example.com"
        );
        assert_eq!(
            SecurityOrigin::new("http", "example.com", Some(8080)).serialize(),
            "http://example.com:8080"
        );
    }

    #[test]
    fn hsts_round_trip_and_upgrade() -> Result<(), HstsError> {
        let mut store = HstsStore::default();
        store.process_header("example.com", "max-age=31536000; includeSubDomains", 1000)?;
        assert!(store.is_hsts_host("example.com", 2000));
        assert!(store.is_hsts_host("www.example.com", 2000));
        assert!(!store.is_hsts_host("example.com", 2000 + 31_536_000));
        assert_eq!(
            store.upgrade_url("http://example.com/x", 2000).as_deref(),
            Some("https://example.com/x")
        );
        Ok(())
    }

    #[test]
    fn cors_basic_and_credentials() {
        let mut headers = Headers::new();
        drop(headers.append_str("access-control-allow-origin", "https://a.example"));
        let org = origin("https", "a.example");
        assert_eq!(
            cors_response_check(CorsMode::Cors, &org, &headers, false),
            CorsDecision::Allowed
        );
        assert_eq!(
            cors_response_check(CorsMode::Cors, &org, &headers, true),
            CorsDecision::Denied
        );
        drop(headers.append_str("access-control-allow-credentials", "true"));
        assert_eq!(
            cors_response_check(CorsMode::Cors, &org, &headers, true),
            CorsDecision::Allowed
        );
        let mut star = Headers::new();
        drop(star.append_str("access-control-allow-origin", "*"));
        assert_eq!(
            cors_response_check(CorsMode::Cors, &org, &star, false),
            CorsDecision::Allowed
        );
        assert_eq!(
            cors_response_check(CorsMode::Cors, &org, &star, true),
            CorsDecision::Denied
        );
    }

    #[test]
    fn sri_verifies_sha256() {
        // echo -n "" | sha256sum = known constant
        let meta = parse_integrity_metadata("sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=");
        assert!(sri_matches(&meta, b""));
        assert!(!sri_matches(&meta, b"x"));
        assert!(sri_matches(&[], b"anything"));
    }

    #[test]
    fn csp_parsing_and_matching() {
        let policy = parse_csp(
            "default-src 'self'; script-src 'self' https://cdn.example; upgrade-insecure-requests",
        );
        assert!(policy.upgrade_insecure_requests);
        let protected = origin("https", "site.example");
        let target = origin("https", "cdn.example");
        let script = csp_directive_for(&policy, "script-src")
            .cloned()
            .unwrap_or_default();
        assert!(csp_source_allows(&script, &protected, &target, "/"));
        let img = csp_directive_for(&policy, "img-src")
            .cloned()
            .unwrap_or_default();
        assert!(csp_source_allows(&img, &protected, &protected, "/"));
        assert!(!csp_source_allows(&img, &protected, &target, "/"));
    }

    #[test]
    fn fetch_metadata_policy() {
        let md = FetchMetadata {
            site: FetchSite::CrossSite,
            mode: FetchMode::Navigate,
            dest: FetchDest::Document,
            user_activation: true,
        };
        assert!(fetch_metadata_allows(&md));
        let sub = FetchMetadata {
            site: FetchSite::CrossSite,
            mode: FetchMode::NoCors,
            dest: FetchDest::Image,
            user_activation: false,
        };
        assert!(!fetch_metadata_allows(&sub));
    }

    #[test]
    fn mixed_content_rules() {
        assert_eq!(
            mixed_content_decision(true, false, MixedContentKind::Blockable),
            MixedContentDecision::Blocked
        );
        assert_eq!(
            mixed_content_decision(true, false, MixedContentKind::OptionallyBlockableMedia),
            MixedContentDecision::Upgraded
        );
        assert_eq!(
            mixed_content_decision(false, false, MixedContentKind::Blockable),
            MixedContentDecision::Allowed
        );
    }

    #[test]
    fn orb_blocks_sniffed_json() {
        assert!(orb_blocks(Some("application/json"), true, b"{}", true));
        assert!(orb_blocks(None, false, b"  {\"a\":1}", true));
        assert!(!orb_blocks(Some("image/png"), false, b"\x89PNG", true));
    }

    #[test]
    fn csp_wildcard_and_exact_host_semantics() {
        // CSP3 §6.7.2.10: *.example.com matches subdomains at any depth but NOT
        // the bare apex — the wildcard suffix includes the leading dot.
        let list = parse_csp_source_list("*.example.com");
        let apex = SecurityOrigin::new("https", "example.com", None);
        let sub = SecurityOrigin::new("https", "www.example.com", None);
        let deep = SecurityOrigin::new("https", "a.b.example.com", None);
        let evil = SecurityOrigin::new("https", "notexample.com", None);
        let protected = SecurityOrigin::new("https", "app.example.com", None);
        assert!(
            !csp_source_allows(&list, &protected, &apex, "/"),
            "wildcard must not match apex"
        );
        assert!(csp_source_allows(&list, &protected, &sub, "/"));
        assert!(
            csp_source_allows(&list, &protected, &deep, "/"),
            "nested subdomains match"
        );
        assert!(
            !csp_source_allows(&list, &protected, &evil, "/"),
            "dot boundary prevents suffix attacks"
        );

        // Exact hosts match exactly — no implicit subdomain amplification.
        let exact = parse_csp_source_list("example.com");
        assert!(csp_source_allows(&exact, &protected, &apex, "/"));
        assert!(
            !csp_source_allows(&exact, &protected, &sub, "/"),
            "exact host must not subdomain-match"
        );

        // Case-insensitive per spec.
        let upper_list = parse_csp_source_list("EXAMPLE.com");
        assert!(csp_source_allows(&upper_list, &protected, &apex, "/"));
    }

    #[test]
    fn csp_scheme_port_path_matching() {
        let protected = SecurityOrigin::new("https", "app.example.com", None);
        // CSP3 §6.7.2.9: http source matches https URL (secure upgrade) but NOT reverse.
        let http_src = parse_csp_source_list("http://example.com");
        let https_target = SecurityOrigin::new("https", "example.com", None);
        let http_target = SecurityOrigin::new("http", "example.com", None);
        assert!(csp_source_allows(&http_src, &protected, &https_target, "/"));
        assert!(csp_source_allows(&http_src, &protected, &http_target, "/"));
        let https_src = parse_csp_source_list("https://example.com");
        assert!(
            !csp_source_allows(&https_src, &protected, &http_target, "/"),
            "downgrade must not match"
        );
        assert!(csp_source_allows(
            &https_src,
            &protected,
            &https_target,
            "/"
        ));

        // Port matching: explicit source port requires the same effective port.
        let ported = parse_csp_source_list("example.com:8443");
        let on8443 = SecurityOrigin::new("https", "example.com", Some(8443));
        let on443 = SecurityOrigin::new("https", "example.com", None);
        assert!(csp_source_allows(&ported, &protected, &on8443, "/"));
        assert!(!csp_source_allows(&ported, &protected, &on443, "/"));
        // Unspecified source port matches default-port URLs only.
        let unported = parse_csp_source_list("example.com");
        assert!(csp_source_allows(&unported, &protected, &on443, "/"));
        assert!(!csp_source_allows(&unported, &protected, &on8443, "/"));

        // Path matching (CSP3 §6.7.2.12): trailing slash = prefix; exact otherwise.
        let dir = parse_csp_source_list("example.com/scripts/");
        assert!(csp_source_allows(
            &dir,
            &protected,
            &on443,
            "/scripts/app.js"
        ));
        assert!(!csp_source_allows(
            &dir,
            &protected,
            &on443,
            "/other/app.js"
        ));
        let file = parse_csp_source_list("example.com/exact.js");
        assert!(csp_source_allows(&file, &protected, &on443, "/exact.js"));
        assert!(!csp_source_allows(
            &file,
            &protected,
            &on443,
            "/exact.js/evil"
        ));
        // Percent-encoded segments compare after decoding.
        let encoded = parse_csp_source_list("example.com/a%20b/");
        assert!(csp_source_allows(
            &encoded,
            &protected,
            &on443,
            "/a%20b/file.js"
        ));
        assert!(csp_source_allows(
            &encoded,
            &protected,
            &on443,
            "/a b/file.js"
        ));
    }

    #[test]
    fn csp_schemeless_source_uses_protected_origin_scheme() {
        // CSP3 §6.7.2.9 regression: absent source scheme used to match anything,
        // so `example.com` on an https page authorized cleartext http loads.
        let protected = SecurityOrigin::new("https", "app.example.com", None);
        let list = parse_csp_source_list("example.com");
        let http_target = SecurityOrigin::new("http", "example.com", None);
        assert!(!csp_source_allows(&list, &protected, &http_target, "/"));
        let https_target = SecurityOrigin::new("https", "example.com", None);
        assert!(csp_source_allows(&list, &protected, &https_target, "/"));
        // Upgrade tolerance still applies in the correct direction: an http
        // protected page may load https subresources.
        let http_page = SecurityOrigin::new("http", "app.example.com", None);
        assert!(csp_source_allows(&list, &http_page, &https_target, "/"));
    }

    #[test]
    fn csp_out_of_range_port_never_matches() {
        // Regression: `:99999` overflowed u16 parsing and silently became an
        // absent port, matching default-port URLs it must never authorize.
        let protected = SecurityOrigin::new("https", "app.example.com", None);
        let badport = parse_csp_source_list("example.com:99999");
        let target = SecurityOrigin::new("https", "example.com", None);
        assert!(!csp_source_allows(&badport, &protected, &target, "/"));
        assert!(
            badport.hosts.is_empty(),
            "invalid-port source must be dropped"
        );
    }

    #[test]
    fn csp_paths_are_case_sensitive() {
        // Regression: the whole token was lowercased, corrupting mixed-case paths.
        let protected = SecurityOrigin::new("https", "app.example.com", None);
        let list = parse_csp_source_list("example.com/CaseSensitive/");
        let target = SecurityOrigin::new("https", "example.com", None);
        assert!(csp_source_allows(
            &list,
            &protected,
            &target,
            "/CaseSensitive/x"
        ));
        assert!(!csp_source_allows(
            &list,
            &protected,
            &target,
            "/casesensitive/x"
        ));
    }

    #[test]
    fn csp_wildcard_host_does_not_authorize_custom_schemes() {
        // `*` is schemeless — custom schemes must not match through it.
        let protected = SecurityOrigin::new("https", "app.example.com", None);
        let star = parse_csp_source_list("*");
        let custom = SecurityOrigin::new("custom", "example.com", None);
        assert!(!csp_source_allows(&star, &protected, &custom, "/"));
        let https = SecurityOrigin::new("https", "anything.example", None);
        assert!(csp_source_allows(&star, &protected, &https, "/"));
    }

    #[test]
    fn cors_rejects_duplicate_and_comma_separated_acao_headers() {
        let org = origin("https", "app.example.com");
        let mut dup = Headers::new();
        drop(dup.append_str("access-control-allow-origin", "https://app.example.com"));
        drop(dup.append_str("access-control-allow-origin", "https://other.example"));
        assert_eq!(
            cors_response_check(CorsMode::Cors, &org, &dup, false),
            CorsDecision::Denied
        );

        let mut comma = Headers::new();
        drop(comma.append_str(
            "access-control-allow-origin",
            "https://app.example.com, https://other.example",
        ));
        assert_eq!(
            cors_response_check(CorsMode::Cors, &org, &comma, false),
            CorsDecision::Denied
        );
    }

    #[test]
    fn csp_rejects_double_wildcard_and_supports_ipv6_literals() {
        let protected = SecurityOrigin::new("https", "app.example.com", None);
        // Malformed *.*.example.com must be rejected, never silently normalized to *.example.com.
        let dbl = parse_csp_source_list("*.*.example.com");
        assert_eq!(dbl.hosts.len(), 0);
        let sub = SecurityOrigin::new("https", "a.example.com", None);
        assert!(!csp_source_allows(&dbl, &protected, &sub, "/"));

        // Bare colon must not produce an empty scheme.
        let colon = parse_csp_source_list(":");
        assert_eq!(colon.schemes.len(), 0);
        assert_eq!(colon.hosts.len(), 0);

        // Portless bracketed IPv6 literal http://[::1]/
        let v6_list = parse_csp_source_list("http://[::1]/");
        let v6_target = SecurityOrigin::new("http", "[::1]", None);
        assert_eq!(v6_list.hosts.len(), 1);
        assert!(csp_source_allows(&v6_list, &protected, &v6_target, "/"));

        // Ported bracketed IPv6 literal http://[::1]:8080/api
        let v6_port_list = parse_csp_source_list("http://[::1]:8080/api");
        let v6_port_target = SecurityOrigin::new("http", "[::1]", Some(8080));
        assert!(csp_source_allows(
            &v6_port_list,
            &protected,
            &v6_port_target,
            "/api"
        ));
        assert!(!csp_source_allows(
            &v6_port_list,
            &protected,
            &v6_target,
            "/api"
        ));
    }

    #[test]
    fn hsts_upgrade_handles_uppercase_port80_and_userinfo() -> Result<(), HstsError> {
        let mut hsts = HstsStore::default();
        hsts.process_header("example.com", "max-age=3600", 1000)?;
        assert_eq!(
            hsts.upgrade_url("HTTP://example.com/a", 1001).as_deref(),
            Some("https://example.com/a")
        );
        assert_eq!(
            hsts.upgrade_url("http://example.com:80/a", 1001).as_deref(),
            Some("https://example.com/a")
        );
        assert_eq!(
            hsts.upgrade_url("http://user@example.com/a", 1001)
                .as_deref(),
            Some("https://user@example.com/a")
        );
        Ok(())
    }
}
