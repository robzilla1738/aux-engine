//! RFC 9111 HTTP cache with RFC 9110 semantics and SPEC.md §6 partitioning.
//!
//! The cache is keyed by (partition key, method, URI) — never shared across
//! network partitions — and implements freshness lifetime calculation,
//! heuristic freshness, invalidation, and revalidation metadata.
//!
//! Spec: RFC 9111 (Caching), RFC 9110 §9 (methods), SPEC.md §6 (partitioning).

use std::collections::{HashMap, HashSet};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::headers::{HeaderName, Headers};
use crate::partition::NetworkPartitionKey;
use crate::range::{ByteRange, ContentRange};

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
        let apparent_age = self
            .date_unix
            .map_or(0, |date| self.stored_at_unix.saturating_sub(date));
        let corrected_initial_age = apparent_age.max(self.age_secs);
        let resident_time = now_unix.saturating_sub(self.stored_at_unix);
        corrected_initial_age.saturating_add(resident_time)
    }

    /// RFC 9111 §4.3 conditional revalidation headers derived from stored
    /// validators: `ETag` → `If-None-Match`, `Last-Modified` →
    /// `If-Modified-Since` (ETag preferred when both exist).
    /// Spec: RFC 9110 §13.1.1/§13.1.3, RFC 9111 §4.3.1.
    #[must_use]
    pub fn revalidation_headers(&self) -> Vec<(String, String)> {
        if let Some(etag) = self.headers.get("etag").and_then(|v| v.as_str()) {
            return vec![("if-none-match".to_owned(), etag.to_owned())];
        }
        if let Some(lm) = self.headers.get("last-modified").and_then(|v| v.as_str()) {
            return vec![("if-modified-since".to_owned(), lm.to_owned())];
        }
        Vec::new()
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
        let response_forbids = has_cache_directive(&self.headers, "no-cache")
            || has_cache_directive(&self.headers, "must-revalidate")
            || has_cache_directive(&self.headers, "proxy-revalidate")
            || has_cache_directive(&self.headers, "s-maxage");
        let request_forbids = has_cache_directive(request_headers, "no-cache")
            || directive_delta_seconds(request_headers, "max-age") == Some(0);
        if response_forbids || request_forbids {
            return false;
        }
        let response_window = directive_delta_seconds(&self.headers, "stale-if-error");
        let request_window = directive_delta_seconds(request_headers, "stale-if-error");
        let window = match (response_window, request_window) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => None,
        };
        let Some(window) = window else {
            return false;
        };
        let age = self.current_age(now_unix);
        if age < self.freshness_lifetime_secs {
            return false;
        }
        age.saturating_sub(self.freshness_lifetime_secs) <= window
    }

    /// Applies a 304 Not Modified validation response to this stored entry.
    ///
    /// Updates stored header fields per RFC 9111 §3.2/§4.3.4 while preserving
    /// status and body, then freshens the entry at `now_unix` (§4.3.4). Header
    /// fields excepted from storage, fields listed in `Connection`, and
    /// `Content-Length`/`Content-Range` are not replaced; the old `Age` field is
    /// discarded because the response has just been validated.
    pub fn apply_validation_response(&mut self, response_headers: &Headers, now_unix: u64) {
        merge_stored_header_fields(&mut self.headers, response_headers);
        if let Ok(age_name) = crate::headers::HeaderName::new("age") {
            self.headers.remove(&age_name);
        }
        // Re-add a fresh Age field provided by the 304, if any.
        for (name, value) in response_headers.iter() {
            if name.as_str() == "age" {
                self.headers.append(name.clone(), value.clone());
            }
        }
        self.stored_at_unix = now_unix;
        self.age_secs = age_value(&self.headers);
        self.date_unix = header_text(&self.headers, "date").and_then(parse_http_date);
        self.freshness_lifetime_secs = freshness_lifetime(&self.headers, self.status, now_unix);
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

/// Partitioned HTTP cache. Entries never cross partition boundaries.
///
/// Complete responses live in `entries`; stored 206 partial representations
/// live in `partials` and are assembled per RFC 9111 §3.3/§3.4 without ever
/// being replayed as complete responses unless the union is promoted.
#[derive(Debug, Default)]
pub struct HttpCache {
    entries: HashMap<(NetworkPartitionKey, String, String), Vec<CacheEntry>>,
    partials: HashMap<(NetworkPartitionKey, String, String), Vec<PartialSet>>,
}

impl HttpCache {
    /// Clears all complete and partial entries belonging to `partition`.
    pub fn clear_partition(&mut self, partition: &NetworkPartitionKey) {
        self.entries.retain(|(p, _, _), _| p != partition);
        self.partials.retain(|(p, _, _), _| p != partition);
    }

    /// Stores a complete response, replacing same-key variants.
    /// RFC 9111 §4.1: a stored response is replaced when a newer response selects
    /// the same secondary key — including the empty vary key, which the previous
    /// implementation accidentally exempted, letting duplicates accumulate.
    pub fn store(&mut self, partition: &NetworkPartitionKey, entry: CacheEntry) {
        if entry.status == 206 {
            let _ = self.store_partial(partition, entry);
            return;
        }
        let key = (partition.clone(), entry.method.clone(), entry.uri.clone());
        if let Some(partial_variants) = self.partials.get_mut(&key) {
            partial_variants.retain(|set| set.meta.vary_key != entry.vary_key);
        }
        let variants = self.entries.entry(key).or_default();
        variants.retain(|e| e.vary_key != entry.vary_key);
        variants.push(entry);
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
        let key = (partition.clone(), entry.method.clone(), entry.uri.clone());

        // A complete stored response for the same variant supersedes partials.
        // If it has the same strong validator the incoming 206 is redundant;
        // if the 206 carries a different strong validator it belongs to a newer
        // representation, so drop the stale complete variant.
        let mut drop_complete_variant = false;
        if let Some(variants) = self.entries.get(&key) {
            for existing in variants.iter().filter(|e| e.vary_key == entry.vary_key) {
                let existing_validator = strong_validator(&existing.headers);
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
        if drop_complete_variant && let Some(variants) = self.entries.get_mut(&key) {
            variants.retain(|existing| existing.vary_key != entry.vary_key);
        }

        let new_body = entry.body.clone();
        let new_range = range;
        let new_headers = entry.headers.clone();
        let new_stored_at = entry.stored_at_unix;
        let new_age = entry.age_secs;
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
        };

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
                let merged = merge_segments(&set.segments, new_range, new_body);
                set.segments = merged;
                // RFC 9111 §3.2/§15.3.7.3: update stored header fields from
                // the new response (Content-Range and Content-Length excluded).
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
                    !(set.meta.vary_key == new_meta.meta.vary_key
                        && (validator.is_none()
                            || set.strong_validator != validator
                            || set.complete_length != complete_length))
                });
                variants.push(new_meta);
                // A single 206 whose range is the entire representation is
                // processed as a complete 200 response (§15.3.7.3).
                let set = variants.last_mut();
                match set {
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
        if let Some(complete) = promoted {
            let complete_clone = complete.clone();
            self.store(partition, complete);
            return Some(complete_clone);
        }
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
        let key = (partition.clone(), method.to_owned(), uri.to_owned());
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

    /// Looks up a cache decision for a request.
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
        let key = (partition.clone(), method.to_owned(), uri.to_owned());
        let Some(variants) = self.entries.get(&key) else {
            return (CacheDecision::Miss, None);
        };
        let matches_request = |entry: &&CacheEntry| entry_matches_vary(entry, request_headers);
        // RFC 9111 §4/§4.1: when multiple stored responses match, use the most
        // recent one as determined by the Date header field.
        let recency = |entry: &CacheEntry| {
            header_text(&entry.headers, "date")
                .and_then(parse_http_date)
                .or(entry.date_unix)
                .unwrap_or(entry.stored_at_unix)
        };
        let Some(entry) = variants
            .iter()
            .filter(matches_request)
            .max_by_key(|entry| recency(entry))
        else {
            return (CacheDecision::Miss, None);
        };
        (
            cache_decision_for_entry(entry, request_headers, now_unix),
            Some(entry),
        )
    }

    /// Invalidates entries for a URI after non-error unsafe methods.
    /// Spec: RFC 9111 §4.4 + SPEC §6 — invalidation is strictly partition-scoped:
    /// a POST in one partition must never evict another partition's entries, or
    /// cross-partition cache probing/destruction becomes possible.
    pub fn invalidate(&mut self, partition: &NetworkPartitionKey, uri: &str) {
        self.entries
            .retain(|(key_partition, _method, entry_uri), _| {
                !(key_partition == partition && entry_uri == uri)
            });
        self.partials
            .retain(|(key_partition, _method, entry_uri), _| {
                !(key_partition == partition && entry_uri == uri)
            });
    }

    /// Applies a 304 validation response to a stored complete entry whose
    /// secondary key and validator snapshot still match.
    ///
    /// Used by asynchronous background revalidation so a completion can never
    /// overwrite an entry that was replaced or evicted while the refresh was
    /// in flight.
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
        let key = (partition.clone(), method.to_owned(), uri.to_owned());
        let Some(variants) = self.entries.get_mut(&key) else {
            return false;
        };
        let Some(entry) = variants.iter_mut().find(|entry| {
            entry.vary_key == *vary_key
                && header_text(&entry.headers, "etag") == expected_etag
                && header_text(&entry.headers, "last-modified") == expected_last_modified
        }) else {
            return false;
        };
        entry.apply_validation_response(response_headers, now_unix);
        entry.vary_key = HttpCache::vary_key_for(&entry.headers, request_headers);
        let updated = entry.clone();
        self.store(partition, updated);
        true
    }

    /// Builds conditional revalidation headers from a stale entry.
    /// Spec: RFC 9110 §13.2 — If-None-Match / If-Modified-Since.
    #[must_use]
    pub fn revalidation_headers(entry: &CacheEntry) -> Vec<(String, String)> {
        let mut out = Vec::new();
        if let Some(etag) = header_text(&entry.headers, "etag") {
            out.push(("if-none-match".to_owned(), etag.to_owned()));
        }
        if let Some(lm) = header_text(&entry.headers, "last-modified") {
            out.push(("if-modified-since".to_owned(), lm.to_owned()));
        }
        out
    }

    /// Age header value for a served-from-cache response. Spec: RFC 9111 §4.2.3.
    #[must_use]
    pub fn current_age(entry: &CacheEntry, now_unix: u64) -> u64 {
        entry.current_age(now_unix)
    }

    /// Number of stored variant entries (complete and partial sets).
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.values().map(Vec::len).sum::<usize>() + self.partial_count()
    }

    /// Whether the cache is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.partials.is_empty()
    }

    /// Purges entries whose staleness exceeds a multiple of their freshness lifetime.
    pub fn purge_stale(&mut self, now_unix: u64, max_staleness: Duration) {
        let max = max_staleness.as_secs();
        self.entries.retain(|_, variants| {
            variants.retain(|entry| {
                entry.current_age(now_unix) <= entry.freshness_lifetime_secs.saturating_add(max)
            });
            !variants.is_empty()
        });
        self.partials.retain(|_, variants| {
            variants.retain(|set| {
                set.meta.current_age(now_unix)
                    <= set.meta.freshness_lifetime_secs.saturating_add(max)
            });
            !variants.is_empty()
        });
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
