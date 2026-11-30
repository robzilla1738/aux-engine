//! Pure-Rust RFC 3492 Punycode and IDNA domain-to-ASCII / domain-to-Unicode conversion.
//!
//! Spec: RFC 3492 (Punycode) and WHATWG URL §3.3 (IDNA).

use std::fmt;

const BASE: u32 = 36;
const TMIN: u32 = 1;
const TMAX: u32 = 26;
const SKEW: u32 = 38;
const DAMP: u32 = 700;
const INITIAL_BIAS: u32 = 72;
const INITIAL_N: u32 = 128;

/// Errors produced during Punycode or IDNA domain conversion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdnaError {
    /// Arithmetic overflow during Punycode encoding/decoding.
    Overflow,
    /// Invalid Punycode digit or malformed ACE label.
    InvalidPunycode,
    /// Label violates IDNA validity constraints (empty, hyphen placement, length, or forbidden char).
    InvalidDomainLabel,
}

impl fmt::Display for IdnaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Overflow => f.write_str("punycode arithmetic overflow"),
            Self::InvalidPunycode => f.write_str("invalid punycode sequence"),
            Self::InvalidDomainLabel => f.write_str("invalid IDNA domain label"),
        }
    }
}

impl std::error::Error for IdnaError {}

/// Bias adaptation function from RFC 3492 §6.1.
///
/// Spec: RFC 3492 §6.1 (`adapt`).
const fn adapt(mut delta: u32, num_points: u32, first_time: bool) -> u32 {
    if first_time {
        delta /= DAMP;
    } else {
        delta >>= 1;
    }
    delta += delta / num_points;
    let mut k = 0;
    while delta > ((BASE - TMIN) * TMAX) / 2 {
        delta /= BASE - TMIN;
        k += BASE;
    }
    k + (((BASE - TMIN + 1) * delta) / (delta + SKEW))
}

const fn encode_digit(d: u32) -> Option<char> {
    const ALPHABET: &[u8; 36] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    if d < 36 {
        Some(ALPHABET[d as usize] as char)
    } else {
        None
    }
}

const fn decode_digit(byte: u8) -> Option<u32> {
    match byte {
        b'a'..=b'z' => Some((byte - b'a') as u32),
        b'A'..=b'Z' => Some((byte - b'A') as u32),
        b'0'..=b'9' => Some((byte - b'0') as u32 + 26),
        _ => None,
    }
}

/// Encodes a Unicode label into RFC 3492 Punycode (without the `xn--` ACE prefix).
///
/// Spec: RFC 3492 §6.3 (Encoding procedure).
///
/// # Errors
/// Returns [`IdnaError::Overflow`] if input causes integer overflow.
pub fn encode(input: &str) -> Result<String, IdnaError> {
    let code_points: Vec<u32> = input.chars().map(u32::from).collect();
    let mut out = String::with_capacity(input.len());

    for &cp in &code_points {
        if cp < INITIAL_N {
            let ch = char::from_u32(cp).ok_or(IdnaError::InvalidPunycode)?;
            out.push(ch);
        }
    }

    let basic_count = u32::try_from(out.len()).map_err(|_| IdnaError::Overflow)?;
    let total_count = u32::try_from(code_points.len()).map_err(|_| IdnaError::Overflow)?;
    let mut handled = basic_count;

    if basic_count > 0 {
        out.push('-');
    }

    let mut current_cp = INITIAL_N;
    let mut delta: u32 = 0;
    let mut bias = INITIAL_BIAS;

    while handled < total_count {
        let mut next_cp = u32::MAX;
        for &cp in &code_points {
            if cp >= current_cp && cp < next_cp {
                next_cp = cp;
            }
        }
        if next_cp == u32::MAX {
            return Err(IdnaError::InvalidPunycode);
        }

        let step = (next_cp - current_cp)
            .checked_mul(handled.checked_add(1).ok_or(IdnaError::Overflow)?)
            .ok_or(IdnaError::Overflow)?;
        delta = delta.checked_add(step).ok_or(IdnaError::Overflow)?;
        current_cp = next_cp;

        for &cp in &code_points {
            if cp < current_cp {
                delta = delta.checked_add(1).ok_or(IdnaError::Overflow)?;
            } else if cp == current_cp {
                let mut quotient = delta;
                let mut step_k = BASE;
                loop {
                    let threshold = if step_k <= bias {
                        TMIN
                    } else if step_k >= bias + TMAX {
                        TMAX
                    } else {
                        step_k - bias
                    };
                    if quotient < threshold {
                        break;
                    }
                    let digit = threshold + ((quotient - threshold) % (BASE - threshold));
                    out.push(encode_digit(digit).ok_or(IdnaError::InvalidPunycode)?);
                    quotient = (quotient - threshold) / (BASE - threshold);
                    step_k = step_k.checked_add(BASE).ok_or(IdnaError::Overflow)?;
                }
                out.push(encode_digit(quotient).ok_or(IdnaError::InvalidPunycode)?);
                bias = adapt(delta, handled + 1, handled == basic_count);
                delta = 0;
                handled += 1;
            }
        }

        delta = delta.checked_add(1).ok_or(IdnaError::Overflow)?;
        current_cp = current_cp.checked_add(1).ok_or(IdnaError::Overflow)?;
    }

    Ok(out)
}

