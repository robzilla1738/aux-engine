//! Optional, off-by-default URL reputation checking and RFC 9458 Oblivious HTTP
//! (OHTTP) hook types. Neither feature phones home by default: reputation checks
//! are synchronous embedder callbacks, and OHTTP is only used when an embedder
//! explicitly configures a gateway for a request context.
//!
//! Spec: RFC 9458 (Oblivious HTTP), SPEC.md §6 (URL reputation hook).

use std::fmt;

/// Verdict returned by a reputation delegate for a URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReputationVerdict {
    /// No objection; proceed normally.
    Allow,
    /// Embedder should present a warning interstitial but may proceed.
    Warn,
    /// Embedder must block the navigation/request.
    Block,
}

/// Embedder-implemented reputation hook (Safe-Browsing-style). Implementations
/// must be non-blocking or fast; Aux Engine calls them on the network thread
/// only when configured. The default state is `None` — fully off.
pub trait UrlReputationDelegate: core::fmt::Debug + Send + Sync {
    /// Evaluates a fully serialized URL. The implementation receives no cookies,
    /// credentials, or partition state — only the URL string.
    fn check_url(&self, url: &str) -> ReputationVerdict;
}

/// Decision helper combining verdict with embedder policy.
#[must_use]
pub const fn verdict_blocks(verdict: ReputationVerdict) -> bool {
    matches!(verdict, ReputationVerdict::Block)
}

/// An RFC 9458 Oblivious HTTP gateway configuration.
///
/// The gateway configuration contains the gateway's HPKE public key material
/// encoded as an `application/ohttp-keys` payload. Aux Engine does not implement
/// HPKE itself in Tier 0; the encapsulation is delegated to a configured
/// [`OhttpBackend`] so embedders can plug audited HPKE implementations without
/// expanding the unsafe or dependency surface of the core.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OhttpGatewayConfig {
    /// Gateway URI, e.g. `https://gateway.example/oblivious`.
    pub gateway_uri: String,
    /// Relay URI used to reach the gateway, e.g. `https://relay.example/`.
    pub relay_uri: String,
    /// Raw `application/ohttp-keys` payload.
    pub key_config: Vec<u8>,
}

/// Errors from OHTTP key configuration parsing or encapsulation backends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OhttpError {
    /// Key configuration malformed.
    MalformedKeyConfig(String),
    /// Backend encapsulation/decapsulation failure.
    Backend(String),
    /// No backend configured while OHTTP was requested.
    NoBackend,
}

impl fmt::Display for OhttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MalformedKeyConfig(msg) => write!(f, "malformed OHTTP key config: {msg}"),
            Self::Backend(msg) => write!(f, "OHTTP backend error: {msg}"),
            Self::NoBackend => f.write_str("OHTTP requested but no HPKE backend configured"),
        }
    }
}
impl std::error::Error for OhttpError {}

/// One parsed OHTTP key configuration entry (RFC 9458 §3.1 Key Configuration).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OhttpKeyConfig {
    /// Key identifier byte.
    pub key_id: u8,
    /// HPKE KEM identifier.
    pub kem_id: u16,
    /// HPKE public key bytes.
    pub public_key: Vec<u8>,
    /// Supported (KDF, AEAD) algorithm pairs.
    pub cipher_suites: Vec<(u16, u16)>,
}

