//! RFC 9111 HTTP cache with RFC 9110 semantics and SPEC.md §6 partitioning.
//!
//! The cache is keyed by (partition key, method, URI) — never shared across
//! network partitions — and implements freshness lifetime calculation,
//! heuristic freshness, invalidation, and revalidation metadata.
//!
//! Spec: RFC 9111 (Caching), RFC 9110 §9 (methods), SPEC.md §6 (partitioning).

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ae_base::{SiteKey, StoragePartitionId};
use ae_url::Url;

use crate::address::AddressSpace;
use crate::cache_disk::{DiskCache, DiskCacheKey, DiskEntryData, DiskIndexRecord, disk_key_hash};
use crate::headers::{HeaderName, Headers};
use crate::partition::NetworkPartitionKey;
use crate::range::{ByteRange, ContentRange};

/// Default in-memory HTTP cache budget (64 MiB).
pub const DEFAULT_MAX_MEMORY_BYTES: usize = 64 * 1024 * 1024;
/// Default on-disk HTTP cache budget (512 MiB).
pub const DEFAULT_MAX_DISK_BYTES: usize = 512 * 1024 * 1024;

/// Partition key for the HTTP cache: `(StoragePartitionId, TopLevelSite, FrameSite)`.
///
/// Spec: Aux Engine SPEC §6 (HTTP cache double-keyed partitioning).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CachePartitionKey {
    /// Storage/profile partition minted by the kernel.
    pub storage_partition: StoragePartitionId,
    /// Schemeful top-level site.
    pub top_level_site: SiteKey,
    /// Schemeful requesting frame site.
    pub frame_site: SiteKey,
}

impl CachePartitionKey {
    /// Derives the HTTP cache partition key from a [`NetworkPartitionKey`].
    #[must_use]
    pub fn from_network(key: &NetworkPartitionKey) -> Self {
        Self {
            storage_partition: key.storage_partition,
            top_level_site: key.top_level_site.clone(),
            frame_site: key.frame_site.clone(),
        }
    }
}

type CacheBucketKey = (CachePartitionKey, String, String);

/// Kind of compiled side entry attached to an HTTP cache entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CodeCacheKind {
    /// Compiled JS bytecode/snapshot artifact.
    JsBytecode = 1,
    /// Compiled WebAssembly module artifact.
    WasmModule = 2,
    /// Embedder-defined compiled side artifact.
    Other = 3,
}

impl CodeCacheKind {
    pub(crate) const fn as_byte(self) -> u8 {
        self as u8
    }

    pub(crate) const fn from_byte(raw: u8) -> Option<Self> {
        match raw {
            1 => Some(Self::JsBytecode),
            2 => Some(Self::WasmModule),
            3 => Some(Self::Other),
            _ => None,
        }
    }
}

/// Compiled side entry persisted alongside a complete HTTP cache entry.
///
/// Automatically invalidated when the owning HTTP response is replaced,
/// evicted, invalidated, or cleared by `Clear-Site-Data`. Preserved across
/// `304 Not Modified` revalidations because the resource body is unchanged.
#[derive(Debug, Clone)]
pub struct CodeCacheEntry {
    /// Artifact family.
    pub kind: CodeCacheKind,
    /// Engine/version fingerprint checked on lookup so stale artifacts are rejected.
    pub tag: u64,
    /// Serialized artifact bytes shared via `Arc`.
    pub bytes: Arc<[u8]>,
}

/// Query-parameter matching mode for `No-Vary-Search`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoVarySearchParams {
    /// All query parameters are significant.
    None,
    /// All query parameters are ignored (`params` / `params=?1`).
    All,
    /// All query parameters except the listed decoded names are ignored (`params, except=(...)`).
    Except(Vec<String>),
    /// Only the listed decoded parameter names are ignored (`params=(...)`).
    Ignore(Vec<String>),
}

/// Parsed `No-Vary-Search` response header policy.
///
/// Spec: `draft-ietf-httpbis-no-vary-search` (RFC 8941 Structured Fields dictionary).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoVarySearch {
    /// When true, parameter order differences do not create cache misses (`key-order`).
    pub key_order: bool,
    /// Which query parameters are ignored during matching.
    pub params: NoVarySearchParams,
}

impl NoVarySearch {
    /// Parses a `No-Vary-Search` field value. Returns `None` on malformed syntax
    /// or when `except` is present without `params=?1`.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return None;
        }
        let mut key_order = false;
        let mut params_bool: Option<bool> = None;
        let mut params_list: Option<Vec<String>> = None;
        let mut except_list: Option<Vec<String>> = None;

        for member in split_top_level(trimmed, ',') {
            let member = member.trim();
            if member.is_empty() {
                return None;
            }
            let (raw_key, raw_val) = match split_top_level_once(member, '=') {
                Some((k, v)) => (k.trim(), Some(v.trim())),
                None => (member, None),
            };
            match raw_key {
                "key-order" => match raw_val {
                    None | Some("?1") => key_order = true,
                    Some("?0") => key_order = false,
                    _ => return None,
                },
                "params" => match raw_val {
                    None | Some("?1") => {
                        params_bool = Some(true);
                        params_list = None;
                    }
                    Some("?0") => {
                        params_bool = Some(false);
                        params_list = None;
                    }
                    Some(list) if list.starts_with('(') && list.ends_with(')') => {
                        params_bool = None;
                        params_list = Some(parse_sf_string_list(list)?);
                    }
                    _ => return None,
                },
                "except" => {
                    let list = raw_val?;
                    if !list.starts_with('(') || !list.ends_with(')') {
                        return None;
                    }
                    except_list = Some(parse_sf_string_list(list)?);
                }
                _ => {
                    // Forward-compatibility: ignore unknown dictionary members.
                }
            }
        }

        let params = if let Some(except) = except_list {
            if params_bool != Some(true) {
                return None;
            }
            NoVarySearchParams::Except(except)
        } else if let Some(ignore) = params_list {
            NoVarySearchParams::Ignore(ignore)
        } else if params_bool == Some(true) {
            NoVarySearchParams::All
        } else {
            NoVarySearchParams::None
        };
        Some(Self { key_order, params })
    }

    /// Parses the combined `No-Vary-Search` header from `headers`, if present.
    #[must_use]
    pub fn from_headers(headers: &Headers) -> Option<Self> {
        let combined = header_combined(headers, "no-vary-search")?;
        Self::parse(&combined)
    }

    /// Returns whether `stored_uri` and `request_uri` are equivalent under this rule.
    #[must_use]
    pub fn matches_uris(&self, stored_uri: &str, request_uri: &str) -> bool {
        let (stored_base, stored_query) = split_base_and_query(stored_uri);
        let (req_base, req_query) = split_base_and_query(request_uri);
        if stored_base != req_base {
            return false;
        }
        if matches!(self.params, NoVarySearchParams::All) {
            return true;
        }
        let mut stored_pairs = self.filter_query(stored_query);
        let mut req_pairs = self.filter_query(req_query);
        if self.key_order {
            stored_pairs.sort();
            req_pairs.sort();
        }
        stored_pairs == req_pairs
    }

    fn filter_query(&self, query: Option<&str>) -> Vec<(String, String)> {
        let Some(query) = query else {
            return Vec::new();
        };
        query
            .split('&')
            .filter(|part| !part.is_empty())
            .filter_map(|part| {
                let (raw_k, raw_v) = part.split_once('=').unwrap_or((part, ""));
                let key = decode_query_component(raw_k);
                let keep = match &self.params {
                    NoVarySearchParams::None => true,
                    NoVarySearchParams::All => false,
                    NoVarySearchParams::Ignore(list) => !list.iter().any(|item| item == &key),
                    NoVarySearchParams::Except(list) => list.iter().any(|item| item == &key),
                };
                keep.then(|| (key, decode_query_component(raw_v)))
            })
            .collect()
    }
}

/// Returns `uri` stripped of its query string (`?...`) and fragment (`#...`).
#[must_use]
pub fn uri_without_query_or_fragment(uri: &str) -> &str {
    split_base_and_query(uri).0
}

fn split_base_and_query(uri: &str) -> (&str, Option<&str>) {
    let without_fragment = uri.split('#').next().unwrap_or(uri);
    match without_fragment.split_once('?') {
        Some((base, query)) => (base, Some(query)),
        None => (without_fragment, None),
    }
}

fn split_top_level(input: &str, delim: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut in_quotes = false;
    let mut escaped = false;
    let mut paren_depth = 0usize;
    let mut start = 0usize;
    for (idx, ch) in input.char_indices() {
        if in_quotes {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_quotes = false;
            }
            continue;
        }
        match ch {
            '"' => in_quotes = true,
            '(' => paren_depth += 1,
            ')' => paren_depth = paren_depth.saturating_sub(1),
            c if c == delim && paren_depth == 0 => {
                parts.push(&input[start..idx]);
                start = idx + ch.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(&input[start..]);
    parts
}

fn split_top_level_once(input: &str, delim: char) -> Option<(&str, &str)> {
    let mut in_quotes = false;
    let mut escaped = false;
    let mut paren_depth = 0usize;
    for (idx, ch) in input.char_indices() {
        if in_quotes {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_quotes = false;
            }
            continue;
        }
        match ch {
            '"' => in_quotes = true,
            '(' => paren_depth += 1,
            ')' => paren_depth = paren_depth.saturating_sub(1),
            c if c == delim && paren_depth == 0 => {
                return Some((&input[..idx], &input[idx + ch.len_utf8()..]));
            }
            _ => {}
        }
    }
    None
}

fn parse_sf_string_list(list: &str) -> Option<Vec<String>> {
    let inner = list.strip_prefix('(')?.strip_suffix(')')?;
    let mut out = Vec::new();
    let mut chars = inner.chars().peekable();
    while let Some(&ch) = chars.peek() {
        if ch.is_ascii_whitespace() {
            let _ = chars.next();
            continue;
        }
        if ch != '"' {
            return None;
        }
        let _ = chars.next();
        let mut item = String::new();
        let mut closed = false;
        while let Some(c) = chars.next() {
            if c == '\\' {
                item.push(chars.next()?);
            } else if c == '"' {
                closed = true;
                break;
            } else {
                item.push(c);
            }
        }
        if !closed {
            return None;
        }
        out.push(item);
    }
    Some(out)
}

fn decode_query_component(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

const fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Checks whether `uri` belongs to `(scheme, host, port)` (for `Clear-Site-Data`).
#[must_use]
pub fn uri_matches_origin(uri: &str, scheme: &str, host: &str, port: Option<u16>) -> bool {
    let Ok(parsed) = Url::parse(uri) else {
        return false;
    };
    let parsed_port = parsed.port_or_known_default();
    let expected_port = port.or_else(|| default_port(scheme));
    parsed.scheme().eq_ignore_ascii_case(scheme)
        && parsed.hostname().eq_ignore_ascii_case(host)
        && parsed_port == expected_port
}

fn default_port(scheme: &str) -> Option<u16> {
    if scheme.eq_ignore_ascii_case("https") {
        Some(443)
    } else if scheme.eq_ignore_ascii_case("http") {
        Some(80)
    } else {
        None
    }
}

/// Estimates bytes charged against memory and disk LRU budgets for one entry.
#[must_use]
pub fn estimate_entry_bytes(
    method: &str,
    uri: &str,
    headers: &Headers,
    body_len: usize,
    code_cache: &[CodeCacheEntry],
) -> usize {
    let header_bytes: usize = headers
        .iter()
        .map(|(k, v)| k.as_str().len().saturating_add(v.as_bytes().len()))
        .fold(0usize, usize::saturating_add);
    let code_bytes: usize = code_cache
        .iter()
        .map(|side| side.bytes.len())
        .fold(0usize, usize::saturating_add);
    method
        .len()
        .saturating_add(uri.len())
        .saturating_add(header_bytes)
        .saturating_add(body_len)
        .saturating_add(code_bytes)
}

/// Whether `headers` carries an `ETag` or `Last-Modified` validator usable for
/// conditional `304 Not Modified` revalidation.
///
/// Spec: RFC 9110 §8.8, RFC 9111 §4.3.1.
#[must_use]
pub fn has_validators(headers: &Headers) -> bool {
    header_text(headers, "etag").is_some_and(|v| !v.trim().is_empty())
        || header_text(headers, "last-modified").is_some_and(|v| !v.trim().is_empty())
}

/// Whether a response should be stored in the cache: either it has positive
/// freshness lifetime or it carries validators (`ETag`/`Last-Modified`) so
/// future requests can revalidate with `304 Not Modified`.
///
/// Spec: RFC 9111 §3 (storing) and §4.3 (validation).
#[must_use]
pub fn is_storable_with_validators(
    method: &str,
    status: u16,
    request_cc: Option<&str>,
    response_headers: &Headers,
    lifetime_secs: u64,
) -> bool {
    is_storable(method, status, request_cc, response_headers)
        && (lifetime_secs > 0 || has_validators(response_headers))
}

/// A strong validator usable for combining partial responses.
///
/// Spec: RFC 9110 §8.8.1 (weak versus strong), §8.8.2.2 (Last-Modified
/// comparison), §8.8.3.2 (strong ETag comparison), RFC 9111 §3.4.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StrongValidator {
    /// A strong entity-tag (never the weak `W/` form).
    EntityTag(String),
    /// A strong `Last-Modified` value (Unix seconds), established when the
    /// stored response includes a `Date` at least one second later.
    LastModified(u64),
}

/// Parses an HTTP entity-tag, returning `(is_weak, opaque_tag_with_quotes)`.
///
/// Spec: RFC 9110 §8.8.3 (`entity-tag = [ weak ] opaque-tag`).
fn parse_entity_tag(value: &str) -> Option<(bool, &str)> {
    let value = value.trim();
    let (weak, tag) = match value.strip_prefix("W/") {
        Some(rest) => (true, rest),
        None => (false, value),
    };
    if tag.len() < 2 || !tag.starts_with('"') || !tag.ends_with('"') {
        return None;
    }
    let inner = tag.get(1..tag.len() - 1)?;
    if !inner
        .bytes()
        .all(|byte| byte == 0x21 || matches!(byte, 0x23..=0x7E | 0x80..=0xFF))
    {
        return None;
    }
    Some((weak, tag))
}

/// Extracts the strong validator of a stored response, if it has one.
///
/// A weak ETag is never a strong validator (RFC 9110 §8.8.3.2). A
/// `Last-Modified` value is treated as strong only when the response also
/// carries a `Date` at least one second after it (RFC 9110 §8.8.2.2).
#[must_use]
pub fn strong_validator(headers: &Headers) -> Option<StrongValidator> {
    if let Some(etag) = header_text(headers, "etag") {
        let (weak, tag) = parse_entity_tag(etag)?;
        return if weak {
            None
        } else {
            Some(StrongValidator::EntityTag(tag.to_owned()))
        };
    }
    let last_modified = header_text(headers, "last-modified").and_then(parse_http_date)?;
    let date = header_text(headers, "date").and_then(parse_http_date)?;
    if date >= last_modified.saturating_add(1) {
        Some(StrongValidator::LastModified(last_modified))
    } else {
        None
    }
}

fn has_non_identity_content_encoding(headers: &Headers) -> bool {
    headers
        .get_all("content-encoding")
        .into_iter()
        .filter_map(|value| value.as_str())
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .any(|token| !token.is_empty() && !token.eq_ignore_ascii_case("identity"))
}

fn remove_header(headers: &mut Headers, name: &str) {
    if let Ok(field) = HeaderName::new(name) {
        headers.remove(&field);
    }
}

fn set_header(headers: &mut Headers, name: &str, value: &str) {
    if let Ok(field) = HeaderName::new(name) {
        drop(headers.set_str(field.as_str(), value));
    }
}

/// A stored incomplete (206) response representation with continuous byte
/// segments, returned by [`HttpCache::partial_lookup`].
///
/// Spec: RFC 9111 §3.3 (storing incomplete responses), §3.4 (combining partial
/// content), RFC 9110 §15.3.7.3.
#[derive(Debug, Clone)]
pub struct PartialCacheView {
    /// Metadata entry for the stored partial representation. `status` is 206
    /// and `body` is empty; bytes live in `segments`.
    pub meta: CacheEntry,
    /// Complete representation length from the stored `Content-Range`.
    pub complete_length: u64,
    /// Continuous stored byte segments in ascending order.
    pub segments: Vec<(ByteRange, Vec<u8>)>,
}

impl PartialCacheView {
    /// Whether `range` is wholly covered by a stored segment.
    #[must_use]
    pub fn covers(&self, range: ByteRange) -> bool {
        self.segments
            .iter()
            .any(|(segment, _)| segment.contains(range))
    }

    /// Extracts the bytes of `range` when wholly covered by one segment.
    #[must_use]
    pub fn slice(&self, range: ByteRange) -> Option<Vec<u8>> {
        let (segment, body) = self
            .segments
            .iter()
            .find(|(segment, _)| segment.contains(range))?;
        let start = usize::try_from(range.first.checked_sub(segment.first)?).ok()?;
        let len = usize::try_from(range.len()).ok()?;
        let end = start.checked_add(len)?;
        body.get(start..end).map(<[u8]>::to_vec)
    }
}

/// Internal stored partial representation: one normalize/merged set of
/// disjoint, non-adjacent byte segments sharing a validator and full length.
#[derive(Debug, Clone)]
struct PartialSet {
    complete_length: u64,
    strong_validator: Option<StrongValidator>,
    segments: Vec<(ByteRange, Vec<u8>)>,
    meta: CacheEntry,
    lru_seq: u64,
    byte_size: usize,
}

/// Zero-copy HTTP cache response holding the body in `Arc<[u8]>`.
#[derive(Debug, Clone)]
pub struct CachedResponse {
    /// HTTP status code.
    pub status: u16,
    /// Response headers.
    pub headers: Headers,
    /// Shared response body bytes (cloned by reference count, never copied).
    pub body: Arc<[u8]>,
    /// Time the response was received (Unix seconds).
    pub stored_at_unix: u64,
    /// Freshness lifetime computed at store time.
    pub freshness_lifetime_secs: u64,
    /// Serialized request method.
    pub method: String,
    /// Serialized request URI (primary cache key component).
    pub uri: String,
    /// Vary-selected request header values keyed by header name.
    pub vary_key: Vec<(String, String)>,
    /// `Date` header value at receipt (Unix seconds), for age calculation.
    pub date_unix: Option<u64>,
    /// `Age` header value at receipt (seconds), for age calculation.
    pub age_secs: u64,
    /// Parsed `No-Vary-Search` header policy, if present.
    pub no_vary_search: Option<NoVarySearch>,
    /// Address space of the server the body came from, when that is known.
    pub address_space: Option<AddressSpace>,
}

impl CachedResponse {
    /// Builds a [`CachedResponse`] from a legacy [`CacheEntry`].
    #[must_use]
    pub fn from_cache_entry(entry: CacheEntry) -> Self {
        let no_vary_search = NoVarySearch::from_headers(&entry.headers);
        Self {
            status: entry.status,
            headers: entry.headers,
            body: Arc::from(entry.body),
            stored_at_unix: entry.stored_at_unix,
            freshness_lifetime_secs: entry.freshness_lifetime_secs,
            method: entry.method,
            uri: entry.uri,
            vary_key: entry.vary_key,
            date_unix: entry.date_unix,
            age_secs: entry.age_secs,
            no_vary_search,
            address_space: None,
        }
    }

    /// Materializes a legacy [`CacheEntry`] (copies body bytes).
    #[must_use]
    pub fn to_cache_entry(&self) -> CacheEntry {
        CacheEntry {
            status: self.status,
            headers: self.headers.clone(),
            body: self.body.to_vec(),
            stored_at_unix: self.stored_at_unix,
            freshness_lifetime_secs: self.freshness_lifetime_secs,
            method: self.method.clone(),
            uri: self.uri.clone(),
            vary_key: self.vary_key.clone(),
            date_unix: self.date_unix,
            age_secs: self.age_secs,
        }
    }

    /// RFC 9111 §4.2.3 current-age calculation.
    #[must_use]
    pub fn current_age(&self, now_unix: u64) -> u64 {
        compute_current_age(self.date_unix, self.age_secs, self.stored_at_unix, now_unix)
    }

    /// RFC 9111 §4.3 conditional revalidation headers derived from stored validators.
    #[must_use]
    pub fn revalidation_headers(&self) -> Vec<(String, String)> {
        extract_revalidation_headers(&self.headers)
    }

    /// Whether stored validators exist for conditional revalidation.
    #[must_use]
    pub fn has_validators(&self) -> bool {
        has_validators(&self.headers)
    }

    /// Whether this stale entry satisfies a failure under RFC 5861 §4 `stale-if-error`.
    #[must_use]
    pub fn allows_stale_if_error(&self, request_headers: &Headers, now_unix: u64) -> bool {
        check_stale_if_error(
            &self.headers,
            request_headers,
            self.current_age(now_unix),
            self.freshness_lifetime_secs,
        )
    }

    /// Applies a 304 Not Modified validation response to this entry's metadata.
    pub fn apply_validation_response(&mut self, response_headers: &Headers, now_unix: u64) {
        apply_validation_to_fields(
            self.status,
            &mut self.headers,
            &mut self.stored_at_unix,
            &mut self.age_secs,
            &mut self.date_unix,
            &mut self.freshness_lifetime_secs,
            response_headers,
            now_unix,
        );
        self.no_vary_search = NoVarySearch::from_headers(&self.headers);
    }

    fn meta_entry(&self) -> CacheEntry {
        CacheEntry {
            status: self.status,
            headers: self.headers.clone(),
            body: Vec::new(),
            stored_at_unix: self.stored_at_unix,
            freshness_lifetime_secs: self.freshness_lifetime_secs,
            method: self.method.clone(),
            uri: self.uri.clone(),
            vary_key: self.vary_key.clone(),
            date_unix: self.date_unix,
            age_secs: self.age_secs,
        }
    }
}

fn compute_current_age(
    date_unix: Option<u64>,
    age_secs: u64,
    stored_at_unix: u64,
    now_unix: u64,
) -> u64 {
    let apparent_age = date_unix.map_or(0, |date| stored_at_unix.saturating_sub(date));
    let corrected_initial_age = apparent_age.max(age_secs);
    let resident_time = now_unix.saturating_sub(stored_at_unix);
    corrected_initial_age.saturating_add(resident_time)
}

fn extract_revalidation_headers(headers: &Headers) -> Vec<(String, String)> {
    if let Some(etag) = headers.get("etag").and_then(|v| v.as_str()) {
        return vec![("if-none-match".to_owned(), etag.to_owned())];
    }
    if let Some(lm) = headers.get("last-modified").and_then(|v| v.as_str()) {
        return vec![("if-modified-since".to_owned(), lm.to_owned())];
    }
    Vec::new()
}

fn check_stale_if_error(
    stored_headers: &Headers,
    request_headers: &Headers,
    age: u64,
    freshness_lifetime_secs: u64,
) -> bool {
    let response_forbids = has_cache_directive(stored_headers, "no-cache")
        || has_cache_directive(stored_headers, "must-revalidate")
        || has_cache_directive(stored_headers, "proxy-revalidate")
        || has_cache_directive(stored_headers, "s-maxage");
    let request_forbids = has_cache_directive(request_headers, "no-cache")
        || directive_delta_seconds(request_headers, "max-age") == Some(0);
    if response_forbids || request_forbids {
        return false;
    }
    let response_window = directive_delta_seconds(stored_headers, "stale-if-error");
    let request_window = directive_delta_seconds(request_headers, "stale-if-error");
    let window = match (response_window, request_window) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) | (None, Some(a)) => Some(a),
        (None, None) => None,
    };
    let Some(window) = window else {
        return false;
    };
    if age < freshness_lifetime_secs {
        return false;
    }
    age.saturating_sub(freshness_lifetime_secs) <= window
}

