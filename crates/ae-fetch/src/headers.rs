//! Header, method and port rules.
//!
//! Spec: WHATWG Fetch §2.2 and §2.8.

/// RFC 9110 §5.6.2 HTTP token characters.
#[must_use]
pub fn is_valid_header_name(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
}

/// WHATWG Fetch §2.2.2 forbidden request-header check.
#[must_use]
pub fn is_forbidden_request_header(lower_name: &str, value: &str) -> bool {
    match lower_name {
        "accept-charset"
        | "accept-encoding"
        | "access-control-request-headers"
        | "access-control-request-method"
        | "access-control-request-private-network"
        | "connection"
        | "content-length"
        | "cookie"
        | "cookie2"
        | "date"
        | "dnt"
        | "expect"
        | "host"
        | "keep-alive"
        | "origin"
        | "referer"
        | "set-cookie"
        | "te"
        | "trailer"
        | "transfer-encoding"
        | "upgrade"
        | "via" => true,
        "x-http-method" | "x-http-method-override" | "x-method-override" => value
            .split(',')
            .map(|m| m.trim_matches(|c| matches!(c, ' ' | '\t' | '\r' | '\n')))
            .any(|m| {
                m.eq_ignore_ascii_case("CONNECT")
                    || m.eq_ignore_ascii_case("TRACE")
                    || m.eq_ignore_ascii_case("TRACK")
            }),
        _ => lower_name.starts_with("proxy-") || lower_name.starts_with("sec-"),
    }
}

fn is_cors_unsafe_request_header_byte(b: u8) -> bool {
    (b < 0x20 && b != 0x09)
        || matches!(
            b,
            b'"' | b'('
                | b')'
                | b':'
                | b'<'
                | b'>'
                | b'?'
                | b'@'
                | b'['
                | b'\\'
                | b']'
                | b'{'
                | b'}'
                | 0x7F
        )
}

#[must_use]
pub fn parse_simple_mime_essence(raw: &str) -> Option<String> {
    let trimmed = raw.trim_matches(|c| matches!(c, ' ' | '\t' | '\r' | '\n'));
    let (essence, params) = match trimmed.split_once(';') {
        Some((e, p)) => (e, Some(p)),
        None => (trimmed, None),
    };
    let (ty, sub) = essence.split_once('/')?;
    let ty = ty.trim_end_matches([' ', '\t']);
    if ty != essence.split_once('/')?.0 || !is_valid_header_name(ty) {
        return None;
    }
    let sub_trimmed = sub.trim_end_matches([' ', '\t', '\r', '\n']);
    if sub.starts_with([' ', '\t']) || !is_valid_header_name(sub_trimmed) {
        return None;
    }
    if let Some(rest) = params {
        for seg in rest.split(';') {
            let s = seg.trim_matches([' ', '\t', '\r', '\n']);
            if s.is_empty() {
                continue;
            }
            let Some((pk, pv)) = s.split_once('=') else {
                continue;
            };
            if pk.is_empty() || pk.ends_with([' ', '\t']) || !is_valid_header_name(pk) {
                continue;
            }
            if pv.starts_with('"') && !pv.ends_with('"') {
                return None;
            }
        }
    }
    Some(format!(
        "{}/{}",
        ty.to_ascii_lowercase(),
        sub_trimmed.to_ascii_lowercase()
    ))
}

/// Whether a `range` value is one byte range with a start: no suffix range and
/// no list of ranges.
///
/// Spec: WHATWG Fetch §2.2.2 (`range`) and RFC 9110 §14.1.
fn is_safelisted_byte_range(value: &str) -> bool {
    let Some((first, last)) = value
        .strip_prefix("bytes=")
        .and_then(|spec| spec.split_once('-'))
    else {
        return false;
    };
    let number = |text: &str| {
        text.bytes()
            .all(|byte| byte.is_ascii_digit())
            .then(|| text.parse::<u64>().ok())
            .flatten()
    };
    let Some(first) = number(first) else {
        return false;
    };
    last.is_empty() || number(last).is_some_and(|last| last >= first)
}

/// Whether `method` needs no preflight by itself.
///
/// Spec: WHATWG Fetch §2.2.1 (CORS-safelisted method).
#[must_use]
pub fn is_cors_safelisted_method(method: &str) -> bool {
    matches!(method, "GET" | "HEAD" | "POST")
}

/// WHATWG Fetch §2.2.2 CORS-safelisted request-header check (also used for
/// `no-cors` request guard and CORS preflight detection).
#[must_use]
pub fn is_cors_safelisted_request_header(lower_name: &str, value: &str) -> bool {
    if value.len() > 128 {
        return false;
    }
    match lower_name {
        "accept" => !value.bytes().any(is_cors_unsafe_request_header_byte),
        "accept-language" | "content-language" => value.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b' ' | b'*' | b',' | b'-' | b'.' | b';' | b'=')
        }),
        "content-type" => {
            if value.bytes().any(is_cors_unsafe_request_header_byte) {
                return false;
            }
            matches!(
                parse_simple_mime_essence(value).as_deref(),
                Some("application/x-www-form-urlencoded" | "multipart/form-data" | "text/plain")
            )
        }
        "range" => is_safelisted_byte_range(value),
        _ => false,
    }
}

#[must_use]
pub fn is_no_cors_safelisted_request_header(lower_name: &str, value: &str) -> bool {
    matches!(
        lower_name,
        "accept" | "accept-language" | "content-language" | "content-type"
    ) && is_cors_safelisted_request_header(lower_name, value)
}

/// WHATWG Fetch §2.8 bad ports list.
/// Whether `port` is on the Fetch bad-port list.
///
/// Spec: WHATWG Fetch §2.8.
#[must_use]
pub fn is_bad_port(port: u16) -> bool {
    matches!(
        port,
        1 | 7
            | 9
            | 11
            | 13
            | 15
            | 17
            | 19
            | 20
            | 21
            | 22
            | 23
            | 25
            | 37
            | 42
            | 43
            | 53
            | 69
            | 77
            | 79
            | 87
            | 95
            | 101..=104
            | 109..=111
            | 113
            | 115
            | 117
            | 119
            | 123
            | 135
            | 137
            | 139
            | 143
            | 161
            | 179
            | 389
            | 427
            | 465
            | 512..=515
            | 526
            | 530..=532
            | 540
            | 548
            | 554
            | 556
            | 563
            | 587
            | 601
            | 636
            | 989
            | 990
            | 993
            | 995
            | 1719
            | 1720
            | 1723
            | 2049
            | 3659
            | 4045
            | 4190
            | 5060
            | 5061
            | 6000..=6063
            | 6566
            | 6665..=6669
            | 6679
            | 6697
            | 10080
    )
}
