//! `WebAuthn` ceremony with a software test authenticator.
//!
//! Spec: Web Authentication, registration and assertion only. The authenticator
//! is an in-process state machine. It does not open a platform dialog, speak
//! CTAP, or emit a CBOR attestation object.
//!
//! Attested credential data ends with the raw uncompressed P-256 point
//! (`0x04 || X || Y`, 65 bytes). The signature is ES256 over
//! `authenticatorData || SHA-256(clientDataJSON)`. `clientDataJSON` uses a
//! fixed key order. Origins are `https://` or `http://localhost`, so the
//! encoder does not accept arbitrary JSON strings.

use std::collections::BTreeMap;
use std::fmt;

use aws_lc_rs::rand::{self, SystemRandom};
use aws_lc_rs::signature::{
    ECDSA_P256_SHA256_FIXED, ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair,
    UnparsedPublicKey,
};

use crate::crypto;

const FLAG_UP: u8 = 0x01;
const FLAG_UV: u8 = 0x04;
const FLAG_AT: u8 = 0x40;
const CREATE_FLAGS: u8 = FLAG_UP | FLAG_UV | FLAG_AT;
const GET_FLAGS: u8 = FLAG_UP | FLAG_UV;
const CREDENTIAL_ID_LEN: usize = 16;
const PUBLIC_KEY_LEN: usize = 65;
const AUTH_DATA_HEAD: usize = 37;
const MIN_CHALLENGE: usize = 16;
const CREATE_TYPE: &str = "webauthn.create";
const GET_TYPE: &str = "webauthn.get";

/// Failure of a ceremony or of checking its result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebAuthnError {
    /// `begin_*` or `finish_*` was called in the wrong phase.
    WrongState,
    /// The challenge was shorter than 16 bytes.
    InvalidChallenge,
    /// The origin was not `https://...` or `http://localhost`.
    InvalidOrigin,
    /// The relying party id was empty or not a hostname label sequence.
    InvalidRpId,
    /// No stored credential matched the id and relying party.
    UnknownCredential,
    /// The signature, flags, or client data did not verify.
    VerificationFailed,
    /// The assertion sign count was not greater than the last accepted count.
    Replay,
    /// A counter or the random source could not finish the ceremony.
    Internal,
}

impl fmt::Display for WebAuthnError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::WrongState => "webauthn ceremony is in the wrong state",
            Self::InvalidChallenge => "webauthn challenge must be at least 16 bytes",
            Self::InvalidOrigin => "webauthn origin is not allowed",
            Self::InvalidRpId => "webauthn relying party id is not a hostname",
            Self::UnknownCredential => "webauthn credential was not found",
            Self::VerificationFailed => "webauthn signature verification failed",
            Self::Replay => "webauthn assertion sign count was already seen",
            Self::Internal => "webauthn authenticator failed",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for WebAuthnError {}

/// Phase of one authenticator. The pending challenge stays private.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// No ceremony is open.
    Idle,
    /// `finish_create` will mint a credential.
    Creating,
    /// `finish_get` will sign an assertion.
    Asserting,
}

/// Registration result. The public key is the uncompressed P-256 point.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attestation {
    /// 16-byte credential id chosen by the test authenticator.
    pub credential_id: [u8; CREDENTIAL_ID_LEN],
    /// Uncompressed point, 65 bytes, leading `0x04`.
    pub public_key: [u8; PUBLIC_KEY_LEN],
    /// `rpIdHash || flags || signCount || AAGUID || credId || publicKey`.
    pub authenticator_data: Vec<u8>,
    /// Canonical client data for this ceremony.
    pub client_data_json: String,
    /// ES256 signature, fixed-width P-256.
    pub signature: Vec<u8>,
}

