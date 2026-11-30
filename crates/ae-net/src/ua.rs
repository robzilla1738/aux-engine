//! Chromium-compatible User-Agent construction, `AuxEngine` branded tokens, and
//! structured User-Agent Client Hints (UA-CH) with embedder override hooks.
//!
//! Spec: W3C/DASWG User-Agent Client Hints (GREASE, high-entropy hints),
//! RFC 9110 §10.1.5 (User-Agent), RFC 8941 (Structured Fields for hint headers).

use std::collections::BTreeMap;

/// Static version token for the Aux Engine.
pub const AUX_ENGINE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Platform token mirroring Chromium compatibility expectations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Windows,
    MacOs,
    Linux,
    Android,
    Ios,
}

impl Platform {
    /// The OS token used in legacy UA strings.
    #[must_use]
    pub const fn os_token(self) -> &'static str {
        match self {
            Self::Windows => "Windows NT 10.0; Win64; x64",
            Self::MacOs => "Macintosh; Intel Mac OS X 10_15_7",
            Self::Linux => "X11; Linux x86_64",
            Self::Android => "Linux; Android 15",
            Self::Ios => "iPhone; CPU iPhone OS 18_0 like Mac OS X",
        }
    }
    /// UA-CH `Sec-CH-UA-Platform` value.
    #[must_use]
    pub const fn ch_platform(self) -> &'static str {
        match self {
            Self::Windows => "Windows",
            Self::MacOs => "macOS",
            Self::Linux => "Linux",
            Self::Android => "Android",
            Self::Ios => "iOS",
        }
    }
}

/// Reduced user-agent data for entropy minimization.
/// Spec: UA Reduction — minor version is frozen at `.0.0.0`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserAgent {
    /// Full UA string in Chromium-compatible token order.
    pub ua_string: String,
    /// Browser brand list for `Sec-CH-UA`.
    pub brands: Vec<(String, String)>,
    /// Whether UA is reported as mobile.
    pub mobile: bool,
    /// Platform metadata.
    pub platform: Platform,
    /// Full major version.
    pub major_version: String,
}

impl UserAgent {
    /// Builds the default Aux Engine UA in Chromium-compatible format.
    /// Format mirrors Chrome/`<major>`.0.0.0 with an AuxEngine/`version` token.
    ///
    /// Spec: RFC 9110 §10.1.5; UA-CH §3.1 (GREASE brand retention).
    #[must_use]
    pub fn chromium_compatible(platform: Platform, major: u32) -> Self {
        let major_string = major.to_string();
        let ua_string = format!(
            "Mozilla/5.0 ({}) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{major}.0.0.0 Safari/537.36 AuxEngine/{AUX_ENGINE_VERSION}",
            platform.os_token()
        );
        Self {
            ua_string,
            brands: vec![
                ("Not_A Brand".to_owned(), "99".to_owned()),
                ("Chromium".to_owned(), major_string.clone()),
                ("AuxEngine".to_owned(), major_string.clone()),
            ],
            mobile: matches!(platform, Platform::Android | Platform::Ios),
            platform,
            major_version: major_string,
        }
    }

    /// Serializes `Sec-CH-UA` as an RFC 8941 structured list.
    #[must_use]
    pub fn ch_ua_header(&self) -> String {
        self.brands
            .iter()
            .map(|(brand, ver)| format!("\"{brand}\";v=\"{ver}\""))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Returns header-value pairs for low-entropy client hints.
    #[must_use]
    pub fn low_entropy_hints(&self) -> Vec<(String, String)> {
        vec![
            ("Sec-CH-UA".to_owned(), self.ch_ua_header()),
            (
                "Sec-CH-UA-Mobile".to_owned(),
                if self.mobile {
                    "?1".to_owned()
                } else {
                    "?0".to_owned()
                },
            ),
            (
                "Sec-CH-UA-Platform".to_owned(),
                format!("\"{}\"", self.platform.ch_platform()),
            ),
        ]
    }
}

/// High-entropy Client Hint keys supported by Aux Engine.
/// Spec: UA-CH §4.1 — high entropy values are gated on delegation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ClientHintKey {
    UaFullVersionList,
    UaArch,
    UaBitness,
    UaModel,
    UaPlatformVersion,
}

