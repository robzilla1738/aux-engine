//! RFC 6265bis cookie parsing, storage, and retrieval with CHIPS partition keys
//! and Storage Access API integration points.
//!
//! Spec: RFC 6265bis-13 (draft-ietf-httpbis-rfc6265bis) §4–§6, CHIPS
//! (draft-cutler-httpbis-partitioned-cookies), Storage Access API.

use std::collections::BTreeMap;
use std::fmt;

use crate::partition::NetworkPartitionKey;

/// `SameSite` enforcement modes (same-site-flag values).
///
/// Spec: RFC 6265bis §4.1.2.7, §5.5.7, §5.6 step 17. `Default` is the
/// enforcement when no valid SameSite attribute was present; retrieval
/// behaves like Lax unless a user agent applies the optional
/// Lax-allowing-unsafe compatibility mode (§5.5.7.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SameSite {
    /// No valid SameSite attribute (same-site-flag "Default").
    Default,
    Lax,
    Strict,
    None,
}

/// Policy for unpartitioned cookies on cross-site requests.
///
/// Spec: RFC 6265bis §7.1/§7.2 (third-party cookie policy) and §5.7.3.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThirdPartyCookiePolicy {
    /// Send unpartitioned cookies on cross-site requests according to
    /// SameSite enforcement.
    #[default]
    Allow,
    /// Block unpartitioned cookies on cross-site requests. Partitioned
    /// (CHIPS) cookies remain governed by their partition key and Storage
    /// Access grants.
    BlockUnpartitioned,
}

/// Embedder-configurable cookie retrieval policy.
///
/// Spec: RFC 6265bis §5.5.7.2 (Lax-allowing-unsafe) and §5.7.3.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CookiePolicy {
    /// Apply "Lax-allowing-unsafe" enforcement to `SameSite=Default` cookies
    /// created within [`Self::lax_allowing_unsafe_seconds`].
    pub lax_allowing_unsafe: bool,
    /// Age bound in seconds for the Lax-allowing-unsafe compatibility window.
    pub lax_allowing_unsafe_seconds: u64,
    /// Policy for unpartitioned cookies on cross-site requests.
    pub third_party: ThirdPartyCookiePolicy,
}

impl Default for CookiePolicy {
    fn default() -> Self {
        Self {
            // RFC 6265bis §5.5.7.2: deployment experience shows two minutes is
            // a reasonable compatibility window for recently created
            // unchecked-default cookies on cross-site top-level navigations.
            lax_allowing_unsafe: true,
            lax_allowing_unsafe_seconds: 120,
            third_party: ThirdPartyCookiePolicy::Allow,
        }
    }
}

/// A single cookie with RFC 6265bis canonical fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cookie {
    /// Cookie name.
    pub name: String,
    /// Cookie value.
    pub value: String,
    /// Host-only flag or domain attribute (lowercase, no leading dot).
    pub domain: String,
    /// Whether the cookie is host-only (no `Domain` attribute).
    pub host_only: bool,
    /// Path attribute (defaults to request directory).
    pub path: String,
    /// Secure attribute.
    pub secure: bool,
    /// `HttpOnly` attribute.
    pub http_only: bool,
    /// `SameSite` attribute.
    pub same_site: SameSite,
    /// Whether the cookie is session-only.
    pub session: bool,
    /// Expiry time as Unix seconds (meaningful when `session` is false).
    /// Expiry as signed Unix seconds — pre-1970 values mean already-expired.
    pub expires_unix: i64,
    /// CHIPS partition key: serialized top-level site or `None` for unpartitioned.
    pub partition_key: Option<String>,
    /// Creation time for eviction ordering (Unix seconds).
    pub creation_unix: u64,
}

/// Cookie parse/validation errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CookieError {
    /// Invalid characters in name or value.
    InvalidCharacters,
    /// Domain attribute does not domain-match the request host.
    DomainMismatch,
    /// `Secure` required for `SameSite=None`. Spec: RFC 6265bis §4.1.3.2.
    NoneRequiresSecure,
    /// `Secure` and secure scheme required for `Partitioned` (CHIPS).
    PartitionedRequiresSecure,
    /// Cookie prefix (`__Secure-` or `__Host-`) invariants violated.
    /// Spec: RFC 6265bis §4.1.3.1–§4.1.3.2.
    PrefixViolation,
    /// Cookie exceeds implementation limits.
    TooLarge,
    /// Domain attribute names a public suffix (RFC 6265bis §5.6).
    PublicSuffixDomain,
}

impl fmt::Display for CookieError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidCharacters => f.write_str("invalid characters in cookie"),
            Self::DomainMismatch => f.write_str("cookie domain mismatch"),
            Self::NoneRequiresSecure => f.write_str("SameSite=None requires Secure"),
            Self::PartitionedRequiresSecure => f.write_str("Partitioned requires Secure"),
            Self::PrefixViolation => f.write_str("cookie prefix requirements violated"),
            Self::TooLarge => f.write_str("cookie too large"),
            Self::PublicSuffixDomain => f.write_str("cookie domain is a public suffix"),
        }
    }
}
impl std::error::Error for CookieError {}

fn is_ip_literal(host: &str) -> bool {
    let stripped = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    stripped.parse::<std::net::IpAddr>().is_ok()
}

fn valid_cookie_octet(byte: u8) -> bool {
    matches!(byte, 0x21 | 0x23..=0x2B | 0x2D..=0x3A | 0x3C..=0x5B | 0x5D..=0x7E)
}