fn apply_validation_to_fields(
    status: u16,
    headers: &mut Headers,
    stored_at_unix: &mut u64,
    age_secs: &mut u64,
    date_unix: &mut Option<u64>,
    freshness_lifetime_secs: &mut u64,
    response_headers: &Headers,
    now_unix: u64,
) {
    merge_stored_header_fields(headers, response_headers);
    if let Ok(age_name) = crate::headers::HeaderName::new("age") {
        headers.remove(&age_name);
    }
    for (name, value) in response_headers.iter() {
        if name.as_str() == "age" {
            headers.append(name.clone(), value.clone());
        }
    }
    *stored_at_unix = now_unix;
    *age_secs = age_value(headers);
    *date_unix = header_text(headers, "date").and_then(parse_http_date);
    *freshness_lifetime_secs = freshness_lifetime(headers, status, now_unix);
}

#[derive(Debug)]
struct StoredEntry {
    address_space: Option<AddressSpace>,
    meta: CacheEntry,
    body: Arc<[u8]>,
    no_vary_search: Option<NoVarySearch>,
    code_cache: Vec<CodeCacheEntry>,
    lru_seq: u64,
    byte_size: usize,
    disk_key_hash: Option<String>,
    materialized: OnceLock<CacheEntry>,
}

impl StoredEntry {
    fn to_cached_response(&self) -> CachedResponse {
        CachedResponse {
            status: self.meta.status,
            headers: self.meta.headers.clone(),
            body: Arc::clone(&self.body),
            stored_at_unix: self.meta.stored_at_unix,
            freshness_lifetime_secs: self.meta.freshness_lifetime_secs,
            method: self.meta.method.clone(),
            uri: self.meta.uri.clone(),
            vary_key: self.meta.vary_key.clone(),
            date_unix: self.meta.date_unix,
            age_secs: self.meta.age_secs,
            no_vary_search: self.no_vary_search.clone(),
            address_space: self.address_space,
        }
    }

    fn as_legacy_entry(&self) -> &CacheEntry {
        self.materialized.get_or_init(|| {
            let mut out = self.meta.clone();
            out.body = self.body.to_vec();
            out
        })
    }

    fn disk_data(&self, partition: &CachePartitionKey) -> DiskEntryData {
        DiskEntryData {
            key: DiskCacheKey {
                partition: partition.clone(),
                method: self.meta.method.clone(),
                uri: self.meta.uri.clone(),
                vary_key: self.meta.vary_key.clone(),
            },
            status: self.meta.status,
            headers: self.meta.headers.clone(),
            body: Arc::clone(&self.body),
            stored_at_unix: self.meta.stored_at_unix,
            freshness_lifetime_secs: self.meta.freshness_lifetime_secs,
            date_unix: self.meta.date_unix,
            age_secs: self.meta.age_secs,
            no_vary_search_header: header_combined(&self.meta.headers, "no-vary-search"),
            code_cache: self.code_cache.clone(),
            lru_seq: self.lru_seq,
            address_space: self.address_space,
        }
    }
}

/// A cache entry storing the response head and body with metadata.
#[derive(Debug, Clone)]
pub struct CacheEntry {
    /// HTTP status code.
    pub status: u16,
    /// Response headers.
    pub headers: Headers,
    /// Stored response body.
    pub body: Vec<u8>,
    /// Time the response was received (Unix seconds).
    pub stored_at_unix: u64,
    /// Freshness lifetime computed at store time.
    pub freshness_lifetime_secs: u64,
    /// Serialized request method.
    pub method: String,
    /// Serialized request URI (primary cache key component).
    pub uri: String,
    /// Vary-selected request header values keyed by header name.
    pub vary_key: Vec<(String, String)>,
    /// `Date` header value at receipt (Unix seconds), for age calculation.
    pub date_unix: Option<u64>,
    /// `Age` header value at receipt (seconds), for age calculation.
    pub age_secs: u64,
}

impl CacheEntry {
    /// RFC 9111 §4.2.3 current-age calculation: corrected initial age plus
    /// resident time. Using `now - stored_at` alone undercounts age for
    /// responses that spent time in upstream/shared caches or in transit.
    ///
    /// `request_time`/`response_time` collapse to `stored_at` here (same-hop
    /// delay is not separately tracked), so `response_delay` is zero and the
    /// corrected initial age is `max(apparent_age, age_value)`.
    #[must_use]
    pub fn current_age(&self, now_unix: u64) -> u64 {
        compute_current_age(self.date_unix, self.age_secs, self.stored_at_unix, now_unix)
    }

    /// RFC 9111 §4.3 conditional revalidation headers derived from stored
    /// validators: `ETag` → `If-None-Match`, `Last-Modified` →
    /// `If-Modified-Since` (ETag preferred when both exist).
    /// Spec: RFC 9110 §13.1.1/§13.1.3, RFC 9111 §4.3.1.
    #[must_use]
    pub fn revalidation_headers(&self) -> Vec<(String, String)> {
        extract_revalidation_headers(&self.headers)
    }

    /// Response `stale-while-revalidate` window in seconds.
    /// Spec: RFC 5861 §3.
    #[must_use]
    pub fn stale_while_revalidate_seconds(headers: &Headers) -> Option<u64> {
        directive_delta_seconds(headers, "stale-while-revalidate")
    }

    /// Whether this stale entry may satisfy a request after an error (network
    /// failure or 500/502/503/504) under the RFC 5861 §4 `stale-if-error`
    /// extension. The response may be used while allowed by either the response
    /// or request directive (the larger window), unless an explicit directive
    /// prohibits serving stale responses (RFC 9111 §4.2.4).
    #[must_use]
    pub fn allows_stale_if_error(&self, request_headers: &Headers, now_unix: u64) -> bool {
        check_stale_if_error(
            &self.headers,
            request_headers,
            self.current_age(now_unix),
            self.freshness_lifetime_secs,
        )
    }

    /// Applies a 304 Not Modified validation response to this stored entry.
    ///
    /// Updates stored header fields per RFC 9111 §3.2/§4.3.4 while preserving
    /// status and body, then freshens the entry at `now_unix` (§4.3.4). Header
    /// fields excepted from storage, fields listed in `Connection`, and
    /// `Content-Length`/`Content-Range` are not replaced; the old `Age` field is
    /// discarded because the response has just been validated.
    pub fn apply_validation_response(&mut self, response_headers: &Headers, now_unix: u64) {
        apply_validation_to_fields(
            self.status,
            &mut self.headers,
            &mut self.stored_at_unix,
            &mut self.age_secs,
            &mut self.date_unix,
            &mut self.freshness_lifetime_secs,
            response_headers,
            now_unix,
        );
    }
}

/// Merges `fresh` headers into `stored` per RFC 9111 §3.2: each provided field
/// replaces existing values of the same name, except hop-by-hop fields,
/// proxy-specific fields, `Content-Length`, and `Content-Range`.
fn merge_stored_header_fields(stored: &mut Headers, fresh: &Headers) {
    const ALWAYS_EXCLUDED: &[&str] = &[
        "connection",
        "keep-alive",
        "proxy-connection",
        "proxy-authenticate",
        "proxy-authentication-info",
        "proxy-authorization",
        "te",
        "transfer-encoding",
        "upgrade",
        "content-length",
        "content-range",
    ];
    let mut excluded: HashSet<String> = ALWAYS_EXCLUDED.iter().map(|n| (*n).to_owned()).collect();
    for headers in [stored as &Headers, fresh] {
        for value in headers.get_all("connection") {
            if let Some(text) = value.as_str() {
                for token in text.split(',') {
                    let token = token.trim();
                    if !token.is_empty() {
                        excluded.insert(token.to_ascii_lowercase());
                    }
                }
            }
        }
    }
    let snapshot: Vec<_> = fresh
        .iter()
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    let mut replaced: HashSet<String> = HashSet::new();
    for (name, value) in snapshot {
        if excluded.contains(name.as_str()) {
            continue;
        }
        if replaced.insert(name.as_str().to_owned()) {
            stored.remove(&name);
        }
        stored.append(name, value);
    }
}

/// Cache policy decision for a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheDecision {
    /// Serve the stored response without contacting the network.
    Fresh,
    /// Serve the still-stale response immediately, then revalidate it in the
    /// background within the response's `stale-while-revalidate` window.
    /// Spec: RFC 5861 §3.
    StaleWhileRevalidate,
    /// Must revalidate with validators (ETag/Last-Modified).
    Revalidate,
    /// No usable entry; fetch from network.
    Miss,
    /// Explicitly not stored / not cacheable.
    Uncacheable,
}

/// Parses HTTP-date (IMF-fixdate preferred) into Unix seconds.
/// Spec: RFC 9110 §5.6.7 — three accepted formats.
#[must_use]
pub fn parse_http_date(value: &str) -> Option<u64> {
    parse_imf_date(value)
        .or_else(|| parse_rfc850_date(value))
        .or_else(|| parse_asctime_date(value))
}

fn days_since_epoch(year: i64, month: u32, day: u32) -> Option<u64> {
    if !(1970..=9999).contains(&year) || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (i64::from(month) + 9) % 12;
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    u64::try_from(days).ok()
}

fn month_number(name: &str) -> Option<u32> {
    Some(match name {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    })
}

fn assemble_unix(year: i64, month: u32, day: u32, hour: u64, min: u64, sec: u64) -> Option<u64> {
    let days = days_since_epoch(year, month, day)?;
    days.checked_mul(86_400)?
        .checked_add(hour.checked_mul(3600)?.checked_add(min.checked_mul(60)?)?)?
        .checked_add(sec)
}

fn parse_imf_date(value: &str) -> Option<u64> {
    // "Sun, 06 Nov 1994 08:49:37 GMT"
    let parts: Vec<&str> = value.split_whitespace().collect();
    if parts.len() != 6 || parts.last().copied() != Some("GMT") {
        return None;
    }
    let day: u32 = parts.get(1)?.parse().ok()?;
    let month = month_number(parts.get(2)?)?;
    let year: i64 = parts.get(3)?.parse().ok()?;
    let time: Vec<&str> = parts.get(4)?.split(':').collect();
    if time.len() != 3 {
        return None;
    }
    assemble_unix(
        year,
        month,
        day,
        time.first()?.parse().ok()?,
        time.get(1)?.parse().ok()?,
        time.get(2)?.parse().ok()?,
    )
}

fn parse_rfc850_date(value: &str) -> Option<u64> {
    // "Sunday, 06-Nov-94 08:49:37 GMT" (obsolete; 2-digit year windowing)
    let parts: Vec<&str> = value.split_whitespace().collect();
    if parts.len() != 4 {
        return None;
    }
    let date: Vec<&str> = parts.get(1)?.split('-').collect();
    if date.len() != 3 {
        return None;
    }
    let day: u32 = date.first()?.parse().ok()?;
    let month = month_number(date.get(1)?)?;
    let mut year: i64 = date.get(2)?.parse().ok()?;
    if year < 100 {
        year += if year >= 70 { 1900 } else { 2000 };
    }
    let time: Vec<&str> = parts.get(2)?.split(':').collect();
    if time.len() != 3 {
        return None;
    }
    assemble_unix(
        year,
        month,
        day,
        time.first()?.parse().ok()?,
        time.get(1)?.parse().ok()?,
        time.get(2)?.parse().ok()?,
    )
}

fn parse_asctime_date(value: &str) -> Option<u64> {
    // "Sun Nov  6 08:49:37 1994"
    let parts: Vec<&str> = value.split_whitespace().collect();
    if parts.len() != 5 {
        return None;
    }
    let month = month_number(parts.get(1)?)?;
    let day: u32 = parts.get(2)?.parse().ok()?;
    let time: Vec<&str> = parts.get(3)?.split(':').collect();
    let year: i64 = parts.get(4)?.parse().ok()?;
    assemble_unix(
        year,
        month,
        day,
        time.first()?.parse().ok()?,
        time.get(1)?.parse().ok()?,
        time.get(2)?.parse().ok()?,
    )
}

fn header_text<'a>(headers: &'a Headers, name: &str) -> Option<&'a str> {
    headers.get(name)?.as_str()
}

/// Combines all field values for `name` per RFC 9110 §5.3 (comma-joined, or
/// semicolon-joined for `Cookie` per RFC 6265 §5.4).
fn header_combined(headers: &Headers, name: &str) -> Option<String> {
    let values = headers.get_all(name);
    if values.is_empty() {
        return None;
    }
    let parts: Vec<&str> = values.into_iter().filter_map(|v| v.as_str()).collect();
    if parts.is_empty() {
        return None;
    }
    let sep = if name.eq_ignore_ascii_case("cookie") {
        "; "
    } else {
        ", "
    };
    Some(parts.join(sep))
}

/// Parses RFC 9111 §1.2.2 `delta-seconds`: 1*DIGIT. Overflow clamps to the
/// greatest representable value (RFC 9111 §1.2.2). Anything else is invalid;
/// callers treat invalid freshness values as already stale (RFC 9111 §4.2.1).
fn parse_delta_seconds(value: &str) -> Option<u64> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some(value.parse::<u64>().unwrap_or(u64::MAX))
}

/// Parses a Cache-Control field value into `(name, value)` pairs. Field names
/// are ASCII case-insensitive (RFC 9111 §5.2).
fn cache_directives(value: &str) -> impl Iterator<Item = (&str, Option<&str>)> {
    value.split(',').filter_map(move |directive| {
        let directive = directive.trim();
        if directive.is_empty() {
            return None;
        }
        match directive.split_once('=') {
            Some((name, argument)) => Some((name.trim(), Some(argument.trim()))),
            None => Some((directive, None)),
        }
    })
}

/// Returns the smallest valid delta-seconds value for `name` among repeated
/// response or request cache directives. Malformed values are ignored.
fn directive_delta_seconds(headers: &Headers, name: &str) -> Option<u64> {
    let cc = header_combined(headers, "cache-control")?;
    let mut result: Option<u64> = None;
    for (directive, argument) in cache_directives(&cc) {
        if !directive.eq_ignore_ascii_case(name) {
            continue;
        }
        if let Some(secs) = argument.and_then(parse_delta_seconds) {
            result = Some(result.map_or(secs, |previous| previous.min(secs)));
        }
    }
    result
}

/// Whether `headers` contains the named Cache-Control directive, with or
/// without an argument.
fn has_cache_directive(headers: &Headers, name: &str) -> bool {
    header_combined(headers, "cache-control").is_some_and(|cc| {
        cache_directives(&cc).any(|(directive, _)| directive.eq_ignore_ascii_case(name))
    })
}

/// Extracts the `Age` field value per RFC 9111 §5.1: the first list member is
/// used, non-negative digits only, and an invalid value is ignored (zero).
#[must_use]
pub fn age_value(headers: &Headers) -> u64 {
    let Some(value) = headers.get("age").and_then(|value| value.as_str()) else {
        return 0;
    };
    let first = value.split(',').next().unwrap_or_default().trim();
    parse_delta_seconds(first).unwrap_or(0)
}

/// Computes freshness lifetime per RFC 9111 §4.2.1: s-maxage/max-age directives
/// take precedence over Expires/Date delta, falling back to heuristic freshness
/// (10% of time since Last-Modified, §4.2.2).
///
/// Repeated directives combine restrictively (the smallest valid value wins),
/// while an invalid freshness value makes the response stale immediately
/// (RFC 9111 §4.2.1, §5.3). An `Expires` field without a `Date` is measured
/// from `now_unix`, the time the message was received (RFC 9111 §4.2.1).
#[must_use]
pub fn freshness_lifetime(headers: &Headers, status: u16, now_unix: u64) -> u64 {
    if let Some(cc) = header_combined(headers, "cache-control") {
        let mut max_age_present = false;
        let mut max_age: Option<u64> = None;
        let mut max_age_invalid = false;
        let mut s_maxage_present = false;
        let mut s_maxage: Option<u64> = None;
        let mut s_maxage_invalid = false;
        for (directive, argument) in cache_directives(&cc) {
            if directive.eq_ignore_ascii_case("s-maxage") {
                s_maxage_present = true;
                match argument.and_then(parse_delta_seconds) {
                    Some(secs) => {
                        s_maxage = Some(s_maxage.map_or(secs, |previous| previous.min(secs)));
                    }
                    None => s_maxage_invalid = true,
                }
            } else if directive.eq_ignore_ascii_case("max-age") {
                max_age_present = true;
                match argument.and_then(parse_delta_seconds) {
                    Some(secs) => {
                        max_age = Some(max_age.map_or(secs, |previous| previous.min(secs)));
                    }
                    None => max_age_invalid = true,
                }
            }
        }
        // RFC 9111 §4.2.1, §5.2.2.10: s-maxage overrides max-age and Expires.
        if s_maxage_present {
            return if s_maxage_invalid {
                0
            } else {
                s_maxage.unwrap_or(0)
            };
        }
        if max_age_present {
            return if max_age_invalid {
                0
            } else {
                max_age.unwrap_or(0)
            };
        }
    }
    if headers.contains("expires") {
        // RFC 9111 §4.2.1/§5.3: invalid Expires means already expired; Date is
        // the receipt time when absent.
        let Some(expires) = header_text(headers, "expires").and_then(parse_http_date) else {
            return 0;
        };
        let date = header_text(headers, "date")
            .and_then(parse_http_date)
            .unwrap_or(now_unix);
        return expires.saturating_sub(date);
    }
    let heuristically_cacheable = matches!(
        status,
        200 | 203 | 204 | 206 | 300 | 301 | 308 | 404 | 405 | 410 | 414 | 501
    );
    if heuristically_cacheable
        && let Some(last_modified) = header_text(headers, "last-modified").and_then(parse_http_date)
    {
        let since = now_unix.saturating_sub(last_modified);
        return since / 10;
    }
    0
}

