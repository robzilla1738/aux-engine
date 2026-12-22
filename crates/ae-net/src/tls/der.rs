//! Minimal bounded zero-copy DER/ASN.1 reader for X.509v3 certificate inspection.
//!
//! Spec: ITU-T X.690 (DER), RFC 5280 §4.1 (X.509v3 certificate structure),
//! RFC 6962 §3.2 (precertificate `TBSCertificate` reconstruction),
//! RFC 8017 §A.1.1 (`RSAPublicKey`).

use aws_lc_rs::digest::{SHA256, digest};

/// ASN.1 DER tag byte values used for X.509v3 parsing.
const TAG_INTEGER: u8 = 0x02;
const TAG_BIT_STRING: u8 = 0x03;
const TAG_OCTET_STRING: u8 = 0x04;
const TAG_OID: u8 = 0x06;
const TAG_SEQUENCE: u8 = 0x30;
const TAG_EXPLICIT_0: u8 = 0xA0;
const TAG_EXPLICIT_3: u8 = 0xA3;

/// OID `1.2.840.113549.1.1.1` (`rsaEncryption`).
pub(crate) const OID_RSA_ENCRYPTION: &[u8] =
    &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x01];
/// OID `1.2.840.113549.1.1.4` (`md5WithRSAEncryption`).
pub(crate) const OID_MD5_WITH_RSA: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x04];
/// OID `1.2.840.113549.1.1.5` (`sha1WithRSAEncryption`).
pub(crate) const OID_SHA1_WITH_RSA: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x05];
/// OID `1.2.840.10045.4.1` (`ecdsa-with-SHA1`).
pub(crate) const OID_ECDSA_WITH_SHA1: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x04, 0x01];
/// OID `1.3.14.3.2.29` (`sha1WithRSA` obsolete).
pub(crate) const OID_SHA1_WITH_RSA_OBS: &[u8] = &[0x2B, 0x0E, 0x03, 0x02, 0x1D];
/// OID `1.2.840.10040.4.3` (`dsa-with-sha1`).
pub(crate) const OID_DSA_WITH_SHA1: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x38, 0x04, 0x03];
/// OID `1.3.6.1.4.1.11129.2.4.2` (RFC 6962 embedded SCT list extension).
pub(crate) const OID_CT_SCT_LIST: &[u8] =
    &[0x2B, 0x06, 0x01, 0x04, 0x01, 0xD6, 0x79, 0x02, 0x04, 0x02];

/// One decoded DER TLV element borrowing from the input slice.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Tlv<'a> {
    pub tag: u8,
    pub content: &'a [u8],
    pub full: &'a [u8],
}

/// Errors returned while decoding X.509 DER structures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DerError {
    Truncated,
    InvalidLength,
    UnexpectedTag { expected: u8, actual: u8 },
    MalformedCertificate(&'static str),
}

/// Parsed fields of an X.509v3 certificate needed for policy checks.
#[derive(Debug, Clone)]
pub(crate) struct ParsedCertificate<'a> {
    pub serial: &'a [u8],
    pub signature_alg_oid: &'a [u8],
    pub not_before_raw: &'a [u8],
    pub not_after_raw: &'a [u8],
    pub spki_full: &'a [u8],
    pub rsa_key_bits: Option<usize>,
    /// True when the certificate's raw DER `issuer` equals its `subject`.
    pub is_self_issued: bool,
    /// Embedded `SignedCertificateTimestampList` OCTET STRING payload (inner bytes).
    pub ct_sct_list: Option<&'a [u8]>,
    /// `TBSCertificate` DER re-encoded with the `OID_CT_SCT_LIST` extension removed,
    /// per RFC 6962 §3.2 precertificate reconstruction.
    pub precert_tbs_without_sct: Option<Vec<u8>>,
}