fn valid_name_octet(byte: u8) -> bool {
    // token chars per RFC 9110
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

/// Parses a `Set-Cookie` header value per RFC 6265bis §5.5 (cookie-string parse),
/// validating §4.1 syntax and §5.6 storage model constraints.
///
/// # Errors
/// Returns [`CookieError`] for invalid characters, domain mismatch, or unsafe attributes.
#[allow(clippy::too_many_lines)]
pub fn parse_set_cookie(
    header_value: &str,
    request_host: &str,
    request_path: &str,
    secure_scheme: bool,
    now_unix: u64,
) -> Result<Cookie, CookieError> {
    let mut parts = header_value.split(';');
    let pair = parts.next().unwrap_or_default().trim();
    let (name, value) = pair.split_once('=').ok_or(CookieError::InvalidCharacters)?;
    let name = name.trim().to_owned();
    // RFC 6265bis §5.5 cookie-value: *cookie-octet or DQUOTE *cookie-octet
    // DQUOTE. Only a matching pair of quotes is stripped; a stray quote is not
    // a cookie-octet and invalidates the cookie.
    let value = value.trim();
    let value = match value
        .strip_prefix('"')
        .and_then(|inner| inner.strip_suffix('"'))
    {
        Some(inner) if !inner.contains('"') => inner.to_owned(),
        Some(_) => return Err(CookieError::InvalidCharacters),
        None => value.to_owned(),
    };
    if name.is_empty()
        || !name.bytes().all(valid_name_octet)
        || !value.bytes().all(valid_cookie_octet)
    {
        return Err(CookieError::InvalidCharacters);
    }
    if name.len() + value.len() > 4096 {
        return Err(CookieError::TooLarge);
    }

    let mut domain = request_host.to_ascii_lowercase();
    let mut host_only = true;
    let mut path = default_path(request_path);
    let mut has_path_attr = false;
    let mut secure = false;
    let mut http_only = false;
    let mut same_site = SameSite::Default;
    let mut session = true;
    // RFC 6265bis §5.5: Max-Age takes precedence over Expires regardless of
    // attribute order, so the two are tracked independently and reconciled
    // after the loop rather than letting whichever appears last win.
    let mut max_age_expiry: Option<i64> = None;
    let mut expires_attr_expiry: Option<i64> = None;
    let mut partitioned = false;

    for attribute in parts {
        let attribute = attribute.trim();
        let (attr_name, attr_value) = attribute
            .split_once('=')
            .map_or((attribute, ""), |(n, v)| (n.trim(), v.trim()));
        match attr_name.to_ascii_lowercase().as_str() {
            "domain" => {
                let candidate = attr_value.trim_start_matches('.').to_ascii_lowercase();
                let request = request_host.to_ascii_lowercase();
                // RFC 6265bis §5.1.3 / §5.6: IPv4 and IPv6 literals cannot use
                // Domain attributes (especially suffix matching like 127.0.0.1 -> 0.1).
                if candidate.is_empty()
                    || is_ip_literal(&request)
                    || !domain_matches(&request, &candidate)
                {
                    return Err(CookieError::DomainMismatch);
                }
                domain = candidate;
                host_only = false;
            }
            "path" => {
                if attr_value.starts_with('/') {
                    attr_value.clone_into(&mut path);
                    has_path_attr = true;
                }
            }
            "secure" => secure = true,
            "httponly" => http_only = true,
            "samesite" => {
                // RFC 6265bis §5.5.7: an unrecognized attribute-value maps to
                // "Default" (and the last SameSite attribute wins, §5.6 step
                // 17), rather than silently becoming an explicit Lax value.
                same_site = match attr_value.to_ascii_lowercase().as_str() {
                    "strict" => SameSite::Strict,
                    "lax" => SameSite::Lax,
                    "none" => SameSite::None,
                    _ => SameSite::Default,
                };
            }
            "max-age" => {
                if let Some(delta) = parse_max_age_delta(attr_value) {
                    session = false;
                    if delta <= 0 {
                        // Non-positive Max-Age expires the cookie immediately;
                        // a negative delta must not wrap the epoch forward.
                        max_age_expiry = Some(-1);
                    } else {
                        max_age_expiry =
                            Some(i64::try_from(now_unix).unwrap_or(0).saturating_add(delta));
                    }
                }
            }
            "expires" => {
                if let Some(epoch) = crate::cookie_date::parse_cookie_date(attr_value) {
                    session = false;
                    expires_attr_expiry = Some(epoch);
                }
            }
            "partitioned" => partitioned = true,
            _ => {}
        }
    }

    // RFC 6265bis §5.6 (storage model, step on domain attribute): a Domain
    // attribute naming a PUBLIC SUFFIX aborts the set — otherwise a hostile
    // subdomain could plant cookies visible across every registrant of
    // co.uk / appspot.com / github.io / …. Host-only cookies (no Domain
    // attribute) are never affected. Evaluation uses the real Mozilla PSL,
    // not a suffix approximation.
    if !host_only && ae_url::is_public_suffix(&domain) {
        // RFC 6265bis §5.6: a Domain attribute naming a public suffix is
        // rejected unless it is identical to the request host, in which case
        // the cookie is stored host-only.
        if domain == request_host.to_ascii_lowercase() {
            host_only = true;
        } else {
            return Err(CookieError::PublicSuffixDomain);
        }
    }
    if secure && !secure_scheme {
        // Spec: RFC 6265bis §5.6 step — Secure cookies only from secure schemes
        // (localhost exception handled by caller passing secure_scheme=true).
        return Err(CookieError::InvalidCharacters);
    }
    if same_site == SameSite::None && !secure {
        return Err(CookieError::NoneRequiresSecure);
    }
    // CHIPS: Partitioned cookies MUST have Secure and arrive over a secure scheme.
    if partitioned && !(secure && secure_scheme) {
        return Err(CookieError::PartitionedRequiresSecure);
    }
    // RFC 6265bis §4.1.3: `__Secure-` and `__Host-` are case-sensitive. A
    // different case is an ordinary name and must not be rejected or rewritten.
    if name.starts_with("__Secure-") && !(secure && secure_scheme) {
        return Err(CookieError::PrefixViolation);
    }
    if name.starts_with("__Host-")
        && !(secure && secure_scheme && host_only && has_path_attr && path == "/")
    {
        return Err(CookieError::PrefixViolation);
    }
    Ok(Cookie {
        name,
        value,
        domain,
        host_only,
        path,
        secure,
        http_only,
        same_site,
        session,
        expires_unix: max_age_expiry.or(expires_attr_expiry).unwrap_or(0),
        partition_key: if partitioned {
            Some(String::new())
        } else {
            None
        },
        creation_unix: now_unix,
    })
}

/// Parses RFC 6265bis §5.5 Max-Age attribute-value: `[ "-" ] 1*DIGIT`.
/// A leading plus sign, empty value, or trailing non-digit is invalid and the
/// attribute is ignored. Positive overflow clamps to `i64::MAX`; any
/// non-positive delta (including `-0`) maps to an expired marker.
fn parse_max_age_delta(value: &str) -> Option<i64> {
    let (negative, digits) = match value.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, value),
    };
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    if negative {
        return Some(-1);
    }
    Some(digits.parse::<i64>().unwrap_or(i64::MAX))
}

/// Default path algorithm. Spec: RFC 6265bis §5.1.4.
#[must_use]
pub fn default_path(request_path: &str) -> String {
    if !request_path.starts_with('/') || request_path.matches('/').count() <= 1 {
        return "/".to_owned();
    }
    match request_path.rfind('/') {
        Some(0) | None => "/".to_owned(),
        Some(index) => request_path.get(..index).unwrap_or("/").to_owned(),
    }
}

/// Domain-match algorithm. Spec: RFC 6265bis §5.1.3.
#[must_use]
pub fn domain_matches(host: &str, domain: &str) -> bool {
    let host = host.to_ascii_lowercase();
    let domain = domain.to_ascii_lowercase();
    host == domain || (host.ends_with(&format!(".{domain}")) && !is_ip_literal(&host))
}