/// Assertion result. `sign_count` starts at 1 and increases by one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assertion {
    /// Credential that signed.
    pub credential_id: [u8; CREDENTIAL_ID_LEN],
    /// `rpIdHash || flags || signCount`.
    pub authenticator_data: Vec<u8>,
    /// Canonical client data for this ceremony.
    pub client_data_json: String,
    /// ES256 signature, fixed-width P-256.
    pub signature: Vec<u8>,
    /// Counter inside `authenticator_data`.
    pub sign_count: u32,
}

#[derive(Clone, PartialEq, Eq)]
struct SecretKey {
    bytes: Vec<u8>,
}

impl fmt::Debug for SecretKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SecretKey")
            .field("len", &self.bytes.len())
            .finish()
    }
}

#[derive(Clone, Debug)]
struct Credential {
    rp_id: String,
    pkcs8: SecretKey,
    public_key: [u8; PUBLIC_KEY_LEN],
    sign_count: u32,
}

#[derive(Debug)]
struct Pending {
    rp_id: String,
    origin: String,
    challenge: Vec<u8>,
}

#[derive(Debug)]
enum Ceremony {
    Idle,
    Creating(Pending),
    Asserting(Pending),
}

/// In-process authenticator. Private keys stay in this value.
#[derive(Debug)]
pub struct TestAuthenticator {
    ceremony: Ceremony,
    credentials: BTreeMap<[u8; CREDENTIAL_ID_LEN], Credential>,
}

impl Default for TestAuthenticator {
    fn default() -> Self {
        Self::new()
    }
}

