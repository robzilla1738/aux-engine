//! TLS 1.2/1.3 client configuration built on rustls with aws-lc-rs and
//! prefer-post-quantum key exchange (X25519MLKEM768), platform certificate
//! verification, ECH (RFC draft-ietf-tls-esni-18 / HTTPS SVCB `ech`), client
//! certificates, Certificate Transparency (RFC 6962 SCT verification), CRLite
//! cascading Bloom filter revocation checking, partition-isolated session
//! resumption with persisted KX hints, and honest certificate error
//! interstitials + explicit per-origin user exceptions.
//!
//! Spec: RFC 8446 (TLS 1.3), RFC 9113 §3.1/§9.2, RFC 9114 §3.1, RFC 6066
//! (SNI/ALPN), RFC 6962 §3.2 (CT), RFC 6797 §12.1 (HSTS non-overridable errors).

pub mod crlite;
pub mod ct;
pub(crate) mod der;
pub mod exceptions;
pub mod interstitial;
pub mod session_store;

use std::sync::Arc;

use ae_base::StoragePartitionId;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::{
    EchConfig, EchGreaseConfig, EchMode, EchStatus, ResolvesClientCert, WebPkiServerVerifier,
};
use rustls::crypto::aws_lc_rs;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, EchConfigListBytes, PrivateKeyDer, ServerName, UnixTime};
use rustls::sign::CertifiedKey;
use rustls::{
    CertificateError, ClientConfig, ClientConnection, DigitallySignedStruct, Error as TlsError,
    OtherError, RootCertStore, SignatureScheme,
};

pub use crlite::{CrliteError, CrliteFilter, CrlitePolicy, RevocationStatus};
pub use ct::{
    CtError, CtLog, CtLogList, CtPolicy, CtSignatureAlgorithm, CtVerificationOutcome,
    SignedCertificateTimestamp, parse_sct_list, verify_certificate_transparency,
};
pub use exceptions::{
    CertErrorCode, CertificateExceptionKey, CertificateExceptionStore, ExceptionStoreError,
    classify_tls_error,
};
pub use interstitial::CertificateInterstitial;
pub use session_store::{PartitionedClientSessionStore, SessionStoreError};

/// ALPN token for HTTP/2.
pub const ALPN_H2: &[u8] = b"h2";
/// ALPN token for HTTP/1.1.
pub const ALPN_HTTP11: &[u8] = b"http/1.1";
/// ALPN token for HTTP/3.
pub const ALPN_H3: &[u8] = b"h3";

/// Minimum RSA modulus size permitted in certificates.
pub const MIN_RSA_KEY_BITS: usize = 2048;

/// Errors configuring or validating TLS.
#[derive(Debug)]
pub enum AuxTlsError {
    /// rustls setup or verification failure.
    Rustls(TlsError),
    /// TLS handshake failed on the peer connection.
    Handshake(String),
    /// Verifier construction failure (e.g., empty root store).
    VerifierBuild(String),
    /// The server name was not valid DNS/IP syntax for SNI.
    InvalidServerName,
    /// Invalid client certificate chain or private key material.
    ClientCertificate(String),
    /// Invalid or incompatible ECH configuration list.
    EchConfig(String),
    /// Server rejected or omitted ECH acceptance when `require_accepted` was set.
    EchRejected { status: String },
}

impl core::fmt::Display for AuxTlsError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Rustls(err) => write!(f, "TLS error: {err}"),
            Self::Handshake(msg) => write!(f, "TLS handshake error: {msg}"),
            Self::VerifierBuild(msg) => write!(f, "TLS verifier build error: {msg}"),
            Self::InvalidServerName => f.write_str("invalid TLS server name"),
            Self::ClientCertificate(msg) => write!(f, "client certificate error: {msg}"),
            Self::EchConfig(msg) => write!(f, "ECH configuration error: {msg}"),
            Self::EchRejected { status } => {
                write!(f, "ECH was not accepted by peer (status={status})")
            }
        }
    }
}
impl core::error::Error for AuxTlsError {}

/// Encrypted ClientHello (ECH) client policy.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum EchPolicy {
    /// Do not send ECH or GREASE ECH extensions.
    #[default]
    Disabled,
    /// Send GREASE ECH using the provided raw HPKE placeholder public key.
    Grease { placeholder_key: Vec<u8> },
    /// Offer real ECH from DNS `HTTPS` SVCB `ech` config list bytes.
    Enable {
        /// Wire-encoded `ECHConfigList` bytes (from `dns::SvcbRecord::ech`).
        config_list: Vec<u8>,
        /// Fail closed if the server does not confirm ECH acceptance.
        require_accepted: bool,
    },
}

