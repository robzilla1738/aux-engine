//! Cookie jars and HTTP caches that do not cross top-level sites.
//!
//! The jar is keyed by the `ae-net` storage partition id plus the top-level
//! site carried on [`NetworkPartitionKey`]. Cache entries stay inside that jar
//! and are still looked up with the full network key, so two frame origins do
//! not share a response. Two top-level sites never share the jar or the cache.
//!
//! Spec: Aux Engine SPEC §6 (storage and network partitioning) and §8
//! (`StoragePartition`).

use std::collections::HashMap;
use std::fmt;

use ae_base::{SiteKey, StoragePartitionId};
use ae_net::NetworkPartitionKey;
use ae_net::cache::{CacheDecision, CacheEntry, HttpCache};
use ae_net::cookies::{Cookie, CookieRequest, CookieStore};

/// Key of one site-scoped jar: network storage partition plus top-level site.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StoragePartitionKey {
    storage_partition: StoragePartitionId,
    top_level_site: SiteKey,
}

impl StoragePartitionKey {
    /// Copies the storage id and top-level site out of a network partition key.
    #[must_use]
    pub fn from_network(key: &NetworkPartitionKey) -> Self {
        Self {
            storage_partition: key.storage_partition,
            top_level_site: key.top_level_site.clone(),
        }
    }

    /// Network storage partition id.
    #[must_use]
    pub const fn storage_partition(&self) -> StoragePartitionId {
        self.storage_partition
    }

    /// Top-level site that owns this jar.
    #[must_use]
    pub const fn top_level_site(&self) -> &SiteKey {
        &self.top_level_site
    }
}

/// A network key named a different storage partition or top-level site.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartitionError {
    /// The network key is not this jar's storage partition and top-level site.
    MismatchedSite,
}

impl fmt::Display for PartitionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MismatchedSite => {
                f.write_str("network partition is outside this top-level site jar")
            }
        }
    }
}

impl std::error::Error for PartitionError {}

/// Cookie jar and HTTP cache for one storage partition and one top-level site.
#[derive(Debug)]
pub struct StoragePartition {
    id: StoragePartitionId,
    top_level_site: SiteKey,
    cookies: CookieStore,
    cache: HttpCache,
}

impl StoragePartition {
    fn new(id: StoragePartitionId, top_level_site: SiteKey) -> Self {
        Self {
            id,
            top_level_site,
            cookies: CookieStore::default(),
            cache: HttpCache::default(),
        }
    }

    /// Storage partition id.
    #[must_use]
    pub const fn id(&self) -> StoragePartitionId {
        self.id
    }

    /// Top-level site this jar is locked to.
    #[must_use]
    pub const fn top_level_site(&self) -> &SiteKey {
        &self.top_level_site
    }

    /// Number of cookies in this jar only.
    #[must_use]
    pub fn cookie_count(&self) -> usize {
        self.cookies.len()
    }

    /// Number of cached responses in this jar only.
    #[must_use]
    pub fn response_count(&self) -> usize {
        self.cache.len()
    }

    /// Stores a cookie when `network` names this jar.
    ///
    /// # Errors
    /// Returns [`PartitionError::MismatchedSite`] when the network key's
    /// storage partition or top-level site differs. The jar is unchanged.
    pub fn store_cookie(
        &mut self,
        network: &NetworkPartitionKey,
        cookie: Cookie,
        now_unix: u64,
        from_secure_scheme: bool,
    ) -> Result<(), PartitionError> {
        self.require(network)?;
        let chips = if cookie.partition_key.is_some() {
            Some(self.top_level_site.to_string())
        } else {
            None
        };
        self.cookies
            .store(cookie, chips, now_unix, from_secure_scheme);
        Ok(())
    }

    /// Cookies visible to `request` inside this jar.
    ///
    /// # Errors
    /// Returns [`PartitionError::MismatchedSite`] when `network` names another jar.
    pub fn cookies_for<'a>(
        &'a self,
        network: &NetworkPartitionKey,
        request: &CookieRequest<'_>,
    ) -> Result<Vec<&'a Cookie>, PartitionError> {
        self.require(network)?;
        Ok(self.cookies.cookies_for(request))
    }

    /// Stores a response in this site's cache, keyed by the full network partition.
    ///
    /// # Errors
    /// Returns [`PartitionError::MismatchedSite`] when `network` names another jar.
    pub fn store_response(
        &mut self,
        network: &NetworkPartitionKey,
        entry: CacheEntry,
    ) -> Result<(), PartitionError> {
        self.require(network)?;
        self.cache.store(network, entry);
        Ok(())
    }

    /// Looks up a cached response. Same-site frames sharing
    /// `(StoragePartitionId, TopLevelSite, FrameSite)` share entries;
    /// cross-site frames remain isolated.
    ///
    /// # Errors
    /// Returns [`PartitionError::MismatchedSite`] when `network` names another jar.
    pub fn lookup<'a>(
        &'a self,
        network: &'a NetworkPartitionKey,
        method: &str,
        uri: &str,
        request_headers: &'a ae_net::Headers,
        now_unix: u64,
    ) -> Result<(CacheDecision, Option<&'a CacheEntry>), PartitionError> {
        self.require(network)?;
        Ok(self
            .cache
            .lookup(network, method, uri, request_headers, now_unix))
    }

    fn require(&self, network: &NetworkPartitionKey) -> Result<(), PartitionError> {
        if network.storage_partition == self.id && network.top_level_site == self.top_level_site {
            Ok(())
        } else {
            Err(PartitionError::MismatchedSite)
        }
    }
}