impl TestAuthenticator {
    /// Authenticator with no credentials and no open ceremony.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            ceremony: Ceremony::Idle,
            credentials: BTreeMap::new(),
        }
    }

    /// Current phase, without the pending challenge.
    #[must_use]
    pub const fn phase(&self) -> Phase {
        match self.ceremony {
            Ceremony::Idle => Phase::Idle,
            Ceremony::Creating(_) => Phase::Creating,
            Ceremony::Asserting(_) => Phase::Asserting,
        }
    }

    /// Number of credentials this authenticator will assert.
    #[must_use]
    pub fn credential_count(&self) -> usize {
        self.credentials.len()
    }

    /// Drops an open ceremony. Stored credentials stay.
    pub fn abort(&mut self) {
        self.ceremony = Ceremony::Idle;
    }

    /// Starts registration.
    ///
    /// # Errors
    /// Returns [`WebAuthnError::WrongState`], [`WebAuthnError::InvalidRpId`],
    /// [`WebAuthnError::InvalidOrigin`], or [`WebAuthnError::InvalidChallenge`].
    pub fn begin_create(
        &mut self,
        rp_id: &str,
        origin: &str,
        challenge: &[u8],
    ) -> Result<(), WebAuthnError> {
        self.begin(rp_id, origin, challenge, true)
    }

    /// Mints a credential, verifies it, then stores it and returns to idle.
    ///
    /// # Errors
    /// Returns [`WebAuthnError::WrongState`] when creation is not open.
    /// A signing failure leaves the ceremony open and stores nothing.
    pub fn finish_create(&mut self) -> Result<Attestation, WebAuthnError> {
        let Ceremony::Creating(pending) = &self.ceremony else {
            return Err(WebAuthnError::WrongState);
        };
        let rp_id = pending.rp_id.clone();
        let origin = pending.origin.clone();
        let challenge = pending.challenge.clone();
        let id = self.fresh_id()?;
        let (public_key, pkcs8) = generate_identity()?;
        let authenticator_data = attested_auth_data(&rp_id, &id, &public_key)?;
        let client_data_json = client_data(CREATE_TYPE, &challenge, &origin)?;
        let message = signed_message(&authenticator_data, &client_data_json)?;
        let signature = sign_with(&pkcs8, &message)?;
        let attestation = Attestation {
            credential_id: id,
            public_key,
            authenticator_data,
            client_data_json,
            signature,
        };
        attestation.verify(&rp_id, &origin, &challenge)?;
        self.credentials.insert(
            id,
            Credential {
                rp_id,
                pkcs8: SecretKey { bytes: pkcs8 },
                public_key,
                sign_count: 0,
            },
        );
        self.ceremony = Ceremony::Idle;
        Ok(attestation)
    }

    /// Starts an assertion ceremony.
    ///
    /// # Errors
    /// Same as [`Self::begin_create`].
    pub fn begin_get(
        &mut self,
        rp_id: &str,
        origin: &str,
        challenge: &[u8],
    ) -> Result<(), WebAuthnError> {
        self.begin(rp_id, origin, challenge, false)
    }

    /// Signs for `credential_id` and increases its sign count only after the
    /// signature verifies. A missing id leaves the ceremony open.
    ///
    /// # Errors
    /// Returns [`WebAuthnError::WrongState`], [`WebAuthnError::UnknownCredential`],
    /// [`WebAuthnError::VerificationFailed`], or [`WebAuthnError::Internal`].
    pub fn finish_get(&mut self, credential_id: &[u8]) -> Result<Assertion, WebAuthnError> {
        let Ceremony::Asserting(pending) = &self.ceremony else {
            return Err(WebAuthnError::WrongState);
        };
        let rp_id = pending.rp_id.clone();
        let origin = pending.origin.clone();
        let challenge = pending.challenge.clone();
        let id: [u8; CREDENTIAL_ID_LEN] = credential_id
            .try_into()
            .map_err(|_| WebAuthnError::UnknownCredential)?;
        let credential = self
            .credentials
            .get(&id)
            .filter(|credential| credential.rp_id == rp_id)
            .ok_or(WebAuthnError::UnknownCredential)?;
        let sign_count = credential
            .sign_count
            .checked_add(1)
            .ok_or(WebAuthnError::Internal)?;
        let public_key = credential.public_key;
        let pkcs8 = credential.pkcs8.bytes.clone();
        let authenticator_data = assertion_auth_data(&rp_id, sign_count)?;
        let client_data_json = client_data(GET_TYPE, &challenge, &origin)?;
        let message = signed_message(&authenticator_data, &client_data_json)?;
        let signature = sign_with(&pkcs8, &message)?;
        let assertion = Assertion {
            credential_id: id,
            authenticator_data,
            client_data_json,
            signature,
            sign_count,
        };
        assertion.check(&public_key, &rp_id, &origin, &challenge)?;
        let stored = self
            .credentials
            .get_mut(&id)
            .ok_or(WebAuthnError::Internal)?;
        stored.sign_count = sign_count;
        self.ceremony = Ceremony::Idle;
        Ok(assertion)
    }

    fn begin(
        &mut self,
        rp_id: &str,
        origin: &str,
        challenge: &[u8],
        create: bool,
    ) -> Result<(), WebAuthnError> {
        if !matches!(self.ceremony, Ceremony::Idle) {
            return Err(WebAuthnError::WrongState);
        }
        if !valid_rp_id(rp_id) {
            return Err(WebAuthnError::InvalidRpId);
        }
        if !valid_origin(origin) {
            return Err(WebAuthnError::InvalidOrigin);
        }
        if challenge.len() < MIN_CHALLENGE {
            return Err(WebAuthnError::InvalidChallenge);
        }
        let pending = Pending {
            rp_id: rp_id.to_owned(),
            origin: origin.to_owned(),
            challenge: challenge.to_vec(),
        };
        self.ceremony = if create {
            Ceremony::Creating(pending)
        } else {
            Ceremony::Asserting(pending)
        };
        Ok(())
    }

    fn fresh_id(&self) -> Result<[u8; CREDENTIAL_ID_LEN], WebAuthnError> {
        for _ in 0..8 {
            let mut id = [0_u8; CREDENTIAL_ID_LEN];
            rand::fill(&mut id).map_err(|_| WebAuthnError::Internal)?;
            if !self.credentials.contains_key(&id) {
                return Ok(id);
            }
        }
        Err(WebAuthnError::Internal)
    }
}

