//! Structured TLS certificate error classification and explicit per-origin user exceptions.
//!
//! Spec: RFC 6797 §12.1 (HSTS errors are non-overridable), Chrome/Mozilla interstitial rules
//! (revoked certificates, ECH rejection, and weak cryptography are non-overridable; explicit
//! exceptions pin exact `(partition, host, port, leaf_sha256, error_code)` and never wildcard).

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use ae_base::StoragePartitionId;
use rustls::{CertificateError, Error as TlsError, OtherError};

use super::der::sha256_bytes;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Typed wrapper carried inside `CertificateError::Other` so classification never
/// relies on substring matching arbitrary error strings.
#[derive(Debug)]
struct TypedCertError {
    code: CertErrorCode,
    message: String,
}

impl core::fmt::Display for TypedCertError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(&self.message)
    }
}

impl core::error::Error for TypedCertError {}

pub(crate) fn typed_tls_error(code: CertErrorCode, message: impl Into<String>) -> TlsError {
    TlsError::InvalidCertificate(CertificateError::Other(OtherError(Arc::new(
        TypedCertError {
            code,
            message: message.into(),
        },
    ))))
}

const EXCEPTIONS_MAGIC: &[u8; 8] = b"AETLSXC\x01";
const MAX_EXCEPTIONS: usize = 1024;

/// Canonical certificate/TLS verification error categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CertErrorCode {
    Expired,
    NotYetValid,
    WrongHost,
    SelfSigned,
    UntrustedRoot,
    Revoked,
    MissingSct,
    WeakKeyOrSignature,
    EchRejected,
    Other,
}

impl CertErrorCode {
    /// Stable wire/display identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Expired => "ERR_CERT_DATE_EXPIRED",
            Self::NotYetValid => "ERR_CERT_DATE_NOT_YET_VALID",
            Self::WrongHost => "ERR_CERT_COMMON_NAME_INVALID",
            Self::SelfSigned => "ERR_CERT_AUTHORITY_INVALID_SELF_SIGNED",
            Self::UntrustedRoot => "ERR_CERT_AUTHORITY_INVALID",
            Self::Revoked => "ERR_CERT_REVOKED",
            Self::MissingSct => "ERR_CERTIFICATE_TRANSPARENCY_REQUIRED",
            Self::WeakKeyOrSignature => "ERR_CERT_WEAK_KEY_OR_SIGNATURE",
            Self::EchRejected => "ERR_ECH_NOT_NEGOTIATED",
            Self::Other => "ERR_CERT_INVALID",
        }
    }

    /// True when an explicit user exception may bypass this error on a non-HSTS origin.
    #[must_use]
    pub const fn is_overridable(self) -> bool {
        matches!(
            self,
            Self::Expired
                | Self::NotYetValid
                | Self::WrongHost
                | Self::SelfSigned
                | Self::UntrustedRoot
        )
    }

    /// Converts a wire tag byte back into [`CertErrorCode`].
    fn from_u8(byte: u8) -> Option<Self> {
        match byte {
            0 => Some(Self::Expired),
            1 => Some(Self::NotYetValid),
            2 => Some(Self::WrongHost),
            3 => Some(Self::SelfSigned),
            4 => Some(Self::UntrustedRoot),
            5 => Some(Self::Revoked),
            6 => Some(Self::MissingSct),
            7 => Some(Self::WeakKeyOrSignature),
            8 => Some(Self::EchRejected),
            9 => Some(Self::Other),
            _ => None,
        }
    }

    const fn to_u8(self) -> u8 {
        match self {
            Self::Expired => 0,
            Self::NotYetValid => 1,
            Self::WrongHost => 2,
            Self::SelfSigned => 3,
            Self::UntrustedRoot => 4,
            Self::Revoked => 5,
            Self::MissingSct => 6,
            Self::WeakKeyOrSignature => 7,
            Self::EchRejected => 8,
            Self::Other => 9,
        }
    }
}

