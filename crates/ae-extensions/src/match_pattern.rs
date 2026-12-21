//! Chrome extension match patterns.
//!
//! Spec: Chrome Extensions "Match patterns"
//! (<https://developer.chrome.com/docs/extensions/develop/concepts/match-patterns>).
//! A pattern is `<scheme>://<host><path>`. Supported schemes are `http`,
//! `https`, `file`, `ftp`, and `*` (which matches `http` and `https`). The host
//! is ignored for `file`, may be `*`, an exact host, or `*.example.com` which
//! matches `example.com` and every subdomain. Ports are not part of a match
//! pattern and are ignored when matching. The path must start with `/` and `*`
//! matches any run of characters.

use std::fmt;

use crate::error::ExtensionError;

const MAX_PATTERN_LEN: usize = 4096;

/// Scheme component of a Chrome match pattern.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PatternScheme {
    /// `http`.
    Http,
    /// `https`.
    Https,
    /// `*` — matches both `http` and `https`.
    HttpOrHttps,
    /// `file`.
    File,
    /// `ftp`.
    Ftp,
}

/// Host component of a Chrome match pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostPattern {
    /// `*` — any host.
    Any,
    /// Exact hostname.
    Exact(String),
    /// `*.example.com` — `example.com` and all its subdomains.
    Subdomains(String),
}

/// One compiled Chrome extension match pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchPattern {
    all_urls: bool,
    scheme: PatternScheme,
    host: HostPattern,
    path: String,
}

impl MatchPattern {
    /// Parses and validates a Chrome match pattern.
    ///
    /// # Errors
    /// Returns [`ExtensionError::InvalidFilter`] when the pattern is empty,
    /// too long, uses an unsupported scheme, carries a port or credentials, or
    /// has a path that does not begin with `/`.
    pub fn parse(pattern: &str) -> Result<Self, ExtensionError> {
        if pattern.is_empty() || pattern.len() > MAX_PATTERN_LEN {
            return Err(ExtensionError::InvalidFilter);
        }
        if pattern == "<all_urls>" {
            return Ok(Self {
                all_urls: true,
                scheme: PatternScheme::HttpOrHttps,
                host: HostPattern::Any,
                path: "/*".to_owned(),
            });
        }
        let Some((scheme_text, rest)) = pattern.split_once("://") else {
            return Err(ExtensionError::InvalidFilter);
        };
        let scheme = match scheme_text {
            "http" => PatternScheme::Http,
            "https" => PatternScheme::Https,
            "*" => PatternScheme::HttpOrHttps,
            "file" => PatternScheme::File,
            "ftp" => PatternScheme::Ftp,
            _ => return Err(ExtensionError::InvalidFilter),
        };
        let path_start = rest.find('/').ok_or(ExtensionError::InvalidFilter)?;
        let (authority, path) = rest.split_at(path_start);
        if !path.starts_with('/') {
            return Err(ExtensionError::InvalidFilter);
        }
        let host = if scheme == PatternScheme::File {
            if !authority.is_empty() {
                return Err(ExtensionError::InvalidFilter);
            }
            HostPattern::Any
        } else {
            parse_host(authority)?
        };
        Ok(Self {
            all_urls: false,
            scheme,
            host,
            path: path.to_ascii_lowercase(),
        })
    }

    /// Whether this pattern matches `url`.
    #[must_use]
    pub fn matches(&self, url: &str) -> bool {
        if url.len() > 8192 {
            return false;
        }
        let Some((scheme, rest)) = url.split_once("://") else {
            return false;
        };
        let parsed_scheme = scheme.to_ascii_lowercase();
        let all_scheme =
            self.all_urls && matches!(parsed_scheme.as_str(), "http" | "https" | "file" | "ftp");
        if !all_scheme && !self.scheme_matches(&parsed_scheme) {
            return false;
        }
        if self.scheme == PatternScheme::File || parsed_scheme == "file" {
            return self.glob_matches(rest);
        }
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let authority = rest.get(..end).unwrap_or("");
        let path_and_query = rest.get(end..).unwrap_or("/");
        let host = authority_host(authority);
        if !self.host_matches(host) {
            return false;
        }
        let target = if path_and_query.is_empty() {
            "/"
        } else {
            path_and_query
        };
        let lower = target.to_ascii_lowercase();
        // A match pattern's path matches path + query; a fragment is not sent
        // to servers and is not part of a navigation request URL match.
        let without_fragment = lower.split('#').next().unwrap_or(&lower);
        self.glob_matches(without_fragment)
    }

    fn scheme_matches(&self, scheme: &str) -> bool {
        match self.scheme {
            PatternScheme::Http => scheme == "http",
            PatternScheme::Https => scheme == "https",
            PatternScheme::HttpOrHttps => matches!(scheme, "http" | "https"),
            PatternScheme::File => scheme == "file",
            PatternScheme::Ftp => scheme == "ftp",
        }
    }

    fn host_matches(&self, host: &str) -> bool {
        let host = host.to_ascii_lowercase();
        match &self.host {
            HostPattern::Any => !host.is_empty(),
            HostPattern::Exact(expected) => host == *expected,
            HostPattern::Subdomains(base) => {
                host == *base
                    || host
                        .strip_suffix(base.as_str())
                        .is_some_and(|prefix| prefix.ends_with('.'))
            }
        }
    }

    fn glob_matches(&self, target: &str) -> bool {
        glob_match(self.path.as_bytes(), target.as_bytes())
    }
}