/// Whether a 206 response is eligible for partial storage before validating
/// the range framing (method, no-store, and identity content coding).
///
/// A multipart/byteranges 206 carries `Content-Range` only in each body part
/// (RFC 9110 §15.3.7.2), so callers validate the parts themselves; a
/// single-part 206 must additionally pass [`is_partial_storable`].
///
/// Spec: RFC 9111 §3, §3.3.
#[must_use]
pub fn partial_response_store_allowed(
    method: &str,
    status: u16,
    request_cc: Option<&str>,
    response_headers: &Headers,
) -> bool {
    if method != "GET" || status != 206 {
        return false;
    }
    let no_store = request_cc.is_some_and(|cc| {
        cache_directives(cc).any(|(directive, _)| directive.eq_ignore_ascii_case("no-store"))
    }) || has_cache_directive(response_headers, "no-store");
    if no_store {
        return false;
    }
    // RFC 9111 §3.3: a cache without identity encoding support must not store
    // partial content; only the identity coding is supported for reassembly.
    !has_non_identity_content_encoding(response_headers)
}

/// Whether a 206 (Partial Content) response may be stored as partial content.
///
/// Spec: RFC 9111 §3 (storing), §3.3 (storing incomplete responses). The cache
/// understands `bytes` ranges with a known complete length and can combine
/// them (§3.4); a 206 without a valid byte `Content-Range`, with an unknown
/// complete length, or with a content coding other than identity MUST NOT be
/// stored as partial content.
#[must_use]
pub fn is_partial_storable(
    method: &str,
    status: u16,
    request_cc: Option<&str>,
    response_headers: &Headers,
) -> bool {
    if !partial_response_store_allowed(method, status, request_cc, response_headers) {
        return false;
    }
    let Some(value) = header_text(response_headers, "content-range") else {
        return false;
    };
    let Some(ContentRange::Range {
        unit,
        first,
        last,
        complete_length: Some(complete_length),
    }) = ContentRange::parse(value)
    else {
        return false;
    };
    unit == "bytes" && first <= last && complete_length > last
}

/// Whether a response may be stored in this client's (private) cache.
///
/// Spec: RFC 9111 §3 (storing). A private cache may store `private`
/// responses (`private` also makes the response explicitly storable, §5.2.2.7),
/// but `no-store` from either request or response forbids storage. A 206
/// response is storable only through [`is_partial_storable`] and the partial
/// storage path ([`HttpCache::store_partial`]), never as a complete response.
#[must_use]
pub fn is_storable(
    method: &str,
    status: u16,
    request_cc: Option<&str>,
    response_headers: &Headers,
) -> bool {
    if !matches!(method, "GET" | "HEAD") {
        return false;
    }
    // RFC 9111 §3: final responses only; 304 is a validation update, 206 is
    // partial content stored through the separate partial path
    // ([`is_partial_storable`] / [`HttpCache::store_partial`]), and 1xx is not
    // final. A caller must never replay a 206 as a complete response.
    if status == 206 || status == 304 || (100..200).contains(&status) {
        return false;
    }
    let no_store = request_cc.is_some_and(|cc| {
        cache_directives(cc).any(|(directive, _)| directive.eq_ignore_ascii_case("no-store"))
    }) || has_cache_directive(response_headers, "no-store");
    if no_store {
        return false;
    }
    let heuristically_cacheable = matches!(
        status,
        200 | 203 | 204 | 300 | 301 | 308 | 404 | 405 | 410 | 414 | 501
    );
    heuristically_cacheable
        || has_cache_directive(response_headers, "max-age")
        || has_cache_directive(response_headers, "s-maxage")
        || has_cache_directive(response_headers, "public")
        || has_cache_directive(response_headers, "private")
        || response_headers.contains("expires")
}

/// Partitioned HTTP cache with byte-budgeted LRU eviction, `Arc<[u8]>` bodies,
/// `No-Vary-Search` matching, code-cache side entries, and optional disk backing.
///
/// Keyed by `(CachePartitionKey { storage_partition, top_level_site, frame_site }, method, uri)`.
/// Complete responses live in `entries`; stored 206 partial representations
/// live in `partials` and are assembled per RFC 9111 §3.3/§3.4 without ever
/// being replayed as complete responses unless the union is promoted.
#[derive(Debug)]
pub struct HttpCache {
    entries: HashMap<CacheBucketKey, Vec<StoredEntry>>,
    nvs_index: HashMap<CacheBucketKey, Vec<String>>,
    partials: HashMap<CacheBucketKey, Vec<PartialSet>>,
    disk: Option<DiskCache>,
    disk_exact_index: HashMap<CacheBucketKey, Vec<DiskIndexRecord>>,
    disk_nvs_index: HashMap<CacheBucketKey, Vec<DiskIndexRecord>>,
    max_bytes: usize,
    current_bytes: usize,
    next_lru: u64,
}

impl Default for HttpCache {
    fn default() -> Self {
        Self::with_max_bytes(DEFAULT_MAX_MEMORY_BYTES)
    }
}