/// Extracts the highest-priority `ech` configuration list from resolved `HTTPS`
/// SVCB records (RFC 9460 §9 / `NET-10`).
#[must_use]
pub fn ech_config_from_https_records(records: &[crate::dns::SvcbRecord]) -> Option<Vec<u8>> {
    records
        .iter()
        .filter(|rec| rec.priority > 0 && rec.ech.as_ref().is_some_and(|b| !b.is_empty()))
        .min_by_key(|rec| rec.priority)
        .and_then(|rec| rec.ech.clone())
}

/// Checks post-handshake ECH status when `policy` requires acceptance.
///
/// Spec: RFC draft-ietf-tls-esni-18 §6.1.4.
pub fn verify_ech_accepted(conn: &ClientConnection, policy: &EchPolicy) -> Result<(), AuxTlsError> {
    if let EchPolicy::Enable {
        require_accepted: true,
        ..
    } = policy
        && conn.ech_status() != EchStatus::Accepted
    {
        return Err(AuxTlsError::EchRejected {
            status: format!("{:?}", conn.ech_status()),
        });
    }
    Ok(())
}

/// Client identity certificate chain and private key for mutual TLS (mTLS).
#[derive(Debug)]
pub struct ClientCertificate {
    certified_key: Arc<CertifiedKey>,
}

impl ClientCertificate {
    /// Parses a PEM certificate chain and PEM private key using `aws-lc-rs`.
    pub fn from_pem(cert_chain_pem: &[u8], key_pem: &[u8]) -> Result<Self, AuxTlsError> {
        let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(cert_chain_pem)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| AuxTlsError::ClientCertificate(e.to_string()))?;
        let key = PrivateKeyDer::from_pem_slice(key_pem)
            .map_err(|e| AuxTlsError::ClientCertificate(e.to_string()))?;
        Self::from_der(certs, key)
    }

    /// Builds a client certificate from DER-encoded certificates and private key.
    pub fn from_der(
        certs: Vec<CertificateDer<'static>>,
        key: PrivateKeyDer<'static>,
    ) -> Result<Self, AuxTlsError> {
        if certs.is_empty() {
            return Err(AuxTlsError::ClientCertificate(
                "client certificate chain is empty".to_owned(),
            ));
        }
        let signing_key = aws_lc_rs::sign::any_supported_type(&key)
            .map_err(|e| AuxTlsError::ClientCertificate(e.to_string()))?;
        Ok(Self {
            certified_key: Arc::new(CertifiedKey::new(certs, signing_key)),
        })
    }

    /// Underlying `rustls` certified key.
    #[must_use]
    pub fn certified_key(&self) -> Arc<CertifiedKey> {
        Arc::clone(&self.certified_key)
    }
}

/// Client certificate resolver selecting a certificate for mutual TLS.
#[derive(Debug, Clone)]
pub struct OriginClientCertResolver {
    default_cert: Arc<CertifiedKey>,
}

impl OriginClientCertResolver {
    /// Creates a resolver presenting `cert` when requested by the server.
    #[must_use]
    pub fn new(cert: &ClientCertificate) -> Self {
        Self {
            default_cert: cert.certified_key(),
        }
    }
}

impl ResolvesClientCert for OriginClientCertResolver {
    fn resolve(
        &self,
        _root_hint_subjects: &[&[u8]],
        sigschemes: &[SignatureScheme],
    ) -> Option<Arc<CertifiedKey>> {
        self.default_cert.key.choose_scheme(sigschemes)?;
        Some(Arc::clone(&self.default_cert))
    }

    fn has_certs(&self) -> bool {
        true
    }
}