/// Classifies a `rustls::Error` into a [`CertErrorCode`].
#[must_use]
pub fn classify_tls_error(err: &TlsError) -> CertErrorCode {
    match err {
        TlsError::InvalidCertificate(cert_err) => match cert_err {
            CertificateError::Expired | CertificateError::ExpiredContext { .. } => {
                CertErrorCode::Expired
            }
            CertificateError::NotValidYet | CertificateError::NotValidYetContext { .. } => {
                CertErrorCode::NotYetValid
            }
            CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. } => {
                CertErrorCode::WrongHost
            }
            CertificateError::UnknownIssuer => CertErrorCode::UntrustedRoot,
            CertificateError::Revoked | CertificateError::UnknownRevocationStatus => {
                CertErrorCode::Revoked
            }
            CertificateError::BadSignature => CertErrorCode::WeakKeyOrSignature,
            CertificateError::Other(other) => other
                .0
                .downcast_ref::<TypedCertError>()
                .map_or(CertErrorCode::Other, |typed| typed.code),
            _ => CertErrorCode::Other,
        },
        TlsError::InvalidEncryptedClientHello(_) => CertErrorCode::EchRejected,
        _ => CertErrorCode::Other,
    }
}

/// Exact lookup key for a user-granted certificate exception.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CertificateExceptionKey {
    pub partition: StoragePartitionId,
    pub host: String,
    pub port: u16,
    pub leaf_sha256: [u8; 32],
    pub error_code: CertErrorCode,
}

/// Errors returned when adding or persisting certificate exceptions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExceptionStoreError {
    /// Error code is non-overridable (e.g., `Revoked`, `MissingSct`, `WeakKeyOrSignature`, `EchRejected`).
    NonOverridable(CertErrorCode),
    /// Origin is protected by HSTS; RFC 6797 §12.1 forbids user bypass.
    HstsProtected,
    /// Wildcard or empty hostnames are never accepted as exception targets.
    InvalidHost,
    /// Disk serialization/deserialization failed.
    Codec(String),
    /// Filesystem I/O failure.
    Io(String),
}

impl core::fmt::Display for ExceptionStoreError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::NonOverridable(code) => {
                write!(
                    f,
                    "certificate error {} cannot be overridden",
                    code.as_str()
                )
            }
            Self::HstsProtected => {
                f.write_str("certificate errors on HSTS-protected origins cannot be overridden")
            }
            Self::InvalidHost => f.write_str("invalid exception hostname"),
            Self::Codec(msg) => write!(f, "exception store codec error: {msg}"),
            Self::Io(msg) => write!(f, "exception store I/O error: {msg}"),
        }
    }
}

impl core::error::Error for ExceptionStoreError {}

/// Thread-safe, partition-isolated store of explicit user certificate exceptions.
#[derive(Debug, Clone, Default)]
pub struct CertificateExceptionStore {
    inner: Arc<RwLock<BTreeMap<CertificateExceptionKey, u64>>>,
}

impl CertificateExceptionStore {
    /// Creates an empty exception store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records an explicit user override for one exact `(partition, host, port, leaf_sha256, error_code)`
    /// until `expires_at_unix`. Refuses HSTS hosts, non-overridable errors, and wildcards.
    pub fn grant_exception(
        &self,
        partition: StoragePartitionId,
        host: &str,
        port: u16,
        leaf_sha256: [u8; 32],
        error_code: CertErrorCode,
        hsts_active: bool,
        expires_at_unix: u64,
    ) -> Result<(), ExceptionStoreError> {
        if hsts_active {
            return Err(ExceptionStoreError::HstsProtected);
        }
        if !error_code.is_overridable() {
            return Err(ExceptionStoreError::NonOverridable(error_code));
        }
        let normalized = normalize_host(host).ok_or(ExceptionStoreError::InvalidHost)?;
        let key = CertificateExceptionKey {
            partition,
            host: normalized,
            port,
            leaf_sha256,
            error_code,
        };
        if let Ok(mut map) = self.inner.write() {
            if map.len() >= MAX_EXCEPTIONS && !map.contains_key(&key) {
                // Evict the entry expiring soonest so store growth stays bounded.
                if let Some(oldest) = map
                    .iter()
                    .min_by_key(|(_, exp)| **exp)
                    .map(|(k, _)| k.clone())
                {
                    map.remove(&oldest);
                }
            }
            map.insert(key, expires_at_unix);
        }
        Ok(())
    }

