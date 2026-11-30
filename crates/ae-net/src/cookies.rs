//! RFC 6265bis cookie parsing, storage, and retrieval with CHIPS partition keys
//! and Storage Access API integration points.
//!
//! Spec: RFC 6265bis-13 (draft-ietf-httpbis-rfc6265bis) §4–§6, CHIPS
//! (draft-cutler-httpbis-partitioned-cookies), Storage Access API.

use std::collections::BTreeMap;
use std::fmt;

use crate::partition::NetworkPartitionKey;

/// `SameSite` attribute values. Spec: RFC 6265bis §4.1.2.7.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SameSite {
    Lax,
    Strict,
    None,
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
    pub expires_unix: u64,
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
    /// Cookie exceeds implementation limits.
    TooLarge,
}

impl fmt::Display for CookieError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidCharacters => f.write_str("invalid characters in cookie"),
            Self::DomainMismatch => f.write_str("cookie domain mismatch"),
            Self::NoneRequiresSecure => f.write_str("SameSite=None requires Secure"),
            Self::TooLarge => f.write_str("cookie too large"),
        }
    }
}
impl std::error::Error for CookieError {}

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
    let value = value.trim().trim_matches('"').to_owned();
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
    let mut secure = false;
    let mut http_only = false;
    let mut same_site = SameSite::Lax;
    let mut session = true;
    let mut expires_unix = 0u64;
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
                if !(request == candidate || request.ends_with(&format!(".{candidate}"))) {
                    return Err(CookieError::DomainMismatch);
                }
                domain = candidate;
                host_only = false;
            }
            "path" => {
                if attr_value.starts_with('/') {
                    attr_value.clone_into(&mut path);
                }
            }
            "secure" => secure = true,
            "httponly" => http_only = true,
            "samesite" => {
                same_site = match attr_value.to_ascii_lowercase().as_str() {
                    "strict" => SameSite::Strict,
                    "none" => SameSite::None,
                    _ => SameSite::Lax,
                };
            }
            "max-age" => {
                if let Ok(delta) = attr_value.parse::<i64>() {
                    if delta <= 0 {
                        session = false;
                        expires_unix = 0; // immediately expired
                    } else {
                        session = false;
                        expires_unix = now_unix.saturating_add(u64::try_from(delta).unwrap_or(0));
                    }
                }
            }
            "expires" => {
                // RFC 6265bis §5.1.1 date parsing is performed by ae-url's time machinery in
                // production; here numeric epoch values are accepted for deterministic use.
                if let Ok(epoch) = attr_value.parse::<u64>() {
                    session = false;
                    expires_unix = epoch;
                }
            }
            "partitioned" => partitioned = true,
            _ => {}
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
        expires_unix,
        partition_key: if partitioned {
            Some(String::new())
        } else {
            None
        },
        creation_unix: now_unix,
    })
}

/// Default path algorithm. Spec: RFC 6265bis §5.1.4.
#[must_use]
pub fn default_path(request_path: &str) -> String {
    if !request_path.starts_with('/') || request_path.matches('/').count() == 1 {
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
    host == domain
        || (host.ends_with(&format!(".{domain}")) && host.parse::<std::net::IpAddr>().is_err())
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
#[must_use]
pub fn samesite_allows(
    cookie: &Cookie,
    same_site_for_cookies: bool,
    is_top_level_navigation: bool,
    safe_method: bool,
) -> bool {
    match cookie.same_site {
        SameSite::None => true,
        SameSite::Lax => same_site_for_cookies || (is_top_level_navigation && safe_method),
        SameSite::Strict => same_site_for_cookies,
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

/// Partitioned cookie store keyed by (partition, domain, path, name).
/// Spec: RFC 6265bis §6.1 storage model + CHIPS partition dimension.
#[derive(Debug, Default)]
pub struct CookieStore {
    cookies: BTreeMap<(String, String, String, String), Cookie>,
}

impl CookieStore {
    /// Inserts or replaces a cookie; expired cookies are removed.
    /// The CHIPS partition key is the caller-computed serialized top-level site.
    pub fn store(&mut self, mut cookie: Cookie, partition: Option<String>, now_unix: u64) {
        if !cookie.session && cookie.expires_unix <= now_unix {
            self.remove(&cookie, partition.as_deref());
            return;
        }
        if cookie.partition_key.is_some() {
            cookie.partition_key = partition;
        }
        let key = Self::key_for(&cookie);
        self.cookies.insert(key, cookie);
    }

    fn key_for(cookie: &Cookie) -> (String, String, String, String) {
        (
            cookie.partition_key.clone().unwrap_or_default(),
            cookie.domain.clone(),
            cookie.path.clone(),
            cookie.name.clone(),
        )
    }

    fn remove(&mut self, cookie: &Cookie, _partition: Option<&str>) {
        let key = Self::key_for(cookie);
        self.cookies.remove(&key);
    }

    /// Returns cookies eligible for a request, sorted per RFC 6265bis §5.5:
    /// longer paths first, then earlier creation first.
    #[must_use]
    pub fn cookies_for(&self, request: &CookieRequest<'_>) -> Vec<&Cookie> {
        let host = request.host;
        let path = request.path;
        let secure_scheme = request.secure_scheme;
        let same_site_for_cookies = request.same_site_for_cookies;
        let is_top_level_navigation = request.is_top_level_navigation;
        let safe_method = request.safe_method;
        let partition = request.partition;
        let has_storage_access = request.has_storage_access;
        let now_unix = request.now_unix;
        let mut matched: Vec<&Cookie> = self
            .cookies
            .values()
            .filter(|c| {
                let expired = !c.session && c.expires_unix <= now_unix;
                if expired || c.secure && !secure_scheme {
                    return false;
                }
                if c.host_only && c.domain != host {
                    return false;
                }
                if !c.host_only && !domain_matches(host, &c.domain) {
                    return false;
                }
                if !path_matches(path, &c.path) {
                    return false;
                }
                if c.partition_key.is_some() {
                    let key_matches = c.partition_key.as_deref().unwrap_or_default()
                        == partition.unwrap_or_default();
                    if !(key_matches || (has_storage_access && same_site_for_cookies)) {
                        return false;
                    }
                }
                if !samesite_allows(
                    c,
                    same_site_for_cookies,
                    is_top_level_navigation,
                    safe_method,
                ) {
                    return false;
                }
                true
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
            .retain(|_, c| c.session || c.expires_unix > now_unix);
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
        store.store(cookie, None, 1000);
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
        store.store(cookie, Some("https://top-a.example".to_owned()), 0);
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
}