impl Attestation {
    /// Checks this registration against the ceremony inputs.
    ///
    /// # Errors
    /// Returns [`WebAuthnError::VerificationFailed`] when the client data,
    /// authenticator data, or signature does not match.
    pub fn verify(&self, rp_id: &str, origin: &str, challenge: &[u8]) -> Result<(), WebAuthnError> {
        if self.client_data_json != client_data(CREATE_TYPE, challenge, origin)? {
            return Err(WebAuthnError::VerificationFailed);
        }
        let parsed = parse_auth(&self.authenticator_data)?;
        if parsed.flags != CREATE_FLAGS || parsed.sign_count != 0 {
            return Err(WebAuthnError::VerificationFailed);
        }
        if parsed.rp_id_hash != sha256(rp_id.as_bytes())?.as_ref() {
            return Err(WebAuthnError::VerificationFailed);
        }
        if parsed.credential_id != Some(self.credential_id.as_ref()) {
            return Err(WebAuthnError::VerificationFailed);
        }
        if parsed.public_key != Some(self.public_key.as_ref()) {
            return Err(WebAuthnError::VerificationFailed);
        }
        let message = signed_message(&self.authenticator_data, &self.client_data_json)?;
        verify_with(&self.public_key, &message, &self.signature)
    }
}

impl Assertion {
    /// Checks the assertion with the credential public key and rejects a sign
    /// count that is not newer than `previous_sign_count`.
    ///
    /// # Errors
    /// Returns [`WebAuthnError::VerificationFailed`] for a bad signature and
    /// [`WebAuthnError::Replay`] when the sign count was already accepted.
    pub fn accept(
        &self,
        public_key: &[u8],
        rp_id: &str,
        origin: &str,
        challenge: &[u8],
        previous_sign_count: u32,
    ) -> Result<u32, WebAuthnError> {
        self.check(public_key, rp_id, origin, challenge)?;
        if self.sign_count <= previous_sign_count {
            return Err(WebAuthnError::Replay);
        }
        Ok(self.sign_count)
    }

    fn check(
        &self,
        public_key: &[u8],
        rp_id: &str,
        origin: &str,
        challenge: &[u8],
    ) -> Result<(), WebAuthnError> {
        if self.client_data_json != client_data(GET_TYPE, challenge, origin)? {
            return Err(WebAuthnError::VerificationFailed);
        }
        let parsed = parse_auth(&self.authenticator_data)?;
        if parsed.flags != GET_FLAGS || parsed.sign_count != self.sign_count {
            return Err(WebAuthnError::VerificationFailed);
        }
        if parsed.credential_id.is_some() || parsed.public_key.is_some() {
            return Err(WebAuthnError::VerificationFailed);
        }
        if parsed.rp_id_hash != sha256(rp_id.as_bytes())?.as_ref() {
            return Err(WebAuthnError::VerificationFailed);
        }
        let message = signed_message(&self.authenticator_data, &self.client_data_json)?;
        verify_with(public_key, &message, &self.signature)
    }
}

struct AuthView<'a> {
    rp_id_hash: &'a [u8],
    flags: u8,
    sign_count: u32,
    credential_id: Option<&'a [u8]>,
    public_key: Option<&'a [u8]>,
}

fn attested_auth_data(
    rp_id: &str,
    id: &[u8; CREDENTIAL_ID_LEN],
    public_key: &[u8; PUBLIC_KEY_LEN],
) -> Result<Vec<u8>, WebAuthnError> {
    let mut out = auth_head(rp_id, CREATE_FLAGS, 0)?;
    out.extend_from_slice(&[0_u8; CREDENTIAL_ID_LEN]);
    let id_len = u16::try_from(CREDENTIAL_ID_LEN).map_err(|_| WebAuthnError::Internal)?;
    out.extend_from_slice(&id_len.to_be_bytes());
    out.extend_from_slice(id);
    out.extend_from_slice(public_key);
    Ok(out)
}

fn assertion_auth_data(rp_id: &str, sign_count: u32) -> Result<Vec<u8>, WebAuthnError> {
    auth_head(rp_id, GET_FLAGS, sign_count)
}