/// Jars for every `(storage partition, top-level site)` pair the kernel has seen.
#[derive(Debug, Default)]
pub struct PartitionRegistry {
    parts: HashMap<StoragePartitionKey, StoragePartition>,
}

impl PartitionRegistry {
    /// Returns the jar for `network`, creating it on first use.
    pub fn partition_mut(&mut self, network: &NetworkPartitionKey) -> &mut StoragePartition {
        let id = network.storage_partition;
        let site = network.top_level_site.clone();
        let key = StoragePartitionKey::from_network(network);
        self.parts
            .entry(key)
            .or_insert_with(|| StoragePartition::new(id, site))
    }
}

#[cfg(test)]
mod tests {
    use ae_base::StoragePartitionId;
    use ae_net::Headers;
    use ae_net::NetworkPartitionKey;
    use ae_net::cache::{CacheDecision, CacheEntry};
    use ae_net::cookies::{CookieRequest, parse_set_cookie};
    use ae_url::Url;

    use super::PartitionRegistry;

    fn net(
        partition: u64,
        top: &str,
        frame: &str,
    ) -> Result<NetworkPartitionKey, Box<dyn std::error::Error>> {
        let top_url = Url::parse(top)?;
        let frame_url = Url::parse(frame)?;
        NetworkPartitionKey::from_urls(StoragePartitionId::new(partition), &top_url, &frame_url)
            .ok_or("url has no schemeful site")
            .map_err(Into::into)
    }

    fn entry(uri: &str) -> CacheEntry {
        CacheEntry {
            status: 200,
            headers: Headers::new(),
            body: b"body".to_vec(),
            stored_at_unix: 1_700_000_000,
            freshness_lifetime_secs: 3_600,
            method: "GET".to_owned(),
            uri: uri.to_owned(),
            vary_key: Vec::new(),
            date_unix: Some(1_700_000_000),
            age_secs: 0,
        }
    }

    fn request(host: &str) -> CookieRequest<'_> {
        CookieRequest {
            host,
            path: "/",
            secure_scheme: true,
            same_site_for_cookies: true,
            is_top_level_navigation: true,
            safe_method: true,
            partition: None,
            has_storage_access: false,
            now_unix: 1_700_000_001,
        }
    }

    #[test]
    fn two_sites_do_not_share_cookies_or_caches() -> Result<(), Box<dyn std::error::Error>> {
        let frame_a = net(1, "https://example.com/", "https://example.com/a")?;
        let frame_b = net(1, "https://example.com/", "https://cdn.example.com/b")?;
        let other = net(1, "https://other.test/", "https://other.test/")?;
        let other_profile = net(2, "https://example.com/", "https://example.com/")?;
        assert_eq!(
            super::StoragePartitionKey::from_network(&frame_a),
            super::StoragePartitionKey::from_network(&frame_b)
        );
        assert_ne!(
            super::StoragePartitionKey::from_network(&frame_a),
            super::StoragePartitionKey::from_network(&other)
        );
        assert_ne!(
            super::StoragePartitionKey::from_network(&frame_a),
            super::StoragePartitionKey::from_network(&other_profile)
        );

        let mut registry = PartitionRegistry::default();
        let cookie = parse_set_cookie("id=from-a", "example.com", "/", true, 1_700_000_000)?;
        registry
            .partition_mut(&frame_a)
            .store_cookie(&frame_a, cookie, 1_700_000_000, true)?;
        let foreign = parse_set_cookie("id=nope", "other.test", "/", true, 1_700_000_000)?;
        assert!(
            registry
                .partition_mut(&frame_a)
                .store_cookie(&other, foreign, 1_700_000_000, true)
                .is_err()
        );
        assert_eq!(registry.partition_mut(&frame_a).cookie_count(), 1);
        assert_eq!(registry.partition_mut(&frame_b).cookie_count(), 1);
        assert_eq!(registry.partition_mut(&other).cookie_count(), 0);
        assert_eq!(registry.partition_mut(&other_profile).cookie_count(), 0);
        let found = registry
            .partition_mut(&frame_b)
            .cookies_for(&frame_b, &request("example.com"))?;
        assert_eq!(found.len(), 1);
        assert_eq!(
            registry
                .partition_mut(&other)
                .cookies_for(&other, &request("example.com"))?
                .len(),
            0
        );

        let uri = "https://example.com/a";
        registry
            .partition_mut(&frame_a)
            .store_response(&frame_a, entry(uri))?;
        let headers = Headers::new();
        let (hit, body) = registry.partition_mut(&frame_a).lookup(
            &frame_a,
            "GET",
            uri,
            &headers,
            1_700_000_000,
        )?;
        assert_eq!(hit, CacheDecision::Fresh);
        assert!(body.is_some());
        let (same_site_hit, _) = registry.partition_mut(&frame_b).lookup(
            &frame_b,
            "GET",
            uri,
            &headers,
            1_700_000_000,
        )?;
        assert_eq!(same_site_hit, CacheDecision::Fresh);
        let cross_site_frame = net(1, "https://example.com/", "https://sub.other.test/b")?;
        let (cross_site_miss, _) = registry.partition_mut(&cross_site_frame).lookup(
            &cross_site_frame,
            "GET",
            uri,
            &headers,
            1_700_000_000,
        )?;
        assert_eq!(cross_site_miss, CacheDecision::Miss);
        assert_eq!(registry.partition_mut(&other).response_count(), 0);
        assert!(
            registry
                .partition_mut(&other)
                .lookup(&frame_a, "GET", uri, &headers, 1_700_000_000)
                .is_err()
        );
        Ok(())
    }
}
