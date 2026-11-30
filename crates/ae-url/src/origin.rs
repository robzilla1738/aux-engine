//! Origin representation and same-origin / same-site comparisons.
//!
//! Spec: WHATWG URL §4.5 (Origin) & WHATWG HTML §7.5 (Origin).

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};

use ae_base::SiteKey;

use crate::Host;

static NEXT_OPAQUE_ORIGIN_ID: AtomicU64 = AtomicU64::new(1);

/// A web security origin: either a unique opaque origin or a `(scheme, host, port)` tuple.
///
/// Spec: WHATWG HTML §7.5 (Origin).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Origin {
    /// A globally unique opaque origin (serializes to `"null"`).
    Opaque(u64),
    /// A tuple origin `(scheme, host, port)`.
    Tuple {
        /// Lowercase ASCII scheme (`"http"`, `"https"`, `"ws"`, `"wss"`, `"ftp"`).
        scheme: String,
        /// Parsed host.
        host: Host,
        /// Optional non-default port (`None` when port equals the scheme's default port).
        port: Option<u16>,
    },
}

impl Origin {
    /// Allocates a fresh unique opaque origin.
    ///
    /// Two calls to `Origin::new_opaque()` always return unequal origins.
    #[must_use]
    pub fn new_opaque() -> Self {
        Self::Opaque(NEXT_OPAQUE_ORIGIN_ID.fetch_add(1, Ordering::Relaxed))
    }

    /// Creates a tuple origin with normalized default port handling.
    #[must_use]
    pub fn new_tuple(scheme: &str, host: Host, port: Option<u16>) -> Self {
        let scheme_lower = scheme.to_ascii_lowercase();
        let default = crate::parser::default_port(&scheme_lower);
        let normalized_port = if port == default { None } else { port };
        Self::Tuple {
            scheme: scheme_lower,
            host,
            port: normalized_port,
        }
    }

    /// Returns `true` if this is an opaque origin.
    #[must_use]
    pub const fn is_opaque(&self) -> bool {
        matches!(self, Self::Opaque(_))
    }

    /// Serializes the origin per WHATWG HTML §7.5 (`serialization of an origin`).
    ///
    /// Spec: WHATWG HTML §7.5.
    #[must_use]
    pub fn serialize(&self) -> String {
        match self {
            Self::Opaque(_) => "null".to_owned(),
            Self::Tuple { scheme, host, port } => match port {
                Some(p) => format!("{scheme}://{}:{p}", host.serialize()),
                None => format!("{scheme}://{}", host.serialize()),
            },
        }
    }

    /// Returns `true` if `self` and `other` are same-origin.
    ///
    /// Spec: WHATWG HTML §7.5 (same origin).
    #[must_use]
    pub fn is_same_origin(&self, other: &Self) -> bool {
        self == other
    }

    /// Returns `true` if `self` and `other` are schemefully same-site.
    ///
    /// Spec: WHATWG HTML §7.5 (schemefully same site).
    #[must_use]
    pub fn is_same_site(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Opaque(a), Self::Opaque(b)) => a == b,
            (
                Self::Tuple {
                    scheme: sa,
                    host: ha,
                    ..
                },
                Self::Tuple {
                    scheme: sb,
                    host: hb,
                    ..
                },
            ) => sa == sb && registrable_site_host(ha) == registrable_site_host(hb),
            _ => false,
        }
    }

    /// Returns `true` if this origin is potentially trustworthy (`https`, `wss`, or loopback).
    ///
    /// Spec: W3C Secure Contexts §3.2 (Is origin potentially trustworthy?).
    #[must_use]
    pub fn is_potentially_trustworthy(&self) -> bool {
        match self {
            Self::Opaque(_) => false,
            Self::Tuple { scheme, host, .. } => {
                if matches!(scheme.as_str(), "https" | "wss") {
                    return true;
                }
                match host {
                    Host::Ipv4(bits) => (bits >> 24) == 127,
                    Host::Ipv6(pieces) => *pieces == [0, 0, 0, 0, 0, 0, 0, 1],
                    Host::Domain(d) => d == "localhost" || d.ends_with(".localhost"),
                    Host::Opaque(_) => false,
                }
            }
        }
    }

    /// Converts this origin into an `ae_base::SiteKey` (using schemeful site host).
    #[must_use]
    pub fn to_site_key(&self) -> Option<SiteKey> {
        match self {
            Self::Opaque(_) => None,
            Self::Tuple { scheme, host, .. } => {
                let site_host = registrable_site_host(host);
                SiteKey::new(scheme, &site_host).ok()
            }
        }
    }
}

impl fmt::Display for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.serialize())
    }
}

/// Computes a schemeful site host key (eTLD+1 approximation for common multi-part suffixes,
/// exact IP literal for IPv4/IPv6).
///
/// Spec: WHATWG URL §3.4 (registrable domain) & HTML §7.5 (obtain a site).
#[must_use]
pub fn registrable_site_host(host: &Host) -> String {
    match host {
        Host::Ipv4(_) | Host::Ipv6(_) | Host::Opaque(_) => host.serialize(),
        Host::Domain(domain) => {
            let trimmed = domain.trim_end_matches('.');
            let labels: Vec<&str> = trimmed.split('.').collect();
            if labels.len() <= 2 {
                return trimmed.to_owned();
            }
            let last = labels[labels.len() - 1];
            let second_last = labels[labels.len() - 2];
            // Common multi-label public suffixes (e.g. co.uk, com.au, co.jp, org.uk, gov.uk).
            let is_two_part_psl = matches!(
                (second_last, last),
                ("co" | "org" | "gov" | "ac" | "net" | "me", "uk")
                    | (
                        "com" | "net" | "org" | "edu" | "gov",
                        "au" | "br" | "cn" | "mx" | "sg"
                    )
                    | (
                        "co" | "ne" | "or" | "ac" | "go",
                        "jp" | "kr" | "nz" | "za" | "in"
                    )
            );
            let keep = if is_two_part_psl && labels.len() >= 3 {
                3
            } else {
                2
            };
            labels[labels.len() - keep..].join(".")
        }
    }
}
