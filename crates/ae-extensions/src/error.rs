//! Failures from extension ids, rules, scripts, and host lookup.

use std::fmt;

use ae_js_vm::VmError;

/// A rule, script, or host operation was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtensionError {
    /// The extension id was empty, too long, or not `[A-Za-z0-9_-]`.
    InvalidId,
    /// This id already has a host.
    DuplicateHost,
    /// No host is open for the id.
    UnknownHost,
    /// The redirect target is not an `http`, `https`, `ws`, or `wss` URL.
    InvalidRedirect,
    /// The `urlFilter` is empty, too long, or not a supported pattern.
    InvalidFilter,
    /// Two declarative rules share an id.
    DuplicateRule,
    /// The extension script exceeds the host limit.
    ScriptTooLarge,
    /// The request URL exceeds the filter limit.
    UrlTooLarge,
    /// A blocking listener returned something other than cancel, continue, or redirect.
    UnknownDecision,
    /// A content script declaration is empty, oversized, or has no match.
    InvalidContentScript,
    /// Two content script ids collide within one extension.
    DuplicateContentScript,
    /// The extension manifest is malformed or unsupported.
    InvalidManifest,
    /// The isolated realm rejected the script.
    Vm(VmError),
}

impl fmt::Display for ExtensionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidId => formatter.write_str("invalid extension id"),
            Self::DuplicateHost => formatter.write_str("extension host already exists"),
            Self::UnknownHost => formatter.write_str("extension host is not open"),
            Self::InvalidRedirect => formatter.write_str("redirect URL scheme is not allowed"),
            Self::InvalidFilter => formatter.write_str("declarative URL filter is invalid"),
            Self::DuplicateRule => formatter.write_str("declarative rule id is already used"),
            Self::ScriptTooLarge => formatter.write_str("extension script exceeds the size limit"),
            Self::UrlTooLarge => formatter.write_str("request URL exceeds the size limit"),
            Self::UnknownDecision => {
                formatter.write_str("blocking listener returned an unknown decision")
            }
            Self::InvalidContentScript => formatter.write_str("invalid content script"),
            Self::DuplicateContentScript => formatter.write_str("duplicate content script id"),
            Self::InvalidManifest => formatter.write_str("invalid extension manifest"),
            Self::Vm(err) => write!(formatter, "extension script failed: {err}"),
        }
    }
}

impl std::error::Error for ExtensionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Vm(err) => Some(err),
            Self::InvalidId
            | Self::DuplicateHost
            | Self::UnknownHost
            | Self::InvalidRedirect
            | Self::InvalidFilter
            | Self::DuplicateRule
            | Self::ScriptTooLarge
            | Self::UrlTooLarge
            | Self::UnknownDecision
            | Self::InvalidContentScript
            | Self::DuplicateContentScript
            | Self::InvalidManifest => None,
        }
    }
}