/// Reads a single DER TLV starting at `input[0]`, returning `(tlv, rest)`.
pub(crate) fn read_tlv(input: &[u8]) -> Result<(Tlv<'_>, &[u8]), DerError> {
    let Some((&tag, after_tag)) = input.split_first() else {
        return Err(DerError::Truncated);
    };
    let Some((&first_len, after_len_byte)) = after_tag.split_first() else {
        return Err(DerError::Truncated);
    };
    let (len, content_start) = if first_len < 0x80 {
        (usize::from(first_len), after_len_byte)
    } else {
        let count = usize::from(first_len & 0x7F);
        // Reject indefinite lengths (0x80) and non-minimal/huge lengths (> 4 bytes).
        if count == 0 || count > 4 {
            return Err(DerError::InvalidLength);
        }
        if after_len_byte.len() < count {
            return Err(DerError::Truncated);
        }
        let mut value = 0usize;
        for &byte in &after_len_byte[..count] {
            value = value
                .checked_shl(8)
                .and_then(|v| v.checked_add(usize::from(byte)))
                .ok_or(DerError::InvalidLength)?;
        }
        if value < 0x80 {
            return Err(DerError::InvalidLength);
        }
        (value, &after_len_byte[count..])
    };
    if content_start.len() < len {
        return Err(DerError::Truncated);
    }
    let header_len = input.len() - content_start.len();
    let total_len = header_len.checked_add(len).ok_or(DerError::InvalidLength)?;
    Ok((
        Tlv {
            tag,
            content: &content_start[..len],
            full: &input[..total_len],
        },
        &content_start[len..],
    ))
}

pub(crate) fn expect_tag(input: &[u8], expected: u8) -> Result<(Tlv<'_>, &[u8]), DerError> {
    let (tlv, rest) = read_tlv(input)?;
    if tlv.tag != expected {
        return Err(DerError::UnexpectedTag {
            expected,
            actual: tlv.tag,
        });
    }
    Ok((tlv, rest))
}

/// Returns true when `oid` identifies a deprecated MD5 or SHA-1 signature algorithm.
#[must_use]
pub(crate) fn is_weak_signature_oid(oid: &[u8]) -> bool {
    matches!(
        oid,
        OID_MD5_WITH_RSA
            | OID_SHA1_WITH_RSA
            | OID_SHA1_WITH_RSA_OBS
            | OID_ECDSA_WITH_SHA1
            | OID_DSA_WITH_SHA1
    )
}

/// Computes the SHA-256 digest of `bytes`.
#[must_use]
pub(crate) fn sha256_bytes(bytes: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    let d = digest(&SHA256, bytes);
    out.copy_from_slice(d.as_ref());
    out
}

