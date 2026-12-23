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
    ///
    /// Spec: Secure Contexts §3.2 (is origin potentially trustworthy?):
    /// `https`/`wss`, `file`, localhost names, and loopback IP addresses in
    /// `127.0.0.0/8` or `::1/128`.
    #[must_use]
    pub fn potentially_trustworthy(&self) -> bool {
        if matches!(self.scheme.as_str(), "https" | "wss" | "file") {
            return true;
        }
        let host = self.host.as_str();
        if host == "localhost" || host.ends_with(".localhost") {
            return true;
        }
        let unbracketed = host
            .strip_prefix('[')
            .and_then(|value| value.strip_suffix(']'))
            .unwrap_or(host);
        unbracketed
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|address| address.is_loopback())
            || unbracketed
                .parse::<std::net::Ipv6Addr>()
                .is_ok_and(|address| address.is_loopback())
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
#[derive(Debug, Default, Clone)]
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

/// Parses an HSTS directive value: either a token or an RFC quoted-string
/// (with quoted-pair unescaping). Spec: RFC 6797 §6.1.
fn unquote_hsts_value(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    if let Some(inner) = raw.strip_prefix('"') {
        let inner = inner.strip_suffix('"')?;
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                out.push(chars.next()?);
            } else if ch == '"' {
                return None;
            } else {
                out.push(ch);
            }
        }
        Some(out)
    } else if raw.bytes().all(crate::headers::is_tchar) {
        Some(raw.to_owned())
    } else {
        None
    }
}

/// Whether `host` is an IPv4 address or bracketed IP-literal.
///
/// Spec: RFC 6797 §8.3 step 3 and §8.1.1 — HSTS never applies to IP-literal
/// or IPv4address host substrings.
fn is_ip_literal_host(host: &str) -> bool {
    let unbracketed = host
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(host);
    unbracketed.parse::<std::net::IpAddr>().is_ok()
}

/// Canonicalizes a host for HSTS storage/matching per RFC 6797 §10:
/// IDNA label conversion (UTS #46/IDNA via the shared URL implementation),
/// lowercase ASCII, and removal of a single root-dot (`example.com.` is the
/// same domain name as `example.com` for label matching). Returns `None` for
/// IP literals or syntactically invalid domain names.
fn canonical_hsts_host(host: &str) -> Option<String> {
    if host.is_empty() || is_ip_literal_host(host) {
        return None;
    }
    let without_root = host.strip_suffix('.').unwrap_or(host);
    if without_root.is_empty() || without_root.ends_with('.') || without_root.starts_with('.') {
        return None;
    }
    if without_root.split('.').any(str::is_empty) {
        return None;
    }
    let ascii = ae_url::domain_to_ascii(without_root, false).ok()?;
    if ascii.is_empty() { None } else { Some(ascii) }
}

