//! Site-per-process keys.
//!
//! Spec: Aux Engine SPEC §4 (Site Isolation and OOPIFs). A schemeful site
//! (scheme plus registrable domain) shares one renderer. Origin isolation uses
//! the full origin and never joins that site process.

use std::fmt;

use ae_base::{SiteKey, StoragePartitionId};
use ae_url::Url;

/// How a navigation chooses its renderer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IsolationMode {
    /// One process per schemeful site. Subdomains and ports reuse it.
    Site,
    /// One process per origin. Stricter than [`IsolationMode::Site`].
    Origin,
}

/// Why a process key could not be built.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IsolationError {
    /// The origin token was empty, too long, or not printable ASCII.
    InvalidOrigin,
    /// A parent key was required and has no assigned process.
    UnmappedParent,
}

impl fmt::Display for IsolationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidOrigin => f.write_str("invalid origin isolation token"),
            Self::UnmappedParent => f.write_str("parent frame has no site process"),
        }
    }
}

impl std::error::Error for IsolationError {}

/// Process-assignment key. Equality is the reuse decision.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum AgentClusterKey {
    /// Site isolation. The origin is intentionally absent.
    Site {
        /// Profile that owns cookies, cache, and this process.
        partition: StoragePartitionId,
        /// Schemeful registrable site.
        site: SiteKey,
    },
    /// Origin isolation. `origin` makes the key stricter than [`Self::Site`].
    Origin {
        /// Profile that owns cookies, cache, and this process.
        partition: StoragePartitionId,
        /// Schemeful registrable site of the origin.
        site: SiteKey,
        /// Canonical origin token, including a non-default port.
        origin: String,
    },
    /// Opaque origin. Each token is its own process.
    Unique {
        /// Profile that owns cookies, cache, and this process.
        partition: StoragePartitionId,
        /// `Origin::isolation_token` for this opaque origin.
        origin: String,
    },
}

impl AgentClusterKey {
    /// Builds the key for one navigation URL.
    ///
    /// # Errors
    /// Returns [`IsolationError::InvalidOrigin`] when the origin token is not
    /// a usable process key.
    pub fn from_url(
        partition: StoragePartitionId,
        url: &Url,
        mode: IsolationMode,
    ) -> Result<Self, IsolationError> {
        let origin = url.origin();
        let token = origin.isolation_token();
        validate_token(&token)?;
        match (mode, url.as_site_key()) {
            (IsolationMode::Site, Some(site)) => Ok(Self::Site { partition, site }),
            (_, Some(site)) => Ok(Self::Origin {
                partition,
                site,
                origin: token,
            }),
            (_, None) => Ok(Self::Unique {
                partition,
                origin: token,
            }),
        }
    }

    /// Storage profile embedded in the key.
    #[must_use]
    pub const fn partition(&self) -> StoragePartitionId {
        match self {
            Self::Site { partition, .. }
            | Self::Origin { partition, .. }
            | Self::Unique { partition, .. } => *partition,
        }
    }

    /// Registrable site when the URL has a tuple origin.
    #[must_use]
    pub const fn site(&self) -> Option<&SiteKey> {
        match self {
            Self::Site { site, .. } | Self::Origin { site, .. } => Some(site),
            Self::Unique { .. } => None,
        }
    }

    /// Whether this key is origin-isolated rather than site-isolated.
    #[must_use]
    pub const fn is_origin_isolated(&self) -> bool {
        !matches!(self, Self::Site { .. })
    }

    /// Site string locked into the renderer. Opaque origins get a synthetic site.
    pub(crate) fn lock_site(&self) -> Result<SiteKey, IsolationError> {
        match self {
            Self::Site { site, .. } | Self::Origin { site, .. } => Ok(site.clone()),
            Self::Unique { origin, .. } => {
                let host = origin.strip_prefix("opaque:").unwrap_or(origin);
                SiteKey::new("opaque", host).map_err(|_| IsolationError::InvalidOrigin)
            }
        }
    }
}

