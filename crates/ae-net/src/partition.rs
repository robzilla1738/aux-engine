//! Network state partitioning keys.
//!
//! Aux Engine never shares sockets, DNS entries, cache objects, cookies, or authentication
//! state across storage partitions or sites. This module gives every network subsystem one
//! strongly typed composite key instead of ad-hoc string concatenation.
//!
//! Spec: Aux Engine SPEC §4 (Network process state keying) and §6
//! (Storage & Network Partitioning).

use ae_base::{SiteKey, StoragePartitionId};
use ae_url::{Origin, Url};

/// Composite key for all network state visible to web content.
///
/// The key deliberately contains both the schemeful top-level site and frame site plus
/// the exact requesting origin. Tuple origins can share partitioned state only when all
/// components are equal; opaque origins remain isolated by their unique identity.
///
/// Spec: Aux Engine SPEC §6 (`(StoragePartitionId, TopLevelSite, Origin)`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NetworkPartitionKey {
    /// Lightweight profile/storage partition minted by the browser kernel.
    pub storage_partition: StoragePartitionId,
    /// Schemeful site of the top-level browsing context.
    pub top_level_site: SiteKey,
    /// Schemeful site of the requesting frame.
    pub frame_site: SiteKey,
    /// Exact requesting origin.
    pub origin: Origin,
}

impl NetworkPartitionKey {
    /// Creates a network partition key from already-normalized site and origin values.
    #[must_use]
    pub const fn new(
        storage_partition: StoragePartitionId,
        top_level_site: SiteKey,
        frame_site: SiteKey,
        origin: Origin,
    ) -> Self {
        Self {
            storage_partition,
            top_level_site,
            frame_site,
            origin,
        }
    }

    /// Derives a key from a top-level URL and requesting frame URL.
    ///
    /// Returns `None` when either URL has an opaque origin and therefore cannot be
    /// represented as a schemeful `SiteKey`. Embedders can use [`Origin::new_opaque`]
    /// with explicit site keys for those rare contexts.
    #[must_use]
    pub fn from_urls(
        storage_partition: StoragePartitionId,
        top_level_url: &Url,
        frame_url: &Url,
    ) -> Option<Self> {
        let top_level_site = top_level_url.as_site_key()?;
        let frame_site = frame_url.as_site_key()?;
        Some(Self::new(
            storage_partition,
            top_level_site,
            frame_site,
            frame_url.origin(),
        ))
    }

    /// Returns whether two keys are in the same storage partition and top-level site.
    ///
    /// This is the correct boundary for third-party-cookie policy decisions, not mere
    /// key equality.
    #[must_use]
    pub fn same_top_level_partition(&self, other: &Self) -> bool {
        self.storage_partition == other.storage_partition
            && self.top_level_site == other.top_level_site
    }
}

/// Transport-level connection key.
///
/// Connections are never reused across network partitions, origins, schemes, authorities,
/// proxy identities, or TLS authentication contexts. `proxy` is an already normalized
/// proxy endpoint identifier supplied by the proxy subsystem; direct connections use `None`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ConnectionKey {
    /// Web-visible partition key.
    pub partition: NetworkPartitionKey,
    /// URL scheme (`http`, `https`, `ws`, or `wss` at this layer).
    pub scheme: String,
    /// Canonical URL host serialization.
    pub host: String,
    /// Effective port after applying the scheme default.
    pub port: u16,
    /// Optional normalized proxy endpoint identity.
    pub proxy: Option<String>,
}

impl ConnectionKey {
    /// Creates a key for a direct or proxied connection.
    #[must_use]
    pub fn new(
        partition: NetworkPartitionKey,
        scheme: &str,
        host: &str,
        port: u16,
        proxy: Option<String>,
    ) -> Self {
        Self {
            partition,
            scheme: scheme.to_ascii_lowercase(),
            host: host.to_ascii_lowercase(),
            port,
            proxy,
        }
    }
}

#[cfg(test)]
mod tests {
    use ae_base::StoragePartitionId;
    use ae_url::Url;

    use super::*;

    #[test]
    fn keys_distinguish_top_level_frame_and_origin() -> Result<(), ae_url::UrlError> {
        let partition = StoragePartitionId::new(7);
        let top = Url::parse("https://example.com/")?;
        let frame = Url::parse("https://sub.example.com/")?;
        let key = NetworkPartitionKey::from_urls(partition, &top, &frame);
        assert!(key.is_some());

        let other_frame = Url::parse("https://other.example/")?;
        let other = NetworkPartitionKey::from_urls(partition, &top, &other_frame);
        assert_ne!(key, other);

        let another_top = Url::parse("https://another.example/")?;
        let cross_top = NetworkPartitionKey::from_urls(partition, &another_top, &frame);
        if let (Some(key), Some(cross_top)) = (key, cross_top) {
            assert!(!key.same_top_level_partition(&cross_top));
        }
        Ok(())
    }
}