    /// Returns `true` only when an unexpired explicit exception exists for the exact tuple
    /// AND `hsts_active` is false AND `error_code.is_overridable()` is true.
    #[must_use]
    pub fn is_allowed(
        &self,
        partition: StoragePartitionId,
        host: &str,
        port: u16,
        leaf_sha256: &[u8; 32],
        error_code: CertErrorCode,
        hsts_active: bool,
        now_unix: u64,
    ) -> bool {
        if hsts_active || !error_code.is_overridable() {
            return false;
        }
        let Some(normalized) = normalize_host(host) else {
            return false;
        };
        let key = CertificateExceptionKey {
            partition,
            host: normalized,
            port,
            leaf_sha256: *leaf_sha256,
            error_code,
        };
        self.inner
            .read()
            .ok()
            .and_then(|map| map.get(&key).copied())
            .is_some_and(|exp| exp > now_unix)
    }

    /// Removes an existing exception for the given exact key.
    pub fn revoke(&self, key: &CertificateExceptionKey) {
        if let Ok(mut map) = self.inner.write() {
            map.remove(key);
        }
    }

    /// Drops all expired exceptions relative to `now_unix`.
    pub fn prune_expired(&self, now_unix: u64) {
        if let Ok(mut map) = self.inner.write() {
            map.retain(|_, exp| *exp > now_unix);
        }
    }

    /// Encodes all unexpired entries with magic header and SHA-256 checksum.
    #[must_use]
    pub fn encode(&self, now_unix: u64) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(EXCEPTIONS_MAGIC);
        let entries: Vec<(CertificateExceptionKey, u64)> = self
            .inner
            .read()
            .ok()
            .map(|map| {
                map.iter()
                    .filter(|(_, exp)| **exp > now_unix)
                    .map(|(k, exp)| (k.clone(), *exp))
                    .collect()
            })
            .unwrap_or_default();
        out.extend_from_slice(&u32::try_from(entries.len()).unwrap_or(0).to_be_bytes());
        for (key, exp) in entries {
            out.extend_from_slice(&key.partition.raw().to_be_bytes());
            let host_bytes = key.host.as_bytes();
            out.extend_from_slice(&u16::try_from(host_bytes.len()).unwrap_or(0).to_be_bytes());
            out.extend_from_slice(host_bytes);
            out.extend_from_slice(&key.port.to_be_bytes());
            out.extend_from_slice(&key.leaf_sha256);
            out.push(key.error_code.to_u8());
            out.extend_from_slice(&exp.to_be_bytes());
        }
        let sum = sha256_bytes(&out);
        out.extend_from_slice(&sum);
        out
    }

    /// Decodes a checksummed exception store file, pruning entries expired as of `now_unix`.
    pub fn decode(bytes: &[u8], now_unix: u64) -> Result<Self, ExceptionStoreError> {
        if bytes.len() < EXCEPTIONS_MAGIC.len() + 32 {
            return Err(ExceptionStoreError::Codec("truncated file".to_owned()));
        }
        let payload_len = bytes.len() - 32;
        let payload = &bytes[..payload_len];
        if sha256_bytes(payload) != bytes[payload_len..] {
            return Err(ExceptionStoreError::Codec("checksum mismatch".to_owned()));
        }
        if !payload.starts_with(EXCEPTIONS_MAGIC) {
            return Err(ExceptionStoreError::Codec("bad magic".to_owned()));
        }
        let mut cur = &payload[EXCEPTIONS_MAGIC.len()..];
        let count = usize::try_from(read_u32(&mut cur)?).unwrap_or(usize::MAX);
        if count > MAX_EXCEPTIONS {
            return Err(ExceptionStoreError::Codec("entry count limit".to_owned()));
        }
        let mut map = BTreeMap::new();
        for _ in 0..count {
            let part_id = read_u64(&mut cur)?;
            let host_len = usize::from(read_u16(&mut cur)?);
            if cur.len() < host_len + 2 + 32 + 1 + 8 {
                return Err(ExceptionStoreError::Codec("truncated entry".to_owned()));
            }
            let host_str = core::str::from_utf8(&cur[..host_len])
                .map_err(|_| ExceptionStoreError::Codec("invalid host utf-8".to_owned()))?;
            cur = &cur[host_len..];
            let port = read_u16(&mut cur)?;
            let mut leaf_sha256 = [0u8; 32];
            leaf_sha256.copy_from_slice(&cur[..32]);
            cur = &cur[32..];
            let code_byte = cur[0];
            cur = &cur[1..];
            let error_code = CertErrorCode::from_u8(code_byte)
                .ok_or_else(|| ExceptionStoreError::Codec("invalid error code".to_owned()))?;
            let exp = read_u64(&mut cur)?;
            if exp > now_unix
                && error_code.is_overridable()
                && let Some(host) = normalize_host(host_str)
            {
                map.insert(
                    CertificateExceptionKey {
                        partition: StoragePartitionId::new(part_id),
                        host,
                        port,
                        leaf_sha256,
                        error_code,
                    },
                    exp,
                );
            }
        }
        if !cur.is_empty() {
            return Err(ExceptionStoreError::Codec("trailing bytes".to_owned()));
        }
        Ok(Self {
            inner: Arc::new(RwLock::new(map)),
        })
    }

    /// Saves unexpired entries atomically to `path` (`0o600` on Unix).
    pub fn save_to_path(&self, path: &Path, now_unix: u64) -> Result<(), ExceptionStoreError> {
        let bytes = self.encode(now_unix);
        write_atomic_private(path, &bytes).map_err(|e| ExceptionStoreError::Io(e.to_string()))
    }

    /// Loads entries from `path`, returning an empty store when the file does not exist.
    pub fn load_from_path(path: &Path, now_unix: u64) -> Result<Self, ExceptionStoreError> {
        match fs::read(path) {
            Ok(bytes) => Self::decode(&bytes, now_unix),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Self::new()),
            Err(err) => Err(ExceptionStoreError::Io(err.to_string())),
        }
    }
}