fn auth_head(rp_id: &str, flags: u8, sign_count: u32) -> Result<Vec<u8>, WebAuthnError> {
    let mut out = Vec::with_capacity(AUTH_DATA_HEAD);
    out.extend_from_slice(&sha256(rp_id.as_bytes())?);
    out.push(flags);
    out.extend_from_slice(&sign_count.to_be_bytes());
    Ok(out)
}

fn parse_auth(data: &[u8]) -> Result<AuthView<'_>, WebAuthnError> {
    let head = data
        .get(..AUTH_DATA_HEAD)
        .ok_or(WebAuthnError::VerificationFailed)?;
    let rp_id_hash = head.get(..32).ok_or(WebAuthnError::VerificationFailed)?;
    let flags = *head.get(32).ok_or(WebAuthnError::VerificationFailed)?;
    let count_bytes: [u8; 4] = head
        .get(33..37)
        .ok_or(WebAuthnError::VerificationFailed)?
        .try_into()
        .map_err(|_| WebAuthnError::VerificationFailed)?;
    let sign_count = u32::from_be_bytes(count_bytes);
    let rest = data
        .get(AUTH_DATA_HEAD..)
        .ok_or(WebAuthnError::VerificationFailed)?;
    if flags & FLAG_AT == 0 {
        if !rest.is_empty() {
            return Err(WebAuthnError::VerificationFailed);
        }
        return Ok(AuthView {
            rp_id_hash,
            flags,
            sign_count,
            credential_id: None,
            public_key: None,
        });
    }
    if rest.len() < CREDENTIAL_ID_LEN + 2
        || !rest.iter().take(CREDENTIAL_ID_LEN).all(|byte| *byte == 0)
    {
        return Err(WebAuthnError::VerificationFailed);
    }
    let len_bytes: [u8; 2] = rest
        .get(CREDENTIAL_ID_LEN..CREDENTIAL_ID_LEN + 2)
        .ok_or(WebAuthnError::VerificationFailed)?
        .try_into()
        .map_err(|_| WebAuthnError::VerificationFailed)?;
    let id_len = usize::from(u16::from_be_bytes(len_bytes));
    let id_start = CREDENTIAL_ID_LEN + 2;
    let id_end = id_start
        .checked_add(id_len)
        .ok_or(WebAuthnError::VerificationFailed)?;
    let credential_id = rest
        .get(id_start..id_end)
        .ok_or(WebAuthnError::VerificationFailed)?;
    let public_key = rest
        .get(id_end..)
        .ok_or(WebAuthnError::VerificationFailed)?;
    if public_key.len() != PUBLIC_KEY_LEN || public_key.first() != Some(&0x04) {
        return Err(WebAuthnError::VerificationFailed);
    }
    Ok(AuthView {
        rp_id_hash,
        flags,
        sign_count,
        credential_id: Some(credential_id),
        public_key: Some(public_key),
    })
}

fn sha256(data: &[u8]) -> Result<[u8; 32], WebAuthnError> {
    crypto::sha256(data).map_err(|_| WebAuthnError::Internal)
}

fn client_data(kind: &str, challenge: &[u8], origin: &str) -> Result<String, WebAuthnError> {
    let encoded = base64url(challenge)?;
    Ok(format!(
        "{{\"type\":\"{kind}\",\"challenge\":\"{encoded}\",\"origin\":\"{origin}\",\"crossOrigin\":false}}"
    ))
}

fn signed_message(
    authenticator_data: &[u8],
    client_data_json: &str,
) -> Result<Vec<u8>, WebAuthnError> {
    let hash = sha256(client_data_json.as_bytes())?;
    let mut message = Vec::with_capacity(authenticator_data.len().saturating_add(hash.len()));
    message.extend_from_slice(authenticator_data);
    message.extend_from_slice(&hash);
    Ok(message)
}