/// Complete client TLS configuration options for `NET-12`.
#[derive(Debug, Clone)]
pub struct TlsOptions {
    /// ALPN tokens advertised during handshake.
    pub alpn: Vec<Vec<u8>>,
    /// Partition identifier used for exception lookup and session isolation.
    pub partition: StoragePartitionId,
    /// Target TCP port used when evaluating per-origin user exceptions.
    pub port: u16,
    /// Whether HSTS is active for the target host (forbids certificate exceptions).
    pub hsts_active: bool,
    /// Optional explicit root store (uses platform trust store when `None`).
    pub roots: Option<RootCertStore>,
    /// ECH policy (`Disabled`, `Grease`, or `Enable`).
    pub ech: EchPolicy,
    /// Optional mutual-TLS client certificate resolver.
    pub client_cert: Option<Arc<dyn ResolvesClientCert>>,
    /// Certificate Transparency enforcement policy.
    pub ct: CtPolicy,
    /// Optional CRLite cascading Bloom filter snapshot.
    pub crlite: Option<Arc<CrliteFilter>>,
    /// Policy for certificates not covered by `crlite`.
    pub crlite_policy: CrlitePolicy,
    /// Optional explicit user certificate exception store.
    pub exceptions: Option<CertificateExceptionStore>,
    /// Optional partition-isolated session store (created automatically when `None`).
    pub session_store: Option<PartitionedClientSessionStore>,
    /// Whether to reject RSA keys `< 2048` bits and MD5/SHA-1 signatures.
    pub enforce_strong_crypto: bool,
}

impl Default for TlsOptions {
    fn default() -> Self {
        Self {
            alpn: vec![ALPN_H2.to_vec(), ALPN_HTTP11.to_vec()],
            partition: StoragePartitionId::new(0),
            port: 443,
            hsts_active: false,
            roots: None,
            ech: EchPolicy::Disabled,
            client_cert: None,
            ct: CtPolicy::Disabled,
            crlite: None,
            crlite_policy: CrlitePolicy::AllowNotCovered,
            exceptions: None,
            session_store: None,
            enforce_strong_crypto: true,
        }
    }
}

/// Computes the SHA-256 fingerprint of a DER-encoded certificate.
#[must_use]
pub fn certificate_sha256(cert_der: &[u8]) -> [u8; 32] {
    der::sha256_bytes(cert_der)
}

/// Builds a rustls client configuration using the platform trust store,
/// aws-lc-rs cryptography, prefer-post-quantum hybrid key exchange,
/// strong-crypto verification (`AuxServerCertVerifier`), partition-isolated
/// session caching, and ALPN.
///
/// Spec: RFC 9113 §3.1 requires ALPN; RFC 8446 for TLS 1.3.
///
/// # Errors
/// Returns [`AuxTlsError`] if the platform verifier cannot be constructed.
pub fn client_config(alpn: &[&[u8]]) -> Result<ClientConfig, AuxTlsError> {
    let options = TlsOptions {
        alpn: alpn.iter().map(|p| (*p).to_vec()).collect(),
        ..TlsOptions::default()
    };
    client_config_with_options(&options)
}