/// Parses an `application/ohttp-keys` payload.
///
/// Wire format per RFC 9458 §3.1: repeated key configurations of
/// `key_id (1) ‖ kem_id (2) ‖ len (2) ‖ public key ‖ len (2) ‖ cipher suites…`,
/// each cipher suite being `kdf_id (2) ‖ aead_id (2)`.
///
/// # Errors
/// Returns [`OhttpError::MalformedKeyConfig`] for truncation or empty suites.
pub fn parse_ohttp_keys(payload: &[u8]) -> Result<Vec<OhttpKeyConfig>, OhttpError> {
    fn err() -> OhttpError {
        OhttpError::MalformedKeyConfig("truncated key configuration".to_owned())
    }
    let mut configs = Vec::new();
    let mut pos = 0usize;
    while pos < payload.len() {
        let key_id = *payload.get(pos).ok_or_else(err)?;
        let kem = payload.get(pos + 1..pos + 3).ok_or_else(err)?;
        let kem_id = u16::from_be_bytes([kem[0], kem[1]]);
        let len_bytes = payload.get(pos + 3..pos + 5).ok_or_else(err)?;
        let key_len = usize::from(u16::from_be_bytes([len_bytes[0], len_bytes[1]]));
        let key_start = pos + 5;
        let key_end = key_start.checked_add(key_len).ok_or_else(err)?;
        let public_key = payload.get(key_start..key_end).ok_or_else(err)?.to_vec();
        let suites_len_bytes = payload.get(key_end..key_end + 2).ok_or_else(err)?;
        let suites_len = usize::from(u16::from_be_bytes([
            suites_len_bytes[0],
            suites_len_bytes[1],
        ]));
        if suites_len == 0 || suites_len % 4 != 0 {
            return Err(OhttpError::MalformedKeyConfig(
                "cipher suite list must be non-empty and a multiple of 4 bytes".to_owned(),
            ));
        }
        let suites_start = key_end + 2;
        let suites_end = suites_start.checked_add(suites_len).ok_or_else(err)?;
        let suites = payload.get(suites_start..suites_end).ok_or_else(err)?;
        let cipher_suites = suites
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| {
                (
                    u16::from_be_bytes([c[0], c[1]]),
                    u16::from_be_bytes([c[2], c[3]]),
                )
            })
            .collect();
        configs.push(OhttpKeyConfig {
            key_id,
            kem_id,
            public_key,
            cipher_suites,
        });
        pos = suites_end;
    }
    if configs.is_empty() {
        return Err(OhttpError::MalformedKeyConfig(
            "no key configurations present".to_owned(),
        ));
    }
    Ok(configs)
}

/// HPKE backend plug for OHTTP encapsulation. Embedders provide audited
/// implementations; the core never silently selects a backend.
pub trait OhttpBackend: core::fmt::Debug + Send + Sync {
    /// Encapsulates a plaintext HTTP request per RFC 9458 §4. Returns the
    /// binary HTTP message to POST to the gateway via the relay.
    ///
    /// # Errors
    /// Implementation-defined backend errors.
    fn encapsulate(
        &self,
        config: &OhttpKeyConfig,
        target_uri: &str,
        request: &[u8],
    ) -> Result<Vec<u8>, OhttpError>;
    /// Decapsulates a gateway response using context from a prior encapsulate.
    ///
    /// # Errors
    /// Implementation-defined backend errors.
    fn decapsulate(
        &self,
        config: &OhttpKeyConfig,
        encapsulated_response: &[u8],
    ) -> Result<Vec<u8>, OhttpError>;
}

/// Resolved network-policy inputs for one fetch: reputation verdict plus
/// optional OHTTP routing decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OhttpRouting {
    /// Fetch directly (default).
    Direct,
    /// Fetch through configured OHTTP relay+gateway.
    Oblivious,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rfc_key_config_shape() -> Result<(), OhttpError> {
        // key_id=0x01, kem=DHKEM(X25519,HKDF-SHA256)=0x0020, 32-byte key, one suite.
        let mut payload = vec![0x01, 0x00, 0x20, 0x00, 0x20];
        payload.extend([0xAA; 32]);
        payload.extend_from_slice(&[0x00, 0x04]); // suites length 4
        payload.extend_from_slice(&[0x00, 0x01, 0x00, 0x01]); // HKDF-SHA256/AES-128-GCM
        let configs = parse_ohttp_keys(&payload)?;
        assert_eq!(configs.len(), 1);
        assert_eq!(
            configs
                .first()
                .map(|c| (c.key_id, c.kem_id, c.cipher_suites.len())),
            Some((1, 0x20, 1))
        );
        Ok(())
    }

    #[test]
    fn rejects_malformed_configs() {
        assert!(parse_ohttp_keys(&[]).is_err());
        assert!(parse_ohttp_keys(&[0x01]).is_err());
    }
}
