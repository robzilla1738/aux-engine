//! Proxy protocol codecs: HTTP CONNECT (RFC 9110 §9.3.6), SOCKS5 (RFC 1928/1929),
//! and PAC file endpoint resolution hooks.
//!
//! Aux Engine implements the client half of each wire protocol itself; PAC
//! evaluation requires a JavaScript engine and is exposed as a host hook.

use std::fmt;

/// Proxy configuration for one origin lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProxyConfig {
    /// Direct connection.
    Direct,
    /// HTTP CONNECT proxy `host:port`.
    HttpConnect { host: String, port: u16 },
    /// SOCKS5 proxy `host:port`.
    Socks5 { host: String, port: u16 },
}

/// PAC resolution hook implemented by the embedder's JS engine.
/// Input is the PAC file source plus target URL/host; output follows
/// `FindProxyForURL` return grammar (`DIRECT`, `PROXY host:port`, `SOCKS5 host:port`).
pub trait PacEvaluator: core::fmt::Debug + Send + Sync {
    /// Evaluates `FindProxyForURL(url, host)`.
    fn find_proxy_for_url(
        &self,
        pac_source: &str,
        url: &str,
        host: &str,
    ) -> Result<String, ProxyError>;
}

/// Proxy errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProxyError {
    /// PAC evaluation failed.
    PacFailed(String),
    /// Malformed PAC result string.
    InvalidPacResult(String),
    /// SOCKS5 failure reply code.
    SocksFailure(u8),
    /// Truncated or malformed proxy response.
    MalformedResponse,
    /// Hostname or credential exceeds the 255-octet wire limit or is empty.
    /// RFC 1928/1929 length fields are one octet; silently truncating
    /// security-relevant input is never acceptable.
    InputTooLong,
    /// CONNECT authority or header bytes would inject control characters (CR/LF/NUL).
    InvalidAuthority,
}

impl fmt::Display for ProxyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "proxy error: {self:?}")
    }
}
impl std::error::Error for ProxyError {}

/// Parses the first usable entry of a `FindProxyForURL` result.
///
/// Spec: PAC return-value grammar (Netscape spec; entries separated by `;`).
///
/// # Errors
/// Returns [`ProxyError::InvalidPacResult`] for unknown directives or bad endpoints.
pub fn parse_pac_result(result: &str) -> Result<ProxyConfig, ProxyError> {
    for entry in result.split(';') {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let upper = entry.to_ascii_uppercase();
        if upper == "DIRECT" {
            return Ok(ProxyConfig::Direct);
        }
        for (prefix, is_socks) in [("PROXY ", false), ("SOCKS5 ", true), ("SOCKS ", true)] {
            if let Some(endpoint) = upper
                .strip_prefix(prefix)
                .or_else(|| entry.strip_prefix(prefix))
            {
                let (host, port) = endpoint
                    .split_once(':')
                    .ok_or_else(|| ProxyError::InvalidPacResult(entry.to_owned()))?;
                let port: u16 = port
                    .parse()
                    .map_err(|_| ProxyError::InvalidPacResult(entry.to_owned()))?;
                return Ok(if is_socks {
                    ProxyConfig::Socks5 {
                        host: host.to_ascii_lowercase(),
                        port,
                    }
                } else {
                    ProxyConfig::HttpConnect {
                        host: host.to_ascii_lowercase(),
                        port,
                    }
                });
            }
        }
    }
    Err(ProxyError::InvalidPacResult(result.to_owned()))
}