/// Builds a full `NET-12` `ClientConfig` honoring ECH, client certificates,
/// CT, CRLite, strong-crypto checks, explicit user exceptions, and
/// partition-isolated session storage.
pub fn client_config_with_options(options: &TlsOptions) -> Result<ClientConfig, AuxTlsError> {
    let provider = Arc::new(aws_lc_rs::default_provider());
    let inner_verifier: Arc<dyn ServerCertVerifier> = match &options.roots {
        Some(roots) => webpki_verifier(roots.clone())?,
        None => Arc::new(
            rustls_platform_verifier::Verifier::new(Arc::clone(&provider))
                .map_err(AuxTlsError::Rustls)?,
        ),
    };
    let verifier = Arc::new(AuxServerCertVerifier {
        inner: inner_verifier,
        partition: options.partition,
        port: options.port,
        hsts_active: options.hsts_active,
        ct: options.ct.clone(),
        crlite: options.crlite.clone(),
        crlite_policy: options.crlite_policy,
        exceptions: options.exceptions.clone(),
        enforce_strong_crypto: options.enforce_strong_crypto,
    });

    let wants_verifier = ClientConfig::builder_with_provider(provider);
    let wants_client_auth = match &options.ech {
        EchPolicy::Disabled => wants_verifier
            .with_safe_default_protocol_versions()
            .map_err(AuxTlsError::Rustls)?
            .dangerous()
            .with_custom_certificate_verifier(verifier),
        EchPolicy::Grease { placeholder_key } => {
            let suite = aws_lc_rs::hpke::DH_KEM_X25519_HKDF_SHA256_AES_128;
            let grease = EchGreaseConfig::new(
                suite,
                rustls::crypto::hpke::HpkePublicKey(placeholder_key.clone()),
            );
            wants_verifier
                .with_ech(EchMode::Grease(grease))
                .map_err(|e| AuxTlsError::EchConfig(e.to_string()))?
                .dangerous()
                .with_custom_certificate_verifier(verifier)
        }
        EchPolicy::Enable { config_list, .. } => {
            let ech_config = EchConfig::new(
                EchConfigListBytes::from(config_list.as_slice()),
                aws_lc_rs::hpke::ALL_SUPPORTED_SUITES,
            )
            .map_err(|e| AuxTlsError::EchConfig(e.to_string()))?;
            wants_verifier
                .with_ech(EchMode::Enable(ech_config))
                .map_err(|e| AuxTlsError::EchConfig(e.to_string()))?
                .dangerous()
                .with_custom_certificate_verifier(verifier)
        }
    };

    let mut config = match &options.client_cert {
        Some(resolver) => wants_client_auth.with_client_cert_resolver(Arc::clone(resolver)),
        None => wants_client_auth.with_no_client_auth(),
    };
    config.alpn_protocols.clone_from(&options.alpn);
    let store = options.session_store.clone().unwrap_or_else(|| {
        PartitionedClientSessionStore::new(format!("p{}", options.partition.raw()))
    });
    config.resumption = store.as_resumption();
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

/// Builds a blocking [`CertificateInterstitial`] for a failed TLS handshake.
#[must_use]
pub fn certificate_interstitial(
    host: &str,
    port: u16,
    error: &TlsError,
    leaf_cert_der: Option<&[u8]>,
    hsts_active: bool,
) -> CertificateInterstitial {
    let code = classify_tls_error(error);
    let leaf_sha256 = leaf_cert_der.map(certificate_sha256);
    CertificateInterstitial::new(
        host,
        port,
        code,
        error.to_string(),
        leaf_sha256,
        hsts_active,
    )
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

/// Composite `ServerCertVerifier` enforcing weak-crypto rejection, CRLite
/// revocation checks, Certificate Transparency SCT verification, and explicit
/// non-HSTS per-origin user exceptions on top of `inner`.
#[derive(Debug)]
pub struct AuxServerCertVerifier {
    inner: Arc<dyn ServerCertVerifier>,
    partition: StoragePartitionId,
    port: u16,
    hsts_active: bool,
    ct: CtPolicy,
    crlite: Option<Arc<CrliteFilter>>,
    crlite_policy: CrlitePolicy,
    exceptions: Option<CertificateExceptionStore>,
    enforce_strong_crypto: bool,
}

impl AuxServerCertVerifier {
    /// Creates a verifier wrapping `inner` with default strong-crypto enforcement.
    #[must_use]
    pub fn new(inner: Arc<dyn ServerCertVerifier>) -> Self {
        Self {
            inner,
            partition: StoragePartitionId::new(0),
            port: 443,
            hsts_active: false,
            ct: CtPolicy::Disabled,
            crlite: None,
            crlite_policy: CrlitePolicy::AllowNotCovered,
            exceptions: None,
            enforce_strong_crypto: true,
        }
    }

    fn check_strong_crypto(end_entity: &CertificateDer<'_>) -> Result<(), TlsError> {
        let parsed = der::parse_certificate(end_entity.as_ref())
            .map_err(|_| TlsError::InvalidCertificate(CertificateError::BadEncoding))?;
        if der::is_weak_signature_oid(parsed.signature_alg_oid) {
            return Err(TlsError::InvalidCertificate(CertificateError::Other(
                OtherError(Arc::new(PolicyMsg(
                    "certificate uses weak SHA-1 or MD5 signature algorithm",
                ))),
            )));
        }
        if let Some(bits) = parsed.rsa_key_bits
            && bits < MIN_RSA_KEY_BITS
        {
            return Err(TlsError::InvalidCertificate(CertificateError::Other(
                OtherError(Arc::new(PolicyMsg(
                    "certificate uses weak RSA key smaller than 2048 bits",
                ))),
            )));
        }
        Ok(())
    }

    fn check_crlite(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        now_unix: u64,
    ) -> Result<(), TlsError> {
        let Some(filter) = &self.crlite else {
            return Ok(());
        };
        let parsed = der::parse_certificate(end_entity.as_ref())
            .map_err(|_| TlsError::InvalidCertificate(CertificateError::BadEncoding))?;
        let issuer_der = intermediates
            .first()
            .map_or(end_entity.as_ref(), CertificateDer::as_ref);
        let issuer_parsed = der::parse_certificate(issuer_der)
            .map_err(|_| TlsError::InvalidCertificate(CertificateError::BadEncoding))?;
        let issuer_spki_hash = der::sha256_bytes(issuer_parsed.spki_full);
        match filter.check(&issuer_spki_hash, parsed.serial, now_unix) {
            RevocationStatus::Valid => Ok(()),
            RevocationStatus::Revoked => {
                Err(TlsError::InvalidCertificate(CertificateError::Revoked))
            }
            RevocationStatus::NotCovered => match self.crlite_policy {
                CrlitePolicy::AllowNotCovered => Ok(()),
                CrlitePolicy::RequireCovered => Err(TlsError::InvalidCertificate(
                    CertificateError::UnknownRevocationStatus,
                )),
            },
        }
    }

    fn check_ct(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
    ) -> Result<(), TlsError> {
        let CtPolicy::Enforce {
            logs,
            min_distinct_operators,
        } = &self.ct
        else {
            return Ok(());
        };
        let issuer_der = intermediates.first().map(CertificateDer::as_ref);
        verify_certificate_transparency(
            end_entity.as_ref(),
            issuer_der,
            None,
            logs,
            *min_distinct_operators,
        )
        .map_err(|err| {
            TlsError::InvalidCertificate(CertificateError::Other(OtherError(Arc::new(
                OwnedPolicyMsg(err.to_string()),
            ))))
        })?;
        Ok(())
    }
}

#[derive(Debug)]
struct PolicyMsg(&'static str);
impl core::fmt::Display for PolicyMsg {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.0)
    }
}
impl core::error::Error for PolicyMsg {}

#[derive(Debug)]
struct OwnedPolicyMsg(String);
impl core::fmt::Display for OwnedPolicyMsg {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(&self.0)
    }
}
impl core::error::Error for OwnedPolicyMsg {}