impl ClientHintKey {
    /// Wire header name.
    #[must_use]
    pub const fn header(self) -> &'static str {
        match self {
            Self::UaFullVersionList => "Sec-CH-UA-Full-Version-List",
            Self::UaArch => "Sec-CH-UA-Arch",
            Self::UaBitness => "Sec-CH-UA-Bitness",
            Self::UaModel => "Sec-CH-UA-Model",
            Self::UaPlatformVersion => "Sec-CH-UA-Platform-Version",
        }
    }
}

/// Parses an `Accept-CH` response header into requested hint keys.
///
/// Spec: RFC 8941 structured fields parsing rules for a Token/List grammar.
#[must_use]
pub fn parse_accept_ch(value: &str) -> Vec<ClientHintKey> {
    let known: BTreeMap<&str, ClientHintKey> = BTreeMap::from([
        (
            "sec-ch-ua-full-version-list",
            ClientHintKey::UaFullVersionList,
        ),
        ("sec-ch-ua-arch", ClientHintKey::UaArch),
        ("sec-ch-ua-bitness", ClientHintKey::UaBitness),
        ("sec-ch-ua-model", ClientHintKey::UaModel),
        (
            "sec-ch-ua-platform-version",
            ClientHintKey::UaPlatformVersion,
        ),
    ]);
    value
        .split(',')
        .filter_map(|token| {
            let normalized = token.trim().trim_matches('"').to_ascii_lowercase();
            known.get(normalized.as_str()).copied()
        })
        .collect()
}

/// High-entropy values an embedder may override.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientHintValues {
    /// Full version list brand/version pairs.
    pub full_version_list: Vec<(String, String)>,
    /// CPU architecture token (e.g., `"arm"`, `"x86"`).
    pub arch: String,
    /// Bitness token (`"32"`/`"64"`).
    pub bitness: String,
    /// Device model; empty on desktop per UA-CH privacy guidance.
    pub model: String,
    /// Platform version token.
    pub platform_version: String,
}

impl ClientHintValues {
    /// Renders the high-entropy header values for a permitted request.
    #[must_use]
    pub fn headers(&self) -> Vec<(String, String)> {
        vec![
            (
                ClientHintKey::UaFullVersionList.header().to_owned(),
                self.full_version_list
                    .iter()
                    .map(|(brand, ver)| format!("\"{brand}\";v=\"{ver}\""))
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
            (
                ClientHintKey::UaArch.header().to_owned(),
                format!("\"{}\"", self.arch),
            ),
            (
                ClientHintKey::UaBitness.header().to_owned(),
                format!("\"{}\"", self.bitness),
            ),
            (
                ClientHintKey::UaModel.header().to_owned(),
                format!("\"{}\"", self.model),
            ),
            (
                ClientHintKey::UaPlatformVersion.header().to_owned(),
                format!("\"{}\"", self.platform_version),
            ),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chromium_compatible_shape() {
        let ua = UserAgent::chromium_compatible(Platform::MacOs, 131);
        assert!(
            ua.ua_string
                .starts_with("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)")
        );
        assert!(ua.ua_string.contains("Chrome/131.0.0.0"));
        assert!(ua.ua_string.contains("AuxEngine/"));
        assert!(ua.ch_ua_header().contains("\"AuxEngine\";v=\"131\""));
        assert_eq!(ua.low_entropy_hints()[1].1, "?0");
    }

    #[test]
    fn parses_accept_ch_tokens() {
        let keys = parse_accept_ch("\"Sec-CH-UA-Arch\", sec-ch-ua-model, ignore-me");
        assert_eq!(keys, vec![ClientHintKey::UaArch, ClientHintKey::UaModel]);
    }
}