/// Path-match algorithm. Spec: RFC 6265bis §5.1.4.
#[must_use]
pub fn path_matches(request_path: &str, cookie_path: &str) -> bool {
    if request_path == cookie_path {
        return true;
    }
    if request_path.starts_with(cookie_path) {
        return cookie_path.ends_with('/')
            || request_path.as_bytes().get(cookie_path.len()) == Some(&b'/');
    }
    false
}

/// Whether a cookie may be sent for the given site relationship and context.
/// Spec: RFC 6265bis §5.6 retrieval + `SameSite` enforcement.
///
/// This signature performs the baseline SameSite check (Default behaves like
/// Lax, no Lax-allowing-unsafe exception). Use [`samesite_allows_with_policy`]
/// or [`CookieStore::policy`] for the configurable retrieval policy.
#[must_use]
pub fn samesite_allows(
    cookie: &Cookie,
    same_site_for_cookies: bool,
    is_top_level_navigation: bool,
    safe_method: bool,
) -> bool {
    match cookie.same_site {
        SameSite::None => true,
        SameSite::Lax | SameSite::Default => {
            same_site_for_cookies || (is_top_level_navigation && safe_method)
        }
        SameSite::Strict => same_site_for_cookies,
    }
}

/// Whether a cookie may be sent for the given context under an explicit policy.
///
/// Spec: RFC 6265bis §5.5.7.2 (Lax-allowing-unsafe is restricted to
/// `SameSite=Default` cookies created within the policy window on top-level
/// navigations regardless of method) and §5.7.3 (retrieval algorithm).
#[must_use]
pub fn samesite_allows_with_policy(
    cookie: &Cookie,
    same_site_for_cookies: bool,
    is_top_level_navigation: bool,
    safe_method: bool,
    now_unix: u64,
    policy: CookiePolicy,
) -> bool {
    if same_site_for_cookies {
        return true;
    }
    match cookie.same_site {
        SameSite::None => true,
        SameSite::Strict => false,
        SameSite::Lax => is_top_level_navigation && safe_method,
        SameSite::Default => {
            if is_top_level_navigation && safe_method {
                return true;
            }
            if !is_top_level_navigation || !policy.lax_allowing_unsafe {
                return false;
            }
            now_unix.saturating_sub(cookie.creation_unix) <= policy.lax_allowing_unsafe_seconds
        }
    }
}

/// Request context for cookie retrieval, bundling RFC 6265bis §5.6 inputs.
#[derive(Debug, Clone, Copy)]
pub struct CookieRequest<'a> {
    /// Request host.
    pub host: &'a str,
    /// Request path.
    pub path: &'a str,
    /// Whether the scheme is secure.
    pub secure_scheme: bool,
    /// Same-site-for-cookies relationship to the top-level site.
    pub same_site_for_cookies: bool,
    /// Whether this is a top-level navigation.
    pub is_top_level_navigation: bool,
    /// Whether the method is safe (GET/HEAD/OPTIONS/TRACE).
    pub safe_method: bool,
    /// Serialized top-level site for CHIPS keying.
    pub partition: Option<&'a str>,
    /// Storage Access API grant state.
    pub has_storage_access: bool,
    /// Current time as Unix seconds.
    pub now_unix: u64,
}

/// Partitioned cookie store keyed by (partition, domain, host-only, path, name).
/// Spec: RFC 6265bis §5.6 storage model + CHIPS partition dimension.
#[derive(Debug, Default, Clone)]
pub struct CookieStore {
    cookies: BTreeMap<(String, String, bool, String, String), Cookie>,
    /// Retrieval policy (Lax-allowing-unsafe window and third-party policy).
    pub policy: CookiePolicy,
}

impl CookieStore {
    /// Inserts or replaces a cookie; expired cookies are removed.
    /// The CHIPS partition key is the caller-computed serialized top-level site.
    ///
    /// `from_secure_scheme` records whether the response carrying this cookie
    /// arrived over a secure channel — RFC 6265bis §5.6 secure-overlay
    /// protection depends on it.
    pub fn store(
        &mut self,
        mut cookie: Cookie,
        partition: Option<String>,
        now_unix: u64,
        from_secure_scheme: bool,
    ) {
        // The effective partition must be assigned BEFORE computing any removal
        // key: an expired partitioned cookie is removed from the partition it
        // would be stored in, not from the empty/previous key it was parsed with.
        if cookie.partition_key.is_some() {
            // A partitioned (CHIPS) cookie cannot be stored without a
            // top-level-site partition key; never collapse it into the
            // unpartitioned slot.
            let Some(partition) = partition else {
                return;
            };
            cookie.partition_key = Some(partition);
        }
        // RFC 6265bis §5.7 (storage model): enforce secure-cookie protection
        // BEFORE checking expiry/deletion! An insecure channel MUST NEVER delete,
        // overwrite, or shadow an existing Secure cookie (including via
        // Max-Age=0 / past Expires tombstones or from an insecure subdomain).
        if !from_secure_scheme {
            let key = Self::key_for(&cookie);
            let exact_secure = self
                .cookies
                .get(&key)
                .is_some_and(|existing| existing.secure);
            let shadows_secure = self.cookies.values().any(|existing| {
                existing.secure
                    && existing.name == cookie.name
                    && existing.partition_key == cookie.partition_key
                    && (domain_matches(&cookie.domain, &existing.domain)
                        || domain_matches(&existing.domain, &cookie.domain))
                    && (path_matches(&cookie.path, &existing.path)
                        || path_matches(&existing.path, &cookie.path))
            });
            if cookie.secure || exact_secure || shadows_secure {
                return;
            }
        }
        if !cookie.session && cookie.expires_unix <= i64::try_from(now_unix).unwrap_or(0) {
            self.remove(&cookie);
            return;
        }
        let key = Self::key_for(&cookie);
        // RFC 6265bis §5.6 step 23.3: replacing a cookie preserves the old
        // creation-time (which governs the Lax-allowing-unsafe window and
        // eviction ordering).
        if let Some(existing) = self.cookies.get(&key) {
            cookie.creation_unix = existing.creation_unix;
        }
        self.cookies.insert(key, cookie);
        self.evict_within_limits(now_unix);
    }

