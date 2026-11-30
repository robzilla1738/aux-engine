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
    #[must_use]
    pub fn upgrade_url(&self, url: &str, now_unix: u64) -> Option<String> {
        let rest = url.strip_prefix("http://")?;
        let host_port = rest.split(['/', '?', '#']).next().unwrap_or_default();
        let host = host_port.split(':').next().unwrap_or_default();
        if self.is_hsts_host(host, now_unix) {
            Some(format!("https://{rest}"))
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
            let Some(acao) = response_headers.get("access-control-allow-origin") else {
                return CorsDecision::Denied;
            };
            let value = acao.as_str().unwrap_or_default().trim();
            if value == "*" && !with_credentials {
                return CorsDecision::Allowed;
            }
            if value == request_origin.serialize() {
                if with_credentials {
                    match response_headers.get("access-control-allow-credentials") {
                        Some(v)
                            if v.as_str()
                                .unwrap_or_default()
                                .trim()
                                .eq_ignore_ascii_case("true") =>
                        {
                            CorsDecision::Allowed
                        }
                        _ => CorsDecision::Denied,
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
    /// Host sources like `example.com` or `*.example.com`.
    pub hosts: HashSet<String>,
    /// Nonce sources `'nonce-...'`.
    pub nonces: HashSet<String>,
    /// Hash sources `'sha256-...'` etc.
    pub hashes: HashSet<String>,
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
                } else if lower.ends_with(':') && !lower.contains('/') {
                    list.schemes.insert(lower.trim_end_matches(':').to_owned());
                } else {
                    // host-source grammar: [scheme://]host[:port][/path]
                    let without_scheme = lower
                        .split("://")
                        .nth(1)
                        .map_or_else(|| lower.clone(), ToOwned::to_owned);
                    let host = without_scheme.split('/').next().unwrap_or_default();
                    let host = host.split(':').next().unwrap_or_default();
                    list.hosts.insert(host.trim_start_matches("*.").to_owned());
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
/// Spec: CSP3 §6.6.2.6 — does url match source list (simplified to scheme/host
/// matching, `'self'`, and wildcard hosts; paths/nonce matching handled by callers
/// for element-specific checks).
#[must_use]
pub fn csp_source_allows(
    list: &CspSourceList,
    origin: &SecurityOrigin,
    target: &SecurityOrigin,
) -> bool {
    if list.none {
        return false;
    }
    if list.self_ && origin.same_origin(target) {
        return true;
    }
    if list.schemes.contains(&target.scheme) {
        return true;
    }
    if list.hosts.contains(&target.host)
        || list
            .hosts
            .iter()
            .any(|h| target.host.ends_with(&format!(".{h}")))
    {
        return true;
    }
    false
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
        assert!(csp_source_allows(&script, &protected, &target));
        let img = csp_directive_for(&policy, "img-src")
            .cloned()
            .unwrap_or_default();
        assert!(csp_source_allows(&img, &protected, &protected));
        assert!(!csp_source_allows(&img, &protected, &target));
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
}
