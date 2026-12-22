//! Clean-room Certificate Transparency (CT) SCT v1 parser and verifier.
//!
//! Spec: RFC 6962 §3.2 (`SignedCertificateTimestamp` structure and signature
//! computation for `x509_entry` and `precert_entry`), RFC 9162 §4.8.

use std::collections::BTreeSet;

use aws_lc_rs::signature::{ECDSA_P256_SHA256_ASN1, RSA_PKCS1_2048_8192_SHA256, UnparsedPublicKey};

use super::der::{parse_asn1_time_unix, parse_certificate, sha256_bytes};

/// Maximum bytes accepted in an untrusted `SignedCertificateTimestampList`.
const MAX_SCT_LIST_BYTES: usize = 64 * 1024;
/// Maximum number of SCT entries parsed from a single certificate/TLS response.
const MAX_SCTS: usize = 32;
/// 180 days in seconds (Chrome CT policy threshold between 2 and 3 SCTs).
const CT_LONG_LIFETIME_SECS: u64 = 180 * 86_400;

/// Public-key algorithm of a CT log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CtSignatureAlgorithm {
    /// ECDSA P-256 with SHA-256 (RFC 6962 signature algorithm `ecdsa` = 3, hash `sha256` = 4).
    EcdsaP256Sha256,
    /// RSA PKCS#1 v1.5 with SHA-256 (RFC 6962 signature algorithm `rsa` = 1, hash `sha256` = 4).
    RsaSha256,
}

/// One trusted CT log entry.
#[derive(Debug, Clone)]
pub struct CtLog {
    /// Log identifier: SHA-256 of the log's DER `SubjectPublicKeyInfo`.
    pub log_id: [u8; 32],
    /// Operator identifier used to enforce multi-operator diversity.
    pub operator_id: String,
    /// Raw public key bytes expected by `aws_lc_rs::signature::UnparsedPublicKey`:
    /// uncompressed SEC1 point for ECDSA P-256, or DER `RSAPublicKey` for RSA.
    pub public_key_bytes: Vec<u8>,
    /// Signature algorithm used by this log.
    pub algorithm: CtSignatureAlgorithm,
    /// Optional log retirement timestamp (Unix milliseconds).
    pub retired_at_ms: Option<u64>,
}

impl CtLog {
    /// Constructs a [`CtLog`] deriving `log_id` from SHA-256 of `spki_der`.
    #[must_use]
    pub fn from_spki(
        operator_id: impl Into<String>,
        spki_der: &[u8],
        public_key_bytes: Vec<u8>,
        algorithm: CtSignatureAlgorithm,
    ) -> Self {
        Self {
            log_id: sha256_bytes(spki_der),
            operator_id: operator_id.into(),
            public_key_bytes,
            algorithm,
            retired_at_ms: None,
        }
    }
}

/// Set of trusted CT logs.
#[derive(Debug, Clone, Default)]
pub struct CtLogList {
    logs: Vec<CtLog>,
}

impl CtLogList {
    /// Creates a log list from trusted [`CtLog`] entries.
    #[must_use]
    pub fn new(logs: Vec<CtLog>) -> Self {
        Self { logs }
    }

    /// Looks up a trusted log by its 32-byte `log_id`.
    #[must_use]
    pub fn find(&self, log_id: &[u8; 32]) -> Option<&CtLog> {
        self.logs.iter().find(|log| &log.log_id == log_id)
    }

    /// Number of configured logs.
    #[must_use]
    pub fn len(&self) -> usize {
        self.logs.len()
    }

    /// True when no logs are configured.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.logs.is_empty()
    }
}

/// Certificate Transparency enforcement policy.
#[derive(Debug, Clone, Default)]
pub enum CtPolicy {
    /// CT checks are skipped (only for explicit local/testing root stores).
    #[default]
    Disabled,
    /// Requires valid SCTs from distinct operators matching the certificate lifetime.
    Enforce {
        /// Trusted log list used to verify SCT signatures.
        logs: CtLogList,
        /// Minimum number of distinct log operators required.
        min_distinct_operators: usize,
    },
}

/// One decoded RFC 6962 v1 `SignedCertificateTimestamp`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedCertificateTimestamp {
    /// SCT format version (must be `0` for v1).
    pub version: u8,
    /// 32-byte SHA-256 hash of the log's SPKI.
    pub log_id: [u8; 32],
    /// Issuance timestamp in milliseconds since Unix epoch.
    pub timestamp_ms: u64,
    /// Optional CT extensions.
    pub extensions: Vec<u8>,
    /// RFC 5246 hash algorithm byte (`4` = SHA-256).
    pub hash_algorithm: u8,
    /// RFC 5246 signature algorithm byte (`1` = RSA, `3` = ECDSA).
    pub sig_algorithm: u8,
    /// Raw signature bytes.
    pub signature: Vec<u8>,
}

