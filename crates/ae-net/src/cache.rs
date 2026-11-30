//! RFC 9111 HTTP cache with RFC 9110 semantics and SPEC.md §6 partitioning.
//!
//! The cache is keyed by (partition key, method, URI) — never shared across
//! network partitions — and implements freshness lifetime calculation,
//! heuristic freshness, invalidation, and revalidation metadata.
//!
//! Spec: RFC 9111 (Caching), RFC 9110 §9 (methods), SPEC.md §6 (partitioning).

use std::collections::HashMap;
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
}

/// Cache policy decision for a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheDecision {
    /// Serve the stored response without contacting the network.
    Fresh,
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

/// Computes freshness lifetime per RFC 9111 §4.2.1: s-maxage/max-age directives
/// take precedence over Expires/Date delta, falling back to heuristic freshness
/// (10% of time since Last-Modified, §4.2.2).
#[must_use]
pub fn freshness_lifetime(headers: &Headers, status: u16, now_unix: u64) -> u64 {
    let cc = header_combined(headers, "cache-control").map(|s| s.to_ascii_lowercase());
    if let Some(cc) = cc.as_deref() {
        // RFC 9111 §5.2.2.10: s-maxage overrides max-age and Expires.
        // §5.2: repeated directives combine restrictively — the smallest valid
        // lifetime wins, so a later larger value cannot widen freshness.
        let mut max_age: Option<u64> = None;
        let mut s_maxage: Option<u64> = None;
        for directive in cc.split(',').map(str::trim) {
            if let Some(value) = directive.strip_prefix("s-maxage=")
                && let Ok(secs) = value.trim_matches('"').parse::<u64>()
            {
                s_maxage = Some(s_maxage.map_or(secs, |prev| prev.min(secs)));
            } else if let Some(value) = directive.strip_prefix("max-age=")
                && let Ok(secs) = value.trim_matches('"').parse::<u64>()
            {
                max_age = Some(max_age.map_or(secs, |prev| prev.min(secs)));
            }
        }
        if let Some(secs) = s_maxage.or(max_age) {
            return secs;
        }
    }
    if let (Some(expires), Some(date)) = (
        header_text(headers, "expires").and_then(parse_http_date),
        header_text(headers, "date").and_then(parse_http_date),
    ) {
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

/// Whether caching is prohibited by request or response directives.
/// Spec: RFC 9111 §3 (storing) and §5.2 (cache-control).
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
    let response_cc =
        header_combined(response_headers, "cache-control").map(|s| s.to_ascii_lowercase());
    for cc in [request_cc.map(str::to_ascii_lowercase), response_cc.clone()]
        .into_iter()
        .flatten()
    {
        for directive in cc.split(',').map(str::trim) {
            if matches!(directive, "no-store")
                || directive == "private"
                || directive.starts_with("private=")
            {
                return false;
            }
        }
    }
    matches!(
        status,
        200 | 203 | 204 | 206 | 300 | 301 | 308 | 404 | 405 | 410 | 414 | 501
    ) || response_cc.as_deref().is_some_and(|v| {
        v.split(',')
            .map(str::trim)
            .any(|d| d.starts_with("max-age=") || d.starts_with("s-maxage=") || d == "public")
    }) || header_text(response_headers, "expires").is_some()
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
    /// revalidation; `only-if-cached` never forwards.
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
        let entry = variants.iter().find(|entry| {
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
        });
        let Some(entry) = entry else {
            return (CacheDecision::Miss, None);
        };
        let response_cc =
            header_combined(&entry.headers, "cache-control").map(|s| s.to_ascii_lowercase());
        let response_directives: Vec<&str> = response_cc
            .as_deref()
            .map(|cc| cc.split(',').map(str::trim).collect())
            .unwrap_or_default();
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
            .map(|cc| cc.split(',').map(str::trim).collect())
            .unwrap_or_default();
        if directives.contains(&"no-cache") {
            return (CacheDecision::Revalidate, Some(entry));
        }
        let age = entry.current_age(now_unix);
        let mut lifetime = entry.freshness_lifetime_secs;
        for directive in &directives {
            if let Some(value) = directive.strip_prefix("max-age=")
                && let Ok(secs) = value.trim_matches('"').parse::<u64>()
            {
                lifetime = lifetime.min(secs);
            }
        }
        // RFC 9111 §5.2.1.7 only-if-cached: the client accepts ONLY a cached
        // response — no network forward, no revalidation. Serve the matching
        // entry as-is regardless of freshness state.
        if directives.contains(&"only-if-cached") {
            return (CacheDecision::Fresh, Some(entry));
        }
        if let Some(min_fresh) = directives
            .iter()
            .find_map(|d| d.strip_prefix("min-fresh="))
            .and_then(|v| v.trim_matches('"').parse::<u64>().ok())
            && lifetime.saturating_sub(age) < min_fresh
        {
            return (CacheDecision::Revalidate, Some(entry));
        }
        if age < lifetime {
            return (CacheDecision::Fresh, Some(entry));
        }
        // Entry is stale. RFC 9111 §5.2.2.2 / §5.2.2.8: `must-revalidate` and
        // `proxy-revalidate` prohibit serving a stale entry even when the
        // request includes `max-stale`.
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

        // max-age=500 + private -> not storable
        let mut resp_priv = Headers::new();
        resp_priv
            .append_str("cache-control", "max-age=500")
            .map_err(|e| format!("{e:?}"))?;
        resp_priv
            .append_str("cache-control", "private")
            .map_err(|e| format!("{e:?}"))?;
        assert!(!is_storable("GET", 200, None, &resp_priv));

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
}
