//! RFC 9111 HTTP cache with RFC 9110 semantics and SPEC.md §6 partitioning.
//!
//! The cache is keyed by (partition key, method, URI) — never shared across
//! network partitions — and implements freshness lifetime calculation,
//! heuristic freshness, invalidation, and revalidation metadata.
//!
//! Spec: RFC 9111 (Caching), RFC 9110 §9 (methods), SPEC.md §6 (partitioning).

use std::collections::{HashMap, HashSet};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::headers::Headers;
use crate::partition::NetworkPartitionKey;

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

/// Whether a response may be stored in this client's (private) cache.
///
/// Spec: RFC 9111 §3 (storing). A private cache may store `private`
/// responses (`private` also makes the response explicitly storable, §5.2.2.7),
/// but `no-store` from either request or response forbids storage. Partial
/// (206) responses are only storable when the cache implements Range and
/// Content-Range assembly (§3.3), which [`CacheEntry`] does not carry, so
/// they are refused rather than replayed as a complete representation.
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
    // RFC 9111 §3: final responses only; 304 is a validation update, and 206
    // needs range support this cache does not implement.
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
#[derive(Debug, Default)]
pub struct HttpCache {
    entries: HashMap<(NetworkPartitionKey, String, String), Vec<CacheEntry>>,
}

impl HttpCache {
    /// Stores a response if storable, replacing same-key variants.
    /// RFC 9111 §4.1: a stored response is replaced when a newer response selects
    /// the same secondary key — including the empty vary key, which the previous
    /// implementation accidentally exempted, letting duplicates accumulate.
    pub fn store(&mut self, partition: &NetworkPartitionKey, entry: CacheEntry) {
        let key = (partition.clone(), entry.method.clone(), entry.uri.clone());
        let variants = self.entries.entry(key).or_default();
        variants.retain(|e| e.vary_key != entry.vary_key);
        variants.push(entry);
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
        // RFC 9111 §4.1 secondary key matching: combine ALL Vary header fields
        // (RFC 9110 §5.3), normalize field names case-insensitively, and reject
        // any response containing `*` in any Vary field.
        let matches_request = |entry: &&CacheEntry| {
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
                    .is_some_and(|(_, v)| {
                        header_combined(request_headers, name).unwrap_or_default() == *v
                    })
            })
        };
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
        let response_cc =
            header_combined(&entry.headers, "cache-control").map(|s| s.to_ascii_lowercase());
        let response_directives: Vec<&str> = response_cc
            .as_deref()
            .map_or_default(|cc| cc.split(',').map(str::trim).collect());
        if response_directives
            .iter()
            .any(|d| *d == "no-cache" || d.starts_with("no-cache="))
        {
            return (CacheDecision::Revalidate, Some(entry));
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
            return (CacheDecision::Revalidate, Some(entry));
        }
        let directives: Vec<&str> = request_cc
            .as_deref()
            .map_or_default(|cc| cc.split(',').map(str::trim).collect());
        if directives.contains(&"no-cache") {
            return (CacheDecision::Revalidate, Some(entry));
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
            return (CacheDecision::Revalidate, Some(entry));
        }
        let age = entry.current_age(now_unix);
        let mut lifetime = entry.freshness_lifetime_secs;
        if let Some(secs) = request_max_age {
            lifetime = lifetime.min(secs);
        }
        // RFC 9111 §5.2.1.7 only-if-cached: the client accepts ONLY a cached
        // response — no network forward, no revalidation.
        if directives.contains(&"only-if-cached") {
            return (CacheDecision::Fresh, Some(entry));
        }
        if let Some(min_fresh) = min_fresh
            && lifetime.saturating_sub(age) < min_fresh
        {
            return (CacheDecision::Revalidate, Some(entry));
        }
        if age < lifetime {
            return (CacheDecision::Fresh, Some(entry));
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
                return (CacheDecision::Fresh, Some(entry));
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
                return (CacheDecision::StaleWhileRevalidate, Some(entry));
            }
        }
        (CacheDecision::Revalidate, Some(entry))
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

    /// Number of stored variant entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.values().map(Vec::len).sum()
    }

    /// Whether the cache is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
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
    }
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
}