fn generate_identity() -> Result<([u8; PUBLIC_KEY_LEN], Vec<u8>), WebAuthnError> {
    let key = EcdsaKeyPair::generate(&ECDSA_P256_SHA256_FIXED_SIGNING)
        .map_err(|_| WebAuthnError::Internal)?;
    let public_key = <[u8; PUBLIC_KEY_LEN]>::try_from(key.public_key().as_ref())
        .map_err(|_| WebAuthnError::Internal)?;
    if public_key[0] != 0x04 {
        return Err(WebAuthnError::Internal);
    }
    let document = key.to_pkcs8v1().map_err(|_| WebAuthnError::Internal)?;
    Ok((public_key, document.as_ref().to_vec()))
}

fn sign_with(pkcs8: &[u8], message: &[u8]) -> Result<Vec<u8>, WebAuthnError> {
    let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8)
        .map_err(|_| WebAuthnError::Internal)?;
    let signature = key
        .sign(&SystemRandom::new(), message)
        .map_err(|_| WebAuthnError::Internal)?;
    Ok(signature.as_ref().to_vec())
}

fn verify_with(public_key: &[u8], message: &[u8], signature: &[u8]) -> Result<(), WebAuthnError> {
    UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, public_key)
        .verify(message, signature)
        .map_err(|_| WebAuthnError::VerificationFailed)
}

fn valid_rp_id(rp_id: &str) -> bool {
    let mut labels = rp_id.split('.');
    let Some(first) = labels.next() else {
        return false;
    };
    if !valid_label(first) {
        return false;
    }
    labels.all(valid_label)
}

fn valid_label(label: &str) -> bool {
    let bytes = label.as_bytes();
    let Some((first, rest)) = bytes.split_first() else {
        return false;
    };
    if !first.is_ascii_alphanumeric() {
        return false;
    }
    let Some((last, middle)) = rest.split_last() else {
        return true;
    };
    last.is_ascii_alphanumeric()
        && middle
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
}

fn valid_origin(origin: &str) -> bool {
    if origin
        .chars()
        .any(|ch| ch.is_control() || ch == '"' || ch == '\\')
    {
        return false;
    }
    if let Some(rest) = origin.strip_prefix("https://") {
        return valid_https_suffix(rest);
    }
    if let Some(rest) = origin.strip_prefix("http://localhost") {
        return rest.is_empty() || rest.starts_with(':') || rest.starts_with('/');
    }
    false
}

fn valid_https_suffix(rest: &str) -> bool {
    let host_end = rest.find(['/', ':']).unwrap_or(rest.len());
    let host = rest.get(..host_end).unwrap_or("");
    valid_rp_id(host)
}

fn base64url(bytes: &[u8]) -> Result<String, WebAuthnError> {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let (chunks, rest) = bytes.as_chunks::<3>();
    let mut out = String::new();
    for chunk in chunks {
        let n = (u32::from(chunk[0]) << 16) | (u32::from(chunk[1]) << 8) | u32::from(chunk[2]);
        push_b64(&mut out, TABLE, n >> 18)?;
        push_b64(&mut out, TABLE, (n >> 12) & 0x3f)?;
        push_b64(&mut out, TABLE, (n >> 6) & 0x3f)?;
        push_b64(&mut out, TABLE, n & 0x3f)?;
    }
    match rest {
        [] => Ok(out),
        [b0] => {
            let n = u32::from(*b0) << 16;
            push_b64(&mut out, TABLE, n >> 18)?;
            push_b64(&mut out, TABLE, (n >> 12) & 0x3f)?;
            Ok(out)
        }
        [b0, b1] => {
            let n = (u32::from(*b0) << 16) | (u32::from(*b1) << 8);
            push_b64(&mut out, TABLE, n >> 18)?;
            push_b64(&mut out, TABLE, (n >> 12) & 0x3f)?;
            push_b64(&mut out, TABLE, (n >> 6) & 0x3f)?;
            Ok(out)
        }
        _ => Err(WebAuthnError::Internal),
    }
}

