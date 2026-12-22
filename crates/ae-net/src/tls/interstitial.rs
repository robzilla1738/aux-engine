//! Honest blocking TLS certificate error interstitial model and HTML renderer.
//!
//! Never auto-proceeds past invalid certificates. Sets `allow_proceed = false`
//! for HSTS-protected origins (RFC 6797 §12.1), revoked certificates, missing CT,
//! weak cryptography, and ECH rejection.

use core::fmt::Write as _;

use super::exceptions::CertErrorCode;

/// Embedder-facing blocking certificate interstitial payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CertificateInterstitial {
    /// Target host name.
    pub host: String,
    /// Target TCP port.
    pub port: u16,
    /// Classified error code.
    pub error_code: CertErrorCode,
    /// Honest human-readable explanation of the failure.
    pub reason: String,
    /// SHA-256 fingerprint of the leaf certificate, if available.
    pub leaf_sha256: Option<[u8; 32]>,
    /// Whether HSTS forbids proceeding.
    pub hsts_active: bool,
    /// Whether the embedder may offer an explicit user exception action.
    pub allow_proceed: bool,
}

impl CertificateInterstitial {
    /// Constructs a blocking interstitial with honest `allow_proceed` gating.
    #[must_use]
    pub fn new(
        host: impl Into<String>,
        port: u16,
        error_code: CertErrorCode,
        reason: impl Into<String>,
        leaf_sha256: Option<[u8; 32]>,
        hsts_active: bool,
    ) -> Self {
        let allow_proceed = !hsts_active && error_code.is_overridable() && leaf_sha256.is_some();
        Self {
            host: host.into(),
            port,
            error_code,
            reason: reason.into(),
            leaf_sha256,
            hsts_active,
            allow_proceed,
        }
    }

    /// Formats the leaf fingerprint as lowercase colon-free hex, if present.
    #[must_use]
    pub fn fingerprint_hex(&self) -> Option<String> {
        let fp = self.leaf_sha256?;
        let mut s = String::with_capacity(64);
        for byte in fp {
            let _ = write!(&mut s, "{byte:02x}");
        }
        Some(s)
    }

    /// Renders a strictly HTML-escaped standalone blocking interstitial page.
    #[must_use]
    pub fn render_html(&self) -> String {
        let host = escape_html(&self.host);
        let code = escape_html(self.error_code.as_str());
        let reason = escape_html(&self.reason);
        let origin_display = if self.port == 443 {
            host
        } else {
            format!("{host}:{}", self.port)
        };
        let fp_row = match self.fingerprint_hex() {
            Some(hex) => format!("<p><strong>Certificate SHA-256:</strong> <code>{hex}</code></p>"),
            None => String::new(),
        };
        let action_note = if self.allow_proceed {
            "<p>You may return to safety or explicitly add a single-certificate exception for this origin.</p>"
        } else if self.hsts_active {
            "<p>This origin uses HTTP Strict Transport Security (HSTS). Proceeding is disabled.</p>"
        } else {
            "<p>This security error cannot be bypassed.</p>"
        };
        format!(
            "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
             <title>Your connection is not private</title></head>\
             <body><main><h1>Your connection is not private</h1>\
             <p>Aux Engine blocked the connection to <strong>{origin_display}</strong>.</p>\
             <p><strong>Error:</strong> <code>{code}</code></p>\
             <p>{reason}</p>{fp_row}{action_note}</main></body></html>"
        )
    }
}

fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(ch),
        }
    }
    out
}