fn normalize_host(host: &str) -> Option<String> {
    let trimmed = host.trim().trim_end_matches('.');
    if trimmed.is_empty() || trimmed.contains('*') || trimmed.contains('/') || trimmed.contains(' ')
    {
        return None;
    }
    Some(trimmed.to_ascii_lowercase())
}

pub(crate) fn write_atomic_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write as _;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut tmp_os = path.as_os_str().to_os_string();
    tmp_os.push(format!(".tmp-{}-{seq}", std::process::id()));
    let tmp = PathBuf::from(tmp_os);
    let mut file = open_private_file(&tmp)?;
    let write_res = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

#[cfg(unix)]
fn open_private_file(path: &Path) -> io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
fn open_private_file(path: &Path) -> io::Result<fs::File> {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
}

fn read_u16(cur: &mut &[u8]) -> Result<u16, ExceptionStoreError> {
    if cur.len() < 2 {
        return Err(ExceptionStoreError::Codec("truncated u16".to_owned()));
    }
    let v = u16::from_be_bytes([cur[0], cur[1]]);
    *cur = &cur[2..];
    Ok(v)
}

fn read_u32(cur: &mut &[u8]) -> Result<u32, ExceptionStoreError> {
    if cur.len() < 4 {
        return Err(ExceptionStoreError::Codec("truncated u32".to_owned()));
    }
    let mut b = [0u8; 4];
    b.copy_from_slice(&cur[..4]);
    *cur = &cur[4..];
    Ok(u32::from_be_bytes(b))
}

fn read_u64(cur: &mut &[u8]) -> Result<u64, ExceptionStoreError> {
    if cur.len() < 8 {
        return Err(ExceptionStoreError::Codec("truncated u64".to_owned()));
    }
    let mut b = [0u8; 8];
    b.copy_from_slice(&cur[..8]);
    *cur = &cur[8..];
    Ok(u64::from_be_bytes(b))
}