    /// RFC 6265bis §6.1 capacity enforcement: user agents must support at least
    /// 50 cookies per registrable domain and 3000 total. Eviction order: expired
    /// cookies first, then oldest by creation time — never the cookie just
    /// stored, and never silently unbounded growth (the previous behavior).
    fn evict_within_limits(&mut self, now_unix: u64) {
        const MAX_TOTAL: usize = 3000;
        const MAX_PER_DOMAIN: usize = 50;
        let now = i64::try_from(now_unix).unwrap_or(0);
        // Pass 1: drop expired entries regardless of pressure.
        let expired_keys: Vec<_> = self
            .cookies
            .iter()
            .filter(|(_, c)| !c.session && c.expires_unix <= now)
            .map(|(k, _)| k.clone())
            .collect();
        for key in expired_keys {
            self.cookies.remove(&key);
        }
        // Pass 2: per-registrable-domain pressure, oldest first.
        let mut per_domain: std::collections::HashMap<String, Vec<(u64, _)>> =
            std::collections::HashMap::new();
        for (key, cookie) in &self.cookies {
            let registrable = ae_url::registrable_domain_str(&cookie.domain);
            per_domain
                .entry(registrable)
                .or_default()
                .push((cookie.creation_unix, key.clone()));
        }
        for mut entries in per_domain.into_values() {
            if entries.len() > MAX_PER_DOMAIN {
                entries.sort_by_key(|(creation, _)| *creation);
                let excess = entries.len() - MAX_PER_DOMAIN;
                for (_, key) in entries.into_iter().take(excess) {
                    self.cookies.remove(&key);
                }
            }
        }
        // Pass 3: total pressure, oldest first.
        if self.cookies.len() > MAX_TOTAL {
            let mut all: Vec<(u64, _)> = self
                .cookies
                .iter()
                .map(|(k, c)| (c.creation_unix, k.clone()))
                .collect();
            all.sort_by_key(|(creation, _)| *creation);
            let excess = self.cookies.len() - MAX_TOTAL;
            for (_, key) in all.into_iter().take(excess) {
                self.cookies.remove(&key);
            }
        }
    }

    fn key_for(cookie: &Cookie) -> (String, String, bool, String, String) {
        (
            cookie.partition_key.clone().unwrap_or_default(),
            cookie.domain.clone(),
            cookie.host_only,
            cookie.path.clone(),
            cookie.name.clone(),
        )
    }

    fn remove(&mut self, cookie: &Cookie) {
        let key = Self::key_for(cookie);
        self.cookies.remove(&key);
    }

    /// Returns cookies eligible for a request, sorted per RFC 6265bis §5.5:
    /// longer paths first, then earlier creation first.
    #[must_use]
    pub fn cookies_for(&self, request: &CookieRequest<'_>) -> Vec<&Cookie> {
        let host = request.host.to_ascii_lowercase();
        let path = request.path;
        let secure_scheme = request.secure_scheme;
        let same_site_for_cookies = request.same_site_for_cookies;
        let is_top_level_navigation = request.is_top_level_navigation;
        let safe_method = request.safe_method;
        let partition = request.partition;
        let has_storage_access = request.has_storage_access;
        let now_unix = request.now_unix;
        let policy = self.policy;
        let mut matched: Vec<&Cookie> = self
            .cookies
            .values()
            .filter(|c| {
                let expired = !c.session && c.expires_unix <= i64::try_from(now_unix).unwrap_or(0);
                if expired || c.secure && !secure_scheme {
                    return false;
                }
                if c.host_only && !c.domain.eq_ignore_ascii_case(&host) {
                    return false;
                }
                if !c.host_only && !domain_matches(&host, &c.domain) {
                    return false;
                }
                if !path_matches(path, &c.path) {
                    return false;
                }
                if let Some(cookie_partition) = c.partition_key.as_deref() {
                    let key_matches = partition.is_some_and(|top| cookie_partition == top);
                    if !(key_matches || (has_storage_access && same_site_for_cookies)) {
                        return false;
                    }
                } else if !same_site_for_cookies
                    && policy.third_party == ThirdPartyCookiePolicy::BlockUnpartitioned
                {
                    // Embedder-configured unpartitioned third-party cookie
                    // block (RFC 6265bis §7.2); CHIPS cookies are handled by
                    // the partition-key branch above.
                    return false;
                }
                samesite_allows_with_policy(
                    c,
                    same_site_for_cookies,
                    is_top_level_navigation,
                    safe_method,
                    now_unix,
                    policy,
                )
            })
            .collect();
        matched.sort_by(|a, b| {
            b.path
                .len()
                .cmp(&a.path.len())
                .then(a.creation_unix.cmp(&b.creation_unix))
        });
        matched
    }

    /// Renders the `Cookie` request header value. Spec: RFC 6265bis §5.5.
    #[must_use]
    pub fn cookie_header(cookies: &[&Cookie]) -> String {
        cookies
            .iter()
            .map(|c| format!("{}={}", c.name, c.value))
            .collect::<Vec<_>>()
            .join("; ")
    }

    /// Number of stored cookies (for capacity accounting).
    #[must_use]
    pub fn len(&self) -> usize {
        self.cookies.len()
    }

