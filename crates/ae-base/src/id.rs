use std::fmt;
use std::num::NonZeroU64;

/// Unique kernel-assigned identifier for a sandboxed child process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ProcessId(u64);

impl ProcessId {
    /// Creates a `ProcessId` from a raw `u64`.
    #[must_use]
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// Raw numeric identifier.
    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// Unique identifier for a browsing-context frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FrameId(u64);

impl FrameId {
    /// Creates a `FrameId` from a raw `u64`.
    #[must_use]
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// Raw numeric identifier.
    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// Lightweight storage, cookie, cache, and extension partition identifier decoupled from windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct StoragePartitionId(u64);

impl StoragePartitionId {
    /// Creates a `StoragePartitionId` from a raw `u64`.
    #[must_use]
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// Raw numeric identifier.
    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// Unforgeable kernel-minted capability token scoping a process to its granted authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CapabilityToken(u64);

impl CapabilityToken {
    /// Creates a `CapabilityToken` from a non-zero 64-bit token value.
    #[must_use]
    pub const fn new(raw: u64) -> Option<Self> {
        if raw == 0 {
            return None;
        }
        Some(Self(raw))
    }

    /// Creates a `CapabilityToken` infallibly from a [`NonZeroU64`].
    #[must_use]
    pub const fn from_non_zero(raw: NonZeroU64) -> Self {
        Self(raw.get())
    }

    /// Raw token value.
    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// Validation errors for [`SiteKey`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SiteKeyError {
    /// Scheme is empty or contains invalid characters.
    InvalidScheme,
    /// Host is empty or contains whitespace/control characters.
    InvalidHost,
}

impl fmt::Display for SiteKeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidScheme => f.write_str("invalid site scheme"),
            Self::InvalidHost => f.write_str("invalid site host"),
        }
    }
}

impl std::error::Error for SiteKeyError {}

/// Canonical site-isolation key (`scheme` + normalized `host`) for process assignment.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SiteKey {
    scheme: String,
    host: String,
}

impl SiteKey {
    /// Validates and normalizes a site key to lowercase ASCII.
    ///
    /// # Errors
    /// Returns [`SiteKeyError`] if the scheme or host fails syntactic validation.
    pub fn new(scheme: &str, host: &str) -> Result<Self, SiteKeyError> {
        let mut scheme_chars = scheme.chars();
        let Some(first) = scheme_chars.next() else {
            return Err(SiteKeyError::InvalidScheme);
        };
        if !first.is_ascii_alphabetic()
            || !scheme_chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        {
            return Err(SiteKeyError::InvalidScheme);
        }

        if host.is_empty()
            || host
                .bytes()
                .any(|b| b <= 0x20 || b >= 0x7F || matches!(b, b'/' | b'\\' | b'@' | b'?'))
        {
            return Err(SiteKeyError::InvalidHost);
        }

        Ok(Self {
            scheme: scheme.to_ascii_lowercase(),
            host: host.to_ascii_lowercase(),
        })
    }

    /// Lowercase ASCII scheme (for example `"https"`).
    #[must_use]
    pub fn scheme(&self) -> &str {
        &self.scheme
    }

    /// Normalized site host (for example `"example.com"`).
    #[must_use]
    pub fn host(&self) -> &str {
        &self.host
    }
}

impl fmt::Display for SiteKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}://{}", self.scheme, self.host)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_valid_site_keys_and_rejects_malformed() -> Result<(), SiteKeyError> {
        let site = SiteKey::new("HTTPS", "Example.COM")?;
        assert_eq!(site.scheme(), "https");
        assert_eq!(site.host(), "example.com");
        assert_eq!(site.to_string(), "https://example.com");

        assert_eq!(
            SiteKey::new("", "example.com"),
            Err(SiteKeyError::InvalidScheme)
        );
        assert_eq!(
            SiteKey::new("1http", "example.com"),
            Err(SiteKeyError::InvalidScheme)
        );
        assert_eq!(SiteKey::new("https", ""), Err(SiteKeyError::InvalidHost));
        assert_eq!(
            SiteKey::new("https", "evil.com/path"),
            Err(SiteKeyError::InvalidHost)
        );
        assert_eq!(CapabilityToken::new(0), None);
        assert!(CapabilityToken::new(42).is_some());
        Ok(())
    }
}