/// Compares two canonicalized domain names label-by-label from the rightmost
/// label. Spec: RFC 6797 §8.2.
fn hsts_labels_match(host: &str, known: &str) -> bool {
    let host_labels: Vec<&str> = host.split('.').collect();
    let known_labels: Vec<&str> = known.split('.').collect();
    if host_labels.len() < known_labels.len() {
        return false;
    }
    let offset = host_labels.len() - known_labels.len();
    host_labels[offset..]
        .iter()
        .zip(known_labels.iter())
        .all(|(a, b)| a.eq_ignore_ascii_case(b))
}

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
        // Spec: RFC 6797 §6.1 — every directive may appear only once, directive
        // names are case-insensitive tokens, values are tokens or quoted
        // strings, and any non-conforming syntax invalidates the whole field.
        let mut max_age: Option<u64> = None;
        let mut include_subdomains = false;
        let mut seen = HashSet::new();
        for raw in value.split(';') {
            let directive = raw.trim();
            if directive.is_empty() {
                continue;
            }
            let (name, raw_value) = match directive.split_once('=') {
                Some((name, value)) => (name.trim(), Some(value.trim())),
                None => (directive, None),
            };
            if name.is_empty() || !name.bytes().all(crate::headers::is_tchar) {
                return Err(HstsError);
            }
            let lower = name.to_ascii_lowercase();
            if !seen.insert(lower.clone()) {
                return Err(HstsError);
            }
            match lower.as_str() {
                "max-age" => {
                    let raw_value = raw_value.ok_or(HstsError)?;
                    let unquoted = unquote_hsts_value(raw_value).ok_or(HstsError)?;
                    if unquoted.is_empty() || !unquoted.bytes().all(|byte| byte.is_ascii_digit()) {
                        return Err(HstsError);
                    }
                    max_age = Some(unquoted.parse().map_err(|_| HstsError)?);
                }
                "includesubdomains" => {
                    if raw_value.is_some() {
                        return Err(HstsError);
                    }
                    include_subdomains = true;
                }
                _ => {
                    // Unrecognized directives are ignored, but their syntax must
                    // still conform (RFC 6797 §6.1 requirement 4).
                    if let Some(raw_value) = raw_value {
                        let _ = unquote_hsts_value(raw_value).ok_or(HstsError)?;
                    }
                }
            }
        }
        let max_age = max_age.ok_or(HstsError)?;
        // RFC 6797 §8.1.1: a host matching IP-literal/IPv4address productions
        // MUST NOT be noted as a Known HSTS Host.
        if is_ip_literal_host(host) {
            return Ok(());
        }
        let host = canonical_hsts_host(host).ok_or(HstsError)?;
        // RFC 6797 §8.1.1: evict expired Known HSTS Hosts; an update replaces
        // the exact host's policy (superdomains are untouched).
        self.entries
            .retain(|e| e.expires_unix > now_unix && e.host != host);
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
    /// Spec: RFC 6797 §8.3 — IP-literal hosts never match; domain names are
    /// IDNA-canonicalized and matched label-by-label (§8.2/§10) including
    /// superdomain `includeSubDomains` rules and trailing root-dot equivalence.
    #[must_use]
    pub fn is_hsts_host(&self, host: &str, now_unix: u64) -> bool {
        let Some(host) = canonical_hsts_host(host) else {
            return false;
        };
        self.entries.iter().any(|e| {
            if e.expires_unix <= now_unix {
                return false;
            }
            let known_labels = e.host.split('.').count();
            let host_labels = host.split('.').count();
            let congruent = host_labels == known_labels;
            (congruent || e.include_subdomains) && hsts_labels_match(&host, &e.host)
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

    /// Read-only view of stored HSTS entries.
    #[must_use]
    pub fn entries(&self) -> &[HstsEntry] {
        &self.entries
    }

    /// Encodes non-expired entries into a checksummed binary blob.
    /// Spec: RFC 6797 §8.1 (persistent host cache).
    #[must_use]
    pub fn encode(&self, now_unix: u64) -> Vec<u8> {
        crate::cache_disk::encode_hsts_entries(&self.entries, now_unix)
    }

    /// Decodes a checksummed HSTS blob, pruning expired entries and rejecting
    /// IP literals or malformed domains.
    #[must_use]
    pub fn decode(raw: &[u8], now_unix: u64) -> Option<Self> {
        let decoded = crate::cache_disk::decode_hsts_entries(raw, now_unix)?;
        let mut entries = Vec::with_capacity(decoded.len());
        for entry in decoded {
            if let Some(host) = canonical_hsts_host(&entry.host) {
                entries.retain(|existing: &HstsEntry| existing.host != host);
                entries.push(HstsEntry {
                    host,
                    include_subdomains: entry.include_subdomains,
                    expires_unix: entry.expires_unix,
                });
            }
        }
        Some(Self { entries })
    }

    /// Atomically persists non-expired HSTS entries to `path`.
    ///
    /// # Errors
    /// Returns an I/O error if directory creation or atomic write fails.
    pub fn save_to_path(&self, path: &std::path::Path, now_unix: u64) -> std::io::Result<()> {
        crate::cache_disk::save_hsts_to_path(path, &self.entries, now_unix)
    }

    /// Loads persisted HSTS entries from `path`, returning an empty store when absent.
    ///
    /// # Errors
    /// Returns `InvalidData` when the file fails verification or any non-`NotFound` I/O error.
    pub fn load_from_path(path: &std::path::Path, now_unix: u64) -> std::io::Result<Self> {
        let decoded = crate::cache_disk::load_hsts_from_path(path, now_unix)?;
        let mut entries = Vec::with_capacity(decoded.len());
        for entry in decoded {
            if let Some(host) = canonical_hsts_host(&entry.host) {
                entries.retain(|existing: &HstsEntry| existing.host != host);
                entries.push(HstsEntry {
                    host,
                    include_subdomains: entry.include_subdomains,
                    expires_unix: entry.expires_unix,
                });
            }
        }
        Ok(Self { entries })
    }
}

// ---------------------------------------------------------------------------
// Clear-Site-Data — W3C Clear Site Data §3
// ---------------------------------------------------------------------------

/// Parsed `Clear-Site-Data` response directive set.
///
/// Spec: W3C Clear Site Data §3.1 (parsing) and §4 (clearing operations).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClearSiteData {
    /// `"cache"` — clear HTTP cache and code-cache side entries for the origin.
    pub cache: bool,
    /// `"cookies"` — clear cookies matching the origin.
    pub cookies: bool,
    /// `"storage"` — clear origin storage (surfaced to kernel/storage layer).
    pub storage: bool,
    /// `"executionContexts"` — reload/clear execution contexts for the origin.
    pub execution_contexts: bool,
}

impl ClearSiteData {
    /// Parses all `Clear-Site-Data` field values in `headers`.
    ///
    /// Per W3C Clear Site Data §3.1, only exact case-sensitive quoted strings
    /// (`"cache"`, `"cookies"`, `"storage"`, `"executionContexts"`, `"*"`) are
    /// honored; unquoted or unrecognized tokens are ignored.
    #[must_use]
    pub fn parse(headers: &Headers) -> Self {
        let mut out = Self::default();
        for value in headers.get_all("clear-site-data") {
            let Some(text) = value.as_str() else {
                continue;
            };
            for raw in text.split(',') {
                let token = raw.trim();
                match token {
                    "\"cache\"" => out.cache = true,
                    "\"cookies\"" => out.cookies = true,
                    "\"storage\"" => out.storage = true,
                    "\"executionContexts\"" => out.execution_contexts = true,
                    "\"*\"" => {
                        out = Self {
                            cache: true,
                            cookies: true,
                            storage: true,
                            execution_contexts: true,
                        };
                    }
                    _ => {}
                }
            }
        }
        out
    }

    /// Returns whether any clear directive was requested.
    #[must_use]
    pub const fn any(&self) -> bool {
        self.cache || self.cookies || self.storage || self.execution_contexts
    }
}

/// Whether an origin is potentially trustworthy for honoring `Clear-Site-Data`.
///
/// Spec: W3C Secure Contexts §3.2 / Clear Site Data §3.1.
#[must_use]
pub fn is_potentially_trustworthy_host(secure: bool, host: &str) -> bool {
    if secure {
        return true;
    }
    let bare = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    bare.eq_ignore_ascii_case("localhost")
        || bare.to_ascii_lowercase().ends_with(".localhost")
        || bare
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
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

/// A Fetch §2.2.2 CORS-unsafe request-header byte: controls other than HTAB,
/// DEL, and `"():<>?@[\]{}`.
fn is_cors_unsafe_header_byte(byte: u8) -> bool {
    (byte < 0x20 && byte != 0x09)
        || matches!(
            byte,
            0x22 | 0x28
                | 0x29
                | 0x3A
                | 0x3C
                | 0x3F
                | 0x40
                | 0x5B
                | 0x5C
                | 0x5D
                | 0x7B
                | 0x7D
                | 0x7F
        )
}

/// Whether a single byte-range header value is a CORS-safelisted `range`
/// value: `bytes=<first>-<last?>` with no suffix range (`bytes=-500`) and no
/// multiple ranges. Spec: Fetch §2.2.2 `range` branch / HTTP §14.1.
fn is_safelisted_byte_range(value: &str) -> bool {
    let Some(spec) = value.strip_prefix("bytes=") else {
        return false;
    };
    if spec.contains(',') {
        return false;
    }
    let Some((first, last)) = spec.split_once('-') else {
        return false;
    };
    if first.is_empty() || !first.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let Ok(first) = first.parse::<u64>() else {
        return false;
    };
    if last.is_empty() {
        return true;
    }
    if !last.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    last.parse::<u64>().is_ok_and(|last| last >= first)
}

/// Whether a header name/value is CORS-safelisted for requests.
///
/// Spec: Fetch §2.2.2 — safelisted request-headers: value at most 128 bytes,
/// no CORS-unsafe request-header byte for `accept`/`content-type`,
/// restricted byte set for `accept-language`/`content-language`, parsed MIME
/// essence for `content-type`, and a single non-suffix byte range for `range`.
#[must_use]
pub fn is_cors_safelisted_header(name: &str, value: &str) -> bool {
    if value.len() > 128 {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    match lower.as_str() {
        "accept" => !value.bytes().any(is_cors_unsafe_header_byte),
        "accept-language" | "content-language" => value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(byte, 0x20 | 0x2A | 0x2C | 0x2D | 0x2E | 0x3B | 0x3D)
        }),
        "content-type" => {
            if value.bytes().any(is_cors_unsafe_header_byte) {
                return false;
            }
            let Some(mime) = crate::mime::MimeType::parse(value) else {
                return false;
            };
            let essence = format!("{}/{}", mime.type_name, mime.subtype);
            matches!(
                essence.as_str(),
                "application/x-www-form-urlencoded" | "multipart/form-data" | "text/plain"
            )
        }
        "range" => is_safelisted_byte_range(value),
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
    /// Whether `'strict-dynamic'` was specified.
    pub strict_dynamic: bool,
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

/// Validates a CSP3 §2.3.1 `host-part`: ASCII host-char labels separated by
/// dots with an optional single trailing dot. Bracketed IP literals are
/// retained for the pre-existing IPv6 host-source support.
fn is_valid_csp_host(host: &str) -> bool {
    if host.starts_with('[') && host.ends_with(']') && host.len() > 2 {
        return true;
    }
    let host = host.strip_suffix('.').unwrap_or(host);
    !host.is_empty()
        && host.split('.').all(|label| {
            !label.is_empty()
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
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
            "'strict-dynamic'" => list.strict_dynamic = true,
            _ => {
                if lower.starts_with("'nonce-") && token.ends_with('\'') && token.len() > 8 {
                    list.nonces
                        .insert(token.get(7..token.len() - 1).unwrap_or_default().to_owned());
                } else if (lower.starts_with("'sha256-")
                    || lower.starts_with("'sha384-")
                    || lower.starts_with("'sha512-"))
                    && token.ends_with('\'')
                    && token.len() > 9
                {
                    let inner = token.get(1..token.len() - 1).unwrap_or_default();
                    if let Some((algorithm, digest)) = inner.split_once('-') {
                        list.hashes
                            .insert(format!("{}-{digest}", algorithm.to_ascii_lowercase()));
                    }
                } else if token.starts_with('\'') {
                    // Unknown keyword-source or malformed quoted expression.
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
                    if !any_host && !is_valid_csp_host(&host) {
                        continue;
                    }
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
    /// The `allow-*` flags of a `sandbox` directive, when there is one.
    pub sandbox: Option<Vec<String>>,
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
            "sandbox" => {
                policy.sandbox.get_or_insert_with(|| {
                    value
                        .split_ascii_whitespace()
                        .map(str::to_ascii_lowercase)
                        .collect()
                });
            }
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

fn csp_effective_port(origin: &SecurityOrigin) -> Option<u16> {
    origin.port.or(match origin.scheme.as_str() {
        "http" | "ws" => Some(80),
        "https" | "wss" => Some(443),
        _ => None,
    })
}

/// CSP3 §6.7.2.8 `'self'` matching: same origin, or same host with matching
/// (or both default) ports and an allowed secure upgrade from http to
/// https/wss (and http to ws).
fn csp_self_matches(origin: &SecurityOrigin, target: &SecurityOrigin) -> bool {
    if origin.same_origin(target) {
        return true;
    }
    if target.scheme == "blob" || origin.host != target.host {
        return false;
    }
    let ports_match = origin.port == target.port
        || (origin.port.is_none() && target.port.is_none())
        || csp_effective_port(origin) == csp_effective_port(target);
    if !ports_match {
        return false;
    }
    target.scheme == "https"
        || target.scheme == "wss"
        || (origin.scheme == "http" && matches!(target.scheme.as_str(), "http" | "ws"))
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
    // Spec: CSP3 §6.7.2.7 — `'none'` has no effect when other source
    // expressions are present (and the empty list matches nothing anyway).
    if list.self_ && csp_self_matches(origin, target) {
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

/// The CSP3 §6.8.3 fetch directive fallback list. Non-fetch directives
/// (`base-uri`, `form-action`, `frame-ancestors`, `sandbox`, reporting) have
/// no fallback.
fn csp_fetch_fallback_chain(directive: &str) -> &'static [&'static str] {
    match directive {
        "child-src" | "connect-src" | "font-src" | "img-src" | "manifest-src" | "media-src"
        | "object-src" | "script-src" | "style-src" => &["default-src"],
        "frame-src" => &["child-src", "default-src"],
        "script-src-elem" | "script-src-attr" => &["script-src", "default-src"],
        "style-src-elem" | "style-src-attr" => &["style-src", "default-src"],
        "worker-src" => &["child-src", "script-src", "default-src"],
        _ => &[],
    }
}

/// Effective directive resolution with CSP3 §6.8.3 fetch fallback chains
/// (for example `worker-src` -> `child-src` -> `script-src` -> `default-src`).
#[must_use]
pub fn csp_directive_for<'a>(
    policy: &'a ContentSecurityPolicy,
    directive: &str,
) -> Option<&'a CspSourceList> {
    let directive = directive.to_ascii_lowercase();
    if let Some(list) = policy.directives.get(&directive) {
        return Some(list);
    }
    for fallback in csp_fetch_fallback_chain(&directive) {
        if let Some(list) = policy.directives.get(*fallback) {
            return Some(list);
        }
    }
    None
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

    #[test]
    fn csp_none_with_other_sources_is_ignored() {
        // CSP3 §6.7.2.7: 'none' has no effect when other source expressions exist.
        let protected = origin("https", "app.example.com");
        let cdn = origin("https", "cdn.example.com");
        let list = parse_csp_source_list("'none' https://cdn.example.com");
        assert!(csp_source_allows(&list, &protected, &cdn, "/x.js"));
        let evil = origin("https", "evil.example");
        assert!(!csp_source_allows(&list, &protected, &evil, "/x.js"));
        let none_only = parse_csp_source_list("'none'");
        assert!(!csp_source_allows(&none_only, &protected, &protected, "/"));
        let empty = parse_csp_source_list("");
        assert!(!csp_source_allows(&empty, &protected, &protected, "/"));
    }

    #[test]
    fn csp_self_matches_secure_scheme_upgrades() {
        // CSP3 §6.7.2.8 'self': http origin matches https/wss on the same host
        // and default/matching port; https does not downgrade to http.
        let http_page = origin("http", "app.example.com");
        let https_same = origin("https", "app.example.com");
        let http_same = origin("http", "app.example.com");
        let wss_same = origin("wss", "app.example.com");
        let list = parse_csp_source_list("'self'");
        assert!(csp_source_allows(&list, &http_page, &https_same, "/a.js"));
        assert!(csp_source_allows(&list, &http_page, &wss_same, "/ws"));
        assert!(csp_source_allows(&list, &http_page, &http_same, "/a.js"));
        let https_page = origin("https", "app.example.com");
        assert!(!csp_source_allows(&list, &https_page, &http_same, "/a.js"));
        // Non-default port mismatch does not match.
        let other_port = SecurityOrigin::new("https", "app.example.com", Some(8443));
        assert!(!csp_source_allows(&list, &http_page, &other_port, "/a.js"));
        // blob:// does not match 'self'.
        let blob = SecurityOrigin::new("blob", "app.example.com", None);
        assert!(!csp_source_allows(&list, &https_page, &blob, "/"));
    }

    #[test]
    fn csp_fetch_directive_fallback_chains() {
        // CSP3 §6.8.3: worker-src -> child-src -> script-src -> default-src;
        // base-uri/form-action/frame-ancestors do not fall back to default-src.
        let policy = parse_csp(
            "default-src 'none'; script-src 'self'; child-src https://workers.example; base-uri 'self'",
        );
        assert!(
            csp_directive_for(&policy, "worker-src").is_some(),
            "worker-src falls back through child-src"
        );
        let chain_policy = parse_csp("default-src 'none'; script-src 'self'");
        assert!(csp_directive_for(&chain_policy, "worker-src").is_some());
        let style_policy = parse_csp("style-src https://css.example; default-src 'none'");
        let elem = csp_directive_for(&style_policy, "style-src-elem").cloned();
        assert_eq!(elem, style_policy.directives.get("style-src").cloned());
        let default_only = parse_csp("default-src 'self'");
        assert!(csp_directive_for(&default_only, "base-uri").is_none());
        assert!(csp_directive_for(&default_only, "form-action").is_none());
        assert!(csp_directive_for(&default_only, "frame-ancestors").is_none());
        assert!(csp_directive_for(&default_only, "img-src").is_some());
        // Explicit base-uri resolves without default fallback.
        let with_base = parse_csp("default-src 'none'; base-uri 'self'");
        assert!(csp_directive_for(&with_base, "base-uri").is_some());
    }

    #[test]
    fn csp_source_list_keywords_nonce_hash_and_host_validation() {
        let protected = origin("https", "app.example.com");
        let list = parse_csp_source_list(
            "'NONE' 'Nonce-AbC123' 'SHA256-XYZ=' 'strict-dynamic' *.example.com https://cdn.example.com:8443/ok/",
        );
        // 'none' ignored because other expressions exist; nonce prefix is
        // keyword-case-insensitive while value case is preserved.
        assert!(list.nonces.contains("AbC123"));
        assert!(list.hashes.contains("sha256-XYZ="));
        assert_eq!(
            list.hosts.len(),
            2,
            "unknown quoted keyword and invalid host skipped"
        );
        let sub = origin("https", "a.example.com");
        let cdn = SecurityOrigin::new("https", "cdn.example.com", Some(8443));
        let bad_host = origin("https", "bad example");
        assert!(csp_source_allows(&list, &protected, &sub, "/"));
        assert!(csp_source_allows(&list, &protected, &cdn, "/ok/x"));
        assert!(!csp_source_allows(&list, &protected, &bad_host, "/"));
    }

    #[test]
    fn cors_safelisted_header_constraints() {
        // Fetch §2.2.2
        assert!(is_cors_safelisted_header(
            "Accept",
            "text/html,application/xhtml+xml"
        ));
        assert!(!is_cors_safelisted_header("Accept", "text/html\u{7f}"));
        assert!(!is_cors_safelisted_header("Accept", "a:b"));
        assert!(!is_cors_safelisted_header("Accept", &"a".repeat(129)));
        assert!(is_cors_safelisted_header(
            "Accept-Language",
            "en-US,en;q=0.9"
        ));
        assert!(!is_cors_safelisted_header("Accept-Language", "en/US"));
        assert!(!is_cors_safelisted_header("Accept-Language", "en\u{27e9}"));
        assert!(is_cors_safelisted_header(
            "Content-Type",
            "text/plain; charset=utf-8"
        ));
        assert!(is_cors_safelisted_header(
            "Content-Type",
            "multipart/form-data; boundary=x"
        ));
        assert!(!is_cors_safelisted_header(
            "Content-Type",
            "application/json"
        ));
        assert!(!is_cors_safelisted_header(
            "Content-Type",
            "text/plain; evil()"
        ));
        assert!(is_cors_safelisted_header("Range", "bytes=0-"));
        assert!(is_cors_safelisted_header("Range", "bytes=0-9"));
        assert!(!is_cors_safelisted_header("Range", "bytes=-500"));
        assert!(!is_cors_safelisted_header("Range", "bytes=0-1,3-4"));
        assert!(!is_cors_safelisted_header("Range", "bytes=5-1"));
        assert!(!is_cors_safelisted_header("X-Other", "1"));
    }

    #[test]
    fn hsts_canonicalizes_idna_trailing_dot_and_rejects_ip_literals() -> Result<(), HstsError> {
        let mut hsts = HstsStore::default();
        // IDNA U-label with uppercase and trailing root dot is canonicalized.
        hsts.process_header("Bücher.Example.", "max-age=3600; includeSubDomains", 1000)?;
        assert!(hsts.is_hsts_host("xn--bcher-kva.example", 1001));
        assert!(hsts.is_hsts_host("SUB.xn--bcher-kva.example.", 1001));
        assert!(hsts.is_hsts_host("bücher.example", 1001));
        assert_eq!(
            hsts.upgrade_url("http://bücher.example/a", 1001).as_deref(),
            Some("https://bücher.example/a")
        );
        assert_eq!(
            hsts.upgrade_url("http://xn--bcher-kva.example:80/a", 1001)
                .as_deref(),
            Some("https://xn--bcher-kva.example/a")
        );

        let mut hsts = HstsStore::default();
        hsts.process_header("Example.COM", "max-age=3600", 1000)?;
        // Trailing-dot FQDN matches the same label sequence.
        assert!(hsts.is_hsts_host("example.com.", 1001));
        assert!(!hsts.is_hsts_host("sub.example.com.", 1001));
        assert_eq!(
            hsts.upgrade_url("http://example.com./x", 1001).as_deref(),
            Some("https://example.com./x")
        );

        // IPv4 and IPv6 literals are never noted and never match (§8.1.1/§8.3).
        let mut hsts = HstsStore::default();
        hsts.process_header("127.0.0.1", "max-age=3600", 1000)?;
        hsts.process_header("[::1]", "max-age=3600", 1000)?;
        assert!(!hsts.is_hsts_host("127.0.0.1", 1001));
        assert!(!hsts.is_hsts_host("[::1]", 1001));
        assert_eq!(hsts.upgrade_url("http://127.0.0.1/x", 1001), None);
        assert_eq!(hsts.upgrade_url("http://[::1]/x", 1001), None);
        // Invalid domain names are rejected, not stored as opaque strings.
        assert!(
            hsts.process_header("bad..host", "max-age=3600", 1000)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn hsts_header_parsing_rejects_duplicates_and_bad_syntax() -> Result<(), HstsError> {
        let mut hsts = HstsStore::default();
        // RFC 6797 §6.1.2: quoted max-age values are legal.
        hsts.process_header("example.com", "max-age=\"3600\"; includeSubDomains", 1000)?;
        assert!(hsts.is_hsts_host("sub.example.com", 1001));
        // Duplicate directive invalidates the field and leaves the old policy.
        assert!(
            hsts.process_header("example.com", "max-age=0; max-age=0", 1001)
                .is_err()
        );
        assert!(hsts.is_hsts_host("example.com", 1002));
        // Malformed value and valued valueless directive are rejected.
        assert!(
            hsts.process_header("example.com", "max-age=12x", 1001)
                .is_err()
        );
        assert!(
            hsts.process_header("example.com", "max-age===3600", 1001)
                .is_err()
        );
        assert!(
            hsts.process_header("example.com", "max-age=3600; includeSubDomains=1", 1001)
                .is_err()
        );
        // Unknown directives are ignored when syntactically valid.
        hsts.process_header("example.com", "max-age=7200; preload", 2000)?;
        assert!(hsts.is_hsts_host("example.com", 2001));
        // max-age=0 removes the host even with includeSubDomains.
        hsts.process_header("example.com", "max-age=0; includeSubDomains", 3000)?;
        assert!(!hsts.is_hsts_host("example.com", 3001));
        Ok(())
    }

    #[test]
    fn potentially_trustworthy_covers_loopback_and_file_origins() {
        assert!(origin("https", "example.com").potentially_trustworthy());
        assert!(origin("wss", "example.com").potentially_trustworthy());
        assert!(origin("file", "").potentially_trustworthy());
        assert!(origin("http", "localhost").potentially_trustworthy());
        assert!(origin("http", "app.localhost").potentially_trustworthy());
        assert!(origin("http", "127.0.0.1").potentially_trustworthy());
        assert!(origin("http", "127.12.34.56").potentially_trustworthy());
        assert!(origin("http", "[::1]").potentially_trustworthy());
        assert!(origin("http", "::1").potentially_trustworthy());
        assert!(!origin("http", "example.com").potentially_trustworthy());
        assert!(!origin("http", "128.0.0.1").potentially_trustworthy());
        assert!(!origin("http", "localhost.evil").potentially_trustworthy());
    }
}
