//! Delegate requests and decisions.
//!
//! A delegate is asked exactly once per request and cannot call back into the
//! engine while it runs: the host removes the delegate from its cell, asks it,
//! reinstall it, and applies the answer afterwards. That is what keeps the UI
//! thread free of reentrant mutable app calls.
//!
//! Every request carries provenance the page cannot forge: the committed
//! origin, the navigation generation, the renderer PID (when one owns the
//! document), and the host-monotonic timestamp of the gesture that caused it.
//!
//! Spec: Aux Engine SPEC §21 (`ViewDelegate`); Moonshot 03 contract row "Input and
//! delegates".

use super::ids::{DownloadId, PromptId, SurfaceGeneration, ViewHandle};
use super::input::{PointerButton, RevokeReason};

/// Navigation generation carrying command and document identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NavigationGeneration(pub u64);

/// A navigation the host asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavigateRequest {
    /// URL to load.
    pub url: String,
    /// `true` when only the fragment changes (same-document navigation).
    pub same_document: bool,
    /// Whether the load replaced the current history entry.
    pub replace: bool,
}

/// What a delegate wants done with a navigation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavigationDecision {
    /// Load it.
    Allow,
    /// Stay on the current document.
    Cancel,
}

impl NavigationDecision {
    /// Label for diagnostics.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Cancel => "cancel",
        }
    }
}

/// A capability prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptKind {
    /// A permission (camera, geolocation, notifications, …).
    Permission,
    /// An HTTP authentication challenge.
    Auth,
    /// A `beforeunload` confirmation.
    BeforeUnload,
    /// A file picker.
    FilePicker,
    /// A protocol handler registration.
    Protocol,
}

impl PromptKind {
    /// Label for diagnostics.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Permission => "permission",
            Self::Auth => "auth",
            Self::BeforeUnload => "beforeunload",
            Self::FilePicker => "file_picker",
            Self::Protocol => "protocol",
        }
    }
}

/// One prompt the engine is waiting on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptRequest {
    /// Prompt identity, used to answer and to cancel.
    pub id: PromptId,
    /// View that raised it.
    pub view: ViewHandle,
    /// Prompt kind.
    pub kind: PromptKind,
    /// Capability name, host name, or origin depending on `kind`.
    pub subject: String,
    /// Trusted origin of the committed document.
    pub origin: String,
    /// Navigation generation at the time of the request.
    pub navigation: NavigationGeneration,
    /// Renderer PID that asked, when a renderer owns the document.
    pub renderer_pid: Option<u32>,
    /// Host-monotonic microseconds since the engine origin.
    pub ts_us: u64,
}

/// A delegate's answer to a [`PromptRequest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptDecision {
    /// Grant the capability.
    Grant,
    /// Deny it.
    Deny,
    /// Grant and remember for the partition (`"always"` style).
    GrantAlways,
    /// Deny and remember for the partition.
    DenyAlways,
}

impl PromptDecision {
    /// Label for diagnostics.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Grant => "grant",
            Self::Deny => "deny",
            Self::GrantAlways => "grant_always",
            Self::DenyAlways => "deny_always",
        }
    }

    /// Whether the capability is granted.
    #[must_use]
    pub const fn is_grant(&self) -> bool {
        matches!(self, Self::Grant | Self::GrantAlways)
    }

    /// Whether the answer should persist for the partition.
    #[must_use]
    pub const fn is_sticky(&self) -> bool {
        matches!(self, Self::GrantAlways | Self::DenyAlways)
    }
}

/// One download the engine wants saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadRequest {
    /// Download identity.
    pub id: DownloadId,
    /// View that started it.
    pub view: ViewHandle,
    /// Redacted source URL.
    pub url_redacted: String,
    /// Suggested file name from `Content-Disposition`, if any.
    pub suggested_name: Option<String>,
    /// Trusted origin of the committed document.
    pub origin: String,
    /// Click that started it, if there was one.
    pub gesture: Option<NavigationGeneration>,
    /// Host-monotonic microseconds.
    pub ts_us: u64,
}

/// A delegate's answer to a [`DownloadRequest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadDecision {
    /// Accept into the host's download manager.
    Accept,
    /// Accept without the originating gesture token.
    AcceptUnsafe,
    /// Discard.
    Discard,
}

/// Crash details handed to a delegate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrashReport {
    /// View that lost its renderer.
    pub view: ViewHandle,
    /// Renderer PID.
    pub pid: u32,
    /// Why it reached the delegate.
    pub reason: RevokeReason,
    /// Host-monotonic microseconds.
    pub ts_us: u64,
}

/// A theme or transparency change the host applied.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AppearanceNotice {
    /// Dark theme active.
    pub dark: bool,
    /// Accent colour as an `#rrggbb` string.
    pub accent: String,
    /// Translucent materials enabled.
    pub translucent: bool,
    /// Automatic darkening enabled.
    pub auto_dark: bool,
}

/// What a pointer gesture was doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GestureRecord {
    /// Surface generation the hit test ran against.
    pub surface_generation: SurfaceGeneration,
    /// Button in play, if any.
    pub button: Option<PointerButton>,
    /// Host-monotonic microseconds.
    pub ts_us: u64,
}

/// Embedder callbacks for one view.
///
/// All methods are optional. They take `&mut self` so a delegate can keep
/// counters without interior mutability, and they never receive a `&mut Host`.
///
/// Spec: Aux Engine SPEC §21 (`ViewDelegate`).
pub trait HostDelegate: std::fmt::Debug {
    /// Decides whether `request.url` loads.
    fn on_navigate(&mut self, _request: &NavigateRequest) -> NavigationDecision {
        NavigationDecision::Allow
    }

    /// Decides a prompt.
    fn on_prompt(&mut self, _request: &PromptRequest) -> PromptDecision {
        PromptDecision::Deny
    }

    /// Decides a download.
    fn on_download(&mut self, _request: &DownloadRequest) -> DownloadDecision {
        DownloadDecision::Accept
    }

    /// Observes a renderer loss.
    fn on_crash(&mut self, _report: &CrashReport) {}

    /// Observes a shortcut the page did not consume.
    fn on_shortcut(&mut self, _view: ViewHandle, _action: &str) {}
}

/// Delegate that allows navigations, denies prompts, and accepts downloads.
#[derive(Debug, Clone, Copy, Default)]
pub struct PermissiveDelegate;

impl HostDelegate for PermissiveDelegate {}

/// Delegate that cancels every navigation.
#[derive(Debug, Clone, Copy, Default)]
pub struct ClosedDelegate;

impl HostDelegate for ClosedDelegate {
    fn on_navigate(&mut self, _request: &NavigateRequest) -> NavigationDecision {
        NavigationDecision::Cancel
    }
}

/// Rewrites a URL to its trace form, dropping userinfo, query, and fragment.
///
/// Spec: WHATWG URL §4.4 (origin/serialization); the redaction itself is the
/// engine trace contract `aux-engine/trace@1`.
#[must_use]
pub fn redact_url(raw: &str) -> String {
    super::super::navigation::redact_url_for_trace(raw)
}

/// Convenience: an `Option<u32>` renderer PID rendered for traces.
#[must_use]
pub fn pid_label(pid: Option<u32>) -> String {
    match pid {
        Some(value) => format!("pid:{value}"),
        None => "pid:none".to_owned(),
    }
}
