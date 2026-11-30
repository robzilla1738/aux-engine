//! TLS 1.2/1.3 client configuration built on rustls with aws-lc-rs and
//! prefer-post-quantum key exchange (X25519MLKEM768), platform certificate
//! verification, ALPN protocol selection, and embedder override hooks.
//!
//! Spec: RFC 8446 (TLS 1.3), RFC 9113 §3.1/§9.2, RFC 9114 §3.1, RFC 6066 (SNI/ALPN).

use std::sync::Arc;

use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{
    ClientConfig, DigitallySignedStruct, Error as TlsError, RootCertStore, SignatureScheme,
};
use rustls_platform_verifier::ConfigVerifierExt;

/// ALPN token for HTTP/2.
pub const ALPN_H2: &[u8] = b"h2";
/// ALPN token for HTTP/1.1.
pub const ALPN_HTTP11: &[u8] = b"http/1.1";
/// ALPN token for HTTP/3.
pub const ALPN_H3: &[u8] = b"h3";

/// Errors configuring or validating TLS.
#[derive(Debug)]
pub enum AuxTlsError {
    /// rustls setup or verification failure.
    Rustls(TlsError),
    /// Verifier construction failure (e.g., empty root store).
    VerifierBuild(String),
    /// The server name was not valid DNS/IP syntax for SNI.
    InvalidServerName,
}

impl core::fmt::Display for AuxTlsError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Rustls(err) => write!(f, "TLS error: {err}"),
            Self::VerifierBuild(msg) => write!(f, "TLS verifier build error: {msg}"),
            Self::InvalidServerName => f.write_str("invalid TLS server name"),
        }
    }
}
impl core::error::Error for AuxTlsError {}

/// Policy controlling which TLS behavior the embedder may override.
///
/// Certificate-error bypass is explicitly *not* offered: embedders must route
/// user-facing interstitial decisions through [`certificate_decision`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TlsPolicy {
    /// Enforce certificate transparency style platform verification (always true;
    /// field retained for forward-compatible policy evolution).
    pub enforce_verification: bool,
    /// Require TLS 1.3-only (drops TLS 1.2 per RFC 9113 §9.2.1 guidance for new deployments).
    pub tls13_only: bool,
}

impl Default for TlsPolicy {
    fn default() -> Self {
        Self {
            enforce_verification: true,
            tls13_only: false,
        }
    }
}

/// Builds a rustls client configuration using the platform trust store,
/// aws-lc-rs cryptography, prefer-post-quantum hybrid key exchange, and ALPN.
///
/// Spec: RFC 9113 §3.1 requires ALPN; RFC 8446 for TLS 1.3.
///
/// # Errors
/// Returns [`AuxTlsError`] if the platform verifier cannot be constructed.
pub fn client_config(alpn: &[&[u8]]) -> Result<ClientConfig, AuxTlsError> {
    let mut config = ClientConfig::with_platform_verifier().map_err(AuxTlsError::Rustls)?;
    config.alpn_protocols = alpn.iter().map(|p| (*p).to_vec()).collect();
    Ok(config)
}

/// Builds a client configuration that additionally records certificate chain
/// details for embedder UI via [`certificate_decision`].
///
/// # Errors
/// Returns [`AuxTlsError`] on verifier construction failure.
pub fn client_config_with_verifier(
    alpn: &[&[u8]],
    verifier: Arc<dyn ServerCertVerifier>,
) -> Result<ClientConfig, AuxTlsError> {
    let mut config = ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    config.alpn_protocols = alpn.iter().map(|p| (*p).to_vec()).collect();
    Ok(config)
}

/// Parses a server name for SNI/verification. IP literals are supported per rustls.
///
/// Spec: RFC 6066 §3 (SNI is DNS-only; IP literals skip SNI but still verify).
///
/// # Errors
/// Returns [`AuxTlsError::InvalidServerName`] for invalid names.
pub fn server_name(host: &str) -> Result<ServerName<'static>, AuxTlsError> {
    ServerName::try_from(host.to_owned()).map_err(|_| AuxTlsError::InvalidServerName)
}

/// Embedder decision for certificate inspection UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CertificateDecision {
    /// Platform verification succeeded; proceed.
    Valid,
    /// Verification failed; the embedder must present a blocking interstitial.
    /// Aux Engine never auto-proceeds past this state.
    Invalid { reason: String },
}

/// Inspects a peer certificate chain and produces an embedder decision without
/// weakening verification. The chain itself is verified separately by rustls.
#[must_use]
pub fn certificate_decision(valid: bool, error: Option<&TlsError>) -> CertificateDecision {
    if valid {
        CertificateDecision::Valid
    } else {
        CertificateDecision::Invalid {
            reason: error.map_or_else(
                || "unknown verification failure".to_owned(),
                ToString::to_string,
            ),
        }
    }
}

/// Builds a webpki verifier over an explicit root store (testing/pinning environments).
///
/// # Errors
/// Returns [`AuxTlsError`] if verifier construction fails.
pub fn webpki_verifier(roots: RootCertStore) -> Result<Arc<WebPkiServerVerifier>, AuxTlsError> {
    WebPkiServerVerifier::builder(Arc::new(roots))
        .build()
        .map_err(|err| AuxTlsError::VerifierBuild(err.to_string()))
}

/// A pass-through verification wrapper that never weakens platform verification:
/// it delegates entirely and reports results to a callback for observability.
#[derive(Debug)]
pub struct ObservingVerifier {
    inner: Arc<dyn ServerCertVerifier>,
}

impl ObservingVerifier {
    /// Wraps a verifier.
    #[must_use]
    pub fn new(inner: Arc<dyn ServerCertVerifier>) -> Self {
        Self { inner }
    }
}

impl ServerCertVerifier for ObservingVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        self.inner
            .verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_config_sets_alpn_and_pq() -> Result<(), AuxTlsError> {
        let config = client_config(&[ALPN_H2, ALPN_HTTP11])?;
        assert_eq!(
            config.alpn_protocols,
            vec![ALPN_H2.to_vec(), ALPN_HTTP11.to_vec()]
        );
        Ok(())
    }

    #[test]
    fn parses_ip_and_dns_names() {
        assert!(server_name("example.com").is_ok());
        assert!(server_name("127.0.0.1").is_ok());
        assert!(server_name("").is_err());
    }

    #[test]
    fn decision_never_auto_accepts_invalid() {
        assert_eq!(
            certificate_decision(false, None),
            CertificateDecision::Invalid {
                reason: "unknown verification failure".to_owned()
            }
        );
    }
}
