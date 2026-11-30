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
#[must_use]
pub fn connect_request(
    authority_host: &str,
    authority_port: u16,
    extra_headers: &[(String, String)],
) -> Vec<u8> {
    let mut out = format!(
        "CONNECT {authority_host}:{authority_port} HTTP/1.1\r\nHost: {authority_host}:{authority_port}\r\n"
    );
    for (name, value) in extra_headers {
        out.push_str(&format!("{name}: {value}\r\n"));
    }
    out.push_str("\r\n");
    out.into_bytes()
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
#[must_use]
pub fn socks5_userpass_auth(username: &str, password: &str) -> Vec<u8> {
    let mut out = vec![0x01, u8::try_from(username.len().min(255)).unwrap_or(0)];
    out.extend_from_slice(&username.as_bytes()[..username.len().min(255)]);
    out.push(u8::try_from(password.len().min(255)).unwrap_or(0));
    out.extend_from_slice(&password.as_bytes()[..password.len().min(255)]);
    out
}

/// CONNECT request for a domain or IP target. Spec: RFC 1928 §5.
#[must_use]
pub fn socks5_connect_request(host: &str, port: u16) -> Vec<u8> {
    let mut out = vec![0x05, 0x01, 0x00];
    if let Ok(ipv4) = host.parse::<std::net::Ipv4Addr>() {
        out.push(0x01);
        out.extend_from_slice(&ipv4.octets());
    } else if let Ok(ipv6) = host.parse::<std::net::Ipv6Addr>() {
        out.push(0x04);
        out.extend_from_slice(&ipv6.octets());
    } else {
        out.push(0x03);
        out.push(u8::try_from(host.len().min(255)).unwrap_or(0));
        out.extend_from_slice(&host.as_bytes()[..host.len().min(255)]);
    }
    out.extend_from_slice(&port.to_be_bytes());
    out
}

/// Validates the CONNECT reply. Spec: RFC 1928 §6 reply codes.
///
/// # Errors
/// Returns [`ProxyError::SocksFailure`] with the reply code or malformed-response errors.
pub fn socks5_connect_reply(response: &[u8]) -> Result<(), ProxyError> {
    if response.len() < 4 || response.first() != Some(&0x05) {
        return Err(ProxyError::MalformedResponse);
    }
    let rep = response.get(1).copied().unwrap_or(0x01);
    if rep != 0 {
        return Err(ProxyError::SocksFailure(rep));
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
        let req = socks5_connect_request("example.com", 443);
        assert_eq!(req.first(), Some(&0x05));
        assert_eq!(req.get(3), Some(&0x03)); // domain form
        assert_eq!(req.last(), Some(&0xBB)); // 443 low byte
        assert!(socks5_connect_reply(&[0x05, 0x00, 0x00, 0x01]).is_ok());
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
        );
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.starts_with("CONNECT example.com:443 HTTP/1.1\r\n"));
        assert!(text.contains("Proxy-Authorization: Basic x\r\n"));
        assert!(text.ends_with("\r\n\r\n"));
    }
}