fn push_b64(out: &mut String, table: &[u8; 64], value: u32) -> Result<(), WebAuthnError> {
    let index = usize::try_from(value).map_err(|_| WebAuthnError::Internal)?;
    let byte = table.get(index).copied().ok_or(WebAuthnError::Internal)?;
    out.push(char::from(byte));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGIN: &str = "https://example.test";
    const RP_ID: &str = "example.test";

    fn challenge() -> [u8; 16] {
        [7_u8; 16]
    }

    #[test]
    fn ceremony_signs_asserts_and_rejects_replay() -> Result<(), WebAuthnError> {
        let mut auth = TestAuthenticator::new();
        assert_eq!(auth.phase(), Phase::Idle);
        auth.begin_create(RP_ID, ORIGIN, &challenge())?;
        let created = auth.finish_create()?;
        assert_eq!(auth.phase(), Phase::Idle);
        assert_eq!(auth.credential_count(), 1);
        created.verify(RP_ID, ORIGIN, &challenge())?;
        assert_eq!(created.public_key[0], 0x04);

        auth.begin_get(RP_ID, ORIGIN, &challenge())?;
        let wrong = auth.finish_get(&[1_u8; 16]);
        assert!(matches!(wrong, Err(WebAuthnError::UnknownCredential)));
        assert_eq!(auth.phase(), Phase::Asserting);
        let first = auth.finish_get(&created.credential_id)?;
        assert_eq!(first.sign_count, 1);
        assert_eq!(
            first.accept(&created.public_key, RP_ID, ORIGIN, &challenge(), 0)?,
            1
        );
        assert!(matches!(
            first.accept(&created.public_key, RP_ID, ORIGIN, &challenge(), 1),
            Err(WebAuthnError::Replay)
        ));

        auth.begin_get(RP_ID, ORIGIN, &challenge())?;
        let second = auth.finish_get(&created.credential_id)?;
        assert_eq!(second.sign_count, 2);
        assert_eq!(
            second.accept(&created.public_key, RP_ID, ORIGIN, &challenge(), 1)?,
            2
        );

        let mut forged = first.clone();
        let byte = forged
            .signature
            .first_mut()
            .ok_or(WebAuthnError::Internal)?;
        *byte ^= 0xff;
        assert!(matches!(
            forged.accept(&created.public_key, RP_ID, ORIGIN, &challenge(), 0),
            Err(WebAuthnError::VerificationFailed)
        ));
        assert!(matches!(
            first.accept(&created.public_key, "other.test", ORIGIN, &challenge(), 0),
            Err(WebAuthnError::VerificationFailed)
        ));
        Ok(())
    }

    #[test]
    fn origin_challenge_and_state_are_rejected() -> Result<(), WebAuthnError> {
        let mut auth = TestAuthenticator::new();
        assert!(matches!(
            auth.begin_create(RP_ID, "http://example.test", &challenge()),
            Err(WebAuthnError::InvalidOrigin)
        ));
        assert!(matches!(
            auth.begin_create(RP_ID, "http://localhost.evil", &challenge()),
            Err(WebAuthnError::InvalidOrigin)
        ));
        assert!(matches!(
            auth.begin_create("example.test", ORIGIN, &[1_u8; 15]),
            Err(WebAuthnError::InvalidChallenge)
        ));
        assert!(matches!(
            auth.begin_create("", ORIGIN, &challenge()),
            Err(WebAuthnError::InvalidRpId)
        ));
        auth.begin_create(RP_ID, "http://localhost:8080", &challenge())?;
        assert_eq!(auth.phase(), Phase::Creating);
        assert!(matches!(
            auth.finish_get(&[0_u8; 16]),
            Err(WebAuthnError::WrongState)
        ));
        assert!(matches!(
            auth.begin_get(RP_ID, ORIGIN, &challenge()),
            Err(WebAuthnError::WrongState)
        ));
        auth.abort();
        assert_eq!(auth.phase(), Phase::Idle);
        assert_eq!(auth.credential_count(), 0);
        Ok(())
    }
}