impl HttpCache {
    /// Creates an in-memory HTTP cache capped at `max_bytes` with LRU eviction.
    #[must_use]
    pub fn with_max_bytes(max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            nvs_index: HashMap::new(),
            partials: HashMap::new(),
            disk: None,
            disk_exact_index: HashMap::new(),
            disk_nvs_index: HashMap::new(),
            max_bytes,
            current_bytes: 0,
            next_lru: 1,
        }
    }

    /// Creates a disk-backed HTTP cache under `dir` with separate memory and disk budgets.
    ///
    /// # Errors
    /// Returns an I/O error if `dir` cannot be initialized.
    pub fn with_disk(
        dir: PathBuf,
        max_memory_bytes: usize,
        max_disk_bytes: usize,
    ) -> io::Result<Self> {
        let disk = DiskCache::open(dir, max_disk_bytes)?;
        let mut cache = Self::with_max_bytes(max_memory_bytes);
        cache.attach_disk(disk);
        Ok(cache)
    }

    /// Attaches an opened [`DiskCache`] and populates lookup indexes from disk metadata.
    pub fn attach_disk(&mut self, disk: DiskCache) {
        self.disk_exact_index.clear();
        self.disk_nvs_index.clear();
        for rec in disk.index_records() {
            self.index_disk_record(rec);
        }
        self.disk = Some(disk);
    }

    /// Persists the disk cache index if disk backing is attached.
    ///
    /// # Errors
    /// Returns an I/O error if writing `index.bin` fails.
    pub fn flush_disk(&mut self) -> io::Result<()> {
        if let Some(disk) = self.disk.as_mut() {
            disk.flush_index()?;
        }
        Ok(())
    }

    /// Current in-memory byte usage.
    #[must_use]
    pub const fn current_bytes(&self) -> usize {
        self.current_bytes
    }

    /// Configured in-memory byte budget.
    #[must_use]
    pub const fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    /// Current on-disk byte usage (`0` when memory-only).
    #[must_use]
    pub fn disk_bytes(&self) -> usize {
        self.disk.as_ref().map_or(0, DiskCache::total_bytes)
    }

    /// Clears all complete, partial, code-cache, and disk entries belonging to `partition`.
    pub fn clear_partition(&mut self, partition: &NetworkPartitionKey) {
        let pk = CachePartitionKey::from_network(partition);
        self.remove_buckets_matching(|(p, _, _)| p == &pk);
        if let Some(disk) = self.disk.as_mut() {
            let _ = disk.clear_partition(&pk);
            self.sync_disk_index();
        }
    }

    /// Clears every entry of `storage_partition`.
    pub fn clear_storage_partition(&mut self, storage_partition: StoragePartitionId) {
        let partitions: std::collections::HashSet<CachePartitionKey> = self
            .entries
            .keys()
            .chain(self.partials.keys())
            .filter(|(partition, _, _)| partition.storage_partition == storage_partition)
            .map(|(partition, _, _)| partition.clone())
            .collect();
        self.remove_buckets_matching(|(partition, _, _)| {
            partition.storage_partition == storage_partition
        });
        if let Some(disk) = self.disk.as_mut() {
            for partition in &partitions {
                let _ = disk.clear_partition(partition);
            }
            self.sync_disk_index();
        }
    }

    /// Clears all entries in `storage_partition` whose URI matches `(scheme, host, port)`.
    ///
    /// Spec: W3C Clear Site Data §4.2 (`clear cache for origin`).
    pub fn clear_origin(
        &mut self,
        storage_partition: StoragePartitionId,
        scheme: &str,
        host: &str,
        port: Option<u16>,
    ) {
        self.remove_buckets_matching(|(p, _, uri)| {
            p.storage_partition == storage_partition && uri_matches_origin(uri, scheme, host, port)
        });
        if let Some(disk) = self.disk.as_mut() {
            let _ = disk.clear_origin(storage_partition, scheme, host, port);
            self.sync_disk_index();
        }
    }

    /// Stores a complete response (legacy [`CacheEntry`] API), sharing its body via `Arc<[u8]>`.
    pub fn store(&mut self, partition: &NetworkPartitionKey, entry: CacheEntry) {
        if entry.status == 206 {
            let _ = self.store_partial(partition, entry);
            return;
        }
        self.store_arc(partition, CachedResponse::from_cache_entry(entry));
    }

    /// Stores a complete response using an `Arc<[u8]>` body with LRU eviction and
    /// write-through to disk when attached. Replacing an existing entry drops any
    /// attached code-cache side entries.
    pub fn store_arc(&mut self, partition: &NetworkPartitionKey, response: CachedResponse) {
        if response.status == 206 {
            let _ = self.store_partial(partition, response.to_cache_entry());
            return;
        }
        let pk = CachePartitionKey::from_network(partition);
        let key = (pk.clone(), response.method.clone(), response.uri.clone());
        let no_vary_search = response
            .no_vary_search
            .clone()
            .or_else(|| NoVarySearch::from_headers(&response.headers));
        let byte_size = estimate_entry_bytes(
            &response.method,
            &response.uri,
            &response.headers,
            response.body.len(),
            &[],
        );

        let lru_seq = self.bump_lru();
        let mut stored = StoredEntry {
            address_space: response.address_space,
            meta: response.meta_entry(),
            body: response.body,
            no_vary_search,
            code_cache: Vec::new(),
            lru_seq,
            byte_size,
            disk_key_hash: None,
            materialized: OnceLock::new(),
        };

        // Remove any prior matching partial or complete variant.
        self.remove_matching_partial_variant(&key, &stored.meta.vary_key);
        self.remove_matching_entry_variant(&key, &stored.meta.vary_key, true);

        if let Some(disk) = self.disk.as_mut() {
            let disk_data = stored.disk_data(&pk);
            if let Ok(Some(hash)) = disk.put_entry(&disk_data) {
                stored.disk_key_hash = Some(hash);
            }
            self.sync_disk_index();
        }

        if self.max_bytes == 0 || byte_size > self.max_bytes {
            return;
        }
        self.evict_memory_to_fit(byte_size);
        let has_nvs = stored.no_vary_search.is_some();
        self.current_bytes = self.current_bytes.saturating_add(byte_size);
        self.entries.entry(key.clone()).or_default().push(stored);
        if has_nvs {
            self.add_nvs_index(&pk, &key.1, &key.2);
        }
    }

    /// Applies a `304 Not Modified` validation response in place, preserving
    /// both the `Arc<[u8]>` body allocation and any attached code-cache side entries.
    ///
    /// Spec: RFC 9111 §4.3.4 (freshening stored responses upon validation).
    pub fn freshen_validated(
        &mut self,
        partition: &NetworkPartitionKey,
        method: &str,
        uri: &str,
        vary_key: &[(String, String)],
        expected_etag: Option<&str>,
        expected_last_modified: Option<&str>,
        response_headers: &Headers,
        request_headers: &Headers,
        now_unix: u64,
    ) -> Option<CachedResponse> {
        let pk = CachePartitionKey::from_network(partition);
        let key = (pk.clone(), method.to_owned(), uri.to_owned());
        let lru = self.bump_lru();

        let (found_in_mem, disk_old_hash) = {
            let Some(variants) = self.entries.get_mut(&key) else {
                return self.freshen_from_disk(
                    &pk,
                    method,
                    uri,
                    vary_key,
                    expected_etag,
                    expected_last_modified,
                    response_headers,
                    request_headers,
                    now_unix,
                );
            };
            let idx = variants.iter().position(|entry| {
                entry.meta.vary_key == *vary_key
                    && header_text(&entry.meta.headers, "etag") == expected_etag
                    && header_text(&entry.meta.headers, "last-modified") == expected_last_modified
            })?;
            let entry = &mut variants[idx];
            let old_hash = entry.disk_key_hash.clone();
            let old_size = entry.byte_size;
            apply_validation_to_fields(
                entry.meta.status,
                &mut entry.meta.headers,
                &mut entry.meta.stored_at_unix,
                &mut entry.meta.age_secs,
                &mut entry.meta.date_unix,
                &mut entry.meta.freshness_lifetime_secs,
                response_headers,
                now_unix,
            );
            entry.meta.vary_key = Self::vary_key_for(&entry.meta.headers, request_headers);
            entry.no_vary_search = NoVarySearch::from_headers(&entry.meta.headers);
            entry.lru_seq = lru;
            entry.materialized = OnceLock::new();
            let new_size = estimate_entry_bytes(
                &entry.meta.method,
                &entry.meta.uri,
                &entry.meta.headers,
                entry.body.len(),
                &entry.code_cache,
            );
            entry.byte_size = new_size;
            self.current_bytes = self
                .current_bytes
                .saturating_sub(old_size)
                .saturating_add(new_size);
            (idx, old_hash)
        };

        let (updated_vary, has_nvs, disk_data, response) = {
            let entry = self.entries.get(&key)?.get(found_in_mem)?;
            (
                entry.meta.vary_key.clone(),
                entry.no_vary_search.is_some(),
                entry.disk_data(&pk),
                entry.to_cached_response(),
            )
        };

        // Drop any competing variant if the refreshed Vary header collapsed keys.
        if let Some(variants) = self.entries.get_mut(&key) {
            let keep_lru = lru;
            let mut removed_bytes = 0usize;
            variants.retain(|e| {
                let keep = e.lru_seq == keep_lru || e.meta.vary_key != updated_vary;
                if !keep {
                    removed_bytes = removed_bytes.saturating_add(e.byte_size);
                }
                keep
            });
            self.current_bytes = self.current_bytes.saturating_sub(removed_bytes);
        }
        if has_nvs {
            self.add_nvs_index(&pk, method, uri);
        } else {
            self.prune_nvs_index_if_unused(&pk, method, uri);
        }

        if let Some(disk) = self.disk.as_mut() {
            let new_hash = disk_key_hash(&disk_data.key);
            if let Some(old) = disk_old_hash
                && old != new_hash
            {
                let _ = disk.remove(&old);
            }
            let stored_hash = disk.put_entry(&disk_data).ok().flatten();
            if let Some(variants) = self.entries.get_mut(&key)
                && let Some(entry) = variants.iter_mut().find(|e| e.lru_seq == lru)
            {
                entry.disk_key_hash = stored_hash;
            }
            self.sync_disk_index();
        }
        self.evict_memory_to_fit(0);
        Some(response)
    }

    fn freshen_from_disk(
        &mut self,
        pk: &CachePartitionKey,
        method: &str,
        uri: &str,
        vary_key: &[(String, String)],
        expected_etag: Option<&str>,
        expected_last_modified: Option<&str>,
        response_headers: &Headers,
        request_headers: &Headers,
        now_unix: u64,
    ) -> Option<CachedResponse> {
        let lookup_key = DiskCacheKey {
            partition: pk.clone(),
            method: method.to_owned(),
            uri: uri.to_owned(),
            vary_key: vary_key.to_vec(),
        };
        let old_hash = disk_key_hash(&lookup_key);
        let mut data = self.disk.as_mut()?.get_entry(&old_hash)?;
        if header_text(&data.headers, "etag") != expected_etag
            || header_text(&data.headers, "last-modified") != expected_last_modified
        {
            return None;
        }
        apply_validation_to_fields(
            data.status,
            &mut data.headers,
            &mut data.stored_at_unix,
            &mut data.age_secs,
            &mut data.date_unix,
            &mut data.freshness_lifetime_secs,
            response_headers,
            now_unix,
        );
        data.key.vary_key = Self::vary_key_for(&data.headers, request_headers);
        data.no_vary_search_header = header_combined(&data.headers, "no-vary-search");
        data.lru_seq = self.bump_lru();
        let new_hash = disk_key_hash(&data.key);
        if let Some(disk) = self.disk.as_mut() {
            if old_hash != new_hash {
                let _ = disk.remove(&old_hash);
            }
            let _ = disk.put_entry(&data);
            self.sync_disk_index();
        }
        let response = CachedResponse {
            status: data.status,
            headers: data.headers.clone(),
            body: Arc::clone(&data.body),
            stored_at_unix: data.stored_at_unix,
            freshness_lifetime_secs: data.freshness_lifetime_secs,
            method: data.key.method.clone(),
            uri: data.key.uri.clone(),
            vary_key: data.key.vary_key.clone(),
            date_unix: data.date_unix,
            age_secs: data.age_secs,
            no_vary_search: data
                .no_vary_search_header
                .as_deref()
                .and_then(NoVarySearch::parse),
            address_space: data.address_space,
        };
        // Promote only if it fits `self.max_bytes`; never recurse back into `freshen_validated`.
        self.promote_disk_entry(data);
        Some(response)
    }

    /// Attaches a compiled code-cache side entry to an existing complete HTTP cache entry.
    ///
    /// Returns `false` if no matching complete entry exists or the budget rejects it.
    pub fn store_code_cache(
        &mut self,
        partition: &NetworkPartitionKey,
        method: &str,
        uri: &str,
        kind: CodeCacheKind,
        tag: u64,
        bytes: Arc<[u8]>,
    ) -> bool {
        let pk = CachePartitionKey::from_network(partition);
        let key = (pk.clone(), method.to_owned(), uri.to_owned());
        if !self.entries.contains_key(&key) {
            let Some(hash) = self
                .disk_exact_index
                .get(&key)
                .and_then(|list| list.first())
                .map(|rec| rec.key_hash.clone())
            else {
                return false;
            };
            let Some(data) = self.disk.as_mut().and_then(|d| d.get_entry(&hash)) else {
                return false;
            };
            self.promote_disk_entry(data);
        }

        let side = CodeCacheEntry { kind, tag, bytes };
        let lru = self.bump_lru();
        let disk_hash = {
            let Some(variants) = self.entries.get_mut(&key) else {
                return false;
            };
            let Some(entry) = variants.last_mut() else {
                return false;
            };
            let old_size = entry.byte_size;
            let mut next_codes = entry.code_cache.clone();
            next_codes.retain(|existing| existing.kind != kind);
            next_codes.push(side.clone());
            let new_size = estimate_entry_bytes(
                &entry.meta.method,
                &entry.meta.uri,
                &entry.meta.headers,
                entry.body.len(),
                &next_codes,
            );
            if self.max_bytes == 0 || new_size > self.max_bytes {
                return false;
            }
            entry.code_cache = next_codes;
            entry.byte_size = new_size;
            entry.lru_seq = lru;
            self.current_bytes = self
                .current_bytes
                .saturating_sub(old_size)
                .saturating_add(new_size);
            entry.disk_key_hash.clone()
        };

        if let Some(hash) = disk_hash
            && let Some(disk) = self.disk.as_mut()
        {
            let _ = disk.update_code_cache(&hash, &side);
            self.sync_disk_index();
        }
        self.evict_memory_to_fit(0);
        true
    }

    /// Looks up a compiled code-cache side entry matching `(kind, tag)`.
    pub fn lookup_code_cache(
        &mut self,
        partition: &NetworkPartitionKey,
        method: &str,
        uri: &str,
        kind: CodeCacheKind,
        tag: u64,
    ) -> Option<Arc<[u8]>> {
        let pk = CachePartitionKey::from_network(partition);
        let key = (pk, method.to_owned(), uri.to_owned());
        if !self.entries.contains_key(&key) {
            let hash = self
                .disk_exact_index
                .get(&key)
                .and_then(|list| list.first())
                .map(|rec| rec.key_hash.clone())?;
            let data = self.disk.as_mut()?.get_entry(&hash)?;
            self.promote_disk_entry(data);
        }
        let lru = self.bump_lru();
        let variants = self.entries.get_mut(&key)?;
        let entry = variants.last_mut()?;
        let found = entry
            .code_cache
            .iter()
            .find(|side| side.kind == kind && side.tag == tag)
            .map(|side| Arc::clone(&side.bytes));
        if found.is_some() {
            entry.lru_seq = lru;
        }
        found
    }

    /// Stores a 206 (Partial Content) response as incomplete content and
    /// combines it with stored partials that share the same strong validator
    /// and complete length.
    ///
    /// Spec: RFC 9111 §3.3 (storing incomplete responses), §3.4 (combining
    /// partial content), §3.2 (updating stored header fields); RFC 9110
    /// §8.8.1 (strong validators), §14.4 (Content-Range), §15.3.7.3.
    ///
    /// The entry must be a `GET` 206 whose `Content-Range` is a valid `bytes`
    /// range with a known complete length, whose body length equals
    /// `last - first + 1`, and whose content coding is identity. When the union
    /// of stored segments covers the entire representation, the partials are
    /// promoted to a complete 200 entry and returned.
    pub fn store_partial(
        &mut self,
        partition: &NetworkPartitionKey,
        entry: CacheEntry,
    ) -> Option<CacheEntry> {
        if entry.method != "GET" || entry.status != 206 {
            return None;
        }
        if has_non_identity_content_encoding(&entry.headers) {
            return None;
        }
        let content_range =
            header_text(&entry.headers, "content-range").and_then(ContentRange::parse)?;
        let (range, Some(complete_length)) = content_range.byte_range()? else {
            return None;
        };
        if complete_length <= range.last || u64::try_from(entry.body.len()).ok()? != range.len() {
            return None;
        }
        let validator = strong_validator(&entry.headers);
        let pk = CachePartitionKey::from_network(partition);
        let key = (pk, entry.method.clone(), entry.uri.clone());

        let mut drop_complete_variant = false;
        if let Some(variants) = self.entries.get(&key) {
            for existing in variants
                .iter()
                .filter(|e| e.meta.vary_key == entry.vary_key)
            {
                let existing_validator = strong_validator(&existing.meta.headers);
                if validator.is_some() && existing_validator == validator {
                    return None;
                }
                if validator.is_some() && existing_validator != validator {
                    drop_complete_variant = true;
                } else {
                    return None;
                }
            }
        }
        if drop_complete_variant {
            self.remove_matching_entry_variant(&key, &entry.vary_key, true);
            if self.disk.is_some() {
                self.sync_disk_index();
            }
        }

        let new_body = entry.body.clone();
        let new_range = range;
        let new_headers = entry.headers.clone();
        let new_stored_at = entry.stored_at_unix;
        let new_age = entry.age_secs;
        let initial_lru = self.bump_lru();
        let new_meta = PartialSet {
            complete_length,
            strong_validator: validator.clone(),
            segments: vec![(new_range, new_body.clone())],
            meta: {
                let mut meta = entry;
                meta.body = Vec::new();
                meta.status = 206;
                strip_partial_entity_length_headers(&mut meta.headers);
                meta
            },
            lru_seq: initial_lru,
            byte_size: new_body.len(),
        };

        let mut bytes_delta_old = 0usize;
        let bytes_delta_new;
        let promoted = {
            let variants = self.partials.entry(key.clone()).or_default();
            let matching_index = variants.iter().position(|set| {
                set.meta.vary_key == new_meta.meta.vary_key
                    && validator.is_some()
                    && set.strong_validator == validator
                    && set.complete_length == complete_length
            });
            if let Some(index) = matching_index {
                let set = &mut variants[index];
                bytes_delta_old = set.byte_size;
                let merged = merge_segments(&set.segments, new_range, new_body);
                set.byte_size = merged
                    .iter()
                    .map(|(_, seg)| seg.len())
                    .fold(0usize, usize::saturating_add);
                bytes_delta_new = set.byte_size;
                set.segments = merged;
                set.lru_seq = initial_lru;
                merge_stored_header_fields(&mut set.meta.headers, &new_headers);
                strip_partial_entity_length_headers(&mut set.meta.headers);
                set.meta.stored_at_unix = new_stored_at;
                set.meta.age_secs = new_age;
                set.meta.status = 206;
                set.meta.body = Vec::new();
                set.meta.date_unix =
                    header_text(&set.meta.headers, "date").and_then(parse_http_date);
                set.meta.freshness_lifetime_secs =
                    freshness_lifetime(&set.meta.headers, 206, new_stored_at);
                let covered = set.segments.len() == 1
                    && set.segments[0].0.first == 0
                    && set.segments[0].0.last + 1 == complete_length
                    && u64::try_from(set.segments[0].1.len()).ok() == Some(complete_length);
                if covered {
                    let body = set.segments[0].1.clone();
                    Some(complete_from_partial(set, body))
                } else {
                    None
                }
            } else {
                variants.retain(|set| {
                    let drop_it = set.meta.vary_key == new_meta.meta.vary_key
                        && (validator.is_none()
                            || set.strong_validator != validator
                            || set.complete_length != complete_length);
                    if drop_it {
                        bytes_delta_old = bytes_delta_old.saturating_add(set.byte_size);
                    }
                    !drop_it
                });
                bytes_delta_new = new_meta.byte_size;
                variants.push(new_meta);
                match variants.last_mut() {
                    Some(set)
                        if set.segments.len() == 1
                            && set.segments[0].0.first == 0
                            && set.segments[0].0.last + 1 == complete_length =>
                    {
                        let body = set.segments[0].1.clone();
                        Some(complete_from_partial(set, body))
                    }
                    _ => None,
                }
            }
        };
        self.current_bytes = self
            .current_bytes
            .saturating_sub(bytes_delta_old)
            .saturating_add(bytes_delta_new);
        if let Some(complete) = promoted {
            let complete_clone = complete.clone();
            self.store(partition, complete);
            return Some(complete_clone);
        }
        self.evict_memory_to_fit(0);
        None
    }

    /// Looks up a stored incomplete representation (206) matching `request_headers`
    /// and applies the same cache decision logic as [`HttpCache::lookup`].
    ///
    /// Spec: RFC 9111 §3.3 — an incomplete response MUST NOT answer a request
    /// unless the request is partial and specifies a range wholly within the
    /// stored response, or the response has been made complete. Callers must
    /// therefore only serve stored partials for Range requests covered by the
    /// returned view.
    #[must_use]
    pub fn partial_lookup(
        &self,
        partition: &NetworkPartitionKey,
        method: &str,
        uri: &str,
        request_headers: &Headers,
        now_unix: u64,
    ) -> (CacheDecision, Option<PartialCacheView>) {
        let key = (
            CachePartitionKey::from_network(partition),
            method.to_owned(),
            uri.to_owned(),
        );
        let Some(variants) = self.partials.get(&key) else {
            return (CacheDecision::Miss, None);
        };
        let recency = |set: &PartialSet| {
            header_text(&set.meta.headers, "date")
                .and_then(parse_http_date)
                .or(set.meta.date_unix)
                .unwrap_or(set.meta.stored_at_unix)
        };
        let Some(set) = variants
            .iter()
            .filter(|set| entry_matches_vary(&set.meta, request_headers))
            .max_by_key(|set| recency(set))
        else {
            return (CacheDecision::Miss, None);
        };
        let decision = cache_decision_for_entry(&set.meta, request_headers, now_unix);
        let view = PartialCacheView {
            meta: set.meta.clone(),
            complete_length: set.complete_length,
            segments: set.segments.clone(),
        };
        (decision, Some(view))
    }

    /// Number of stored partial representation sets.
    #[must_use]
    pub fn partial_count(&self) -> usize {
        self.partials.values().map(Vec::len).sum()
    }

    /// Computes the secondary cache key for a stored response: the request's
    /// values for each header named by the response `Vary` header.
    /// Spec: RFC 9111 §4.1 — secondary cache keys / selecting header fields.
    #[must_use]
    pub fn vary_key_for(
        response_headers: &Headers,
        request_headers: &Headers,
    ) -> Vec<(String, String)> {
        let Some(vary) = header_combined(response_headers, "vary") else {
            return Vec::new();
        };
        vary.split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(|name| {
                let value = header_combined(request_headers, name).unwrap_or_default();
                (name.to_ascii_lowercase(), value)
            })
            .collect()
    }

    /// Looks up a cache decision and returns a zero-copy [`CachedResponse`]
    /// (`Arc<[u8]>` body), updating LRU order and loading from disk on memory miss.
    ///
    /// Supports exact URI match plus `No-Vary-Search` equivalence.
    /// Spec: RFC 9111 §4, `draft-ietf-httpbis-no-vary-search`.
    pub fn lookup_arc(
        &mut self,
        partition: &NetworkPartitionKey,
        method: &str,
        uri: &str,
        request_headers: &Headers,
        now_unix: u64,
    ) -> (CacheDecision, Option<CachedResponse>) {
        let pk = CachePartitionKey::from_network(partition);
        if let Some((bucket_key, idx)) =
            self.find_best_memory_match(&pk, method, uri, request_headers)
        {
            let lru = self.bump_lru();
            if let Some(variants) = self.entries.get_mut(&bucket_key)
                && let Some(entry) = variants.get_mut(idx)
            {
                entry.lru_seq = lru;
                let decision = cache_decision_for_entry(&entry.meta, request_headers, now_unix);
                return (decision, Some(entry.to_cached_response()));
            }
        }

        // Memory miss: check persistent disk index (exact + No-Vary-Search).
        let disk_candidates = self.disk_candidates(&pk, method, uri);
        for rec in disk_candidates {
            let Some(data) = self.disk.as_mut().and_then(|d| d.get_entry(&rec.key_hash)) else {
                continue;
            };
            let meta = CacheEntry {
                status: data.status,
                headers: data.headers.clone(),
                body: Vec::new(),
                stored_at_unix: data.stored_at_unix,
                freshness_lifetime_secs: data.freshness_lifetime_secs,
                method: data.key.method.clone(),
                uri: data.key.uri.clone(),
                vary_key: data.key.vary_key.clone(),
                date_unix: data.date_unix,
                age_secs: data.age_secs,
            };
            if !entry_matches_vary(&meta, request_headers) {
                continue;
            }
            let decision = cache_decision_for_entry(&meta, request_headers, now_unix);
            let response = CachedResponse {
                status: meta.status,
                headers: meta.headers,
                body: Arc::clone(&data.body),
                stored_at_unix: meta.stored_at_unix,
                freshness_lifetime_secs: meta.freshness_lifetime_secs,
                method: meta.method,
                uri: meta.uri,
                vary_key: meta.vary_key,
                date_unix: meta.date_unix,
                age_secs: meta.age_secs,
                no_vary_search: data
                    .no_vary_search_header
                    .as_deref()
                    .and_then(NoVarySearch::parse),
                address_space: data.address_space,
            };
            self.promote_disk_entry(data);
            return (decision, Some(response));
        }

        (CacheDecision::Miss, None)
    }

    /// Looks up a cache decision for a request (in-memory view, legacy [`CacheEntry`] API).
    ///
    /// Spec: RFC 9111 §4 — constructing responses from caches: freshness check
    /// uses `current_age` vs `freshness_lifetime`; `no-cache`/`max-age=0` force
    /// revalidation; `only-if-cached` never forwards. When multiple stored
    /// responses match, the most recent one (by `Date`, §4/§4.1) is selected.
    /// Stale responses within `stale-while-revalidate` return
    /// [`CacheDecision::StaleWhileRevalidate`] (RFC 5861 §3).
    #[must_use]
    pub fn lookup(
        &self,
        partition: &NetworkPartitionKey,
        method: &str,
        uri: &str,
        request_headers: &Headers,
        now_unix: u64,
    ) -> (CacheDecision, Option<&CacheEntry>) {
        let pk = CachePartitionKey::from_network(partition);
        let Some((bucket_key, idx)) =
            self.find_best_memory_match(&pk, method, uri, request_headers)
        else {
            return (CacheDecision::Miss, None);
        };
        let Some(entry) = self.entries.get(&bucket_key).and_then(|v| v.get(idx)) else {
            return (CacheDecision::Miss, None);
        };
        (
            cache_decision_for_entry(&entry.meta, request_headers, now_unix),
            Some(entry.as_legacy_entry()),
        )
    }

    /// Invalidates entries for a URI after non-error unsafe methods.
    /// Spec: RFC 9111 §4.4 + SPEC §6 — invalidation is strictly partition-scoped:
    /// a POST in one context must never evict another partition's entries.
    pub fn invalidate(&mut self, partition: &NetworkPartitionKey, uri: &str) {
        let pk = CachePartitionKey::from_network(partition);
        let mut disk_hashes = Vec::new();
        self.entries.retain(|(p, _, entry_uri), variants| {
            if p == &pk && entry_uri == uri {
                for v in variants.iter() {
                    self.current_bytes = self.current_bytes.saturating_sub(v.byte_size);
                    if let Some(h) = &v.disk_key_hash {
                        disk_hashes.push(h.clone());
                    }
                }
                false
            } else {
                true
            }
        });
        self.partials.retain(|(p, _, entry_uri), variants| {
            if p == &pk && entry_uri == uri {
                for v in variants.iter() {
                    self.current_bytes = self.current_bytes.saturating_sub(v.byte_size);
                }
                false
            } else {
                true
            }
        });
        let base = uri_without_query_or_fragment(uri);
        self.nvs_index.retain(|(p, _, b), list| {
            if p == &pk && b == base {
                list.retain(|u| u != uri);
                !list.is_empty()
            } else {
                true
            }
        });
        if let Some(disk) = self.disk.as_mut() {
            for rec in disk.index_records() {
                if rec.key.partition == pk && rec.key.uri == uri {
                    disk_hashes.push(rec.key_hash);
                }
            }
            for h in disk_hashes {
                let _ = disk.remove(&h);
            }
            self.sync_disk_index();
        }
    }

    /// Applies a 304 validation response to a stored complete entry whose
    /// secondary key and validator snapshot still match.
    ///
    /// Spec: RFC 9111 §4.3.4 (freshening stored responses upon validation),
    /// §3.2 (updating stored header fields).
    pub fn apply_background_revalidation(
        &mut self,
        partition: &NetworkPartitionKey,
        method: &str,
        uri: &str,
        vary_key: &[(String, String)],
        expected_etag: Option<&str>,
        expected_last_modified: Option<&str>,
        response_headers: &Headers,
        request_headers: &Headers,
        now_unix: u64,
    ) -> bool {
        self.freshen_validated(
            partition,
            method,
            uri,
            vary_key,
            expected_etag,
            expected_last_modified,
            response_headers,
            request_headers,
            now_unix,
        )
        .is_some()
    }

    /// Builds conditional revalidation headers from a stale entry.
    /// Spec: RFC 9110 §13.2 — If-None-Match / If-Modified-Since.
    #[must_use]
    pub fn revalidation_headers(entry: &CacheEntry) -> Vec<(String, String)> {
        extract_revalidation_headers(&entry.headers)
    }

    /// Age header value for a served-from-cache response. Spec: RFC 9111 §4.2.3.
    #[must_use]
    pub fn current_age(entry: &CacheEntry, now_unix: u64) -> u64 {
        entry.current_age(now_unix)
    }

    /// Number of stored in-memory variant entries (complete and partial sets).
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.values().map(Vec::len).sum::<usize>() + self.partial_count()
    }

    /// Whether the in-memory cache is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.partials.is_empty()
    }

    /// Purges entries whose staleness exceeds a multiple of their freshness lifetime.
    pub fn purge_stale(&mut self, now_unix: u64, max_staleness: Duration) {
        let max = max_staleness.as_secs();
        let mut removed_hashes = Vec::new();
        let mut removed_nvs = Vec::new();
        self.entries.retain(|(p, m, u), variants| {
            variants.retain(|entry| {
                let keep = entry.meta.current_age(now_unix)
                    <= entry.meta.freshness_lifetime_secs.saturating_add(max);
                if !keep {
                    self.current_bytes = self.current_bytes.saturating_sub(entry.byte_size);
                    if let Some(h) = &entry.disk_key_hash {
                        removed_hashes.push(h.clone());
                    }
                }
                keep
            });
            if variants.is_empty() {
                removed_nvs.push((p.clone(), m.clone(), u.clone()));
                false
            } else {
                true
            }
        });
        for (p, m, u) in removed_nvs {
            self.prune_nvs_index_if_unused(&p, &m, &u);
        }
        self.partials.retain(|_, variants| {
            variants.retain(|set| {
                let keep = set.meta.current_age(now_unix)
                    <= set.meta.freshness_lifetime_secs.saturating_add(max);
                if !keep {
                    self.current_bytes = self.current_bytes.saturating_sub(set.byte_size);
                }
                keep
            });
            !variants.is_empty()
        });
        if let Some(disk) = self.disk.as_mut() {
            for h in removed_hashes {
                let _ = disk.remove(&h);
            }
            self.sync_disk_index();
        }
    }

    fn bump_lru(&mut self) -> u64 {
        let next = self.next_lru;
        self.next_lru = self.next_lru.saturating_add(1);
        next
    }

    fn find_best_memory_match(
        &self,
        pk: &CachePartitionKey,
        method: &str,
        uri: &str,
        request_headers: &Headers,
    ) -> Option<(CacheBucketKey, usize)> {
        let exact_key = (pk.clone(), method.to_owned(), uri.to_owned());
        let recency = |entry: &StoredEntry| {
            header_text(&entry.meta.headers, "date")
                .and_then(parse_http_date)
                .or(entry.meta.date_unix)
                .unwrap_or(entry.meta.stored_at_unix)
        };

        let mut best: Option<(u64, CacheBucketKey, usize)> = None;
        if let Some(variants) = self.entries.get(&exact_key) {
            for (idx, entry) in variants.iter().enumerate() {
                if !entry_matches_vary(&entry.meta, request_headers) {
                    continue;
                }
                let r = recency(entry);
                if best.as_ref().is_none_or(|(br, _, _)| r >= *br) {
                    best = Some((r, exact_key.clone(), idx));
                }
            }
        }
        if best.is_some() {
            return best.map(|(_, k, i)| (k, i));
        }

        let base_key = (
            pk.clone(),
            method.to_owned(),
            uri_without_query_or_fragment(uri).to_owned(),
        );
        let candidate_uris = self.nvs_index.get(&base_key)?;
        for cand_uri in candidate_uris {
            if cand_uri == uri {
                continue;
            }
            let cand_key = (pk.clone(), method.to_owned(), cand_uri.clone());
            let Some(variants) = self.entries.get(&cand_key) else {
                continue;
            };
            for (idx, entry) in variants.iter().enumerate() {
                let Some(nvs) = entry.no_vary_search.as_ref() else {
                    continue;
                };
                if !nvs.matches_uris(&entry.meta.uri, uri)
                    || !entry_matches_vary(&entry.meta, request_headers)
                {
                    continue;
                }
                let r = recency(entry);
                if best.as_ref().is_none_or(|(br, _, _)| r >= *br) {
                    best = Some((r, cand_key.clone(), idx));
                }
            }
        }
        best.map(|(_, k, i)| (k, i))
    }

    fn disk_candidates(
        &self,
        pk: &CachePartitionKey,
        method: &str,
        uri: &str,
    ) -> Vec<DiskIndexRecord> {
        let mut out = Vec::new();
        let exact_key = (pk.clone(), method.to_owned(), uri.to_owned());
        if let Some(list) = self.disk_exact_index.get(&exact_key) {
            out.extend(list.iter().cloned());
        }
        let base_key = (
            pk.clone(),
            method.to_owned(),
            uri_without_query_or_fragment(uri).to_owned(),
        );
        if let Some(list) = self.disk_nvs_index.get(&base_key) {
            for rec in list {
                if rec.key.uri == uri {
                    continue;
                }
                if let Some(nvs) = rec
                    .no_vary_search_header
                    .as_deref()
                    .and_then(NoVarySearch::parse)
                    && nvs.matches_uris(&rec.key.uri, uri)
                {
                    out.push(rec.clone());
                }
            }
        }
        out.sort_by_key(|rec| std::cmp::Reverse(rec.date_unix.unwrap_or(rec.stored_at_unix)));
        out
    }

    fn promote_disk_entry(&mut self, data: DiskEntryData) {
        let byte_size = data.byte_size();
        if self.max_bytes == 0 || byte_size > self.max_bytes {
            return;
        }
        let pk = data.key.partition.clone();
        let key = (pk.clone(), data.key.method.clone(), data.key.uri.clone());
        let hash = disk_key_hash(&data.key);
        let no_vary_search = data
            .no_vary_search_header
            .as_deref()
            .and_then(NoVarySearch::parse);
        let lru = self.bump_lru();
        let has_nvs = no_vary_search.is_some();
        let stored = StoredEntry {
            address_space: data.address_space,
            meta: CacheEntry {
                status: data.status,
                headers: data.headers,
                body: Vec::new(),
                stored_at_unix: data.stored_at_unix,
                freshness_lifetime_secs: data.freshness_lifetime_secs,
                method: data.key.method,
                uri: data.key.uri,
                vary_key: data.key.vary_key,
                date_unix: data.date_unix,
                age_secs: data.age_secs,
            },
            body: data.body,
            no_vary_search,
            code_cache: data.code_cache,
            lru_seq: lru,
            byte_size,
            disk_key_hash: Some(hash),
            materialized: OnceLock::new(),
        };
        self.remove_matching_entry_variant(&key, &stored.meta.vary_key, false);
        self.evict_memory_to_fit(byte_size);
        self.current_bytes = self.current_bytes.saturating_add(byte_size);
        self.entries.entry(key.clone()).or_default().push(stored);
        if has_nvs {
            self.add_nvs_index(&pk, &key.1, &key.2);
        }
    }

    fn evict_memory_to_fit(&mut self, incoming_bytes: usize) {
        while self.current_bytes.saturating_add(incoming_bytes) > self.max_bytes {
            let oldest_entry = self
                .entries
                .iter()
                .flat_map(|(k, variants)| {
                    variants
                        .iter()
                        .enumerate()
                        .map(move |(i, e)| (e.lru_seq, k.clone(), i))
                })
                .min_by_key(|(lru, _, _)| *lru);
            if let Some((_, key, idx)) = oldest_entry
                && let Some(variants) = self.entries.get_mut(&key)
            {
                let removed = variants.remove(idx);
                self.current_bytes = self.current_bytes.saturating_sub(removed.byte_size);
                if variants.is_empty() {
                    self.entries.remove(&key);
                    self.prune_nvs_index_if_unused(&key.0, &key.1, &key.2);
                }
                continue;
            }
            let oldest_partial = self
                .partials
                .iter()
                .flat_map(|(k, variants)| {
                    variants
                        .iter()
                        .enumerate()
                        .map(move |(i, p)| (p.lru_seq, k.clone(), i))
                })
                .min_by_key(|(lru, _, _)| *lru);
            let Some((_, key, idx)) = oldest_partial else {
                break;
            };
            if let Some(variants) = self.partials.get_mut(&key) {
                let removed = variants.remove(idx);
                self.current_bytes = self.current_bytes.saturating_sub(removed.byte_size);
                if variants.is_empty() {
                    self.partials.remove(&key);
                }
            }
        }
    }

    fn remove_matching_entry_variant(
        &mut self,
        key: &CacheBucketKey,
        vary_key: &[(String, String)],
        remove_from_disk: bool,
    ) {
        let mut removed_hashes = Vec::new();
        let mut became_empty = false;
        if let Some(variants) = self.entries.get_mut(key) {
            variants.retain(|e| {
                if e.meta.vary_key == *vary_key {
                    self.current_bytes = self.current_bytes.saturating_sub(e.byte_size);
                    if remove_from_disk && let Some(h) = &e.disk_key_hash {
                        removed_hashes.push(h.clone());
                    }
                    false
                } else {
                    true
                }
            });
            became_empty = variants.is_empty();
        }
        if became_empty {
            self.entries.remove(key);
            self.prune_nvs_index_if_unused(&key.0, &key.1, &key.2);
        }
        if remove_from_disk && let Some(disk) = self.disk.as_mut() {
            for h in removed_hashes {
                let _ = disk.remove(&h);
            }
        }
    }

    fn remove_matching_partial_variant(
        &mut self,
        key: &CacheBucketKey,
        vary_key: &[(String, String)],
    ) {
        let mut became_empty = false;
        if let Some(variants) = self.partials.get_mut(key) {
            variants.retain(|set| {
                if set.meta.vary_key == *vary_key {
                    self.current_bytes = self.current_bytes.saturating_sub(set.byte_size);
                    false
                } else {
                    true
                }
            });
            became_empty = variants.is_empty();
        }
        if became_empty {
            self.partials.remove(key);
        }
    }

    fn remove_buckets_matching<F>(&mut self, mut predicate: F)
    where
        F: FnMut(&CacheBucketKey) -> bool,
    {
        self.entries.retain(|k, variants| {
            if predicate(k) {
                for v in variants.iter() {
                    self.current_bytes = self.current_bytes.saturating_sub(v.byte_size);
                }
                false
            } else {
                true
            }
        });
        self.partials.retain(|k, variants| {
            if predicate(k) {
                for v in variants.iter() {
                    self.current_bytes = self.current_bytes.saturating_sub(v.byte_size);
                }
                false
            } else {
                true
            }
        });
        self.nvs_index.retain(|(p, m, base), list| {
            list.retain(|uri| !predicate(&(p.clone(), m.clone(), uri.clone())));
            let _ = base;
            !list.is_empty()
        });
    }

    fn add_nvs_index(&mut self, pk: &CachePartitionKey, method: &str, uri: &str) {
        let base_key = (
            pk.clone(),
            method.to_owned(),
            uri_without_query_or_fragment(uri).to_owned(),
        );
        let list = self.nvs_index.entry(base_key).or_default();
        if !list.iter().any(|u| u == uri) {
            list.push(uri.to_owned());
        }
    }

    fn prune_nvs_index_if_unused(&mut self, pk: &CachePartitionKey, method: &str, uri: &str) {
        let exact_key = (pk.clone(), method.to_owned(), uri.to_owned());
        let still_has_nvs = self
            .entries
            .get(&exact_key)
            .is_some_and(|list| list.iter().any(|e| e.no_vary_search.is_some()));
        if still_has_nvs {
            return;
        }
        let base_key = (
            pk.clone(),
            method.to_owned(),
            uri_without_query_or_fragment(uri).to_owned(),
        );
        if let Some(list) = self.nvs_index.get_mut(&base_key) {
            list.retain(|u| u != uri);
            if list.is_empty() {
                self.nvs_index.remove(&base_key);
            }
        }
    }

    fn index_disk_record(&mut self, rec: DiskIndexRecord) {
        let exact_key = (
            rec.key.partition.clone(),
            rec.key.method.clone(),
            rec.key.uri.clone(),
        );
        self.disk_exact_index
            .entry(exact_key)
            .or_default()
            .push(rec.clone());
        if rec.no_vary_search_header.is_some() {
            let base_key = (
                rec.key.partition.clone(),
                rec.key.method.clone(),
                rec.base_uri.clone(),
            );
            self.disk_nvs_index.entry(base_key).or_default().push(rec);
        }
    }

    fn sync_disk_index(&mut self) {
        self.disk_exact_index.clear();
        self.disk_nvs_index.clear();
        let records = self
            .disk
            .as_ref()
            .map(DiskCache::index_records)
            .unwrap_or_default();
        for rec in records {
            self.index_disk_record(rec);
        }
    }
}

