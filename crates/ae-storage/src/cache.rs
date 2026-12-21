//! Cache API records.
//!
//! Spec: WHATWG Service Workers §5.2 (`Cache`, `Cache.match`,
//! `Cache.matchAll`, `Cache.keys`, `Cache.delete`, `Cache.put`) and §5.4
//! (`CacheStorage`). A record stores the request body and the response status,
//! headers, and body under an exact method and URL. Match is exact. Vary and
//! `ignoreSearch` are not implemented. A put that does not fit in the
//! partition or per-cache quota does not replace or shorten the previous
//! record.

use ae_storage_kv::{Snapshot, Transaction};

use crate::codec::{
    self, TAG_CACHE, prefix_range, prefix_scan, read_bytes, valid_name, write_bytes,
};
use crate::error::StorageError;
use crate::{StorageSnapshot, StorageTx};

/// Exact request identity in a cache (`Cache.keys` row).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheKey {
    /// Request method.
    pub method: String,
    /// Request URL.
    pub url: String,
}

/// Request bytes stored beside the response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheRequest {
    /// Method token, matched exactly.
    pub method: String,
    /// Absolute URL, matched exactly.
    pub url: String,
    /// Request body. It is not part of the match key.
    pub body: Vec<u8>,
}

/// Response bytes stored by [`StorageTx::cache_put`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheResponse {
    /// HTTP status in `100..=599`.
    pub status: u16,
    /// Header pairs, stored in the given order.
    pub headers: Vec<(String, String)>,
    /// Response body.
    pub body: Vec<u8>,
}

/// A cache hit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheMatch {
    /// Body that was stored with the request.
    pub request_body: Vec<u8>,
    /// Stored response.
    pub response: CacheResponse,
}

impl StorageTx {
    /// Stores `response` for `request`, replacing an exact method and URL.
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidName`], [`StorageError::InvalidStatus`],
    /// [`StorageError::QuotaExceeded`], or [`StorageError::ReadOnly`]. The
    /// previous record is kept when the new one does not fit.
    pub fn cache_put(
        &mut self,
        cache: &str,
        request: &CacheRequest,
        response: &CacheResponse,
    ) -> Result<(), StorageError> {
        self.cache_put_impl(cache, request, response, None)
    }

    /// Stores `response` for `request` while enforcing an independent cache
    /// quota in addition to the partition quota.
    ///
    /// Spec: WHATWG Service Workers §5.2 and Storage Standard §4 (a cache
    /// bottle has its own usage budget). The previous record is kept when the
    /// new one would exceed `cache_quota`.
    ///
    /// # Errors
    /// Returns the same errors as [`Self::cache_put`] or
    /// [`StorageError::QuotaExceeded`] when the cache budget is exceeded.
    pub fn cache_put_with_quota(
        &mut self,
        cache: &str,
        request: &CacheRequest,
        response: &CacheResponse,
        cache_quota: u64,
    ) -> Result<(), StorageError> {
        self.cache_put_impl(cache, request, response, Some(cache_quota))
    }

    fn cache_put_impl(
        &mut self,
        cache: &str,
        request: &CacheRequest,
        response: &CacheResponse,
        cache_quota: Option<u64>,
    ) -> Result<(), StorageError> {
        validate(cache, request, response)?;
        let key = cache_key(cache, &request.method, &request.url);
        let value = encode(request, response)?;
        self.mutate(|tx| {
            if let Some(quota) = cache_quota {
                let usage = cache_usage_in(tx, cache)?;
                let replaced = tx
                    .get(&key)
                    .map_or(0, |old| key.len().saturating_add(old.len()));
                let projected = usage
                    .saturating_sub(u64::try_from(replaced).unwrap_or(u64::MAX))
                    .saturating_add(u64::try_from(key.len() + value.len()).unwrap_or(u64::MAX));
                if projected > quota {
                    return Err(StorageError::QuotaExceeded {
                        used: projected,
                        quota,
                    });
                }
            }
            tx.insert(&key, &value)?;
            Ok(())
        })
    }

    /// Encoded bytes held by one cache (request keys and stored values).
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidName`] or a catalog/corruption error.
    pub fn cache_usage(&self, cache: &str) -> Result<u64, StorageError> {
        if !valid_name(cache) {
            return Err(StorageError::InvalidName);
        }
        cache_usage_in(self.read(), cache)
    }

    /// Every request key in `cache`, ordered by method and URL bytes.
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidName`] or a decode error.
    pub fn cache_keys(&self, cache: &str) -> Result<Vec<CacheKey>, StorageError> {
        if !valid_name(cache) {
            return Err(StorageError::InvalidName);
        }
        cache_keys_in(self.read(), cache)
    }

    /// Removes every entry in `cache`. Returns the number removed.
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidName`], [`StorageError::ReadOnly`], or
    /// quota/catalog errors.
    pub fn cache_clear(&mut self, cache: &str) -> Result<usize, StorageError> {
        if !valid_name(cache) {
            return Err(StorageError::InvalidName);
        }
        self.mutate(|tx| {
            let prefix = cache_prefix(cache);
            let keys: Vec<Vec<u8>> = prefix_scan(tx.scan(&prefix_range(&prefix)), &prefix)
                .into_iter()
                .map(|(key, _)| key)
                .collect();
            let mut removed = 0usize;
            for key in keys {
                if tx.remove(&key)? {
                    removed = removed.saturating_add(1);
                }
            }
            Ok(removed)
        })
    }

    /// Exact method and URL match.
    ///
    /// # Errors
    /// Returns name and decode errors. A miss is `Ok(None)`.
    pub fn cache_match(
        &self,
        cache: &str,
        method: &str,
        url: &str,
    ) -> Result<Option<CacheMatch>, StorageError> {
        read_cache(self.read(), cache, method, url)
    }

    /// Deletes one exact match. Returns whether a record was removed.
    ///
    /// # Errors
    /// Returns name, quota, and read-only errors.
    pub fn cache_delete(
        &mut self,
        cache: &str,
        method: &str,
        url: &str,
    ) -> Result<bool, StorageError> {
        if !valid_name(cache) || method.is_empty() || url.is_empty() {
            return Err(StorageError::InvalidName);
        }
        let key = cache_key(cache, method, url);
        self.mutate(|tx| Ok(tx.remove(&key)?))
    }
}