/// Parses an X.509 certificate DER byte slice into [`ParsedCertificate`].
pub(crate) fn parse_certificate(der: &[u8]) -> Result<ParsedCertificate<'_>, DerError> {
    let (cert_seq, trailing) = expect_tag(der, TAG_SEQUENCE)?;
    if !trailing.is_empty() {
        return Err(DerError::MalformedCertificate("trailing bytes after cert"));
    }
    let (tbs_seq, after_tbs) = expect_tag(cert_seq.content, TAG_SEQUENCE)?;
    let (outer_sig_alg_seq, _after_sig_alg) = expect_tag(after_tbs, TAG_SEQUENCE)?;
    let (outer_sig_oid, _) = expect_tag(outer_sig_alg_seq.content, TAG_OID)?;

    // Parse TBSCertificate children: [0] version?, serialNumber, signature, issuer, validity, subject, spki, ...
    let mut cursor = tbs_seq.content;
    if let Ok((tlv, rest)) = read_tlv(cursor)
        && tlv.tag == TAG_EXPLICIT_0
    {
        cursor = rest;
    }
    let (serial_tlv, rest) = expect_tag(cursor, TAG_INTEGER)?;
    let (tbs_sig_alg, rest) = expect_tag(rest, TAG_SEQUENCE)?;
    let (tbs_sig_oid, _) = expect_tag(tbs_sig_alg.content, TAG_OID)?;
    let (issuer, rest) = expect_tag(rest, TAG_SEQUENCE)?;
    let (validity, rest) = expect_tag(rest, TAG_SEQUENCE)?;
    let (not_before, vrest) = read_tlv(validity.content)?;
    let (not_after, _) = read_tlv(vrest)?;
    let (subject, rest) = expect_tag(rest, TAG_SEQUENCE)?;
    let is_self_issued = issuer.full == subject.full;
    let (spki_tlv, mut ext_scan) = expect_tag(rest, TAG_SEQUENCE)?;

    let rsa_key_bits = parse_rsa_key_bits(spki_tlv.content);
    let mut ct_sct_list = None;
    let mut precert_tbs_without_sct = None;

    // Scan optional issuerUniqueID [1], subjectUniqueID [2], extensions [3].
    while !ext_scan.is_empty() {
        let consumed_before = tbs_seq.content.len() - ext_scan.len();
        let (field, rest) = read_tlv(ext_scan)?;
        if field.tag == TAG_EXPLICIT_3 {
            let prefix_end_before_exts = consumed_before;
            let (exts_seq, _) = expect_tag(field.content, TAG_SEQUENCE)?;
            let mut ecur = exts_seq.content;
            let mut kept_exts = Vec::with_capacity(exts_seq.content.len());
            let mut found_sct = false;
            while !ecur.is_empty() {
                let (ext_tlv, erest) = expect_tag(ecur, TAG_SEQUENCE)?;
                let (oid_tlv, after_oid) = expect_tag(ext_tlv.content, TAG_OID)?;
                if oid_tlv.content == OID_CT_SCT_LIST {
                    // RFC 5280 §4.2: a certificate must not include duplicate extensions.
                    if found_sct {
                        return Err(DerError::MalformedCertificate(
                            "duplicate embedded SCT list extension",
                        ));
                    }
                    found_sct = true;
                    // Skip optional `critical BOOLEAN`.
                    let mut val_cur = after_oid;
                    if let Ok((maybe_bool, brest)) = read_tlv(val_cur)
                        && maybe_bool.tag == 0x01
                    {
                        val_cur = brest;
                    }
                    let (octets, _) = expect_tag(val_cur, TAG_OCTET_STRING)?;
                    // RFC 6962 §3.3: extnValue wraps a DER-encoded OCTET STRING holding SCTList.
                    let (inner_sct, _) = expect_tag(octets.content, TAG_OCTET_STRING)?;
                    ct_sct_list = Some(inner_sct.content);
                } else {
                    kept_exts.extend_from_slice(ext_tlv.full);
                }
                ecur = erest;
            }
            if found_sct {
                let mut new_tbs_body = Vec::with_capacity(tbs_seq.content.len());
                new_tbs_body.extend_from_slice(&tbs_seq.content[..prefix_end_before_exts]);
                if !kept_exts.is_empty() {
                    let wrapped_seq = encode_tlv(TAG_SEQUENCE, &kept_exts);
                    let wrapped_ext = encode_tlv(TAG_EXPLICIT_3, &wrapped_seq);
                    new_tbs_body.extend_from_slice(&wrapped_ext);
                }
                precert_tbs_without_sct = Some(encode_tlv(TAG_SEQUENCE, &new_tbs_body));
            }
            break;
        }
        ext_scan = rest;
    }

    // Prefer checking both TBSCertificate and outer signatureAlgorithm OIDs.
    let signature_alg_oid = if is_weak_signature_oid(tbs_sig_oid.content) {
        tbs_sig_oid.content
    } else {
        outer_sig_oid.content
    };

    Ok(ParsedCertificate {
        serial: strip_leading_zero_pad(serial_tlv.content),
        signature_alg_oid,
        not_before_raw: not_before.content,
        not_after_raw: not_after.content,
        spki_full: spki_tlv.full,
        rsa_key_bits,
        is_self_issued,
        ct_sct_list,
        precert_tbs_without_sct,
    })
}

/// Strips a single leading `0x00` sign-padding byte from positive DER integers
/// so serial comparisons match RFC 5280 canonical positive serial bytes.
#[must_use]
fn strip_leading_zero_pad(serial: &[u8]) -> &[u8] {
    if serial.len() > 1 && serial[0] == 0x00 {
        &serial[1..]
    } else {
        serial
    }
}