/// Builds an HTTP CONNECT request head. Spec: RFC 9110 §9.3.6 — authority-form target.
pub fn connect_request(
    authority_host: &str,
    authority_port: u16,
    extra_headers: &[(String, String)],
) -> Result<Vec<u8>, ProxyError> {
    // CRLF injection validation: the authority host is interpolated into both
    // the request line and the Host header. A host containing CR/LF/NUL or other
    // control bytes would smuggle attacker-chosen header lines through the proxy
    // (e.g. `example.com\r\nX-Injected: yes`). Header names must be tokens and
    // values must not contain CR/LF either — the infallible previous signature
    // made rejection impossible by construction.
    fn has_ctl(input: &str) -> bool {
        input
            .bytes()
            .any(|b| matches!(b, 0x00..=0x1F | 0x7F) || b == b' ')
    }
    if authority_host.is_empty() || has_ctl(authority_host) {
        return Err(ProxyError::InvalidAuthority);
    }
    for (name, value) in extra_headers {
        let name_ok = !name.is_empty()
            && name.bytes().all(|b| {
                matches!(b, b'!' | b'#'..=b'\'' | b'*' | b'+' | b'-' | b'.' | b'^' | b'_' | b'`' | b'|' | b'~' | b'0'..=b'9' | b'a'..=b'z' | b'A'..=b'Z')
            });
        if !name_ok || value.bytes().any(|b| matches!(b, b'\r' | b'\n' | 0x00)) {
            return Err(ProxyError::InvalidAuthority);
        }
    }
    let mut out = format!(
        "CONNECT {authority_host}:{authority_port} HTTP/1.1\r\nHost: {authority_host}:{authority_port}\r\n"
    );
    for (name, value) in extra_headers {
        use std::fmt::Write as _;
        let _ = write!(out, "{name}: {value}\r\n");
    }
    out.push_str("\r\n");
    Ok(out.into_bytes())
}

/// SOCKS5 client handshake/connection codec. Spec: RFC 1928 §3–§6, RFC 1929 auth.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Socks5State {
    Greeting,
    Authenticating,
    Connecting,
    Established,
}

/// Builds the initial methods-offer greeting (no-auth + optional username/password).
#[must_use]
pub fn socks5_greeting(offer_userpass: bool) -> Vec<u8> {
    if offer_userpass {
        vec![0x05, 0x02, 0x00, 0x02]
    } else {
        vec![0x05, 0x01, 0x00]
    }
}

/// Validates the server's method selection. Returns the selected method.
///
/// # Errors
/// Returns [`ProxyError::MalformedResponse`] for invalid bytes, failure for `0xFF`.
pub fn socks5_method_selected(response: &[u8]) -> Result<u8, ProxyError> {
    if response.len() < 2 || response.first() != Some(&0x05) {
        return Err(ProxyError::MalformedResponse);
    }
    let method = response.get(1).copied().unwrap_or(0xFF);
    if method == 0xFF {
        return Err(ProxyError::SocksFailure(0xFF));
    }
    Ok(method)
}

/// RFC 1929 username/password subnegotiation request.
///
/// # Errors
/// Returns [`ProxyError::InputTooLong`] when either credential is empty or
/// exceeds 255 octets — the one-octet ULEN/PLEN fields cannot represent it,
/// and truncating credentials would silently authenticate as the wrong identity.
pub fn socks5_userpass_auth(username: &str, password: &str) -> Result<Vec<u8>, ProxyError> {
    if username.is_empty() || username.len() > 255 || password.is_empty() || password.len() > 255 {
        return Err(ProxyError::InputTooLong);
    }
    let mut out = vec![
        0x01,
        u8::try_from(username.len()).map_err(|_| ProxyError::InputTooLong)?,
    ];
    out.extend_from_slice(username.as_bytes());
    out.push(u8::try_from(password.len()).map_err(|_| ProxyError::InputTooLong)?);
    out.extend_from_slice(password.as_bytes());
    Ok(out)
}

/// CONNECT request for a domain or IP target. Spec: RFC 1928 §5.
///
/// # Errors
/// Returns [`ProxyError::InputTooLong`] when the hostname is empty or exceeds
/// 255 octets — truncating it would silently connect to a different host,
/// which is a security-relevant mutation.
pub fn socks5_connect_request(host: &str, port: u16) -> Result<Vec<u8>, ProxyError> {
    let mut out = vec![0x05, 0x01, 0x00];
    if let Ok(ipv4) = host.parse::<std::net::Ipv4Addr>() {
        out.push(0x01);
        out.extend_from_slice(&ipv4.octets());
    } else if let Ok(ipv6) = host.parse::<std::net::Ipv6Addr>() {
        out.push(0x04);
        out.extend_from_slice(&ipv6.octets());
    } else {
        if host.is_empty() || host.len() > 255 {
            return Err(ProxyError::InputTooLong);
        }
        out.push(0x03);
        out.push(u8::try_from(host.len()).map_err(|_| ProxyError::InputTooLong)?);
        out.extend_from_slice(host.as_bytes());
    }
    out.extend_from_slice(&port.to_be_bytes());
    Ok(out)
}