impl StorageSnapshot {
    /// Exact match against this committed revision.
    ///
    /// # Errors
    /// Returns name and decode errors.
    pub fn cache_match(
        &self,
        cache: &str,
        method: &str,
        url: &str,
    ) -> Result<Option<CacheMatch>, StorageError> {
        read_cache(self.read(), cache, method, url)
    }

    /// Encoded bytes held by one cache in this committed revision.
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidName`] or a catalog/corruption error.
    pub fn cache_usage(&self, cache: &str) -> Result<u64, StorageError> {
        if !valid_name(cache) {
            return Err(StorageError::InvalidName);
        }
        cache_usage_in(self.read(), cache)
    }

    /// Every request key in `cache` at this committed revision.
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidName`] or a decode error.
    pub fn cache_keys(&self, cache: &str) -> Result<Vec<CacheKey>, StorageError> {
        if !valid_name(cache) {
            return Err(StorageError::InvalidName);
        }
        cache_keys_in(self.read(), cache)
    }
}

fn read_cache(
    reader: &impl CacheRead,
    cache: &str,
    method: &str,
    url: &str,
) -> Result<Option<CacheMatch>, StorageError> {
    if !valid_name(cache) || method.is_empty() || url.is_empty() {
        return Err(StorageError::InvalidName);
    }
    let Some(bytes) = reader.load(&cache_key(cache, method, url)) else {
        return Ok(None);
    };
    decode(&bytes).map(Some)
}

trait CacheRead {
    fn load(&self, key: &[u8]) -> Option<Vec<u8>>;
    fn prefix(&self, prefix: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)>;
}

impl CacheRead for Transaction {
    fn load(&self, key: &[u8]) -> Option<Vec<u8>> {
        self.get(key)
    }

    fn prefix(&self, prefix: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
        prefix_scan(self.scan(&prefix_range(prefix)), prefix)
    }
}

impl CacheRead for Snapshot {
    fn load(&self, key: &[u8]) -> Option<Vec<u8>> {
        self.get(key)
    }

    fn prefix(&self, prefix: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
        prefix_scan(self.scan(&prefix_range(prefix)), prefix)
    }
}