/// Decodes an RFC 3492 Punycode payload (without the `xn--` ACE prefix) into Unicode.
///
/// Spec: RFC 3492 §6.2 (Decoding procedure).
///
/// # Errors
/// Returns [`IdnaError`] if the Punycode stream is malformed or overflows.
pub fn decode(input: &str) -> Result<String, IdnaError> {
    if !input.is_ascii() {
        return Err(IdnaError::InvalidPunycode);
    }

    let bytes = input.as_bytes();
    let (basic_part, encoded_part) = match bytes.iter().rposition(|&b| b == b'-') {
        Some(pos) => (&bytes[..pos], &bytes[pos + 1..]),
        None => (&bytes[..0], bytes),
    };

    let mut out: Vec<char> = Vec::with_capacity(bytes.len());
    for &b in basic_part {
        if b >= 0x80 {
            return Err(IdnaError::InvalidPunycode);
        }
        out.push(char::from(b));
    }

    let mut current_cp = INITIAL_N;
    let mut insert_index: u32 = 0;
    let mut bias = INITIAL_BIAS;
    let mut idx = 0;

    while idx < encoded_part.len() {
        let old_index = insert_index;
        let mut weight: u32 = 1;
        let mut step_k = BASE;
        loop {
            if idx >= encoded_part.len() {
                return Err(IdnaError::InvalidPunycode);
            }
            let digit = decode_digit(encoded_part[idx]).ok_or(IdnaError::InvalidPunycode)?;
            idx += 1;

            let scaled = digit.checked_mul(weight).ok_or(IdnaError::Overflow)?;
            insert_index = insert_index
                .checked_add(scaled)
                .ok_or(IdnaError::Overflow)?;

            let threshold = if step_k <= bias {
                TMIN
            } else if step_k >= bias + TMAX {
                TMAX
            } else {
                step_k - bias
            };
            if digit < threshold {
                break;
            }
            weight = weight
                .checked_mul(BASE - threshold)
                .ok_or(IdnaError::Overflow)?;
            step_k = step_k.checked_add(BASE).ok_or(IdnaError::Overflow)?;
        }

        let next_len = u32::try_from(out.len())
            .ok()
            .and_then(|l| l.checked_add(1))
            .ok_or(IdnaError::Overflow)?;
        bias = adapt(insert_index - old_index, next_len, old_index == 0);
        current_cp = current_cp
            .checked_add(insert_index / next_len)
            .ok_or(IdnaError::Overflow)?;
        insert_index %= next_len;

        if current_cp < INITIAL_N {
            return Err(IdnaError::InvalidPunycode);
        }
        let ch = char::from_u32(current_cp).ok_or(IdnaError::InvalidPunycode)?;
        let insert_at = usize::try_from(insert_index).map_err(|_| IdnaError::Overflow)?;
        out.insert(insert_at, ch);
        insert_index = insert_index.checked_add(1).ok_or(IdnaError::Overflow)?;
    }

    Ok(out.into_iter().collect())
}

/// Returns `true` if `ch` is a UTS #46 label separator dot.
const fn is_label_separator(ch: char) -> bool {
    matches!(ch, '.' | '\u{3002}' | '\u{FF0E}' | '\u{FF61}')
}

/// Returns `true` if `ch` is disallowed as a Unicode IDNA label character (e.g., disallowed
/// control/whitespace or URL forbidden domain code points).
const fn is_disallowed_domain_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{0000}'
            ..='\u{0020}'
                | '#'
                | '%'
                | '/'
                | ':'
                | '<'
                | '>'
                | '?'
                | '@'
                | '['
                | '\\'
                | ']'
                | '^'
                | '|'
                | '\u{007F}'
                | '\u{FFFD}'
    )
}