fn strip_partial_entity_length_headers(headers: &mut Headers) {
    remove_header(headers, "content-range");
    remove_header(headers, "content-length");
}

/// Merges a new contiguous byte range into sorted stored segments, preferring
/// the newer bytes on overlap (the caller has already verified the strong
/// validator is identical) and coalescing adjacent segments.
fn merge_segments(
    existing: &[(ByteRange, Vec<u8>)],
    new_range: ByteRange,
    new_body: Vec<u8>,
) -> Vec<(ByteRange, Vec<u8>)> {
    let mut result = Vec::with_capacity(existing.len() + 1);
    for (range, body) in existing {
        if range.last < new_range.first || range.first > new_range.last {
            result.push((*range, body.clone()));
            continue;
        }
        if range.first < new_range.first {
            let end = new_range.first - 1;
            if let Ok(len) = usize::try_from(end - range.first + 1)
                && let Some(prefix) = body.get(..len)
            {
                result.push((
                    ByteRange {
                        first: range.first,
                        last: end,
                    },
                    prefix.to_vec(),
                ));
            }
        }
        if range.last > new_range.last {
            let start = new_range.last + 1;
            if let Ok(offset) = usize::try_from(start - range.first)
                && let Some(suffix) = body.get(offset..)
            {
                result.push((
                    ByteRange {
                        first: start,
                        last: range.last,
                    },
                    suffix.to_vec(),
                ));
            }
        }
    }
    result.push((new_range, new_body));
    result.sort_by_key(|(range, _)| range.first);
    let mut merged: Vec<(ByteRange, Vec<u8>)> = Vec::with_capacity(result.len());
    for (range, body) in result {
        if let Some((last_range, last_body)) = merged.last_mut()
            && last_range.last.saturating_add(1) == range.first
        {
            last_range.last = range.last;
            last_body.extend_from_slice(&body);
            continue;
        }
        merged.push((range, body));
    }
    merged
}

/// Builds the complete 200 entry produced when stored partial segments cover the
/// entire representation.
///
/// Spec: RFC 9110 §15.3.7.3 ("If the union consists of the entire range of the
/// representation, then the client MUST process the combined response as if it
/// were a complete 200 (OK) response, including a Content-Length header field
/// that reflects the complete length").
fn complete_from_partial(set: &PartialSet, body: Vec<u8>) -> CacheEntry {
    let mut meta = set.meta.clone();
    meta.status = 200;
    meta.body = body;
    remove_header(&mut meta.headers, "content-range");
    let length = meta.body.len().to_string();
    set_header(&mut meta.headers, "content-length", &length);
    meta.date_unix = header_text(&meta.headers, "date").and_then(parse_http_date);
    meta.freshness_lifetime_secs = freshness_lifetime(&meta.headers, 200, meta.stored_at_unix);
    meta
}

/// RFC 9111 §4.1 secondary key matching: combine ALL Vary header fields
/// (RFC 9110 §5.3), normalize field names case-insensitively, and reject any
/// response containing `*` in any Vary field.
fn entry_matches_vary(entry: &CacheEntry, request_headers: &Headers) -> bool {
    let Some(vary) = header_combined(&entry.headers, "vary") else {
        return true;
    };
    let names: Vec<String> = vary
        .split(',')
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    if names.iter().any(|n| n == "*") {
        return false;
    }
    names.iter().all(|name| {
        entry
            .vary_key
            .iter()
            .find(|(n, _)| n == name)
            .is_some_and(|(_, v)| header_combined(request_headers, name).unwrap_or_default() == *v)
    })
}

/// RFC 9111 §4/§5.2 cache-reuse decision for one selected stored response.
/// Shared by complete-response and partial-response lookup.
fn cache_decision_for_entry(
    entry: &CacheEntry,
    request_headers: &Headers,
    now_unix: u64,
) -> CacheDecision {
    let response_cc =
        header_combined(&entry.headers, "cache-control").map(|s| s.to_ascii_lowercase());
    let response_directives: Vec<&str> = response_cc
        .as_deref()
        .map_or_default(|cc| cc.split(',').map(str::trim).collect());
    if response_directives
        .iter()
        .any(|d| *d == "no-cache" || d.starts_with("no-cache="))
    {
        return CacheDecision::Revalidate;
    }
    // RFC 9111 §5.2.2.10: s-maxage implies proxy-revalidate, so a stale
    // s-maxage response cannot be served under max-stale.
    let has_s_maxage = response_directives.iter().any(|directive| {
        directive
            .strip_prefix("s-maxage=")
            .is_some_and(|value| value.trim_matches('"').parse::<u64>().is_ok())
    });
    let response_must_revalidate = has_s_maxage
        || response_directives
            .iter()
            .any(|d| *d == "must-revalidate" || *d == "proxy-revalidate");
    // RFC 9111 §5.2.1 request directives constrain reuse from the cache:
    // no-cache and max-age=0 force revalidation; max-age=N tightens the
    // freshness window; min-fresh requires remaining lifetime; max-stale
    // permits serving stale responses unless must-revalidate / proxy-revalidate.
    let request_cc =
        header_combined(request_headers, "cache-control").map(|s| s.to_ascii_lowercase());
    if request_cc.is_none()
        && header_combined(request_headers, "pragma").is_some_and(|p| {
            p.to_ascii_lowercase()
                .split(',')
                .any(|d| d.trim() == "no-cache")
        })
    {
        // RFC 9111 §5.4: Pragma: no-cache when Cache-Control is absent.
        return CacheDecision::Revalidate;
    }
    let directives: Vec<&str> = request_cc
        .as_deref()
        .map_or_default(|cc| cc.split(',').map(str::trim).collect());
    if directives.contains(&"no-cache") {
        return CacheDecision::Revalidate;
    }
    let mut request_max_age: Option<u64> = None;
    let mut min_fresh: Option<u64> = None;
    for directive in &directives {
        if let Some(value) = directive.strip_prefix("max-age=")
            && let Some(secs) = parse_delta_seconds(value)
        {
            request_max_age = Some(request_max_age.map_or(secs, |previous| previous.min(secs)));
        } else if let Some(value) = directive.strip_prefix("min-fresh=")
            && let Some(secs) = parse_delta_seconds(value)
        {
            min_fresh = Some(min_fresh.map_or(secs, |previous| previous.min(secs)));
        }
    }
    // `max-age=0` is a request for end-to-end revalidation (RFC 9111
    // §5.2.1.1); it must not be satisfied by a stale allowance later.
    if request_max_age == Some(0) {
        return CacheDecision::Revalidate;
    }
    let age = entry.current_age(now_unix);
    let mut lifetime = entry.freshness_lifetime_secs;
    if let Some(secs) = request_max_age {
        lifetime = lifetime.min(secs);
    }
    // RFC 9111 §5.2.1.7 only-if-cached: the client accepts ONLY a cached
    // response — no network forward, no revalidation.
    if directives.contains(&"only-if-cached") {
        return CacheDecision::Fresh;
    }
    if let Some(min_fresh) = min_fresh
        && lifetime.saturating_sub(age) < min_fresh
    {
        return CacheDecision::Revalidate;
    }
    if age < lifetime {
        return CacheDecision::Fresh;
    }
    // Entry is stale. RFC 9111 §5.2.2.2 / §5.2.2.8: `must-revalidate` and
    // `proxy-revalidate` prohibit serving a stale entry even when the
    // request includes `max-stale`. RFC 9111 §4.2.4 and RFC 5861 §3 also
    // prohibit stale-while-revalidate under those directives.
    if !response_must_revalidate {
        // RFC 9111 §5.2.1.2: bare `max-stale` accepts any staleness;
        // `max-stale=N` bounds it. Repeated values combine restrictively —
        // the smallest numeric bound wins over a bare token — and a
        // malformed value (`max-stale=invalid`) is ignored, never unbounded.
        let mut bare = false;
        let mut bound: Option<u64> = None;
        for directive in &directives {
            if *directive == "max-stale" {
                bare = true;
            } else if let Some(value) = directive.strip_prefix("max-stale=")
                && let Ok(secs) = value.trim_matches('"').parse::<u64>()
            {
                bound = Some(bound.map_or(secs, |prev| prev.min(secs)));
            }
        }
        let staleness = age.saturating_sub(lifetime);
        let allowed = match bound {
            Some(secs) => staleness <= secs,
            None => bare,
        };
        if allowed {
            return CacheDecision::Fresh;
        }
        // RFC 5861 §3: stale-while-revalidate allows serving the stale
        // response during its window while the cache revalidates. A
        // request `max-age`/`min-fresh` restriction is not widened by the
        // response extension, so only serve it when the request did not
        // tighten freshness and did not ask for max-stale.
        if request_max_age.is_none()
            && min_fresh.is_none()
            && !bare
            && bound.is_none()
            && let Some(window) = CacheEntry::stale_while_revalidate_seconds(&entry.headers)
            && staleness <= window
        {
            return CacheDecision::StaleWhileRevalidate;
        }
    }
    CacheDecision::Revalidate
}