/// Extracts RSA modulus bit length if `spki_content` is an `rsaEncryption` SPKI.
fn parse_rsa_key_bits(spki_content: &[u8]) -> Option<usize> {
    let (alg_seq, rest) = expect_tag(spki_content, TAG_SEQUENCE).ok()?;
    let (alg_oid, _) = expect_tag(alg_seq.content, TAG_OID).ok()?;
    if alg_oid.content != OID_RSA_ENCRYPTION {
        return None;
    }
    let (bits_tlv, _) = expect_tag(rest, TAG_BIT_STRING).ok()?;
    // BIT STRING starts with unused-bits count (0 for RSA public keys).
    let (&unused, pubkey_der) = bits_tlv.content.split_first()?;
    if unused != 0 {
        return None;
    }
    let (rsa_seq, _) = expect_tag(pubkey_der, TAG_SEQUENCE).ok()?;
    let (modulus_tlv, _) = expect_tag(rsa_seq.content, TAG_INTEGER).ok()?;
    let modulus = strip_leading_zero_pad(modulus_tlv.content);
    let first_nonzero = modulus.iter().copied().position(|b| b != 0)?;
    let sig_bytes = &modulus[first_nonzero..];
    let leading_bits = 8 - usize::try_from(sig_bytes[0].leading_zeros()).unwrap_or(0);
    Some((sig_bytes.len() - 1) * 8 + leading_bits)
}

/// Parses an ASN.1 `UTCTime` (`YYMMDDHHMMSSZ`) or `GeneralizedTime` (`YYYYMMDDHHMMSSZ`)
/// roughly into Unix seconds (for CT certificate lifetime bucket calculation).
#[must_use]
pub(crate) fn parse_asn1_time_unix(bytes: &[u8]) -> Option<u64> {
    let s = core::str::from_utf8(bytes).ok()?;
    let (year, rest): (i64, &str) = if s.len() == 13 && s.ends_with('Z') {
        let yy: i64 = s[0..2].parse().ok()?;
        let full = if yy >= 50 { 1900 + yy } else { 2000 + yy };
        (full, &s[2..12])
    } else if s.len() == 15 && s.ends_with('Z') {
        (s[0..4].parse().ok()?, &s[4..14])
    } else {
        return None;
    };
    let month: u64 = rest[0..2].parse().ok()?;
    let day: u64 = rest[2..4].parse().ok()?;
    let hour: u64 = rest[4..6].parse().ok()?;
    let min: u64 = rest[6..8].parse().ok()?;
    let sec: u64 = rest[8..10].parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || min > 59 || sec > 60 {
        return None;
    }
    let days = days_from_civil(year, month, day)?;
    days.checked_mul(86_400)?
        .checked_add(hour * 3_600 + min * 60 + sec)
}

fn days_from_civil(year: i64, month: u64, day: u64) -> Option<u64> {
    let m = i64::try_from(month).ok()?;
    let d = i64::try_from(day).ok()?;
    let y = year - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = m + if m > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    u64::try_from(days).ok()
}

/// Encodes a DER TLV element with minimal big-endian length.
#[must_use]
pub(crate) fn encode_tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let len = content.len();
    let mut out = Vec::with_capacity(len + 6);
    out.push(tag);
    if len < 0x80 {
        out.push(u8::try_from(len).unwrap_or(0));
    } else if len <= 0xFF {
        out.push(0x81);
        out.push(u8::try_from(len).unwrap_or(0));
    } else if len <= 0xFFFF {
        out.push(0x82);
        out.push(u8::try_from(len >> 8).unwrap_or(0));
        out.push(u8::try_from(len & 0xFF).unwrap_or(0));
    } else if len <= 0xFF_FFFF {
        out.push(0x83);
        out.push(u8::try_from((len >> 16) & 0xFF).unwrap_or(0));
        out.push(u8::try_from((len >> 8) & 0xFF).unwrap_or(0));
        out.push(u8::try_from(len & 0xFF).unwrap_or(0));
    } else {
        out.push(0x84);
        out.extend_from_slice(&u32::try_from(len).unwrap_or(u32::MAX).to_be_bytes());
    }
    out.extend_from_slice(content);
    out
}