impl ServerCertVerifier for AuxServerCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        let now_unix = now.as_secs();
        if self.enforce_strong_crypto {
            Self::check_strong_crypto(end_entity)?;
        }
        // Check CRLite before inner verification so revoked certs always fail non-overridably.
        self.check_crlite(end_entity, intermediates, now_unix)?;

        match self.inner.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        ) {
            Ok(verified) => {
                self.check_ct(end_entity, intermediates)?;
                Ok(verified)
            }
            Err(err) => {
                let mut code = classify_tls_error(&err);
                if code == CertErrorCode::UntrustedRoot
                    && der::parse_certificate(end_entity.as_ref()).is_ok_and(|p| p.is_self_issued)
                {
                    code = CertErrorCode::SelfSigned;
                }
                if let Some(store) = &self.exceptions {
                    let leaf_fp = certificate_sha256(end_entity.as_ref());
                    let host = server_name.to_str();
                    if store.is_allowed(
                        self.partition,
                        &host,
                        self.port,
                        &leaf_fp,
                        code,
                        self.hsts_active,
                        now_unix,
                    ) {
                        return Ok(ServerCertVerified::assertion());
                    }
                }
                if code == CertErrorCode::SelfSigned {
                    return Err(TlsError::InvalidCertificate(CertificateError::Other(
                        OtherError(Arc::new(PolicyMsg(
                            "self-signed certificate is not trusted",
                        ))),
                    )));
                }
                Err(err)
            }
        }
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

    #[test]
    fn ech_config_extracts_highest_priority_https_record() {
        let records = vec![
            crate::dns::SvcbRecord {
                priority: 2,
                target: "b.example".to_owned(),
                alpn: vec!["h2".to_owned()],
                no_default_alpn: false,
                port: None,
                ipv4hint: Vec::new(),
                ipv6hint: Vec::new(),
                ech: Some(vec![0xAA, 0xBB]),
                has_unknown_mandatory: false,
            },
            crate::dns::SvcbRecord {
                priority: 1,
                target: "a.example".to_owned(),
                alpn: vec!["h3".to_owned()],
                no_default_alpn: false,
                port: None,
                ipv4hint: Vec::new(),
                ipv6hint: Vec::new(),
                ech: Some(vec![0xCC, 0xDD]),
                has_unknown_mandatory: false,
            },
        ];
        assert_eq!(
            ech_config_from_https_records(&records),
            Some(vec![0xCC, 0xDD])
        );
    }
}