    /// Whether the store is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.cookies.is_empty()
    }

    /// Purges expired cookies. Spec: RFC 6265bis §6.1 removal semantics.
    pub fn purge_expired(&mut self, now_unix: u64) {
        self.cookies
            .retain(|_, c| c.session || c.expires_unix > i64::try_from(now_unix).unwrap_or(0));
    }

    /// Clears all cookies for one network partition key.
    /// Spec: SPEC.md §6 — partition-scoped network state.
    pub fn clear_partition(&mut self, key: &NetworkPartitionKey) {
        let serialized = format!(
            "{}://{}",
            key.top_level_site.scheme(),
            key.top_level_site.host()
        );
        self.cookies
            .retain(|_, c| c.partition_key.as_deref() != Some(serialized.as_str()));
    }

    /// Removes every cookie, partitioned or not.
    pub fn clear(&mut self) {
        self.cookies.clear();
    }

    /// Clears cookies matching `host` (for `Clear-Site-Data: "cookies"`).
    ///
    /// Spec: W3C Clear Site Data §4.3 (`clear cookies for origin`).
    pub fn clear_origin(&mut self, host: &str) {
        let host = host.to_ascii_lowercase();
        self.cookies.retain(|_, c| {
            if c.host_only {
                !c.domain.eq_ignore_ascii_case(&host)
            } else {
                !domain_matches(&host, &c.domain)
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_retrieves_basic_cookie() -> Result<(), CookieError> {
        let cookie = parse_set_cookie("id=abc; Path=/; HttpOnly", "example.com", "/", true, 1000)?;
        assert_eq!(cookie.name, "id");
        assert!(cookie.host_only);
        let mut store = CookieStore::default();
        store.store(cookie, None, 1000, true);
        fn req<'a>(host: &'a str, partition: Option<&'a str>) -> CookieRequest<'a> {
            CookieRequest {
                host,
                path: "/",
                secure_scheme: true,
                same_site_for_cookies: true,
                is_top_level_navigation: true,
                safe_method: true,
                partition,
                has_storage_access: false,
                now_unix: 1001,
            }
        }
        let found = store.cookies_for(&req("example.com", None));
        assert_eq!(found.len(), 1);
        assert_eq!(CookieStore::cookie_header(&found), "id=abc");
        assert_eq!(store.cookies_for(&req("sub.example.com", None)).len(), 0);
        Ok(())
    }

    #[test]
    fn enforces_samesite_none_requires_secure_and_domain() {
        assert!(matches!(
            parse_set_cookie("a=b; SameSite=None", "example.com", "/", true, 0),
            Err(CookieError::NoneRequiresSecure)
        ));
        assert!(matches!(
            parse_set_cookie("a=b; Domain=other.com", "example.com", "/", true, 0),
            Err(CookieError::DomainMismatch)
        ));
    }

    #[test]
    fn chips_partition_isolation() -> Result<(), CookieError> {
        let mut cookie = parse_set_cookie(
            "p=1; Partitioned; SameSite=None; Secure",
            "example.com",
            "/",
            true,
            0,
        )?;
        cookie.partition_key = Some(String::new());
        let mut store = CookieStore::default();
        store.store(cookie, Some("https://top-a.example".to_owned()), 0, true);
        fn req(partition: &str) -> CookieRequest<'_> {
            CookieRequest {
                host: "example.com",
                path: "/",
                secure_scheme: true,
                same_site_for_cookies: false,
                is_top_level_navigation: false,
                safe_method: false,
                partition: Some(partition),
                has_storage_access: false,
                now_unix: 1,
            }
        }
        let a = store.cookies_for(&req("https://top-a.example"));
        assert_eq!(a.len(), 1);
        let b = store.cookies_for(&req("https://top-b.example"));
        assert_eq!(b.len(), 0);
        Ok(())
    }

    #[test]
    fn path_and_domain_matching_rules() {
        assert!(domain_matches("www.example.com", "example.com"));
        assert!(!domain_matches("notexample.com", "example.com"));
        assert!(path_matches("/foo/bar", "/foo"));
        assert!(!path_matches("/foobar", "/foo"));
        assert_eq!(default_path("/a/b/c"), "/a/b");
        assert_eq!(default_path("/a"), "/");
    }

    #[test]
    fn expired_partitioned_cookie_is_removed_from_effective_partition() -> Result<(), CookieError> {
        // Regression: removal used to compute the key before assigning the
        // effective CHIPS partition, so the live cookie survived "deletion".
        fn reqp<'a>(partition: Option<&'a str>, now: u64) -> CookieRequest<'a> {
            CookieRequest {
                host: "example.com",
                path: "/",
                secure_scheme: true,
                same_site_for_cookies: true,
                is_top_level_navigation: true,
                safe_method: true,
                partition,
                has_storage_access: false,
                now_unix: now,
            }
        }
        let mut store = CookieStore::default();
        let live = parse_set_cookie(
            "sess=1; Partitioned; SameSite=None; Secure; Max-Age=10000",
            "example.com",
            "/",
            true,
            1000,
        )?;
        store.store(live, Some("site-a".to_owned()), 1000, true);
        assert_eq!(store.cookies_for(&reqp(Some("site-a"), 1001)).len(), 1);
        // Overwrite with an immediately-expired version in the same partition.
        let tombstone = parse_set_cookie(
            "sess=gone; Partitioned; SameSite=None; Secure; Max-Age=0",
            "example.com",
            "/",
            true,
            1001,
        )?;
        store.store(tombstone, Some("site-a".to_owned()), 1001, true);
        assert_eq!(
            store.cookies_for(&reqp(Some("site-a"), 1002)).len(),
            0,
            "expired overwrite must evict the partitioned cookie"
        );
        Ok(())
    }

    #[test]
    fn pre_1970_expires_means_already_expired_not_session() -> Result<(), CookieError> {
        // RFC 6265bis §5.1.1 parses 1965 dates fine; the epoch is negative, so
        // the cookie is born expired. The unsigned-era bug made it a session cookie.
        let cookie = parse_set_cookie(
            "old=1; Expires=Wed, 01 Jan 1965 00:00:00 GMT",
            "example.com",
            "/",
            true,
            1000,
        )?;
        assert!(
            !cookie.session,
            "parsed Expires must clear the session flag"
        );
        assert!(cookie.expires_unix < 0, "pre-1970 epoch must be negative");
        let mut store = CookieStore::default();
        store.store(cookie, None, 1000, true);
        fn req(now: u64) -> CookieRequest<'static> {
            CookieRequest {
                host: "example.com",
                path: "/",
                secure_scheme: true,
                same_site_for_cookies: true,
                is_top_level_navigation: true,
                safe_method: true,
                partition: None,
                has_storage_access: false,
                now_unix: now,
            }
        }
        assert_eq!(
            store.cookies_for(&req(1001)).len(),
            0,
            "already-expired cookie must never be sent"
        );
        Ok(())
    }

    #[test]
    fn max_age_precedence_is_order_independent() -> Result<(), CookieError> {
        // Max-Age beats Expires in EITHER order (RFC 6265bis §5.5). A zero
        // Max-Age must expire the cookie even when a far-future Expires follows
        // or precedes it.
        let future = "Expires=Sun, 06 Nov 2094 08:49:37 GMT";
        let a = parse_set_cookie(
            &format!("k=1; Max-Age=0; {future}"),
            "example.com",
            "/",
            true,
            1000,
        )?;
        let b = parse_set_cookie(
            &format!("k=1; {future}; Max-Age=0"),
            "example.com",
            "/",
            true,
            1000,
        )?;
        assert_eq!(a.expires_unix, -1, "Max-Age=0 wins when it comes first");
        assert_eq!(b.expires_unix, -1, "Max-Age=0 wins when it comes last");
        // Positive Max-Age likewise overrides a past Expires in either order.
        let past = "Expires=Wed, 01 Jan 2020 00:00:00 GMT";
        let c = parse_set_cookie(
            &format!("k=1; {past}; Max-Age=5000"),
            "example.com",
            "/",
            true,
            1000,
        )?;
        assert_eq!(c.expires_unix, 6000);
        Ok(())
    }

    #[test]
    fn public_suffix_domains_are_rejected() {
        // RFC 6265bis §5.6 regression: Domain attributes naming public suffixes
        // must abort — otherwise hostile subdomains plant cross-registrant cookies.
        // Uses the REAL PSL: co.uk is a suffix; appspot.com is a private suffix;
        // city.kawasaki.jp is an exception rule and NOT a suffix.
        assert_eq!(
            parse_set_cookie("a=1; Domain=co.uk", "www.example.co.uk", "/", true, 1000).map(|_| ()),
            Err(CookieError::PublicSuffixDomain)
        );
        assert_eq!(
            parse_set_cookie(
                "a=1; Domain=appspot.com",
                "foo.appspot.com",
                "/",
                true,
                1000
            )
            .map(|_| ()),
            Err(CookieError::PublicSuffixDomain)
        );
        // Exception-rule domains are registrable, not suffixes — allowed.
        assert!(
            parse_set_cookie(
                "a=1; Domain=city.kawasaki.jp",
                "city.kawasaki.jp",
                "/",
                true,
                1000
            )
            .is_ok()
        );
        // Ordinary registrable parent domains still work.
        assert!(
            parse_set_cookie(
                "a=1; Domain=example.co.uk",
                "www.example.co.uk",
                "/",
                true,
                1000
            )
            .is_ok()
        );
    }

    #[test]
    fn insecure_channel_cannot_overlay_secure_cookie() {
        // RFC 6265bis §5.6 regression: a cleartext response must never replace a
        // Secure cookie — that is a network-attacker session fixation primitive.
        let mut store = CookieStore::default();
        let secure_cookie = parse_set_cookie("sess=secret; Secure", "example.com", "/", true, 1000)
            .unwrap_or_else(|_| unreachable!("parse"));
        store.store(secure_cookie, None, 1000, true);
        // Cleartext overwrite attempt with same name/domain/path, no Secure flag.
        let attacker = parse_set_cookie("sess=evil", "example.com", "/", false, 1001)
            .unwrap_or_else(|_| unreachable!("parse"));
        store.store(attacker, None, 1001, false);
        let req = CookieRequest {
            host: "example.com",
            path: "/",
            secure_scheme: true,
            same_site_for_cookies: true,
            is_top_level_navigation: true,
            safe_method: true,
            partition: None,
            has_storage_access: false,
            now_unix: 1002,
        };
        let cookies = store.cookies_for(&req);
        assert_eq!(cookies.len(), 1);
        assert_eq!(
            cookies.first().map(|c| c.value.as_str()),
            Some("secret"),
            "secure cookie must survive the cleartext overlay attempt"
        );
        // A LEGITIMATE secure-channel update still replaces.
        let update = parse_set_cookie("sess=newsecret; Secure", "example.com", "/", true, 1002)
            .unwrap_or_else(|_| unreachable!("parse"));
        store.store(update, None, 1002, true);
        let cookies = store.cookies_for(&req);
        assert_eq!(cookies.first().map(|c| c.value.as_str()), Some("newsecret"));
    }

    #[test]
    fn capacity_eviction_removes_expired_then_oldest() {
        // RFC 6265bis §6.1 regression: stores must not grow without bound.
        let mut store = CookieStore::default();
        // Plant 55 distinct cookies on the same registrable domain — over the
        // 50-per-domain minimum — oldest first.
        for index in 0..55u64 {
            let set = format!("c{index}=v; Path=/");
            let cookie = parse_set_cookie(&set, "example.com", "/", true, 1000)
                .unwrap_or_else(|_| unreachable!("parse"));
            store.store(cookie, None, 1000 + index, true);
        }
        let count = store
            .cookies_for(&CookieRequest {
                host: "example.com",
                path: "/",
                secure_scheme: true,
                same_site_for_cookies: true,
                is_top_level_navigation: true,
                safe_method: true,
                partition: None,
                has_storage_access: false,
                now_unix: 2000,
            })
            .len();
        assert!(count <= 50, "per-domain cap must hold, got {count}");
        assert!(
            count >= 45,
            "eviction must not destroy within-limit cookies, got {count}"
        );
    }

    #[test]
    fn cleartext_max_age_zero_cannot_evict_or_fixate_secure_cookie() -> Result<(), CookieError> {
        // RFC 6265bis §5.7: 2-step cleartext Max-Age=0 tombstone + fixation
        // bypass MUST fail — secure cookie must remain intact.
        let mut store = CookieStore::default();
        let secure_cookie = parse_set_cookie(
            "sess=victim_secret; Secure; Path=/",
            "example.com",
            "/",
            true,
            1000,
        )?;
        store.store(secure_cookie, None, 1000, true);

        let tombstone = parse_set_cookie(
            "sess=dead; Max-Age=0; Path=/",
            "example.com",
            "/",
            false,
            1001,
        )?;
        store.store(tombstone, None, 1001, false);

        let evil = parse_set_cookie("sess=attacker; Path=/", "example.com", "/", false, 1002)?;
        store.store(evil, None, 1002, false);

        let req = CookieRequest {
            host: "example.com",
            path: "/",
            secure_scheme: true,
            same_site_for_cookies: true,
            is_top_level_navigation: true,
            safe_method: true,
            partition: None,
            has_storage_access: false,
            now_unix: 1003,
        };
        let found = store.cookies_for(&req);
        assert_eq!(found.len(), 1);
        assert_eq!(
            found.first().map(|c| c.value.as_str()),
            Some("victim_secret")
        );
        assert!(found.first().is_some_and(|c| c.secure));

        // Subdomain cleartext Max-Age=0 tombstone targeting parent Domain=example.com
        let parent_sec = parse_set_cookie(
            "auth=topsecret; Domain=example.com; Secure; Path=/",
            "app.example.com",
            "/",
            true,
            1000,
        )?;
        store.store(parent_sec, None, 1000, true);
        let sub_tombstone = parse_set_cookie(
            "auth=x; Domain=example.com; Max-Age=0; Path=/",
            "insecure.example.com",
            "/",
            false,
            1001,
        )?;
        store.store(sub_tombstone, None, 1001, false);
        let req_sub = CookieRequest {
            host: "app.example.com",
            path: "/",
            secure_scheme: true,
            same_site_for_cookies: true,
            is_top_level_navigation: true,
            safe_method: true,
            partition: None,
            has_storage_access: false,
            now_unix: 1002,
        };
        let found_sub = store.cookies_for(&req_sub);
        assert_eq!(found_sub.len(), 1);
        assert_eq!(
            found_sub.first().map(|c| c.value.as_str()),
            Some("topsecret")
        );
        Ok(())
    }

    #[test]
    fn ip_literal_domain_chips_and_cookie_prefixes_enforced() {
        // IPv4 and IPv6 literals must reject Domain= attributes.
        assert_eq!(
            parse_set_cookie("a=1; Domain=0.1", "127.0.0.1", "/", true, 1000),
            Err(CookieError::DomainMismatch)
        );
        assert_eq!(
            parse_set_cookie("a=1; Domain=::1", "[::1]", "/", true, 1000),
            Err(CookieError::DomainMismatch)
        );

        // CHIPS: Partitioned requires Secure + secure scheme.
        assert_eq!(
            parse_set_cookie("p=1; Partitioned", "example.com", "/", false, 1000),
            Err(CookieError::PartitionedRequiresSecure)
        );
        assert_eq!(
            parse_set_cookie("p=1; Partitioned", "example.com", "/", true, 1000),
            Err(CookieError::PartitionedRequiresSecure)
        );
        assert!(
            parse_set_cookie("p=1; Partitioned; Secure", "example.com", "/", true, 1000).is_ok()
        );

        // __Secure- requires Secure + secure scheme.
        assert_eq!(
            parse_set_cookie("__Secure-sid=evil", "example.com", "/", false, 1000),
            Err(CookieError::PrefixViolation)
        );
        assert_eq!(
            parse_set_cookie("__Secure-sid=evil", "example.com", "/", true, 1000),
            Err(CookieError::PrefixViolation)
        );
        assert!(
            parse_set_cookie("__Secure-sid=ok; Secure", "example.com", "/", true, 1000).is_ok()
        );

        // __Host- requires Secure + secure scheme + no Domain + Path=/.
        assert_eq!(
            parse_set_cookie(
                "__Host-sid=evil; Domain=example.com; Path=/sub",
                "example.com",
                "/",
                false,
                1000
            ),
            Err(CookieError::PrefixViolation)
        );
        assert_eq!(
            parse_set_cookie(
                "__Host-sid=evil; Secure; Domain=example.com; Path=/",
                "example.com",
                "/",
                true,
                1000
            ),
            Err(CookieError::PrefixViolation)
        );
        assert_eq!(
            parse_set_cookie(
                "__Host-sid=evil; Secure; Path=/sub",
                "example.com",
                "/",
                true,
                1000
            ),
            Err(CookieError::PrefixViolation)
        );
        assert_eq!(
            parse_set_cookie("__Host-sid=evil; Secure", "example.com", "/", true, 1000),
            Err(CookieError::PrefixViolation)
        );
        assert!(
            parse_set_cookie(
                "__Host-sid=ok; Secure; Path=/",
                "example.com",
                "/",
                true,
                1000
            )
            .is_ok()
        );
        // RFC 6265bis §4.1.3: the prefix match is case-sensitive.
        assert!(parse_set_cookie("__secure-sid=ok", "example.com", "/", true, 1000).is_ok());
        assert!(parse_set_cookie("__host-sid=ok", "example.com", "/", true, 1000).is_ok());
    }

    #[test]
    fn over_limit_cookie_is_rejected_not_truncated() {
        // RFC 6265bis §6.1: an over-limit cookie-octet sequence is refused whole.
        // Truncating it would change the value the server stored.
        let too_big = format!("n={}", "v".repeat(4096));
        assert_eq!(
            parse_set_cookie(&too_big, "example.com", "/", true, 1000),
            Err(CookieError::TooLarge)
        );
        let exact = format!("n={}", "v".repeat(4095));
        let cookie = parse_set_cookie(&exact, "example.com", "/", true, 1000)
            .unwrap_or_else(|_| unreachable!("4096 octets is the required minimum"));
        assert_eq!(cookie.value.len(), 4095);
        assert!(cookie.value.chars().all(|ch| ch == 'v'));
    }

    #[test]
    fn cookie_value_quotes_and_max_age_grammar_are_strict() -> Result<(), CookieError> {
        // RFC 6265bis §5.5: a matching DQUOTE pair is permitted; a stray quote
        // is not a cookie-octet.
        let quoted = parse_set_cookie("q=\"abc\"", "example.com", "/", true, 1000)?;
        assert_eq!(quoted.value, "abc");
        assert_eq!(
            parse_set_cookie("q=\"abc", "example.com", "/", true, 1000),
            Err(CookieError::InvalidCharacters)
        );
        assert_eq!(
            parse_set_cookie("q=abc\"", "example.com", "/", true, 1000),
            Err(CookieError::InvalidCharacters)
        );
        // Max-Age grammar is [ "-" ] 1*DIGIT: '+' and trailing junk are invalid
        // and ignored (the cookie remains a session cookie).
        let plus = parse_set_cookie("a=1; Max-Age=+10", "example.com", "/", true, 1000)?;
        assert!(plus.session);
        let junk = parse_set_cookie("a=1; Max-Age=10x", "example.com", "/", true, 1000)?;
        assert!(junk.session);
        let negative_zero = parse_set_cookie("a=1; Max-Age=-0", "example.com", "/", true, 1000)?;
        assert!(!negative_zero.session);
        assert!(negative_zero.expires_unix < 0);
        Ok(())
    }

    #[test]
    fn default_path_requires_absolute_path() {
        // RFC 6265bis §5.1.4: a non-slash-prefixed request path yields "/".
        assert_eq!(default_path("relative/a/b"), "/");
        assert_eq!(default_path("/a/b/c"), "/a/b");
    }

    #[test]
    fn public_suffix_domain_equal_to_host_becomes_host_only() -> Result<(), CookieError> {
        // RFC 6265bis §5.6: Domain naming the request host itself (even when
        // that host is a public suffix) stores a host-only cookie instead of
        // being rejected; a different public suffix is still rejected.
        let cookie = parse_set_cookie("a=1; Domain=appspot.com", "appspot.com", "/", true, 1000)?;
        assert!(cookie.host_only);
        let mut store = CookieStore::default();
        store.store(cookie, None, 1000, true);
        fn req(host: &str) -> CookieRequest<'_> {
            CookieRequest {
                host,
                path: "/",
                secure_scheme: true,
                same_site_for_cookies: true,
                is_top_level_navigation: true,
                safe_method: true,
                partition: None,
                has_storage_access: false,
                now_unix: 1001,
            }
        }
        assert_eq!(store.cookies_for(&req("appspot.com")).len(), 1);
        assert_eq!(store.cookies_for(&req("foo.appspot.com")).len(), 0);
        Ok(())
    }

    #[test]
    fn partitioned_cookie_without_partition_is_not_stored_in_unpartitioned_slot()
    -> Result<(), CookieError> {
        let mut store = CookieStore::default();
        let plain = parse_set_cookie("p=plain; Path=/", "example.com", "/", true, 1000)?;
        store.store(plain, None, 1000, true);
        let partitioned = parse_set_cookie(
            "p=chips; Partitioned; SameSite=None; Secure; Path=/",
            "example.com",
            "/",
            true,
            1001,
        )?;
        store.store(partitioned, None, 1001, true);
        let req = CookieRequest {
            host: "example.com",
            path: "/",
            secure_scheme: true,
            same_site_for_cookies: true,
            is_top_level_navigation: true,
            safe_method: true,
            partition: None,
            has_storage_access: false,
            now_unix: 1002,
        };
        let found = store.cookies_for(&req);
        assert_eq!(found.len(), 1);
        assert_eq!(found.first().map(|c| c.value.as_str()), Some("plain"));
        Ok(())
    }

    #[test]
    fn cookie_retrieval_host_and_domain_are_case_insensitive() -> Result<(), CookieError> {
        let cookie = parse_set_cookie(
            "id=abc; Domain=Example.COM",
            "www.example.com",
            "/",
            true,
            1000,
        )?;
        assert_eq!(cookie.domain, "example.com");
        let mut store = CookieStore::default();
        store.store(cookie, None, 1000, true);
        let req = CookieRequest {
            host: "WWW.EXAMPLE.COM",
            path: "/",
            secure_scheme: true,
            same_site_for_cookies: true,
            is_top_level_navigation: true,
            safe_method: true,
            partition: None,
            has_storage_access: false,
            now_unix: 1001,
        };
        assert_eq!(store.cookies_for(&req).len(), 1);
        assert!(domain_matches("WWW.Example.Com", "example.com"));
        Ok(())
    }

    #[test]
    fn samesite_parsing_distinguishes_default_from_explicit_values() -> Result<(), CookieError> {
        assert_eq!(
            parse_set_cookie("a=1", "example.com", "/", true, 1000)?.same_site,
            SameSite::Default
        );
        assert_eq!(
            parse_set_cookie("a=1; SameSite=Lax", "example.com", "/", true, 1000)?.same_site,
            SameSite::Lax
        );
        assert_eq!(
            parse_set_cookie("a=1; SameSite=None; Secure", "example.com", "/", true, 1000)?
                .same_site,
            SameSite::None
        );
        assert_eq!(
            parse_set_cookie("a=1; SameSite=bogus", "example.com", "/", true, 1000)?.same_site,
            SameSite::Default
        );
        // RFC 6265bis §5.6 step 17: the last SameSite attribute wins; an
        // invalid final value yields Default, not an explicit Lax.
        assert_eq!(
            parse_set_cookie(
                "a=1; SameSite=None; SameSite=bogus; Secure",
                "example.com",
                "/",
                true,
                1000
            )?
            .same_site,
            SameSite::Default
        );
        assert_eq!(
            parse_set_cookie(
                "a=1; SameSite=bogus; SameSite=Strict",
                "example.com",
                "/",
                true,
                1000
            )?
            .same_site,
            SameSite::Strict
        );
        Ok(())
    }

    #[test]
    fn lax_allowing_unsafe_applies_only_to_fresh_default_cookies() -> Result<(), CookieError> {
        fn req(unsafe_method: bool, top_level: bool, now: u64) -> CookieRequest<'static> {
            CookieRequest {
                host: "example.com",
                path: "/",
                secure_scheme: true,
                same_site_for_cookies: false,
                is_top_level_navigation: top_level,
                safe_method: !unsafe_method,
                partition: None,
                has_storage_access: false,
                now_unix: now,
            }
        }
        // Default (no SameSite attribute) cookie created at t=1000.
        let mut store = CookieStore::default();
        let cookie = parse_set_cookie("d=1; Max-Age=100000", "example.com", "/", true, 1000)?;
        assert_eq!(cookie.same_site, SameSite::Default);
        store.store(cookie, None, 1000, true);

        // Fresh within the 120s window: cross-site top-level POST is allowed by
        // the Lax-allowing-unsafe compatibility mode (§5.5.7.2).
        assert_eq!(store.cookies_for(&req(true, true, 1001)).len(), 1);
        assert_eq!(store.cookies_for(&req(true, true, 1120)).len(), 1);
        // Past the window it behaves as Lax: unsafe top-level POST blocked,
        // safe top-level GET allowed.
        assert_eq!(store.cookies_for(&req(true, true, 1121)).len(), 0);
        assert_eq!(store.cookies_for(&req(false, true, 1121)).len(), 1);
        // Non-top-level unsafe requests are never allowed by the mode.
        assert_eq!(store.cookies_for(&req(true, false, 1001)).len(), 0);
        // Policy can disable the compatibility mode entirely.
        store.policy.lax_allowing_unsafe = false;
        assert_eq!(store.cookies_for(&req(true, true, 1001)).len(), 0);
        assert_eq!(store.cookies_for(&req(false, true, 1001)).len(), 1);

        // Explicit SameSite=Lax never gets the unsafe exception, even when fresh.
        let mut explicit = CookieStore::default();
        let lax = parse_set_cookie(
            "l=1; SameSite=Lax; Max-Age=100000",
            "example.com",
            "/",
            true,
            1000,
        )?;
        explicit.store(lax, None, 1000, true);
        assert_eq!(explicit.cookies_for(&req(true, true, 1001)).len(), 0);

        // Replacing a cookie preserves its original creation-time (§5.6 step
        // 23.3), so refreshing the value cannot reset the compatibility window.
        let replacement = parse_set_cookie("d=2; Max-Age=100000", "example.com", "/", true, 5000)?;
        store.policy.lax_allowing_unsafe = true;
        store.store(replacement, None, 5000, true);
        assert_eq!(store.cookies_for(&req(true, true, 5010)).len(), 0);
        Ok(())
    }

    #[test]
    fn third_party_cookie_policy_blocks_only_unpartitioned_cross_site_cookies()
    -> Result<(), CookieError> {
        let mut store = CookieStore::default();
        let plain = parse_set_cookie(
            "u=1; SameSite=None; Secure; Max-Age=100000",
            "example.com",
            "/",
            true,
            1000,
        )?;
        store.store(plain, None, 1000, true);
        let chips = parse_set_cookie(
            "p=1; Partitioned; SameSite=None; Secure; Max-Age=100000",
            "example.com",
            "/",
            true,
            1000,
        )?;
        store.store(chips, Some("https://top.example".to_owned()), 1000, true);

        let make_req = |same_site: bool, partition: Option<&'static str>| CookieRequest {
            host: "example.com",
            path: "/",
            secure_scheme: true,
            same_site_for_cookies: same_site,
            is_top_level_navigation: true,
            safe_method: true,
            partition,
            has_storage_access: false,
            now_unix: 1001,
        };
        // Default policy Allow: both unpartitioned and partitioned match.
        assert_eq!(
            store
                .cookies_for(&make_req(false, Some("https://top.example")))
                .len(),
            2
        );
        // BlockUnpartitioned removes only the unpartitioned cookie; CHIPS
        // still matches its partition key.
        store.policy.third_party = ThirdPartyCookiePolicy::BlockUnpartitioned;
        let found = store.cookies_for(&make_req(false, Some("https://top.example")));
        assert_eq!(found.len(), 1);
        assert_eq!(found.first().map(|c| c.name.as_str()), Some("p"));
        // Without a matching partition key, partitioned cookies stay blocked.
        assert_eq!(store.cookies_for(&make_req(false, None)).len(), 0);
        // Same-site requests still receive the unpartitioned cookie.
        let same_site = store.cookies_for(&make_req(true, None));
        assert_eq!(same_site.len(), 1);
        assert_eq!(same_site.first().map(|c| c.name.as_str()), Some("u"));
        Ok(())
    }
}