fn validate_token(token: &str) -> Result<(), IsolationError> {
    if token.is_empty() || token.len() > 512 {
        return Err(IsolationError::InvalidOrigin);
    }
    if token.bytes().any(|byte| !(0x21..=0x7E).contains(&byte)) {
        return Err(IsolationError::InvalidOrigin);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use ae_base::{ProcessId, StoragePartitionId};
    use ae_url::Url;

    use super::{AgentClusterKey, IsolationMode};

    fn key(url: &str, mode: IsolationMode) -> Result<AgentClusterKey, Box<dyn std::error::Error>> {
        let parsed = Url::parse(url)?;
        Ok(AgentClusterKey::from_url(
            StoragePartitionId::new(1),
            &parsed,
            mode,
        )?)
    }

    #[test]
    fn same_site_reuses_and_origin_isolation_does_not() -> Result<(), Box<dyn std::error::Error>> {
        let apex = key("https://example.com/", IsolationMode::Site)?;
        let sub = key("https://a.example.com/app", IsolationMode::Site)?;
        let other_sub = key("https://b.example.com/other", IsolationMode::Site)?;
        let port = key("https://a.example.com:8443/", IsolationMode::Site)?;
        let cross = key("https://other.test/", IsolationMode::Site)?;
        let http = key("http://example.com/", IsolationMode::Site)?;
        assert_eq!(apex, sub);
        assert_eq!(sub, other_sub);
        assert_eq!(sub, port);
        assert_ne!(sub, cross);
        assert_ne!(apex, http);

        let origin_a = key("https://a.example.com/", IsolationMode::Origin)?;
        let origin_b = key("https://b.example.com/", IsolationMode::Origin)?;
        let origin_a_again = key("https://a.example.com/path", IsolationMode::Origin)?;
        let origin_port = key("https://a.example.com:8443/", IsolationMode::Origin)?;
        assert_ne!(origin_a, origin_b);
        assert_eq!(origin_a, origin_a_again);
        assert_ne!(origin_a, origin_port);
        assert_ne!(origin_a, sub);
        assert!(origin_a.is_origin_isolated());
        assert!(!sub.is_origin_isolated());

        let uk_a = key("https://a.example.co.uk/", IsolationMode::Site)?;
        let uk_b = key("https://b.example.co.uk/", IsolationMode::Site)?;
        let uk_other = key("https://other.co.uk/", IsolationMode::Site)?;
        assert_eq!(uk_a, uk_b);
        assert_ne!(uk_a, uk_other);

        let other_profile = AgentClusterKey::from_url(
            StoragePartitionId::new(2),
            &Url::parse("https://a.example.com/")?,
            IsolationMode::Site,
        )?;
        assert_ne!(sub, other_profile);

        let mut next = 1_u64;
        let mut assigned = std::collections::HashMap::<AgentClusterKey, ProcessId>::new();
        let mut adopt = |cluster: AgentClusterKey| -> ProcessId {
            if let Some(id) = assigned.get(&cluster).copied() {
                return id;
            }
            let id = ProcessId::new(next);
            next = next.saturating_add(1);
            assigned.insert(cluster, id);
            id
        };
        let site_process = adopt(sub);
        assert_eq!(adopt(other_sub), site_process);
        assert_ne!(adopt(cross), site_process);
        let isolated_a = adopt(origin_a);
        let isolated_b = adopt(origin_b);
        assert_ne!(isolated_a, site_process);
        assert_ne!(isolated_a, isolated_b);
        Ok(())
    }

    #[test]
    fn opaque_urls_do_not_share_a_site_process() -> Result<(), Box<dyn std::error::Error>> {
        let first = key("data:text/html,one", IsolationMode::Site)?;
        let second = key("data:text/html,one", IsolationMode::Site)?;
        assert_ne!(first, second);
        assert!(first.lock_site().is_ok());
        Ok(())
    }
}
