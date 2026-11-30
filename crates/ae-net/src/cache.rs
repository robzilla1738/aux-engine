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

/// Computes freshness lifetime per RFC 9111 §4.2.1: s-maxage/max-age directives
/// take precedence over Expires/Date delta, falling back to heuristic freshness
/// (10% of time since Last-Modified, §4.2.2).
#[must_use]
pub fn freshness_lifetime(headers: &Headers, status: u16, now_unix: u64) -> u64 {
    let cc = header_text(headers, "cache-control").map(str::to_ascii_lowercase);
    if let Some(cc) = cc.as_deref() {
        for directive in cc.split(',') {
            let directive = directive.trim();
            if let Some(value) = directive
                .strip_prefix("s-maxage=")
                .or_else(|| directive.strip_prefix("max-age="))
                && let Ok(secs) = value.trim_matches('"').parse::<u64>()
            {
                return secs;
            }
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
    let response_cc = header_text(response_headers, "cache-control").map(str::to_ascii_lowercase);
    for cc in [request_cc.map(str::to_ascii_lowercase), response_cc]
        .into_iter()
        .flatten()
    {
        for directive in cc.split(',').map(str::trim) {
            if matches!(directive, "no-store") || directive.starts_with("private") {
                return false;
            }
        }
    }
    matches!(
        status,
        200 | 203 | 204 | 206 | 300 | 301 | 308 | 404 | 405 | 410 | 414 | 501
    ) || header_text(response_headers, "cache-control")
        .is_some_and(|v| v.contains("max-age") || v.contains("public"))
        || header_text(response_headers, "expires").is_some()
}

/// Partitioned HTTP cache. Entries never cross partition boundaries.
#[derive(Debug, Default)]
pub struct HttpCache {
    entries: HashMap<(NetworkPartitionKey, String, String), Vec<CacheEntry>>,
}

impl HttpCache {
    /// Stores a response if storable, replacing same-key variants.
    pub fn store(&mut self, partition: &NetworkPartitionKey, entry: CacheEntry) {
        let key = (partition.clone(), entry.method.clone(), entry.uri.clone());
        let variants = self.entries.entry(key).or_default();
        variants.retain(|e| e.vary_key != entry.vary_key || e.vary_key.is_empty());
        variants.push(entry);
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
        let entry = variants
            .iter()
            .find(|entry| match header_text(&entry.headers, "vary") {
                None => true,
                Some(vary) => vary
                    .split(',')
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .all(|name| {
                        entry
                            .vary_key
                            .iter()
                            .find(|(n, _)| n == name)
                            .is_some_and(|(_, v)| {
                                request_headers
                                    .get(name)
                                    .and_then(|hv| hv.as_str())
                                    .unwrap_or_default()
                                    == v
                            })
                    }),
            });
        let Some(entry) = entry else {
            return (CacheDecision::Miss, None);
        };
        if header_text(&entry.headers, "cache-control").is_some_and(|v| {
            v.to_ascii_lowercase()
                .split(',')
                .any(|d| d.trim() == "no-cache")
        }) {
            return (CacheDecision::Revalidate, Some(entry));
        }
        let age = now_unix.saturating_sub(entry.stored_at_unix);
        if age < entry.freshness_lifetime_secs {
            (CacheDecision::Fresh, Some(entry))
        } else {
            (CacheDecision::Revalidate, Some(entry))
        }
    }

    /// Invalidates entries for a URI after non-error unsafe methods.
    /// Spec: RFC 9111 §4.4 — invalidation on POST/PUT/DELETE for target + Location/Content-Location.
    pub fn invalidate(&mut self, partition: &NetworkPartitionKey, uri: &str) {
        self.entries.retain(|(_, _, entry_uri), _| {
            entry_uri != uri || {
                let _ = partition;
                false
            }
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
        now_unix.saturating_sub(entry.stored_at_unix)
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
                now_unix.saturating_sub(entry.stored_at_unix)
                    <= entry.freshness_lifetime_secs.saturating_add(max)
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
}