/// Current Unix time helper (system-dependent, never fails hard).
#[must_use]
pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ae_base::{SiteKey, StoragePartitionId};
    use ae_url::{Host, Origin};

    type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

    fn partition() -> TestResult<NetworkPartitionKey> {
        Ok(NetworkPartitionKey::new(
            StoragePartitionId::new(1),
            SiteKey::new("https", "example.com")?,
            SiteKey::new("https", "example.com")?,
            Origin::new_tuple("https", Host::parse("example.com", false)?, None),
        ))
    }

    fn partition_other_top() -> TestResult<NetworkPartitionKey> {
        Ok(NetworkPartitionKey::new(
            StoragePartitionId::new(1),
            SiteKey::new("https", "other.example")?,
            SiteKey::new("https", "example.com")?,
            Origin::new_tuple("https", Host::parse("example.com", false)?, None),
        ))
    }

    #[test]
    fn parses_all_http_date_formats() {
        assert_eq!(
            parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT"),
            Some(784_111_777)
        );
        assert_eq!(
            parse_http_date("Sunday, 06-Nov-94 08:49:37 GMT"),
            Some(784_111_777)
        );
        assert_eq!(
            parse_http_date("Sun Nov  6 08:49:37 1994"),
            Some(784_111_777)
        );
    }

    #[test]
    fn max_age_and_heuristic_freshness() {
        let mut headers = Headers::new();
        drop(headers.append_str("cache-control", "max-age=600"));
        assert_eq!(freshness_lifetime(&headers, 200, 1000), 600);
        let mut lm = Headers::new();
        drop(lm.append_str("last-modified", "Sun, 06 Nov 1994 08:49:37 GMT"));
        assert_eq!(freshness_lifetime(&lm, 200, 784_111_777 + 1000), 100);
    }

    #[test]
    fn store_lookup_and_partition_isolation() -> TestResult<()> {
        let mut cache = HttpCache::default();
        let mut headers = Headers::new();
        drop(headers.append_str("cache-control", "max-age=60"));
        let entry = CacheEntry {
            status: 200,
            headers,
            body: b"data".to_vec(),
            stored_at_unix: 1000,
            freshness_lifetime_secs: 60,
            method: "GET".to_owned(),
            uri: "https://example.com/x".to_owned(),
            vary_key: Vec::new(),
            date_unix: None,
            age_secs: 0,
        };
        cache.store(&partition()?, entry);
        let req = Headers::new();
        let (decision, found) =
            cache.lookup(&partition()?, "GET", "https://example.com/x", &req, 1030);
        assert_eq!(decision, CacheDecision::Fresh);
        assert!(found.is_some());
        let (decision, _) = cache.lookup(&partition()?, "GET", "https://example.com/x", &req, 2000);
        assert_eq!(decision, CacheDecision::Revalidate);
        // Isolation: different partition yields a miss.
        let other = partition_other_top()?;
        let (decision, _) = cache.lookup(&other, "GET", "https://example.com/x", &req, 1030);
        assert_eq!(decision, CacheDecision::Miss);
        Ok(())
    }

    #[test]
    fn not_storable_with_no_store() {
        let mut headers = Headers::new();
        drop(headers.append_str("cache-control", "no-store"));
        assert!(!is_storable("GET", 200, None, &headers));
        assert!(!is_storable("POST", 200, None, &Headers::new()));
        assert!(is_storable("GET", 404, None, &Headers::new()));
    }

    fn entry(uri: &str, vary_key: Vec<(String, String)>, cc: &str) -> TestResult<CacheEntry> {
        let mut headers = Headers::new();
        headers
            .append_str("cache-control", cc)
            .map_err(|e| format!("{e:?}"))?;
        if !vary_key.is_empty() {
            let names: Vec<&str> = vary_key.iter().map(|(n, _)| n.as_str()).collect();
            headers
                .append_str("vary", &names.join(", "))
                .map_err(|e| format!("{e:?}"))?;
        }
        Ok(CacheEntry {
            status: 200,
            headers,
            body: b"body".to_vec(),
            stored_at_unix: 1000,
            freshness_lifetime_secs: 500,
            method: "GET".to_owned(),
            uri: uri.to_owned(),
            vary_key,
            date_unix: None,
            age_secs: 0,
        })
    }

    #[test]
    fn invalidation_never_crosses_partitions() -> TestResult<()> {
        // Regression: invalidate() used to evict matching URIs across ALL
        // partitions — a POST in one context could destroy another's cache.
        let mut cache = HttpCache::default();
        let pa = partition()?;
        let pb = partition_other_top()?;
        cache.store(
            &pa,
            entry("https://example.com/x", Vec::new(), "max-age=500")?,
        );
        cache.store(
            &pb,
            entry("https://example.com/x", Vec::new(), "max-age=500")?,
        );
        cache.invalidate(&pa, "https://example.com/x");
        let empty = Headers::new();
        assert!(matches!(
            cache
                .lookup(&pa, "GET", "https://example.com/x", &empty, 1001)
                .0,
            CacheDecision::Miss
        ));
        assert!(
            matches!(
                cache
                    .lookup(&pb, "GET", "https://example.com/x", &empty, 1001)
                    .0,
                CacheDecision::Fresh
            ),
            "other partition's entry must survive"
        );
        Ok(())
    }

    #[test]
    fn variant_replacement_and_vary_selection() -> TestResult<()> {
        let mut cache = HttpCache::default();
        let pa = partition()?;
        let uri = "https://example.com/v";
        // Two variants distinguished by Accept-Encoding.
        cache.store(
            &pa,
            entry(
                uri,
                vec![("accept-encoding".to_owned(), "gzip".to_owned())],
                "max-age=500",
            )?,
        );
        cache.store(
            &pa,
            entry(
                uri,
                vec![("accept-encoding".to_owned(), "br".to_owned())],
                "max-age=500",
            )?,
        );
        // Re-storing the gzip variant replaces it rather than accumulating.
        let mut replacement = entry(
            uri,
            vec![("accept-encoding".to_owned(), "gzip".to_owned())],
            "max-age=500",
        )?;
        replacement.body = b"new-gzip".to_vec();
        cache.store(&pa, replacement);
        let mut req = Headers::new();
        req.append_str("accept-encoding", "gzip")
            .map_err(|e| format!("{e:?}"))?;
        let (decision, found) = cache.lookup(&pa, "GET", uri, &req, 1001);
        assert!(matches!(decision, CacheDecision::Fresh));
        assert_eq!(
            found.map(|e| e.body.as_slice()),
            Some(b"new-gzip".as_slice())
        );
        // The br variant is independently selectable.
        let mut req2 = Headers::new();
        req2.append_str("accept-encoding", "br")
            .map_err(|e| format!("{e:?}"))?;
        let (_, found2) = cache.lookup(&pa, "GET", uri, &req2, 1001);
        assert_eq!(found2.map(|e| e.body.as_slice()), Some(b"body".as_slice()));
        // A request whose header matches NEITHER variant misses.
        let mut req3 = Headers::new();
        req3.append_str("accept-encoding", "zstd")
            .map_err(|e| format!("{e:?}"))?;
        assert!(matches!(
            cache.lookup(&pa, "GET", uri, &req3, 1001).0,
            CacheDecision::Miss
        ));
        Ok(())
    }

    #[test]
    fn request_cache_directives_constrain_reuse() -> TestResult<()> {
        let mut cache = HttpCache::default();
        let pa = partition()?;
        let uri = "https://example.com/d";
        cache.store(&pa, entry(uri, Vec::new(), "max-age=500")?);
        let empty = Headers::new();
        assert!(matches!(
            cache.lookup(&pa, "GET", uri, &empty, 1100).0,
            CacheDecision::Fresh
        ));
        // no-cache forces revalidation even when fresh.
        let mut nc = Headers::new();
        nc.append_str("cache-control", "no-cache")
            .map_err(|e| format!("{e:?}"))?;
        assert!(matches!(
            cache.lookup(&pa, "GET", uri, &nc, 1100).0,
            CacheDecision::Revalidate
        ));
        // max-age=10 in the request tightens freshness: age 100 > 10 → revalidate.
        let mut ma = Headers::new();
        ma.append_str("cache-control", "max-age=10")
            .map_err(|e| format!("{e:?}"))?;
        assert!(matches!(
            cache.lookup(&pa, "GET", uri, &ma, 1100).0,
            CacheDecision::Revalidate
        ));
        // max-stale permits even expired entries.
        let mut ms = Headers::new();
        ms.append_str("cache-control", "max-stale")
            .map_err(|e| format!("{e:?}"))?;
        assert!(matches!(
            cache.lookup(&pa, "GET", uri, &ms, 9999).0,
            CacheDecision::Fresh
        ));
        Ok(())
    }

    fn custom_entry(
        headers: Headers,
        uri: &str,
        stored_at: u64,
        lifetime: u64,
        vary_key: Vec<(String, String)>,
    ) -> CacheEntry {
        CacheEntry {
            status: 200,
            headers,
            body: b"body".to_vec(),
            stored_at_unix: stored_at,
            freshness_lifetime_secs: lifetime,
            method: "GET".into(),
            uri: uri.into(),
            vary_key,
            date_unix: None,
            age_secs: 0,
        }
    }

    #[test]
    fn vary_star_never_matches_any_request() -> TestResult<()> {
        // RFC 9111 §4.1: `Vary: *` stored responses are never reusable.
        let pa = partition()?;
        let mut headers = Headers::new();
        headers
            .append_str("cache-control", "max-age=500")
            .map_err(|e| format!("{e:?}"))?;
        headers
            .append_str("vary", "*")
            .map_err(|e| format!("{e:?}"))?;
        let key = HttpCache::vary_key_for(&headers, &Headers::new());
        let mut cache = HttpCache::default();
        cache.store(
            &pa,
            custom_entry(headers, "https://a.example/x", 1000, 500, key),
        );
        let (decision, _) = cache.lookup(&pa, "GET", "https://a.example/x", &Headers::new(), 1001);
        assert_eq!(decision, CacheDecision::Miss, "Vary:* must never match");
        Ok(())
    }

    #[test]
    fn vary_names_are_case_insensitive_in_both_directions() -> TestResult<()> {
        // Regression: mixed-case `Vary: Accept-Encoding` previously never matched
        // because only the stored key was lowercased.
        let pa = partition()?;
        let mut headers = Headers::new();
        headers
            .append_str("cache-control", "max-age=500")
            .map_err(|e| format!("{e:?}"))?;
        headers
            .append_str("vary", "Accept-Encoding")
            .map_err(|e| format!("{e:?}"))?;
        let mut req = Headers::new();
        req.append_str("accept-encoding", "gzip")
            .map_err(|e| format!("{e:?}"))?;
        let key = HttpCache::vary_key_for(&headers, &req);
        let mut cache = HttpCache::default();
        cache.store(
            &pa,
            custom_entry(headers, "https://a.example/v", 1000, 500, key),
        );
        let (decision, _) = cache.lookup(&pa, "GET", "https://a.example/v", &req, 1001);
        assert_eq!(decision, CacheDecision::Fresh, "mixed-case Vary must match");
        Ok(())
    }

    #[test]
    fn s_maxage_overrides_max_age_regardless_of_order() -> TestResult<()> {
        // RFC 9111 §5.2.2.10 — regression: directive iteration order used to win.
        for cc in ["max-age=10, s-maxage=60", "s-maxage=60, max-age=10"] {
            let mut headers = Headers::new();
            headers
                .append_str("cache-control", cc)
                .map_err(|e| format!("{e:?}"))?;
            assert_eq!(freshness_lifetime(&headers, 200, 0), 60, "{cc}");
        }
        Ok(())
    }

    #[test]
    fn max_stale_is_bounded_by_its_value() -> TestResult<()> {
        // Regression: any max-stale token used to relax freshness without limit.
        let pa = partition()?;
        let mut headers = Headers::new();
        headers
            .append_str("cache-control", "max-age=10")
            .map_err(|e| format!("{e:?}"))?;
        let mut cache = HttpCache::default();
        cache.store(
            &pa,
            custom_entry(headers, "https://a.example/s", 1000, 10, vec![]),
        );
        let mut req = Headers::new();
        req.append_str("cache-control", "max-stale=5")
            .map_err(|e| format!("{e:?}"))?;
        // 90 seconds stale exceeds the 5-second bound.
        let (decision, _) = cache.lookup(&pa, "GET", "https://a.example/s", &req, 1100);
        assert_eq!(decision, CacheDecision::Revalidate);
        // 3 seconds stale is within the bound.
        let (decision, _) = cache.lookup(&pa, "GET", "https://a.example/s", &req, 1013);
        assert_eq!(decision, CacheDecision::Fresh);
        // Bare max-stale accepts any staleness.
        let mut req2 = Headers::new();
        req2.append_str("cache-control", "max-stale")
            .map_err(|e| format!("{e:?}"))?;
        let (decision, _) = cache.lookup(&pa, "GET", "https://a.example/s", &req2, 1100);
        assert_eq!(decision, CacheDecision::Fresh);
        Ok(())
    }

    #[test]
    fn only_if_cached_serves_without_revalidation() -> TestResult<()> {
        // RFC 9111 §5.2.1.7 — even a stale entry is served; no network forward.
        let pa = partition()?;
        let mut headers = Headers::new();
        headers
            .append_str("cache-control", "max-age=10")
            .map_err(|e| format!("{e:?}"))?;
        let mut cache = HttpCache::default();
        cache.store(
            &pa,
            custom_entry(headers, "https://a.example/o", 1000, 10, vec![]),
        );
        let mut req = Headers::new();
        req.append_str("cache-control", "only-if-cached")
            .map_err(|e| format!("{e:?}"))?;
        let (decision, _) = cache.lookup(&pa, "GET", "https://a.example/o", &req, 9999);
        assert_eq!(decision, CacheDecision::Fresh);
        Ok(())
    }

    #[test]
    fn current_age_uses_date_and_age_headers() {
        // RFC 9111 §4.2.3 — regression: resident time alone undercounted age.
        let mut headers = Headers::new();
        drop(headers.append_str("cache-control", "max-age=100"));
        drop(headers.append_str("age", "40"));
        let mut e = custom_entry(headers, "https://a.example/age", 1000, 100, vec![]);
        e.age_secs = 40;
        // Age header contributes 40 seconds of initial age even at receipt instant.
        assert_eq!(e.current_age(1000), 40);
        assert_eq!(e.current_age(1010), 50);
    }

    #[test]
    fn revalidation_headers_prefer_etag_then_last_modified() {
        // RFC 9111 §4.3.1 conditional revalidation construction.
        let mut headers = Headers::new();
        drop(headers.append_str("etag", "\"abc\""));
        drop(headers.append_str("last-modified", "Sun, 06 Nov 1994 08:49:37 GMT"));
        let e = custom_entry(headers, "https://a.example/r", 1000, 100, vec![]);
        assert_eq!(
            e.revalidation_headers(),
            vec![("if-none-match".to_owned(), "\"abc\"".to_owned())]
        );
        let mut headers2 = Headers::new();
        drop(headers2.append_str("last-modified", "Sun, 06 Nov 1994 08:49:37 GMT"));
        let e2 = custom_entry(headers2, "https://a.example/r2", 1000, 100, vec![]);
        assert_eq!(e2.revalidation_headers().len(), 1);
    }

    #[test]
    fn repeated_vary_headers_star_and_cookie_are_combined() -> TestResult<()> {
        let pa = partition()?;
        // Vary: Accept-Encoding + Vary: * -> MUST miss.
        let mut resp_star = Headers::new();
        resp_star
            .append_str("cache-control", "max-age=500")
            .map_err(|e| format!("{e:?}"))?;
        resp_star
            .append_str("vary", "Accept-Encoding")
            .map_err(|e| format!("{e:?}"))?;
        resp_star
            .append_str("vary", "*")
            .map_err(|e| format!("{e:?}"))?;
        let mut req = Headers::new();
        req.append_str("accept-encoding", "gzip")
            .map_err(|e| format!("{e:?}"))?;
        let key_star = HttpCache::vary_key_for(&resp_star, &req);
        let mut cache = HttpCache::default();
        cache.store(
            &pa,
            custom_entry(
                resp_star,
                "https://example.com/rep-star",
                1000,
                500,
                key_star,
            ),
        );
        let (dec, _) = cache.lookup(&pa, "GET", "https://example.com/rep-star", &req, 1001);
        assert_eq!(dec, CacheDecision::Miss);

        // Vary: Accept-Encoding + Vary: Cookie -> Bob MUST miss Alice's response.
        let mut resp_cookie = Headers::new();
        resp_cookie
            .append_str("cache-control", "max-age=500")
            .map_err(|e| format!("{e:?}"))?;
        resp_cookie
            .append_str("vary", "Accept-Encoding")
            .map_err(|e| format!("{e:?}"))?;
        resp_cookie
            .append_str("vary", "Cookie")
            .map_err(|e| format!("{e:?}"))?;
        let mut req_alice = Headers::new();
        req_alice
            .append_str("accept-encoding", "gzip")
            .map_err(|e| format!("{e:?}"))?;
        req_alice
            .append_str("cookie", "user=alice")
            .map_err(|e| format!("{e:?}"))?;
        let key_alice = HttpCache::vary_key_for(&resp_cookie, &req_alice);
        cache.store(
            &pa,
            custom_entry(
                resp_cookie,
                "https://example.com/rep-vary",
                1000,
                500,
                key_alice,
            ),
        );
        let mut req_bob = Headers::new();
        req_bob
            .append_str("accept-encoding", "gzip")
            .map_err(|e| format!("{e:?}"))?;
        req_bob
            .append_str("cookie", "user=bob")
            .map_err(|e| format!("{e:?}"))?;
        let (dec_bob, _) = cache.lookup(&pa, "GET", "https://example.com/rep-vary", &req_bob, 1001);
        assert_eq!(dec_bob, CacheDecision::Miss);
        let (dec_alice, _) =
            cache.lookup(&pa, "GET", "https://example.com/rep-vary", &req_alice, 1001);
        assert_eq!(dec_alice, CacheDecision::Fresh);
        Ok(())
    }

    #[test]
    fn repeated_cache_control_headers_are_combined() -> TestResult<()> {
        let pa = partition()?;
        // max-age=500 + no-store -> not storable
        let mut resp_ns = Headers::new();
        resp_ns
            .append_str("cache-control", "max-age=500")
            .map_err(|e| format!("{e:?}"))?;
        resp_ns
            .append_str("cache-control", "no-store")
            .map_err(|e| format!("{e:?}"))?;
        assert!(!is_storable("GET", 200, None, &resp_ns));

        // RFC 9111 §3/§5.2.2.7: this is a private (browser) cache, so a
        // `private` response is storable; `private` itself also makes the
        // response explicitly cacheable.
        let mut resp_priv = Headers::new();
        resp_priv
            .append_str("cache-control", "max-age=500")
            .map_err(|e| format!("{e:?}"))?;
        resp_priv
            .append_str("cache-control", "private")
            .map_err(|e| format!("{e:?}"))?;
        assert!(is_storable("GET", 200, None, &resp_priv));
        let mut resp_private_only = Headers::new();
        resp_private_only
            .append_str("cache-control", "private")
            .map_err(|e| format!("{e:?}"))?;
        assert!(is_storable("GET", 201, None, &resp_private_only));

        // max-age=500 + no-cache -> lookup returns Revalidate
        let mut resp_nc = Headers::new();
        resp_nc
            .append_str("cache-control", "max-age=500")
            .map_err(|e| format!("{e:?}"))?;
        resp_nc
            .append_str("cache-control", "no-cache")
            .map_err(|e| format!("{e:?}"))?;
        let mut cache = HttpCache::default();
        cache.store(
            &pa,
            custom_entry(resp_nc, "https://example.com/rep-nc", 1000, 500, vec![]),
        );
        let (dec, _) = cache.lookup(
            &pa,
            "GET",
            "https://example.com/rep-nc",
            &Headers::new(),
            1001,
        );
        assert_eq!(dec, CacheDecision::Revalidate);

        // max-age=10 + s-maxage=60 -> freshness_lifetime returns 60
        let mut resp_smax = Headers::new();
        resp_smax
            .append_str("cache-control", "max-age=10")
            .map_err(|e| format!("{e:?}"))?;
        resp_smax
            .append_str("cache-control", "s-maxage=60")
            .map_err(|e| format!("{e:?}"))?;
        assert_eq!(freshness_lifetime(&resp_smax, 200, 1000), 60);
        Ok(())
    }

    #[test]
    fn max_stale_invalid_and_must_revalidate_and_current_age_consistency() -> TestResult<()> {
        let pa = partition()?;
        let mut resp = Headers::new();
        resp.append_str("cache-control", "max-age=10, must-revalidate")
            .map_err(|e| format!("{e:?}"))?;
        let mut e = custom_entry(resp, "https://example.com/mr", 1000, 10, vec![]);
        e.date_unix = Some(950);
        e.age_secs = 50;
        assert_eq!(e.current_age(1005), 55);
        assert_eq!(HttpCache::current_age(&e, 1005), e.current_age(1005));

        let mut cache = HttpCache::default();
        cache.store(&pa, e);

        // max-stale=invalid must never allow serving a stale entry.
        let mut req_bad_ms = Headers::new();
        req_bad_ms
            .append_str("cache-control", "max-stale=invalid")
            .map_err(|e| format!("{e:?}"))?;
        assert_eq!(
            cache
                .lookup(&pa, "GET", "https://example.com/mr", &req_bad_ms, 5000)
                .0,
            CacheDecision::Revalidate
        );

        // Bare max-stale must not bypass must-revalidate.
        let mut req_ms = Headers::new();
        req_ms
            .append_str("cache-control", "max-stale")
            .map_err(|e| format!("{e:?}"))?;
        assert_eq!(
            cache
                .lookup(&pa, "GET", "https://example.com/mr", &req_ms, 5000)
                .0,
            CacheDecision::Revalidate
        );

        // max-stale=invalid also rejected even without must-revalidate.
        let mut resp_plain = Headers::new();
        resp_plain
            .append_str("cache-control", "max-age=10")
            .map_err(|e| format!("{e:?}"))?;
        cache.store(
            &pa,
            custom_entry(resp_plain, "https://example.com/plain", 1000, 10, vec![]),
        );
        assert_eq!(
            cache
                .lookup(&pa, "GET", "https://example.com/plain", &req_bad_ms, 5000)
                .0,
            CacheDecision::Revalidate
        );
        Ok(())
    }

    #[test]
    fn repeated_lifetimes_take_the_minimum_and_s_maxage_blocks_max_stale() -> TestResult<()> {
        // RFC 9111 §5.2: `max-age=10, max-age=100` is 10 in either order.
        for cc in ["max-age=10, max-age=100", "max-age=100, max-age=10"] {
            let mut headers = Headers::new();
            headers
                .append_str("cache-control", cc)
                .map_err(|e| format!("{e:?}"))?;
            assert_eq!(freshness_lifetime(&headers, 200, 0), 10, "{cc}");
        }
        let mut both = Headers::new();
        both.append_str("cache-control", "s-maxage=60, s-maxage=15, max-age=1")
            .map_err(|e| format!("{e:?}"))?;
        assert_eq!(freshness_lifetime(&both, 200, 0), 15);

        // RFC 9111 §5.2.2.10: s-maxage implies proxy-revalidate.
        let pa = partition()?;
        let mut resp = Headers::new();
        resp.append_str("cache-control", "s-maxage=10")
            .map_err(|e| format!("{e:?}"))?;
        let mut cache = HttpCache::default();
        cache.store(
            &pa,
            custom_entry(resp, "https://example.com/smax", 1000, 10, vec![]),
        );
        let mut bare = Headers::new();
        bare.append_str("cache-control", "max-stale")
            .map_err(|e| format!("{e:?}"))?;
        assert_eq!(
            cache
                .lookup(&pa, "GET", "https://example.com/smax", &bare, 1100)
                .0,
            CacheDecision::Revalidate
        );

        // Repeated max-stale combines to the tighter bound (5), not the bare token.
        let mut plain = Headers::new();
        plain
            .append_str("cache-control", "max-age=10")
            .map_err(|e| format!("{e:?}"))?;
        cache.store(
            &pa,
            custom_entry(plain, "https://example.com/ms", 1000, 10, vec![]),
        );
        let mut tight = Headers::new();
        tight
            .append_str("cache-control", "max-stale, max-stale=100, max-stale=5")
            .map_err(|e| format!("{e:?}"))?;
        assert_eq!(
            cache
                .lookup(&pa, "GET", "https://example.com/ms", &tight, 1100)
                .0,
            CacheDecision::Revalidate
        );
        let mut loose = Headers::new();
        loose
            .append_str("cache-control", "max-stale=200, max-stale=100")
            .map_err(|e| format!("{e:?}"))?;
        assert_eq!(
            cache
                .lookup(&pa, "GET", "https://example.com/ms", &loose, 1100)
                .0,
            CacheDecision::Fresh
        );
        Ok(())
    }

    #[test]
    fn invalid_freshness_metadata_is_stale_and_expires_uses_receipt_time() {
        // RFC 9111 §4.2.1/§5.3: invalid freshness information means stale, and
        // an Expires field without Date is measured from receipt time.
        for cc in [
            "max-age=notanumber",
            "max-age=-5",
            "max-age=\"10\"",
            "s-maxage=abc",
        ] {
            let mut headers = Headers::new();
            drop(headers.append_str("cache-control", cc));
            drop(headers.append_str("last-modified", "Sun, 06 Nov 1994 08:49:37 GMT"));
            assert_eq!(
                freshness_lifetime(&headers, 200, 784_111_777 + 1000),
                0,
                "{cc} must be stale"
            );
        }
        let mut invalid_expires = Headers::new();
        drop(invalid_expires.append_str("expires", "0"));
        drop(invalid_expires.append_str("last-modified", "Sun, 06 Nov 1994 08:49:37 GMT"));
        assert_eq!(
            freshness_lifetime(&invalid_expires, 200, 784_111_777 + 1000),
            0
        );

        // Expires = 08:50:37, receipt/reference time = 08:49:37 -> 60 seconds.
        let mut expires_no_date = Headers::new();
        drop(expires_no_date.append_str("expires", "Sun, 06 Nov 1994 08:50:37 GMT"));
        assert_eq!(freshness_lifetime(&expires_no_date, 200, 784_111_777), 60);
        // With Date present, the delta comes from Date, not receipt time.
        let mut expires_with_date = Headers::new();
        drop(expires_with_date.append_str("expires", "Sun, 06 Nov 1994 08:50:37 GMT"));
        drop(expires_with_date.append_str("date", "Sun, 06 Nov 1994 08:49:37 GMT"));
        assert_eq!(freshness_lifetime(&expires_with_date, 200, 999_999_999), 60);
    }

    #[test]
    fn partial_and_validation_responses_are_not_stored_as_complete_responses() {
        let mut headers = Headers::new();
        drop(headers.append_str("cache-control", "max-age=500"));
        // RFC 9111 §3.3: 206 needs Range/Content-Range cache support; storing it
        // under the full URI would replay a partial body as complete.
        assert!(!is_storable("GET", 206, None, &headers));
        assert!(!is_storable("GET", 304, None, &headers));
        assert!(!is_storable("GET", 101, None, &headers));
        // Request no-store forbids storing even a nominally cacheable response.
        assert!(!is_storable("GET", 200, Some("no-store"), &headers));
        // A private response is storable, but no-store still wins.
        let mut private_no_store = Headers::new();
        drop(private_no_store.append_str("cache-control", "private, no-store"));
        assert!(!is_storable("GET", 200, None, &private_no_store));
    }

    #[test]
    fn newest_matching_variant_is_selected() -> TestResult<()> {
        // RFC 9111 §4/§4.1: multiple matching stored responses use the most
        // recent one as determined by Date.
        let pa = partition()?;
        let uri = "https://example.com/select";
        // Both variants match a request without Accept-Encoding; the newer
        // response has no Vary, the older one varies on Accept-Encoding.
        let mut old_headers = headers_with(&[
            ("cache-control", "max-age=500"),
            ("date", "Sun, 06 Nov 1994 08:49:37 GMT"),
            ("vary", "Accept-Encoding"),
        ])?;
        let mut older = custom_entry(
            std::mem::take(&mut old_headers),
            uri,
            1000,
            500,
            vec![("accept-encoding".to_owned(), String::new())],
        );
        older.body = b"older".to_vec();
        let new_headers = headers_with(&[
            ("cache-control", "max-age=500"),
            ("date", "Sun, 06 Nov 1994 08:50:37 GMT"),
        ])?;
        // Store newer first to prove selection is by Date, not insertion order.
        let mut newer = custom_entry(new_headers, uri, 1000, 500, Vec::new());
        newer.body = b"newer".to_vec();
        let mut cache = HttpCache::default();
        cache.store(&pa, newer);
        cache.store(&pa, older);
        let (decision, found) = cache.lookup(&pa, "GET", uri, &Headers::new(), 1001);
        assert_eq!(decision, CacheDecision::Fresh);
        assert_eq!(found.map(|e| e.body.as_slice()), Some(b"newer".as_slice()));
        Ok(())
    }

    fn headers_with(pairs: &[(&str, &str)]) -> TestResult<Headers> {
        let mut headers = Headers::new();
        for (name, value) in pairs {
            headers
                .append_str(name, value)
                .map_err(|e| format!("{e:?}"))?;
        }
        Ok(headers)
    }

    #[test]
    fn stale_while_revalidate_and_stale_if_error_windows() -> TestResult<()> {
        let pa = partition()?;
        let uri = "https://example.com/stale";
        let headers = headers_with(&[(
            "cache-control",
            "max-age=10, stale-while-revalidate=30, stale-if-error=100",
        )])?;
        let mut cache = HttpCache::default();
        cache.store(&pa, custom_entry(headers, uri, 1000, 10, Vec::new()));
        let empty = Headers::new();
        // Stale by 10s: inside stale-while-revalidate window.
        let (decision, entry) = cache.lookup(&pa, "GET", uri, &empty, 1020);
        assert_eq!(decision, CacheDecision::StaleWhileRevalidate);
        // Past the window: revalidate.
        let (decision, _) = cache.lookup(&pa, "GET", uri, &empty, 1041);
        assert_eq!(decision, CacheDecision::Revalidate);

        let entry = entry.ok_or("entry")?;
        // stale-if-error allows serving stale within 100s of staleness.
        assert!(entry.allows_stale_if_error(&empty, 1020));
        assert!(entry.allows_stale_if_error(&empty, 1110));
        assert!(!entry.allows_stale_if_error(&empty, 1111));
        // Request no-cache forbids stale-if-error recovery.
        let mut no_cache = Headers::new();
        no_cache.append_str("cache-control", "no-cache")?;
        assert!(!entry.allows_stale_if_error(&no_cache, 1020));
        // A request stale-if-error extends the response window.
        let mut request_extends = Headers::new();
        request_extends.append_str("cache-control", "stale-if-error=200")?;
        assert!(entry.allows_stale_if_error(&request_extends, 1205));

        // Request no-cache/max-age=0 must not be satisfied by SWR.
        let mut force = Headers::new();
        force.append_str("cache-control", "max-age=0")?;
        let (decision, _) = cache.lookup(&pa, "GET", uri, &force, 1020);
        assert_eq!(decision, CacheDecision::Revalidate);

        // must-revalidate blocks both stale extensions (RFC 9111 §4.2.4).
        let mut must = Headers::new();
        drop(must.append_str(
            "cache-control",
            "max-age=10, stale-while-revalidate=30, stale-if-error=100, must-revalidate",
        ));
        cache.store(&pa, custom_entry(must, uri, 1000, 10, Vec::new()));
        assert_eq!(
            cache.lookup(&pa, "GET", uri, &empty, 1020).0,
            CacheDecision::Revalidate
        );
        let (_, must_entry) = cache.lookup(&pa, "GET", uri, &empty, 1020);
        assert!(
            !must_entry
                .ok_or("entry")?
                .allows_stale_if_error(&empty, 1020)
        );
        Ok(())
    }

    #[test]
    fn apply_validation_response_merges_304_headers_per_rfc9111() -> TestResult<()> {
        let headers = headers_with(&[
            ("cache-control", "max-age=60"),
            ("etag", "\"v1\""),
            ("content-type", "text/plain"),
            ("content-length", "5"),
            ("age", "120"),
            ("x-old", "keep"),
            ("connection", "close, x-hop"),
            ("x-hop", "drop-me"),
        ])?;
        let mut entry = custom_entry(headers, "https://example.com/u", 1000, 60, Vec::new());
        entry.body = b"hello".to_vec();
        let not_modified = headers_with(&[
            ("cache-control", "max-age=300"),
            ("etag", "\"v1\""),
            ("content-length", "999"),
            ("content-range", "bytes 0-4/5"),
            ("connection", "x-hop2"),
            ("x-hop", "must-not-replace"),
            ("x-hop2", "also-excluded"),
            ("x-new", "fresh"),
            ("age", "7"),
        ])?;
        entry.apply_validation_response(&not_modified, 2000);
        assert_eq!(entry.status, 200);
        assert_eq!(entry.body, b"hello");
        assert_eq!(
            entry.headers.get("etag").and_then(|v| v.as_str()),
            Some("\"v1\"")
        );
        assert_eq!(
            entry.headers.get("cache-control").and_then(|v| v.as_str()),
            Some("max-age=300")
        );
        assert_eq!(
            entry.headers.get("content-length").and_then(|v| v.as_str()),
            Some("5")
        );
        assert_eq!(
            entry.headers.get("x-old").and_then(|v| v.as_str()),
            Some("keep")
        );
        assert_eq!(
            entry.headers.get("x-hop").and_then(|v| v.as_str()),
            Some("drop-me")
        );
        assert_eq!(
            entry.headers.get("x-new").and_then(|v| v.as_str()),
            Some("fresh")
        );
        assert!(entry.headers.get("x-hop2").is_none());
        assert!(entry.headers.get("content-range").is_none());
        assert_eq!(entry.headers.get("age").and_then(|v| v.as_str()), Some("7"));
        assert_eq!(entry.freshness_lifetime_secs, 300);
        assert_eq!(entry.stored_at_unix, 2000);
        assert_eq!(entry.age_secs, 7);
        Ok(())
    }

    fn partial_entry(
        uri: &str,
        range_header: &str,
        body: &[u8],
        etag: &str,
        headers: &[(&str, &str)],
    ) -> TestResult<CacheEntry> {
        let mut response_headers = headers_with(headers)?;
        response_headers.append_str("content-range", range_header)?;
        response_headers.append_str("etag", etag)?;
        let stored_at = 1000;
        Ok(CacheEntry {
            status: 206,
            freshness_lifetime_secs: freshness_lifetime(&response_headers, 206, stored_at),
            headers: response_headers,
            body: body.to_vec(),
            stored_at_unix: stored_at,
            method: "GET".to_owned(),
            uri: uri.to_owned(),
            vary_key: Vec::new(),
            date_unix: None,
            age_secs: 0,
        })
    }

    #[test]
    fn partial_storability_requires_bytes_content_range_and_identity() -> TestResult<()> {
        let headers = headers_with(&[
            ("cache-control", "max-age=300"),
            ("content-range", "bytes 0-4/10"),
        ])?;
        assert!(is_partial_storable("GET", 206, None, &headers));
        // A 206 without Content-Range is not understood and must not be stored.
        let bare = headers_with(&[("cache-control", "max-age=300")])?;
        assert!(!is_partial_storable("GET", 206, None, &bare));
        assert!(!is_storable(
            "GET",
            206,
            None,
            &headers_with(&[("cache-control", "max-age=500")])?
        ));
        // is_storable covers complete responses; 206 uses partial storage.
        assert!(!is_storable("GET", 206, None, &headers));
        // Unknown complete length and non-byte units cannot be combined.
        for bad in [
            "bytes 0-4/*",
            "items 0-4/10",
            "bytes 5-1/10",
            "bytes 0-10/10",
            "bytes */10",
        ] {
            let h = headers_with(&[("content-range", bad)])?;
            assert!(!is_partial_storable("GET", 206, None, &h), "{bad}");
        }
        let encoded = headers_with(&[
            ("content-range", "bytes 0-4/10"),
            ("content-encoding", "gzip"),
        ])?;
        assert!(!is_partial_storable("GET", 206, None, &encoded));
        assert!(!is_partial_storable("GET", 206, Some("no-store"), &headers));
        assert!(!is_partial_storable("HEAD", 206, None, &headers));
        Ok(())
    }

    #[test]
    fn partial_lookup_serves_covered_ranges_without_full_replay() -> TestResult<()> {
        let pa = partition()?;
        let uri = "https://example.com/video";
        let mut cache = HttpCache::default();
        let e = partial_entry(
            uri,
            "bytes 0-4/10",
            b"Hello",
            "\"v1\"",
            &[("cache-control", "max-age=300")],
        )?;
        assert!(cache.store_partial(&pa, e).is_none());
        assert_eq!(cache.partial_count(), 1);
        // A complete-response lookup must not replay a partial body as 200.
        let empty = Headers::new();
        assert_eq!(
            cache.lookup(&pa, "GET", uri, &empty, 1001).0,
            CacheDecision::Miss
        );
        let (decision, view) = cache.partial_lookup(&pa, "GET", uri, &empty, 1001);
        assert_eq!(decision, CacheDecision::Fresh);
        let view = view.ok_or("partial view")?;
        assert_eq!(view.complete_length, 10);
        assert_eq!(view.meta.status, 206);
        let sub = ByteRange::new(2, 4).ok_or("range")?;
        assert!(view.covers(sub));
        assert_eq!(view.slice(sub).as_deref(), Some(b"llo".as_slice()));
        assert!(!view.covers(ByteRange::new(5, 6).ok_or("range")?));
        // Past freshness lifetime the partial lookup reports revalidation.
        let (stale, _) = cache.partial_lookup(&pa, "GET", uri, &empty, 2000);
        assert_eq!(stale, CacheDecision::Revalidate);
        Ok(())
    }

    #[test]
    fn adjacent_partials_combine_into_complete_response() -> TestResult<()> {
        let pa = partition()?;
        let uri = "https://example.com/combine";
        let mut cache = HttpCache::default();
        let first = partial_entry(
            uri,
            "bytes 0-4/10",
            b"Hello",
            "\"v1\"",
            &[
                ("cache-control", "max-age=300"),
                ("content-type", "text/plain"),
                ("content-length", "5"),
            ],
        )?;
        assert!(cache.store_partial(&pa, first).is_none());
        let second = partial_entry(
            uri,
            "bytes 5-9/10",
            b"World",
            "\"v1\"",
            &[
                ("cache-control", "max-age=120"),
                ("x-latest", "yes"),
                ("content-length", "5"),
            ],
        )?;
        let completed = cache
            .store_partial(&pa, second)
            .ok_or("combined to complete")?;
        assert_eq!(completed.status, 200);
        assert_eq!(completed.body, b"HelloWorld");
        assert_eq!(completed.freshness_lifetime_secs, 120);
        assert_eq!(
            completed
                .headers
                .get("content-length")
                .and_then(|v| v.as_str()),
            Some("10")
        );
        assert!(completed.headers.get("content-range").is_none());
        assert_eq!(
            completed.headers.get("x-latest").and_then(|v| v.as_str()),
            Some("yes")
        );
        assert_eq!(
            completed
                .headers
                .get("content-type")
                .and_then(|v| v.as_str()),
            Some("text/plain")
        );
        assert_eq!(cache.partial_count(), 0);
        let (decision, found) = cache.lookup(&pa, "GET", uri, &Headers::new(), 1001);
        assert_eq!(decision, CacheDecision::Fresh);
        assert_eq!(
            found.map(|e| e.body.as_slice()),
            Some(b"HelloWorld".as_slice())
        );
        Ok(())
    }

    #[test]
    fn partial_combining_requires_same_strong_validator_and_valid_body() -> TestResult<()> {
        let pa = partition()?;
        let uri = "https://example.com/validator";
        let mut cache = HttpCache::default();
        // Weak ETag cannot combine with a later partial.
        let weak_a = partial_entry(
            uri,
            "bytes 0-4/10",
            b"Hello",
            "W/\"v1\"",
            &[("cache-control", "max-age=300")],
        )?;
        assert!(cache.store_partial(&pa, weak_a).is_none());
        let weak_b = partial_entry(
            uri,
            "bytes 5-9/10",
            b"World",
            "W/\"v1\"",
            &[("cache-control", "max-age=300")],
        )?;
        assert!(
            cache.store_partial(&pa, weak_b).is_none(),
            "weak validators must not combine"
        );
        let (_, view) = cache.partial_lookup(&pa, "GET", uri, &Headers::new(), 1001);
        assert!(
            !view
                .ok_or("view")?
                .covers(ByteRange::new(0, 4).ok_or("range")?),
            "second weak partial replaces the first as the newer response"
        );

        // Different strong validators never combine and supersede older partials.
        let mut cache = HttpCache::default();
        let v1 = partial_entry(
            uri,
            "bytes 0-4/10",
            b"Hello",
            "\"v1\"",
            &[("cache-control", "max-age=300")],
        )?;
        assert!(cache.store_partial(&pa, v1).is_none());
        let v2 = partial_entry(
            uri,
            "bytes 5-9/10",
            b"Other",
            "\"v2\"",
            &[("cache-control", "max-age=300")],
        )?;
        assert!(cache.store_partial(&pa, v2).is_none());
        let (_, view) = cache.partial_lookup(&pa, "GET", uri, &Headers::new(), 1001);
        let view = view.ok_or("view")?;
        assert!(view.covers(ByteRange::new(5, 9).ok_or("range")?));
        assert!(!view.covers(ByteRange::new(0, 4).ok_or("range")?));

        // Invalid range responses (body length mismatch, invalid range, coded)
        // are refused rather than stored.
        let mut cache = HttpCache::default();
        let wrong_len = partial_entry(
            uri,
            "bytes 0-4/10",
            b"Hi",
            "\"v1\"",
            &[("cache-control", "max-age=300")],
        )?;
        assert!(cache.store_partial(&pa, wrong_len).is_none());
        assert_eq!(cache.partial_count(), 0);
        let invalid_range = partial_entry(
            uri,
            "bytes 6-4/10",
            b"Hi",
            "\"v1\"",
            &[("cache-control", "max-age=300")],
        )?;
        assert!(cache.store_partial(&pa, invalid_range).is_none());
        let unknown_len = partial_entry(
            uri,
            "bytes 0-4/*",
            b"Hello",
            "\"v1\"",
            &[("cache-control", "max-age=300")],
        )?;
        assert!(cache.store_partial(&pa, unknown_len).is_none());
        let coded = partial_entry(
            uri,
            "bytes 0-4/10",
            b"Hello",
            "\"v1\"",
            &[
                ("cache-control", "max-age=300"),
                ("content-encoding", "gzip"),
            ],
        )?;
        assert!(cache.store_partial(&pa, coded).is_none());
        assert!(cache.is_empty());
        Ok(())
    }

    #[test]
    fn overlapping_partials_prefer_new_bytes_and_strong_last_modified_combines() -> TestResult<()> {
        let pa = partition()?;
        let uri = "https://example.com/overlap";
        let mut cache = HttpCache::default();
        let date = "Sun, 06 Nov 1994 08:49:37 GMT";
        let lm = "Sun, 06 Nov 1994 08:49:30 GMT";
        let mut first = partial_entry(
            uri,
            "bytes 0-4/10",
            b"Hello",
            "",
            &[
                ("cache-control", "max-age=300"),
                ("last-modified", lm),
                ("date", date),
            ],
        )?;
        // No ETag header should be present; remove the empty ETag added by helper.
        remove_header(&mut first.headers, "etag");
        assert_eq!(
            strong_validator(&first.headers),
            Some(StrongValidator::LastModified(784_111_770))
        );
        assert!(cache.store_partial(&pa, first).is_none());
        let mut second = partial_entry(
            uri,
            "bytes 3-7/10",
            b"loWor",
            "",
            &[
                ("cache-control", "max-age=300"),
                ("last-modified", lm),
                ("date", date),
            ],
        )?;
        remove_header(&mut second.headers, "etag");
        assert!(cache.store_partial(&pa, second).is_none());
        let (_, view) = cache.partial_lookup(&pa, "GET", uri, &Headers::new(), 1001);
        let view = view.ok_or("view")?;
        assert_eq!(view.segments.len(), 1);
        assert_eq!(view.segments[0].0, ByteRange::new(0, 7).ok_or("range")?);
        assert_eq!(&view.segments[0].1, b"HelloWor");
        Ok(())
    }
}