fn cache_usage_in(reader: &impl CacheRead, cache: &str) -> Result<u64, StorageError> {
    let prefix = cache_prefix(cache);
    let mut total = 0u64;
    for (key, value) in reader.prefix(&prefix) {
        let key_len = u64::try_from(key.len()).map_err(|_| StorageError::TooLarge)?;
        let value_len = u64::try_from(value.len()).map_err(|_| StorageError::TooLarge)?;
        total = total
            .checked_add(key_len)
            .and_then(|sum| sum.checked_add(value_len))
            .ok_or(StorageError::TooLarge)?;
    }
    Ok(total)
}

fn cache_keys_in(reader: &impl CacheRead, cache: &str) -> Result<Vec<CacheKey>, StorageError> {
    let prefix = cache_prefix(cache);
    let mut keys = Vec::new();
    for (key, _) in reader.prefix(&prefix) {
        let parts = codec::rest_parts(&key, TAG_CACHE).ok_or(StorageError::Corrupt)?;
        if parts.len() != 3 {
            return Err(StorageError::Corrupt);
        }
        let method = utf8(parts.get(1).ok_or(StorageError::Corrupt)?)?;
        let url = utf8(parts.get(2).ok_or(StorageError::Corrupt)?)?;
        keys.push(CacheKey { method, url });
    }
    Ok(keys)
}

fn validate(
    cache: &str,
    request: &CacheRequest,
    response: &CacheResponse,
) -> Result<(), StorageError> {
    if !valid_name(cache) || request.method.is_empty() || request.url.is_empty() {
        return Err(StorageError::InvalidName);
    }
    if !(100..=599).contains(&response.status) {
        return Err(StorageError::InvalidStatus);
    }
    Ok(())
}

fn encode(request: &CacheRequest, response: &CacheResponse) -> Result<Vec<u8>, StorageError> {
    let mut out = Vec::new();
    write_bytes(&mut out, &request.body)?;
    out.extend_from_slice(&response.status.to_be_bytes());
    let count = u32::try_from(response.headers.len()).map_err(|_| StorageError::TooLarge)?;
    out.extend_from_slice(&count.to_be_bytes());
    for (name, value) in &response.headers {
        write_bytes(&mut out, name.as_bytes())?;
        write_bytes(&mut out, value.as_bytes())?;
    }
    write_bytes(&mut out, &response.body)?;
    Ok(out)
}

fn decode(bytes: &[u8]) -> Result<CacheMatch, StorageError> {
    let (request_body, rest) = read_bytes(bytes).ok_or(StorageError::Corrupt)?;
    let status_bytes: [u8; 2] = rest
        .get(..2)
        .ok_or(StorageError::Corrupt)?
        .try_into()
        .map_err(|_| StorageError::Corrupt)?;
    let status = u16::from_be_bytes(status_bytes);
    let (count, mut rest) = read_count(rest.get(2..).ok_or(StorageError::Corrupt)?)?;
    let mut headers = Vec::new();
    for _ in 0..count {
        let (name, next) = read_bytes(rest).ok_or(StorageError::Corrupt)?;
        let (value, next) = read_bytes(next).ok_or(StorageError::Corrupt)?;
        headers.push((utf8(name)?, utf8(value)?));
        rest = next;
    }
    let (body, rest) = read_bytes(rest).ok_or(StorageError::Corrupt)?;
    if !rest.is_empty() {
        return Err(StorageError::Corrupt);
    }
    Ok(CacheMatch {
        request_body: request_body.to_vec(),
        response: CacheResponse {
            status,
            headers,
            body: body.to_vec(),
        },
    })
}

fn read_count(bytes: &[u8]) -> Result<(u32, &[u8]), StorageError> {
    let raw: [u8; 4] = bytes
        .get(..4)
        .ok_or(StorageError::Corrupt)?
        .try_into()
        .map_err(|_| StorageError::Corrupt)?;
    Ok((
        u32::from_be_bytes(raw),
        bytes.get(4..).ok_or(StorageError::Corrupt)?,
    ))
}

fn utf8(bytes: &[u8]) -> Result<String, StorageError> {
    std::str::from_utf8(bytes)
        .map(ToOwned::to_owned)
        .map_err(|_| StorageError::Corrupt)
}

fn cache_prefix(cache: &str) -> Vec<u8> {
    codec::key_with(TAG_CACHE, &[cache.as_bytes()])
}

fn cache_key(cache: &str, method: &str, url: &str) -> Vec<u8> {
    codec::key_with(
        TAG_CACHE,
        &[cache.as_bytes(), method.as_bytes(), url.as_bytes()],
    )
}