/// Converts a domain name into its ASCII ACE representation per WHATWG URL §3.3 (`domain to ASCII`).
///
/// Spec: WHATWG URL §3.3 (domain to ASCII) & UTS #46.
///
/// # Errors
/// Returns [`IdnaError`] if any label fails Punycode decoding/encoding or validity checks.
pub fn domain_to_ascii(domain: &str, be_strict: bool) -> Result<String, IdnaError> {
    if domain.is_empty() {
        return Err(IdnaError::InvalidDomainLabel);
    }

    // Fast path for pure ASCII domains without `xn--` prefixes and without uppercase.
    if domain.is_ascii() && !domain.contains("xn--") && !domain.contains("XN--") {
        let lower = domain.to_ascii_lowercase();
        if !lower.contains("xn--") {
            validate_ascii_domain(&lower, be_strict)?;
            return Ok(lower);
        }
    }

    let mut labels = Vec::new();
    for raw_label in domain.split(is_label_separator) {
        let mapped = map_label(raw_label)?;
        let ascii_label = if mapped.is_ascii() {
            if let Some(puny) = mapped.strip_prefix("xn--") {
                if puny.is_empty() {
                    return Err(IdnaError::InvalidPunycode);
                }
                let decoded = decode(puny)?;
                // Verify decoded label contains at least one non-ASCII char and no disallowed chars.
                if decoded.is_ascii()
                    || decoded
                        .chars()
                        .any(|c| is_disallowed_domain_char(c) || is_label_separator(c))
                {
                    return Err(IdnaError::InvalidPunycode);
                }
                // Re-encode check ensures canonical Punycode validity.
                let reencoded = encode(&decoded)?;
                if reencoded != puny {
                    return Err(IdnaError::InvalidPunycode);
                }
            }
            mapped
        } else {
            // Do not allow an unencoded label that already starts with `xn--`.
            if mapped.starts_with("xn--") {
                return Err(IdnaError::InvalidDomainLabel);
            }
            let encoded = encode(&mapped)?;
            format!("xn--{encoded}")
        };

        if be_strict {
            validate_strict_label(&ascii_label)?;
        }
        labels.push(ascii_label);
    }

    let result = labels.join(".");
    if result.is_empty() {
        return Err(IdnaError::InvalidDomainLabel);
    }
    if be_strict {
        let check_len = result.strip_suffix('.').unwrap_or(&result);
        if check_len.len() > 253 {
            return Err(IdnaError::InvalidDomainLabel);
        }
    }
    Ok(result)
}

/// Converts a domain name into its Unicode display form per WHATWG URL §3.3 (`domain to Unicode`).
///
/// Spec: WHATWG URL §3.3 (domain to Unicode).
#[must_use]
pub fn domain_to_unicode(domain: &str) -> String {
    domain
        .split(is_label_separator)
        .map(|label| {
            let lower = label.to_lowercase();
            if let Some(puny) = lower.strip_prefix("xn--")
                && let Ok(decoded) = decode(puny)
                && !decoded.is_ascii()
            {
                return decoded;
            }
            lower
        })
        .collect::<Vec<_>>()
        .join(".")
}

fn map_label(raw: &str) -> Result<String, IdnaError> {
    let mut mapped = String::with_capacity(raw.len());
    for ch in raw.chars() {
        // UTS #46 default-ignorable soft hyphen (U+00AD) is mapped away.
        if ch == '\u{00AD}' {
            continue;
        }
        for lower_ch in ch.to_lowercase() {
            if is_disallowed_domain_char(lower_ch) {
                return Err(IdnaError::InvalidDomainLabel);
            }
            mapped.push(lower_ch);
        }
    }
    Ok(mapped)
}

fn validate_ascii_domain(domain: &str, be_strict: bool) -> Result<(), IdnaError> {
    if domain.chars().any(is_disallowed_domain_char) {
        return Err(IdnaError::InvalidDomainLabel);
    }
    if be_strict {
        let check_len = domain.strip_suffix('.').unwrap_or(domain);
        if check_len.len() > 253 {
            return Err(IdnaError::InvalidDomainLabel);
        }
        for label in domain.split('.') {
            if !label.is_empty() {
                validate_strict_label(label)?;
            }
        }
    }
    Ok(())
}

fn validate_strict_label(label: &str) -> Result<(), IdnaError> {
    if label.len() > 63 {
        return Err(IdnaError::InvalidDomainLabel);
    }
    let bytes = label.as_bytes();
    if bytes.first() == Some(&b'-') || bytes.last() == Some(&b'-') {
        return Err(IdnaError::InvalidDomainLabel);
    }
    if bytes.len() >= 4 && bytes[2] == b'-' && bytes[3] == b'-' && !label.starts_with("xn--") {
        return Err(IdnaError::InvalidDomainLabel);
    }
    if !bytes
        .iter()
        .all(|&b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err(IdnaError::InvalidDomainLabel);
    }
    Ok(())
}