#[cfg(test)]
mod net08_tests {
    use super::*;
    use crate::security::{ClearSiteData, HstsStore, is_potentially_trustworthy_host};
    use ae_base::{SiteKey, StoragePartitionId};
    use ae_url::{Host, Origin};
    use std::sync::atomic::{AtomicU64, Ordering};

    type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

    static TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> io::Result<Self> {
            let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("ae-net08-{label}-{}-{seq}", std::process::id()));
            std::fs::create_dir_all(&path)?;
            Ok(Self(path))
        }

        fn path(&self) -> &std::path::Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn key(id: u64, top: &str, frame: &str, origin_host: &str) -> TestResult<NetworkPartitionKey> {
        Ok(NetworkPartitionKey::new(
            StoragePartitionId::new(id),
            SiteKey::new("https", top)?,
            SiteKey::new("https", frame)?,
            Origin::new_tuple("https", Host::parse(origin_host, false)?, None),
        ))
    }

    fn response(
        uri: &str,
        body: &[u8],
        headers: &[(&str, &str)],
        stored_at: u64,
        lifetime: u64,
    ) -> TestResult<CachedResponse> {
        let mut h = Headers::new();
        for (k, v) in headers {
            h.append_str(k, v).map_err(|e| format!("{e:?}"))?;
        }
        let no_vary_search = NoVarySearch::from_headers(&h);
        Ok(CachedResponse {
            status: 200,
            headers: h,
            body: Arc::from(body),
            stored_at_unix: stored_at,
            freshness_lifetime_secs: lifetime,
            method: "GET".to_owned(),
            uri: uri.to_owned(),
            vary_key: Vec::new(),
            date_unix: Some(stored_at),
            age_secs: 0,
            no_vary_search,
            address_space: None,
        })
    }

    #[test]
    fn double_key_shares_same_site_and_isolates_cross_site_and_partition() -> TestResult<()> {
        let mut cache = HttpCache::default();
        let a = key(1, "example.com", "example.com", "example.com")?;
        let same_site_subdomain = key(1, "example.com", "example.com", "cdn.example.com")?;
        let cross_frame = key(1, "example.com", "other.test", "other.test")?;
        let cross_top = key(1, "other.test", "example.com", "example.com")?;
        let cross_profile = key(2, "example.com", "example.com", "example.com")?;

        let uri = "https://example.com/shared.js";
        cache.store_arc(
            &a,
            response(uri, b"js", &[("cache-control", "max-age=60")], 1000, 60)?,
        );

        let req = Headers::new();
        let (dec, hit) = cache.lookup_arc(&same_site_subdomain, "GET", uri, &req, 1001);
        assert_eq!(dec, CacheDecision::Fresh);
        assert_eq!(
            hit.as_ref().map(|r| r.body.as_ref()),
            Some(b"js".as_slice())
        );
        for isolated in [cross_frame, cross_top, cross_profile] {
            assert_eq!(
                cache.lookup_arc(&isolated, "GET", uri, &req, 1001).0,
                CacheDecision::Miss
            );
        }
        Ok(())
    }

    #[test]
    fn arc_bodies_share_allocation_on_lookup_and_304() -> TestResult<()> {
        let mut cache = HttpCache::default();
        let p = key(1, "example.com", "example.com", "example.com")?;
        let uri = "https://example.com/app.js";
        let orig = response(
            uri,
            b"console.log('hi')",
            &[("cache-control", "max-age=0"), ("etag", "\"v1\"")],
            1000,
            0,
        )?;
        let orig_ptr = Arc::clone(&orig.body);
        cache.store_arc(&p, orig);

        let req = Headers::new();
        let (dec, hit1) = cache.lookup_arc(&p, "GET", uri, &req, 1001);
        assert_eq!(dec, CacheDecision::Revalidate);
        let hit1 = hit1.ok_or("missing stored entry")?;
        assert!(Arc::ptr_eq(&orig_ptr, &hit1.body));

        let mut reval = Headers::new();
        reval
            .append_str("cache-control", "max-age=300")
            .map_err(|e| format!("{e:?}"))?;
        reval
            .append_str("etag", "\"v1\"")
            .map_err(|e| format!("{e:?}"))?;
        let updated = cache
            .freshen_validated(
                &p,
                "GET",
                uri,
                &[],
                Some("\"v1\""),
                None,
                &reval,
                &req,
                1002,
            )
            .ok_or("freshen failed")?;
        assert!(Arc::ptr_eq(&orig_ptr, &updated.body));
        let (dec2, hit2) = cache.lookup_arc(&p, "GET", uri, &req, 1003);
        assert_eq!(dec2, CacheDecision::Fresh);
        assert!(Arc::ptr_eq(&orig_ptr, &hit2.ok_or("missing fresh")?.body));
        Ok(())
    }

    #[test]
    fn memory_byte_budget_evicts_lru_and_rejects_oversized() -> TestResult<()> {
        let p = key(1, "example.com", "example.com", "example.com")?;
        let req = Headers::new();
        let sample = response("https://example.com/a", &[b'a'; 100], &[], 1000, 60)?;
        let one_size = estimate_entry_bytes(&sample.method, &sample.uri, &sample.headers, 100, &[]);
        let mut cache = HttpCache::with_max_bytes(one_size * 2 + 10);

        cache.store_arc(&p, sample);
        cache.store_arc(
            &p,
            response("https://example.com/b", &[b'b'; 100], &[], 1000, 60)?,
        );
        // Touch /a so /b becomes the LRU victim.
        assert_eq!(
            cache
                .lookup_arc(&p, "GET", "https://example.com/a", &req, 1001)
                .0,
            CacheDecision::Fresh
        );
        cache.store_arc(
            &p,
            response("https://example.com/c", &[b'c'; 100], &[], 1000, 60)?,
        );
        assert!(cache.current_bytes() <= cache.max_bytes());
        assert_eq!(
            cache
                .lookup_arc(&p, "GET", "https://example.com/a", &req, 1001)
                .0,
            CacheDecision::Fresh
        );
        assert_eq!(
            cache
                .lookup_arc(&p, "GET", "https://example.com/b", &req, 1001)
                .0,
            CacheDecision::Miss
        );
        assert_eq!(
            cache
                .lookup_arc(&p, "GET", "https://example.com/c", &req, 1001)
                .0,
            CacheDecision::Fresh
        );

        // Oversized entry is dropped without evicting existing entries.
        let huge = vec![b'x'; one_size * 4];
        cache.store_arc(
            &p,
            response("https://example.com/huge", &huge, &[], 1000, 60)?,
        );
        assert_eq!(
            cache
                .lookup_arc(&p, "GET", "https://example.com/huge", &req, 1001)
                .0,
            CacheDecision::Miss
        );
        assert_eq!(
            cache
                .lookup_arc(&p, "GET", "https://example.com/a", &req, 1001)
                .0,
            CacheDecision::Fresh
        );
        Ok(())
    }

    #[test]
    fn no_vary_search_matching_and_disk_reload() -> TestResult<()> {
        let dir = TempDir::new("nvs")?;
        let p = key(1, "example.com", "example.com", "example.com")?;
        let req = Headers::new();

        assert!(NoVarySearch::parse("except=(\"id\")").is_none());
        assert!(NoVarySearch::parse("params=123").is_none());
        let order = NoVarySearch::parse("key-order").ok_or("parse key-order")?;
        assert!(order.matches_uris(
            "https://example.com/s?b=2&a=1#frag",
            "https://example.com/s?a=1&b=2"
        ));
        let except = NoVarySearch::parse("params, except=(\"id\")").ok_or("parse except")?;
        assert!(except.matches_uris(
            "https://example.com/s?id=42&utm_source=x",
            "https://example.com/s?id=42&fbclid=y"
        ));
        assert!(!except.matches_uris(
            "https://example.com/s?id=42&utm_source=x",
            "https://example.com/s?id=99&utm_source=x"
        ));
        let ignore = NoVarySearch::parse("params=(\"utm_source\")").ok_or("parse ignore")?;
        assert!(ignore.matches_uris(
            "https://example.com/s?id=1&%75tm_source=a",
            "https://example.com/s?id=1"
        ));

        {
            let mut cache = HttpCache::with_disk(dir.path().to_path_buf(), 4096, 65_536)?;
            cache.store_arc(
                &p,
                response(
                    "https://example.com/page?id=7&utm_source=mail",
                    b"nvs-body",
                    &[
                        ("cache-control", "max-age=3600"),
                        ("no-vary-search", "key-order, params=(\"utm_source\")"),
                    ],
                    1000,
                    3600,
                )?,
            );
            assert_eq!(
                cache
                    .lookup_arc(
                        &p,
                        "GET",
                        "https://example.com/page?utm_source=ads&id=7",
                        &req,
                        1005
                    )
                    .0,
                CacheDecision::Fresh
            );
        }

        let mut reloaded = HttpCache::with_disk(dir.path().to_path_buf(), 4096, 65_536)?;
        let (dec, hit) = reloaded.lookup_arc(
            &p,
            "GET",
            "https://example.com/page?id=7&utm_source=new",
            &req,
            1010,
        );
        assert_eq!(dec, CacheDecision::Fresh);
        assert_eq!(
            hit.as_ref().map(|r| r.body.as_ref()),
            Some(b"nvs-body".as_slice())
        );
        Ok(())
    }

    #[test]
    fn code_cache_persists_survives_304_and_invalidates_on_replace_and_clear() -> TestResult<()> {
        let dir = TempDir::new("code-cache")?;
        let p = key(1, "example.com", "example.com", "example.com")?;
        let uri = "https://example.com/bundle.js";
        let req = Headers::new();

        {
            let mut cache = HttpCache::with_disk(dir.path().to_path_buf(), 65_536, 65_536)?;
            cache.store_arc(
                &p,
                response(
                    uri,
                    b"export const x = 1;",
                    &[("cache-control", "max-age=0"), ("etag", "\"c1\"")],
                    1000,
                    0,
                )?,
            );
            assert!(cache.store_code_cache(
                &p,
                "GET",
                uri,
                CodeCacheKind::JsBytecode,
                42,
                Arc::from(&b"bytecode-v42"[..]),
            ));
            assert_eq!(
                cache
                    .lookup_code_cache(&p, "GET", uri, CodeCacheKind::JsBytecode, 42)
                    .as_deref(),
                Some(b"bytecode-v42".as_slice())
            );
            assert!(
                cache
                    .lookup_code_cache(&p, "GET", uri, CodeCacheKind::JsBytecode, 99)
                    .is_none(),
                "mismatched tag must not serve stale bytecode"
            );
        }

        // Reopen: bytecode survives restart and 304 revalidation.
        let mut reloaded = HttpCache::with_disk(dir.path().to_path_buf(), 65_536, 65_536)?;
        assert_eq!(
            reloaded
                .lookup_code_cache(&p, "GET", uri, CodeCacheKind::JsBytecode, 42)
                .as_deref(),
            Some(b"bytecode-v42".as_slice())
        );
        let mut reval = Headers::new();
        reval
            .append_str("cache-control", "max-age=300")
            .map_err(|e| format!("{e:?}"))?;
        reval
            .append_str("etag", "\"c1\"")
            .map_err(|e| format!("{e:?}"))?;
        assert!(
            reloaded
                .freshen_validated(
                    &p,
                    "GET",
                    uri,
                    &[],
                    Some("\"c1\""),
                    None,
                    &reval,
                    &req,
                    1005
                )
                .is_some()
        );
        assert_eq!(
            reloaded
                .lookup_code_cache(&p, "GET", uri, CodeCacheKind::JsBytecode, 42)
                .as_deref(),
            Some(b"bytecode-v42".as_slice())
        );

        // Replacing HTTP response drops side entry.
        reloaded.store_arc(
            &p,
            response(
                uri,
                b"export const x = 2;",
                &[("cache-control", "max-age=300")],
                1010,
                300,
            )?,
        );
        assert!(
            reloaded
                .lookup_code_cache(&p, "GET", uri, CodeCacheKind::JsBytecode, 42)
                .is_none()
        );

        // Clear-Site-Data origin clear drops both HTTP entry and side entry.
        assert!(reloaded.store_code_cache(
            &p,
            "GET",
            uri,
            CodeCacheKind::WasmModule,
            7,
            Arc::from(&b"wasm-bin"[..]),
        ));
        reloaded.clear_origin(StoragePartitionId::new(1), "https", "example.com", None);
        assert_eq!(
            reloaded.lookup_arc(&p, "GET", uri, &req, 1015).0,
            CacheDecision::Miss
        );
        assert!(
            reloaded
                .lookup_code_cache(&p, "GET", uri, CodeCacheKind::WasmModule, 7)
                .is_none()
        );
        Ok(())
    }

    #[test]
    fn disk_cache_discards_corrupt_entry_and_rebuilds_index() -> TestResult<()> {
        let dir = TempDir::new("corrupt")?;
        let p = key(1, "example.com", "example.com", "example.com")?;
        let req = Headers::new();
        {
            let mut cache = HttpCache::with_disk(dir.path().to_path_buf(), 65_536, 65_536)?;
            cache.store_arc(
                &p,
                response("https://example.com/good", b"good-data", &[], 1000, 3600)?,
            );
            cache.store_arc(
                &p,
                response("https://example.com/bad", b"bad-data", &[], 1000, 3600)?,
            );
        }

        let bad_hash = disk_key_hash(&DiskCacheKey {
            partition: CachePartitionKey::from_network(&p),
            method: "GET".to_owned(),
            uri: "https://example.com/bad".to_owned(),
            vary_key: Vec::new(),
        });
        let bad_path = dir.path().join("entries").join(format!("{bad_hash}.entry"));
        let mut raw = std::fs::read(&bad_path)?;
        if let Some(last) = raw.last_mut() {
            *last ^= 0xFF;
        }
        std::fs::write(&bad_path, raw)?;
        // Also corrupt index.bin to force full checksum-verified rebuild.
        std::fs::write(dir.path().join("index.bin"), b"garbage")?;

        let mut reloaded = HttpCache::with_disk(dir.path().to_path_buf(), 65_536, 65_536)?;
        assert!(!bad_path.exists(), "corrupt entry file must be deleted");
        assert_eq!(
            reloaded
                .lookup_arc(&p, "GET", "https://example.com/bad", &req, 1001)
                .0,
            CacheDecision::Miss
        );
        let (dec, hit) = reloaded.lookup_arc(&p, "GET", "https://example.com/good", &req, 1001);
        assert_eq!(dec, CacheDecision::Fresh);
        assert_eq!(
            hit.as_ref().map(|r| r.body.as_ref()),
            Some(b"good-data".as_slice())
        );
        Ok(())
    }

    #[test]
    fn hsts_persistence_and_clear_site_data_parsing() -> TestResult<()> {
        let dir = TempDir::new("hsts")?;
        let path = dir.path().join("hsts.bin");
        let mut store = HstsStore::default();
        store
            .process_header("Example.COM", "max-age=600; includeSubDomains", 1000)
            .map_err(|e| format!("{e}"))?;
        store
            .process_header("short.example", "max-age=10", 1000)
            .map_err(|e| format!("{e}"))?;
        store.save_to_path(&path, 1000)?;

        // Reload at t=1050: short.example expired and pruned, Example.COM active.
        let reloaded = HstsStore::load_from_path(&path, 1050)?;
        assert!(reloaded.is_hsts_host("sub.example.com", 1050));
        assert!(!reloaded.is_hsts_host("short.example", 1050));

        // Corrupt file fails verification instead of panicking.
        std::fs::write(&path, b"corrupt-hsts")?;
        assert!(HstsStore::load_from_path(&path, 1050).is_err());

        // Clear-Site-Data parsing and trustworthy-host check.
        let mut h = Headers::new();
        h.append_str(
            "clear-site-data",
            "\"cache\", cookies, \"Cache\", \"unknown\"",
        )
        .map_err(|e| format!("{e:?}"))?;
        let parsed = ClearSiteData::parse(&h);
        assert!(parsed.cache && !parsed.cookies && !parsed.storage && !parsed.execution_contexts);
        let mut star = Headers::new();
        star.append_str("clear-site-data", "\"*\"")
            .map_err(|e| format!("{e:?}"))?;
        let star = ClearSiteData::parse(&star);
        assert!(star.cache && star.cookies && star.storage && star.execution_contexts);
        assert!(is_potentially_trustworthy_host(true, "example.com"));
        assert!(is_potentially_trustworthy_host(false, "127.0.0.1"));
        assert!(!is_potentially_trustworthy_host(false, "example.com"));
        Ok(())
    }

    #[test]
    fn freshen_validated_on_disk_only_entry_does_not_stack_overflow() -> TestResult<()> {
        let dir = TempDir::new("disk-only-304")?;
        let p = key(1, "example.com", "example.com", "example.com")?;
        let uri = "https://example.com/big.js";
        let req = Headers::new();

        // max_memory_bytes = 0 forces every entry to live on disk only (never promoted to RAM).
        let mut cache = HttpCache::with_disk(dir.path().to_path_buf(), 0, 65_536)?;
        cache.store_arc(
            &p,
            response(
                uri,
                b"disk-only-body",
                &[("cache-control", "max-age=0"), ("etag", "\"d1\"")],
                1000,
                0,
            )?,
        );
        assert!(cache.is_empty());

        let mut reval = Headers::new();
        reval
            .append_str("cache-control", "max-age=600")
            .map_err(|e| format!("{e:?}"))?;
        reval
            .append_str("etag", "\"d1\"")
            .map_err(|e| format!("{e:?}"))?;
        let updated = cache
            .freshen_validated(
                &p,
                "GET",
                uri,
                &[],
                Some("\"d1\""),
                None,
                &reval,
                &req,
                1005,
            )
            .ok_or("expected disk-only 304 freshen to succeed")?;
        assert_eq!(updated.body.as_ref(), b"disk-only-body");
        assert_eq!(updated.freshness_lifetime_secs, 600);

        let (dec, hit) = cache.lookup_arc(&p, "GET", uri, &req, 1010);
        assert_eq!(dec, CacheDecision::Fresh);
        assert_eq!(
            hit.as_ref().map(|r| r.body.as_ref()),
            Some(b"disk-only-body".as_slice())
        );
        Ok(())
    }
}