#[cfg(test)]
mod tests {
    use ae_base::StoragePartitionId;

    use super::*;
    use crate::{Partition, TxMode};

    #[test]
    fn cache_keeps_request_and_response_bytes_or_rejects_quota() -> Result<(), StorageError> {
        let partition = Partition::new(StoragePartitionId::new(3), 4_096);
        let mut tx = partition.begin(TxMode::ReadWrite);
        let request = CacheRequest {
            method: "GET".to_owned(),
            url: "https://example.test/a".to_owned(),
            body: b"query".to_vec(),
        };
        let response = CacheResponse {
            status: 200,
            headers: vec![("content-type".to_owned(), "text/plain".to_owned())],
            body: b"hello".to_vec(),
        };
        tx.cache_put("pages", &request, &response)?;
        let hit = tx
            .cache_match("pages", "GET", "https://example.test/a")?
            .ok_or(StorageError::NotFound)?;
        assert_eq!(hit.request_body, b"query");
        assert_eq!(hit.response.body, b"hello");
        assert_eq!(hit.response.headers[0].1, "text/plain");
        assert_eq!(
            tx.cache_match("pages", "POST", "https://example.test/a")?,
            None
        );

        let bad = CacheResponse {
            status: 99,
            ..response.clone()
        };
        assert!(matches!(
            tx.cache_put("pages", &request, &bad),
            Err(StorageError::InvalidStatus)
        ));
        let used = tx.used();
        let huge = CacheResponse {
            body: vec![9; 8_000],
            ..response
        };
        assert!(matches!(
            tx.cache_put("pages", &request, &huge),
            Err(StorageError::QuotaExceeded { .. })
        ));
        assert_eq!(tx.used(), used);
        let still = tx
            .cache_match("pages", "GET", "https://example.test/a")?
            .ok_or(StorageError::NotFound)?;
        assert_eq!(still.response.body, b"hello");
        assert!(tx.cache_delete("pages", "GET", "https://example.test/a")?);
        assert_eq!(
            tx.cache_match("pages", "GET", "https://example.test/a")?,
            None
        );
        Ok(())
    }

    #[test]
    fn cache_quota_usage_keys_and_clear_are_exact() -> Result<(), StorageError> {
        let partition = Partition::new(StoragePartitionId::new(4), 16_384);
        let mut tx = partition.begin(TxMode::ReadWrite);
        let first = CacheRequest {
            method: "GET".to_owned(),
            url: "https://example.test/b".to_owned(),
            body: Vec::new(),
        };
        let second = CacheRequest {
            method: "GET".to_owned(),
            url: "https://example.test/a".to_owned(),
            body: Vec::new(),
        };
        let response = CacheResponse {
            status: 200,
            headers: vec![("x".to_owned(), "1".to_owned())],
            body: b"body".to_vec(),
        };
        tx.cache_put("pages", &first, &response)?;
        let baseline = tx.cache_usage("pages")?;
        assert!(baseline > 0);
        let budget = baseline + 4;
        tx.cache_put_with_quota("pages", &first, &response, budget)?;
        assert_eq!(tx.cache_usage("pages")?, baseline);
        let too_big = CacheResponse {
            body: vec![1; 64],
            ..response.clone()
        };
        assert!(matches!(
            tx.cache_put_with_quota("pages", &second, &too_big, budget),
            Err(StorageError::QuotaExceeded { quota, .. }) if quota == budget
        ));
        assert_eq!(tx.cache_usage("pages")?, baseline);
        assert_eq!(tx.cache_match("pages", "GET", &second.url)?, None);

        tx.cache_put("other", &second, &response)?;
        tx.cache_put("pages", &second, &response)?;
        assert_eq!(
            tx.cache_keys("pages")?,
            vec![
                CacheKey {
                    method: "GET".to_owned(),
                    url: "https://example.test/a".to_owned(),
                },
                CacheKey {
                    method: "GET".to_owned(),
                    url: "https://example.test/b".to_owned(),
                },
            ]
        );
        assert!(tx.cache_usage("pages")? > baseline);
        assert_eq!(tx.cache_clear("pages")?, 2);
        assert_eq!(tx.cache_usage("pages")?, 0);
        assert_eq!(tx.cache_keys("pages")?.len(), 0);
        assert!(tx.cache_match("other", "GET", &second.url)?.is_some());
        Ok(())
    }
}