/// Result of CT verification for a server certificate chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CtVerificationOutcome {
    /// Number of cryptographically valid SCTs observed.
    pub valid_scts: usize,
    /// Number of distinct operators represented among valid SCTs.
    pub distinct_operators: usize,
    /// Required SCT count derived from the certificate validity lifetime.
    pub required_scts: usize,
}

/// Failure modes reported by CT verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CtError {
    /// Certificate DER could not be parsed for CT verification.
    MalformedCertificate,
    /// `SignedCertificateTimestampList` failed structural bounds or syntax checks.
    MalformedSctList,
    /// Insufficient valid SCTs or distinct operators were presented.
    InsufficientScts {
        valid_scts: usize,
        distinct_operators: usize,
        required_scts: usize,
    },
}

impl core::fmt::Display for CtError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::MalformedCertificate => f.write_str("malformed certificate for CT check"),
            Self::MalformedSctList => f.write_str("malformed SCT list"),
            Self::InsufficientScts {
                valid_scts,
                distinct_operators,
                required_scts,
            } => write!(
                f,
                "missing valid Certificate Transparency SCTs (got {valid_scts} valid across {distinct_operators} operator(s), need {required_scts})"
            ),
        }
    }
}

impl core::error::Error for CtError {}

/// Parses an RFC 6962 `SignedCertificateTimestampList` (2-byte total length followed
/// by 2-byte length-prefixed SCT structs).
pub fn parse_sct_list(raw: &[u8]) -> Result<Vec<SignedCertificateTimestamp>, CtError> {
    if raw.len() < 2 || raw.len() > MAX_SCT_LIST_BYTES {
        return Err(CtError::MalformedSctList);
    }
    let total_len = usize::from(u16::from_be_bytes([raw[0], raw[1]]));
    if total_len + 2 != raw.len() {
        return Err(CtError::MalformedSctList);
    }
    let mut cursor = &raw[2..];
    let mut out = Vec::new();
    while !cursor.is_empty() {
        if out.len() >= MAX_SCTS || cursor.len() < 2 {
            return Err(CtError::MalformedSctList);
        }
        let sct_len = usize::from(u16::from_be_bytes([cursor[0], cursor[1]]));
        cursor = &cursor[2..];
        if cursor.len() < sct_len {
            return Err(CtError::MalformedSctList);
        }
        let sct_bytes = &cursor[..sct_len];
        cursor = &cursor[sct_len..];
        out.push(parse_single_sct(sct_bytes)?);
    }
    Ok(out)
}

fn parse_single_sct(bytes: &[u8]) -> Result<SignedCertificateTimestamp, CtError> {
    // Minimum v1 SCT: version(1) + log_id(32) + timestamp(8) + ext_len(2) + hash(1) + sig(1) + sig_len(2) = 47.
    if bytes.len() < 47 {
        return Err(CtError::MalformedSctList);
    }
    let version = bytes[0];
    let mut log_id = [0u8; 32];
    log_id.copy_from_slice(&bytes[1..33]);
    let mut ts_bytes = [0u8; 8];
    ts_bytes.copy_from_slice(&bytes[33..41]);
    let timestamp_ms = u64::from_be_bytes(ts_bytes);
    let ext_len = usize::from(u16::from_be_bytes([bytes[41], bytes[42]]));
    let ext_end = 43usize
        .checked_add(ext_len)
        .ok_or(CtError::MalformedSctList)?;
    if bytes.len() < ext_end + 4 {
        return Err(CtError::MalformedSctList);
    }
    let extensions = bytes[43..ext_end].to_vec();
    let hash_algorithm = bytes[ext_end];
    let sig_algorithm = bytes[ext_end + 1];
    let sig_len = usize::from(u16::from_be_bytes([bytes[ext_end + 2], bytes[ext_end + 3]]));
    let sig_start = ext_end + 4;
    if sig_start + sig_len != bytes.len() {
        return Err(CtError::MalformedSctList);
    }
    let signature = bytes[sig_start..].to_vec();
    Ok(SignedCertificateTimestamp {
        version,
        log_id,
        timestamp_ms,
        extensions,
        hash_algorithm,
        sig_algorithm,
        signature,
    })
}

/// Builds the RFC 6962 §3.2 `digitally-signed` payload for an SCT entry.
///
/// `entry_type`: `0` = `x509_entry` (raw end-entity DER), `1` = `precert_entry`
/// (`issuer_key_hash` + reconstructed `TBSCertificate` without SCT extension).
#[must_use]
pub fn build_sct_signed_input(
    sct: &SignedCertificateTimestamp,
    entry_type: u16,
    issuer_key_hash: Option<&[u8; 32]>,
    cert_or_tbs: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(64 + cert_or_tbs.len() + sct.extensions.len());
    out.push(sct.version);
    out.push(0); // signature_type = certificate_timestamp (0)
    out.extend_from_slice(&sct.timestamp_ms.to_be_bytes());
    out.extend_from_slice(&entry_type.to_be_bytes());
    if let Some(hash) = issuer_key_hash {
        out.extend_from_slice(hash);
    }
    // 24-bit length prefix for ASN.1Cert / TBSCertificate.
    let len = u32::try_from(cert_or_tbs.len()).unwrap_or(0);
    out.push(u8::try_from((len >> 16) & 0xFF).unwrap_or(0));
    out.push(u8::try_from((len >> 8) & 0xFF).unwrap_or(0));
    out.push(u8::try_from(len & 0xFF).unwrap_or(0));
    out.extend_from_slice(cert_or_tbs);
    out.extend_from_slice(
        &u16::try_from(sct.extensions.len())
            .unwrap_or(0)
            .to_be_bytes(),
    );
    out.extend_from_slice(&sct.extensions);
    out
}