impl fmt::Display for MatchPattern {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.all_urls {
            return formatter.write_str("<all_urls>");
        }
        let scheme = match self.scheme {
            PatternScheme::Http => "http",
            PatternScheme::Https => "https",
            PatternScheme::HttpOrHttps => "*",
            PatternScheme::File => "file",
            PatternScheme::Ftp => "ftp",
        };
        let host = match &self.host {
            HostPattern::Any => "*",
            HostPattern::Exact(host) => host.as_str(),
            HostPattern::Subdomains(host) => {
                formatter.write_str(scheme)?;
                formatter.write_str("://*.")?;
                formatter.write_str(host)?;
                return formatter.write_str(&self.path);
            }
        };
        write!(formatter, "{scheme}://{host}{}", self.path)
    }
}

fn parse_host(authority: &str) -> Result<HostPattern, ExtensionError> {
    if authority.is_empty() || authority.contains('@') || authority.contains(':') {
        return Err(ExtensionError::InvalidFilter);
    }
    if authority == "*" {
        return Ok(HostPattern::Any);
    }
    let lower = authority.to_ascii_lowercase();
    if let Some(base) = lower.strip_prefix("*.") {
        validate_host(base)?;
        return Ok(HostPattern::Subdomains(base.to_owned()));
    }
    validate_host(&lower)?;
    Ok(HostPattern::Exact(lower))
}

fn validate_host(host: &str) -> Result<(), ExtensionError> {
    if host.is_empty() || host.len() > 253 {
        return Err(ExtensionError::InvalidFilter);
    }
    if host.starts_with('.') || host.ends_with('.') || host.contains("..") {
        return Err(ExtensionError::InvalidFilter);
    }
    let valid = host
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'));
    if valid {
        Ok(())
    } else {
        Err(ExtensionError::InvalidFilter)
    }
}

fn authority_host(authority: &str) -> &str {
    let without_userinfo = match authority.rfind('@') {
        Some(index) => authority.get(index + 1..).unwrap_or(authority),
        None => authority,
    };
    if without_userinfo.starts_with('[') {
        return without_userinfo
            .find(']')
            .and_then(|end| without_userinfo.get(..=end))
            .unwrap_or(without_userinfo);
    }
    match without_userinfo.rfind(':') {
        Some(index)
            if without_userinfo[index + 1..]
                .bytes()
                .all(|b| b.is_ascii_digit()) =>
        {
            without_userinfo.get(..index).unwrap_or(without_userinfo)
        }
        _ => without_userinfo,
    }
}

fn glob_match(pattern: &[u8], target: &[u8]) -> bool {
    let (mut p, mut t) = (0_usize, 0_usize);
    let mut star = None;
    let mut star_target = 0_usize;
    while t < target.len() {
        if p < pattern.len() && pattern[p] == b'*' {
            star = Some(p);
            p += 1;
            star_target = t;
        } else if p < pattern.len() && pattern[p] == target[t] {
            p += 1;
            t += 1;
        } else if let Some(star_pos) = star {
            p = star_pos + 1;
            star_target += 1;
            t = star_target;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == b'*' {
        p += 1;
    }
    p == pattern.len()
}

#[cfg(test)]
mod tests {
    use super::{MatchPattern, PatternScheme};

    #[test]
    fn schemes_hosts_ports_and_paths_follow_chrome_match_patterns() -> Result<(), String> {
        let all_http = MatchPattern::parse("*://*/*").map_err(|e| e.to_string())?;
        assert!(all_http.matches("http://example.com/"));
        assert!(all_http.matches("https://example.com/a/b?x=1"));
        assert!(!all_http.matches("ftp://example.com/"));
        assert!(!all_http.matches("file:///tmp/a.html"));
        assert_eq!(all_http.scheme, PatternScheme::HttpOrHttps);

        let sub = MatchPattern::parse("https://*.example.com/api/*").map_err(|e| e.to_string())?;
        assert!(sub.matches("https://example.com/api/v1"));
        assert!(sub.matches("https://a.example.com/api/v1"));
        assert!(sub.matches("https://a.b.example.com/api/v1"));
        assert!(!sub.matches("https://notexample.com/api/v1"));
        assert!(!sub.matches("http://a.example.com/api/v1"));
        assert!(!sub.matches("https://a.example.com/other"));

        let port = MatchPattern::parse("http://example.com/*").map_err(|e| e.to_string())?;
        assert!(port.matches("http://example.com:8080/x"));
        assert!(!port.matches("http://example.org/x"));

        let file = MatchPattern::parse("file:///*.html").map_err(|e| e.to_string())?;
        assert!(file.matches("file:///Users/me/page.html"));
        assert!(file.matches("file:///tmp/a.html"));
        assert!(!file.matches("file:///tmp/a.txt"));

        let all = MatchPattern::parse("<all_urls>").map_err(|e| e.to_string())?;
        assert!(all.matches("https://example.com/x"));
        assert!(all.matches("file:///tmp/a.html"));
        assert!(!all.matches("chrome://extensions/"));
        Ok(())
    }

    #[test]
    fn invalid_patterns_are_rejected() {
        for bad in [
            "",
            "example.com/*",
            "chrome://extensions/*",
            "https://",
            "https://example.com",
            "https://user@example.com/*",
            "https://example.com:443/*",
            "https://*.example.com:443/*",
            "file://host/path",
            "https://example..com/*",
        ] {
            assert!(MatchPattern::parse(bad).is_err(), "accepted {bad}");
        }
    }
}