/// Validates the CONNECT reply. Spec: RFC 1928 §6 reply codes.
///
/// # Errors
/// Returns [`ProxyError::SocksFailure`] with the reply code or malformed-response errors.
pub fn socks5_connect_reply(response: &[u8]) -> Result<(), ProxyError> {
    // RFC 1928 §6: the reply is VER/REP/RSV/ATYP followed by the bound address
    // whose length depends on ATYP — IPv4: 4+4+2, domain: 4+1+len+2, IPv6:
    // 4+16+2. Accepting a 4-byte header as a complete success reply treats a
    // TRUNCATED reply as established, after which the client would speak TLS or
    // HTTP into a broken tunnel.
    if response.len() < 4 || response.first() != Some(&0x05) {
        return Err(ProxyError::MalformedResponse);
    }
    let rep = response.get(1).copied().unwrap_or(0x01);
    if rep != 0 {
        return Err(ProxyError::SocksFailure(rep));
    }
    if response.get(2) != Some(&0x00) {
        return Err(ProxyError::MalformedResponse);
    }
    let required = match response.get(3).copied() {
        Some(0x01) => 4usize.saturating_add(4).saturating_add(2),
        Some(0x04) => 4usize.saturating_add(16).saturating_add(2),
        Some(0x03) => {
            let name_len = usize::from(
                response
                    .get(4)
                    .copied()
                    .ok_or(ProxyError::MalformedResponse)?,
            );
            4usize
                .saturating_add(1)
                .saturating_add(name_len)
                .saturating_add(2)
        }
        _ => return Err(ProxyError::MalformedResponse),
    };
    if response.len() < required {
        return Err(ProxyError::MalformedResponse);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pac_results() -> Result<(), ProxyError> {
        assert_eq!(parse_pac_result("DIRECT")?, ProxyConfig::Direct);
        assert_eq!(
            parse_pac_result("PROXY proxy.example:8080; DIRECT")?,
            ProxyConfig::HttpConnect {
                host: "proxy.example".to_owned(),
                port: 8080
            }
        );
        assert_eq!(
            parse_pac_result("SOCKS5 socks.example:1080")?,
            ProxyConfig::Socks5 {
                host: "socks.example".to_owned(),
                port: 1080
            }
        );
        assert!(parse_pac_result("GARBAGE").is_err());
        Ok(())
    }

    #[test]
    fn socks5_wire_shapes() -> Result<(), ProxyError> {
        assert_eq!(socks5_greeting(false), vec![0x05, 0x01, 0x00]);
        assert_eq!(socks5_method_selected(&[0x05, 0x00])?, 0);
        assert!(matches!(
            socks5_method_selected(&[0x05, 0xFF]),
            Err(ProxyError::SocksFailure(0xFF))
        ));
        let req = socks5_connect_request("example.com", 443).unwrap_or_default();
        assert_eq!(req.first(), Some(&0x05));
        assert_eq!(req.get(3), Some(&0x03)); // domain form
        assert_eq!(req.last(), Some(&0xBB)); // 443 low byte
        // RFC 1928 §6: a bare VER/REP/RSV/ATYP header with no bound address is
        // TRUNCATED, not a success — the tunnel must not be treated as established.
        assert!(matches!(
            socks5_connect_reply(&[0x05, 0x00, 0x00, 0x01]),
            Err(ProxyError::MalformedResponse)
        ));
        // Complete IPv4-form success reply (4 + 4 + 2 bytes) is accepted.
        assert!(socks5_connect_reply(&[0x05, 0x00, 0x00, 0x01, 127, 0, 0, 1, 0, 80]).is_ok());
        // Complete domain-form success reply: len 3 "abc" + port.
        assert!(
            socks5_connect_reply(&[0x05, 0x00, 0x00, 0x03, 3, b'a', b'b', b'c', 0, 80]).is_ok()
        );
        assert!(matches!(
            socks5_connect_reply(&[0x05, 0x05, 0x00, 0x01]),
            Err(ProxyError::SocksFailure(5))
        ));
        Ok(())
    }

    #[test]
    fn connect_request_shape() {
        let bytes = connect_request(
            "example.com",
            443,
            &[("Proxy-Authorization".to_owned(), "Basic x".to_owned())],
        )
        .unwrap_or_default();
        assert!(!bytes.is_empty(), "CONNECT request must serialize");
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.starts_with("CONNECT example.com:443 HTTP/1.1\r\n"));
        assert!(text.contains("Proxy-Authorization: Basic x\r\n"));
        assert!(text.ends_with("\r\n\r\n"));
    }

    #[test]
    fn socks5_over_limit_inputs_error_instead_of_truncating() {
        // RFC 1928/1929 use one-octet length fields: 256-octet inputs cannot be
        // represented. Silently truncating them would target the wrong host or
        // authenticate with the wrong credentials — both must be hard errors.
        let long_host = "a".repeat(256) + ".example.com";
        assert_eq!(
            socks5_connect_request(&long_host, 443).map(|_| ()),
            Err(ProxyError::InputTooLong)
        );
        assert_eq!(
            socks5_connect_request("", 443).map(|_| ()),
            Err(ProxyError::InputTooLong)
        );
        let long_user = "u".repeat(256);
        assert_eq!(
            socks5_userpass_auth(&long_user, "pw").map(|_| ()),
            Err(ProxyError::InputTooLong)
        );
        assert_eq!(
            socks5_userpass_auth("user", &"p".repeat(300)).map(|_| ()),
            Err(ProxyError::InputTooLong)
        );
        assert_eq!(
            socks5_userpass_auth("", "pw").map(|_| ()),
            Err(ProxyError::InputTooLong)
        );
        // Boundary: exactly 255 octets remains legal.
        let max_host = "h".repeat(255);
        assert!(socks5_connect_request(&max_host, 443).is_ok());
        assert!(socks5_userpass_auth(&"u".repeat(255), "pw").is_ok());
    }

    #[test]
    fn connect_authority_rejects_crlf_injection() {
        // Smuggling regression: a host containing CR/LF used to interpolate raw
        // into the request line, injecting attacker-chosen headers into the
        // proxy tunnel setup.
        let injected = connect_request("example.com\r\nX-Injected: yes", 443, &[]);
        assert!(matches!(injected, Err(ProxyError::InvalidAuthority)));
        let nul = connect_request("example.com\0.evil", 443, &[]);
        assert!(matches!(nul, Err(ProxyError::InvalidAuthority)));
        // Header values carrying CR/LF are rejected as well.
        let bad_header = connect_request(
            "example.com",
            443,
            &[("X-Test".to_owned(), "a\r\nInjected: yes".to_owned())],
        );
        assert!(matches!(bad_header, Err(ProxyError::InvalidAuthority)));
        // Legal inputs still produce well-formed requests.
        let ok = connect_request("example.com", 443, &[]);
        assert!(ok.is_ok_and(|bytes| {
            String::from_utf8_lossy(&bytes).starts_with("CONNECT example.com:443 HTTP/1.1\r\n")
        }));
    }

    #[test]
    fn socks5_reply_validates_atyp_dependent_length() {
        // Truncated success replies must not establish tunnels.
        assert!(socks5_connect_reply(&[0x05, 0x00, 0x00, 0x01, 127, 0, 0, 1]).is_err());
        // IPv6 form: 4 + 16 + 2 = 22 bytes.
        let mut v6 = vec![0x05, 0x00, 0x00, 0x04];
        v6.extend([0u8; 16]);
        v6.extend([0, 80]);
        assert!(socks5_connect_reply(&v6).is_ok());
        assert!(socks5_connect_reply(&v6[..20]).is_err());
        // Reserved byte must be zero.
        assert!(socks5_connect_reply(&[0x05, 0x00, 0x01, 0x01, 127, 0, 0, 1, 0, 80]).is_err());
        // Unknown ATYP is malformed.
        assert!(socks5_connect_reply(&[0x05, 0x00, 0x00, 0x09, 0, 0, 0, 0, 0, 0]).is_err());
    }
}