/// Verifies an embedded or TLS-extension SCT list against `logs` and the end-entity certificate.
pub fn verify_certificate_transparency(
    end_entity_der: &[u8],
    issuer_der: Option<&[u8]>,
    tls_sct_list: Option<&[u8]>,
    logs: &CtLogList,
    min_distinct_operators: usize,
    now_unix_secs: u64,
) -> Result<CtVerificationOutcome, CtError> {
    let parsed = parse_certificate(end_entity_der).map_err(|_| CtError::MalformedCertificate)?;
    let required_scts = required_scts_for_validity(parsed.not_before_raw, parsed.not_after_raw);
    let required_ops = min_distinct_operators.max(1);
    let now_ms = now_unix_secs.saturating_mul(1000);

    let mut valid_logs = BTreeSet::new();
    let mut valid_operators = BTreeSet::new();

    // 1. Check embedded X.509v3 SCT extension (precert_entry = 1).
    if let (Some(raw_list), Some(precert_tbs), Some(issuer)) = (
        parsed.ct_sct_list,
        parsed.precert_tbs_without_sct.as_deref(),
        issuer_der,
    ) && let Ok(issuer_parsed) = parse_certificate(issuer)
        && let Ok(scts) = parse_sct_list(raw_list)
    {
        let issuer_key_hash = sha256_bytes(issuer_parsed.spki_full);
        for sct in &scts {
            if let Some(log) =
                verify_single_sct(sct, 1, Some(&issuer_key_hash), precert_tbs, logs, now_ms)
            {
                valid_logs.insert(log.log_id);
                valid_operators.insert(log.operator_id.clone());
            }
        }
    }

    // 2. Check TLS-extension SCT list (x509_entry = 0).
    if let Some(raw_list) = tls_sct_list
        && let Ok(scts) = parse_sct_list(raw_list)
    {
        for sct in &scts {
            if let Some(log) = verify_single_sct(sct, 0, None, end_entity_der, logs, now_ms) {
                valid_logs.insert(log.log_id);
                valid_operators.insert(log.operator_id.clone());
            }
        }
    }

    let valid_scts = valid_logs.len();
    let distinct_operators = valid_operators.len();
    if valid_scts < required_scts || distinct_operators < required_ops {
        return Err(CtError::InsufficientScts {
            valid_scts,
            distinct_operators,
            required_scts,
        });
    }
    Ok(CtVerificationOutcome {
        valid_scts,
        distinct_operators,
        required_scts,
    })
}

fn verify_single_sct<'a>(
    sct: &SignedCertificateTimestamp,
    entry_type: u16,
    issuer_key_hash: Option<&[u8; 32]>,
    cert_or_tbs: &[u8],
    logs: &'a CtLogList,
    now_ms: u64,
) -> Option<&'a CtLog> {
    if sct.version != 0 || sct.hash_algorithm != 4 || sct.timestamp_ms > now_ms {
        return None;
    }
    let log = logs.find(&sct.log_id)?;
    if let Some(retired_ms) = log.retired_at_ms
        && sct.timestamp_ms > retired_ms
    {
        return None;
    }
    let expected_sig_byte = match log.algorithm {
        CtSignatureAlgorithm::EcdsaP256Sha256 => 3,
        CtSignatureAlgorithm::RsaSha256 => 1,
    };
    if sct.sig_algorithm != expected_sig_byte {
        return None;
    }
    let signed_input = build_sct_signed_input(sct, entry_type, issuer_key_hash, cert_or_tbs);
    let verified = match log.algorithm {
        CtSignatureAlgorithm::EcdsaP256Sha256 => {
            UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, &log.public_key_bytes)
                .verify(&signed_input, &sct.signature)
                .is_ok()
        }
        CtSignatureAlgorithm::RsaSha256 => {
            UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, &log.public_key_bytes)
                .verify(&signed_input, &sct.signature)
                .is_ok()
        }
    };
    verified.then_some(log)
}

fn required_scts_for_validity(not_before_raw: &[u8], not_after_raw: &[u8]) -> usize {
    let Some(start) = parse_asn1_time_unix(not_before_raw) else {
        return 3;
    };
    let Some(end) = parse_asn1_time_unix(not_after_raw) else {
        return 3;
    };
    if end.saturating_sub(start) > CT_LONG_LIFETIME_SECS {
        3
    } else {
        2
    }
}
