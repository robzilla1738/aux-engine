//! Reliable, single-winner navigation coordination, typed failure
//! classification, history preservation, and non-idempotent retry protection.
//!
//! Spec: WHATWG HTML §7.4.1 (session history), §7.4.2 (navigating across
//! documents), RFC 9110 §9.2.2 (idempotent methods), and Aux Engine SPEC §21.
//!
//! Every tab owns one [`NavigationCoordinator`] keyed by a stable 1-based
//! `tab_id`. Each started navigation mints a strictly increasing 1-based
//! `navigation_generation` and `request_id` (`NavigationToken`). Late
//! completions, errors, redirects, or paints from superseded, cancelled,
//! moved-from, or closed navigations are rejected with [`StaleNavigation`],
//! guaranteeing **at most one winning commit per generation** and zero late
//! mutations from superseded loads.

use std::fmt;
use std::time::Instant;

use ae_url::Url;

/// Redacts sensitive URL components for diagnostic traces and error logs.
///
/// Matches the `aux-engine/trace@1` redaction rules:
/// - `http`/`https`: strips userinfo (`user:pass@`), replaces non-empty
///   `?query` with `?[redacted]` and non-empty `#fragment` with `#[redacted]`.
/// - `file`: emits `file://[redacted]/<basename>`.
/// - `data`: emits `data:<mime>;[redacted]`.
/// - `about`: preserves the internal page identifier without query/fragment.
/// - Any other scheme: emits `<scheme>:[redacted]`.
#[must_use]
pub fn redact_url_for_trace(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(rest) = strip_scheme_ignore_ascii_case(trimmed, "data:") {
        let mime = rest
            .split([';', ','])
            .next()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .unwrap_or("text/plain");
        return format!("data:{mime};[redacted]");
    }
    if let Some(rest) = strip_scheme_ignore_ascii_case(trimmed, "about:") {
        let page = rest.split(['?', '#']).next().unwrap_or("");
        return format!("about:{page}");
    }
    if let Ok(url) = Url::parse(trimmed) {
        let scheme = url.scheme();
        if scheme == "http" || scheme == "https" {
            // `Url::host()` already includes any non-default `:port`.
            let mut out = format!("{scheme}://{}", url.host());
            let path = url.serialize_path();
            if path.is_empty() {
                out.push('/');
            } else {
                out.push_str(&path);
            }
            if url.query().is_some_and(|q| !q.is_empty()) {
                out.push_str("?[redacted]");
            }
            if url.fragment().is_some_and(|f| !f.is_empty()) {
                out.push_str("#[redacted]");
            }
            return out;
        }
        if scheme == "file" {
            let path = url.serialize_path();
            let base = path
                .rsplit('/')
                .find(|seg| !seg.is_empty())
                .unwrap_or("file");
            return format!("file://[redacted]/{base}");
        }
        return format!("{scheme}:[redacted]");
    }
    if let Some(colon) = trimmed.find(':') {
        let scheme = &trimmed[..colon];
        if !scheme.is_empty()
            && scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        {
            return format!("{}:[redacted]", scheme.to_ascii_lowercase());
        }
    }
    "[invalid-url]".to_owned()
}

fn strip_scheme_ignore_ascii_case<'a>(input: &'a str, prefix: &str) -> Option<&'a str> {
    if input.len() < prefix.len() {
        return None;
    }
    let (head, tail) = input.split_at(prefix.len());
    head.eq_ignore_ascii_case(prefix).then_some(tail)
}

/// HTTP method associated with a top-level document navigation.
///
/// Spec: RFC 9110 §9.2.1 (Safe Methods) & §9.2.2 (Idempotent Methods).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NavigationMethod {
    /// Safe and idempotent `GET`.
    #[default]
    Get,
    /// Safe and idempotent `HEAD`.
    Head,
    /// Non-idempotent `POST` (for example HTML form submission).
    Post,
    /// Any other non-safe / non-idempotent method (`PUT`, `PATCH`, `DELETE`, ...).
    Other,
}

impl NavigationMethod {
    /// Parses an HTTP method token into a [`NavigationMethod`].
    #[must_use]
    pub fn from_http_method(method: &str) -> Self {
        if method.eq_ignore_ascii_case("GET") {
            Self::Get
        } else if method.eq_ignore_ascii_case("HEAD") {
            Self::Head
        } else if method.eq_ignore_ascii_case("POST") {
            Self::Post
        } else {
            Self::Other
        }
    }

    /// Canonical uppercase HTTP method label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Head => "HEAD",
            Self::Post => "POST",
            Self::Other => "OTHER",
        }
    }

    /// Whether this navigation method is safe and idempotent (`GET` or `HEAD`).
    ///
    /// Spec: RFC 9110 §9.2.1–§9.2.2. Only safe, idempotent methods may be
    /// reloaded or retried without explicit form-resubmission consent.
    #[must_use]
    pub const fn is_safe_idempotent(self) -> bool {
        matches!(self, Self::Get | Self::Head)
    }

    /// Whether replaying this navigation requires explicit user confirmation.
    #[must_use]
    pub const fn requires_resubmit_consent(self) -> bool {
        !self.is_safe_idempotent()
    }
}

/// Timeout stage reported by a network failure (mirrors `ae_net::client::TimeoutStage`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeoutStageKind {
    /// TCP connect or TLS handshake timed out.
    Connect,
    /// Reading response headers or body timed out.
    Read,
    /// Writing request bytes timed out.
    Write,
    /// Overall navigation budget (including redirects) expired.
    Total,
}

impl TimeoutStageKind {
    /// Short machine-readable stage name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Connect => "connect",
            Self::Read => "read",
            Self::Write => "write",
            Self::Total => "total",
        }
    }
}

impl fmt::Display for TimeoutStageKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Specific network-layer cause of a [`NavigationFailure::Network`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkFailureKind {
    /// DNS resolution, TCP connect, host unreachable, or connection reset.
    OfflineOrUnreachable,
    /// TLS certificate verification or handshake error (never relaxed).
    Tls,
    /// A network budget expired.
    Timeout(TimeoutStageKind),
    /// Redirect count exceeded the WHATWG Fetch §4.4 limit (20).
    RedirectLoop,
    /// Redirect refused because `RedirectMode::Error` was requested.
    RedirectBlocked,
    /// Malformed URL or same-origin policy violation.
    InvalidUrl,
    /// Non-HTTP(S) URL scheme (initial or redirect target).
    UnsupportedScheme,
    /// Blocked by URL reputation verdict.
    BlockedByReputation,
    /// Malformed HTTP/1.1 or HTTP/2 framing.
    Protocol,
    /// Network worker thread/process exited before completing the fetch.
    WorkerDisconnected,
    /// Any other network transport error.
    Other,
}

impl NetworkFailureKind {
    /// Short machine-readable label for trace events and error pages.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OfflineOrUnreachable => "offline_or_unreachable",
            Self::Tls => "tls",
            Self::Timeout(TimeoutStageKind::Connect) => "timeout_connect",
            Self::Timeout(TimeoutStageKind::Read) => "timeout_read",
            Self::Timeout(TimeoutStageKind::Write) => "timeout_write",
            Self::Timeout(TimeoutStageKind::Total) => "timeout_total",
            Self::RedirectLoop => "redirect_loop",
            Self::RedirectBlocked => "redirect_blocked",
            Self::InvalidUrl => "invalid_url",
            Self::UnsupportedScheme => "unsupported_scheme",
            Self::BlockedByReputation => "blocked_by_reputation",
            Self::Protocol => "protocol",
            Self::WorkerDisconnected => "worker_disconnected",
            Self::Other => "network_other",
        }
    }
}

/// Specific content-layer cause of a [`NavigationFailure::Content`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentFailureKind {
    /// `Content-Encoding` (`gzip`/`deflate`/`br`/unknown) failed to decode.
    ContentDecoding,
    /// Main document `Content-Type` was missing or not HTML/XHTML.
    UnsupportedMediaType,
    /// HTML document parsing or DOM installation failed.
    ParseFailed,
    /// The response is to be saved rather than shown.
    Download,
}

impl ContentFailureKind {
    /// Short machine-readable label for trace events and error pages.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ContentDecoding => "content_decoding",
            Self::UnsupportedMediaType => "unsupported_media_type",
            Self::ParseFailed => "parse_failed",
            Self::Download => "download",
        }
    }
}

/// Coarse source category of a [`NavigationFailure`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavigationFailureCategory {
    /// Network transport, TLS, redirect loop, timeout, or URL scheme error.
    Network,
    /// Non-2xx HTTP response status (e.g. 404, 500, 503).
    HttpErrorStatus,
    /// Response content-encoding, unsupported MIME type, or parse failure.
    Content,
    /// Page script exception or execution budget failure during load.
    PageScript,
    /// Layout, paint, or first-visible-paint rasterization failure.
    Paint,
    /// Backing renderer process exited or IPC channel disconnected.
    RendererLoss,
}

impl NavigationFailureCategory {
    /// Canonical lowercase category string matching `aux-engine/trace@1`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Network => "network",
            Self::HttpErrorStatus => "http_error_status",
            Self::Content => "content",
            Self::PageScript => "page_script",
            Self::Paint => "paint",
            Self::RendererLoss => "renderer_loss",
        }
    }
}

/// Typed navigation failure constructed at the failure source — eliminates
/// ambiguous string-matching (such as substring checks on `"renderer"` or
/// `"channel"`) when routing error pages vs crash recovery pages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NavigationFailure {
    /// Network transport, TLS, timeout, redirect loop, or URL/scheme failure.
    Network {
        /// Structured network failure kind.
        kind: NetworkFailureKind,
        /// Requested or final URL where the failure occurred.
        url: String,
        /// Human-readable diagnostic detail.
        detail: String,
    },
    /// Server responded with a non-2xx HTTP status code.
    HttpErrorStatus {
        /// Final URL after any redirects.
        url: String,
        /// HTTP status code (e.g. 404, 500, 503).
        status: u16,
        /// Response `Content-Type` header if present.
        content_type: Option<String>,
        /// Decoded server error page HTML if the response carried HTML/XHTML.
        error_body_html: Option<String>,
        /// Realm named by a `WWW-Authenticate` header on a `401` response.
        auth_realm: Option<String>,
    },
    /// The response asks to be saved rather than shown, and saving is not built yet.
    Download {
        /// Final URL after any redirects.
        url: String,
        /// File name suggested by `Content-Disposition`, if any.
        suggested_name: Option<String>,
    },
    /// Main-resource content decoding, MIME validation, or HTML parse failure.
    Content {
        /// Structured content failure kind.
        kind: ContentFailureKind,
        /// Final URL after any redirects.
        url: String,
        /// Human-readable diagnostic detail.
        detail: String,
    },
    /// Page script error during navigation or initial load.
    PageScript {
        /// Document URL.
        url: String,
        /// Script exception or budget summary.
        detail: String,
    },
    /// Layout, paint, or first-visible-paint failure.
    Paint {
        /// Document URL.
        url: String,
        /// Paint/raster diagnostic detail.
        detail: String,
    },
    /// Backing renderer process crashed, exited, or closed its IPC channel.
    RendererLoss {
        /// Document URL owned by the lost renderer.
        url: String,
        /// Process exit or IPC disconnect detail.
        detail: String,
    },
}

impl NavigationFailure {
    /// Returns the coarse [`NavigationFailureCategory`] for routing and tracing.
    #[must_use]
    pub const fn category(&self) -> NavigationFailureCategory {
        match self {
            Self::Network { .. } => NavigationFailureCategory::Network,
            Self::HttpErrorStatus { .. } => NavigationFailureCategory::HttpErrorStatus,
            Self::Download { .. } | Self::Content { .. } => NavigationFailureCategory::Content,
            Self::PageScript { .. } => NavigationFailureCategory::PageScript,
            Self::Paint { .. } => NavigationFailureCategory::Paint,
            Self::RendererLoss { .. } => NavigationFailureCategory::RendererLoss,
        }
    }

    /// Canonical lowercase category string matching `aux-engine/trace@1`:
    /// `"network" | "http_error_status" | "content" | "page_script" | "paint" | "renderer_loss"`.
    #[must_use]
    pub const fn category_str(&self) -> &'static str {
        self.category().as_str()
    }

    /// Whether this failure represents a lost/crashed renderer process.
    ///
    /// Replaces brittle string checks like `err.contains("renderer")`.
    #[must_use]
    pub const fn is_renderer_loss(&self) -> bool {
        matches!(self, Self::RendererLoss { .. })
    }

    /// URL associated with this failure.
    #[must_use]
    pub fn url(&self) -> &str {
        match self {
            Self::Network { url, .. }
            | Self::HttpErrorStatus { url, .. }
            | Self::Download { url, .. }
            | Self::Content { url, .. }
            | Self::PageScript { url, .. }
            | Self::Paint { url, .. }
            | Self::RendererLoss { url, .. } => url,
        }
    }

    /// Redacted URL safe for trace logs and telemetry.
    #[must_use]
    pub fn redacted_url(&self) -> String {
        redact_url_for_trace(self.url())
    }

    /// Concise user-facing heading for error / crash recovery pages.
    #[must_use]
    pub const fn user_heading(&self) -> &'static str {
        match self {
            Self::Network { kind, .. } => match kind {
                NetworkFailureKind::OfflineOrUnreachable => "Could not connect to server",
                NetworkFailureKind::Tls => "Secure connection failed",
                NetworkFailureKind::Timeout(_) => "The connection timed out",
                NetworkFailureKind::RedirectLoop => "Too many redirects",
                NetworkFailureKind::RedirectBlocked => "Redirect was blocked",
                NetworkFailureKind::InvalidUrl | NetworkFailureKind::UnsupportedScheme => {
                    "Unsupported or invalid address"
                }
                NetworkFailureKind::BlockedByReputation => "Navigation blocked for safety",
                NetworkFailureKind::Protocol => "Invalid server response",
                NetworkFailureKind::WorkerDisconnected | NetworkFailureKind::Other => {
                    "This page could not be loaded"
                }
            },
            Self::HttpErrorStatus { .. } => "Server returned an error",
            Self::Download { .. } => "This file cannot be saved yet",
            Self::Content { kind, .. } => match kind {
                ContentFailureKind::ContentDecoding => "Could not decode page content",
                ContentFailureKind::UnsupportedMediaType => "Unsupported page content type",
                ContentFailureKind::ParseFailed => "Could not parse page document",
                ContentFailureKind::Download => "This file cannot be saved yet",
            },
            Self::PageScript { .. } => "Page script failed during load",
            Self::Paint { .. } => "Could not display this page",
            Self::RendererLoss { .. } => "This tab encountered a problem",
        }
    }

    /// Human-readable diagnostic summary without exposing raw secrets.
    #[must_use]
    pub fn detail_message(&self) -> String {
        match self {
            Self::Network { detail, .. }
            | Self::Content { detail, .. }
            | Self::PageScript { detail, .. }
            | Self::Paint { detail, .. }
            | Self::RendererLoss { detail, .. } => detail.clone(),
            Self::Download { url, .. } => format!("download offered by {url}"),
            Self::HttpErrorStatus {
                status,
                content_type,
                auth_realm,
                ..
            } => {
                let base = match content_type.as_deref().filter(|ct| !ct.is_empty()) {
                    Some(ct) => format!("HTTP {status} ({ct})"),
                    None => format!("HTTP {status}"),
                };
                match auth_realm {
                    Some(realm) if !realm.is_empty() => format!("{base}: {realm}"),
                    _ => base,
                }
            }
        }
    }
}

impl fmt::Display for NavigationFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} ({}): {}",
            self.user_heading(),
            self.category_str(),
            self.detail_message()
        )
    }
}

impl std::error::Error for NavigationFailure {}

/// Unique correlation handle minted by [`NavigationCoordinator::begin`].
///
/// All IDs are 1-based monotonic `u64` values aligned with `aux-engine/trace@1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NavigationToken {
    /// Stable 1-based tab identifier (preserved across tab moves).
    pub tab_id: u64,
    /// Strictly increasing 1-based navigation generation within this tab.
    pub navigation_generation: u64,
    /// Strictly increasing 1-based network request identifier within this tab.
    pub request_id: u64,
}

/// Ordered lifecycle stages of a navigation for tracing and debugging.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NavigationStage {
    /// Main-resource fetch started.
    FetchStarted {
        /// HTTP method.
        method: NavigationMethod,
    },
    /// HTTP redirect followed (WHATWG Fetch §4.4).
    Redirected {
        /// Redacted previous URL.
        from_redacted: String,
        /// Redacted target URL.
        to_redacted: String,
        /// 1-based redirect hop number.
        hop: u8,
    },
    /// Response headers arrived.
    ResponseReceived {
        /// HTTP status code.
        status: u16,
        /// Response `Content-Type` essence/value if present.
        content_type: Option<String>,
    },
    /// Response body content-encoding and charset decoded cleanly.
    ContentDecoded {
        /// Decoded HTML byte length.
        bytes: usize,
    },
    /// HTML document parsed into the live DOM tree.
    Parsed,
    /// Navigation won and committed a new document.
    Committed {
        /// Newly minted 1-based document identifier.
        document_id: u64,
    },
    /// First visible frame painted for the committed document.
    FirstVisiblePaint {
        /// Presented frame identifier from the compositor/shell.
        presented_frame_id: u64,
    },
    /// In-flight navigation cancelled by stop, Back/Forward, fragment, or close.
    Cancelled {
        /// Short machine-readable cancellation reason.
        reason: String,
    },
    /// In-flight navigation superseded by a newer generation.
    Superseded {
        /// Generation number of the newer navigation that replaced this one.
        by_generation: u64,
    },
    /// Navigation terminated with a typed failure.
    Failed {
        /// Coarse failure category.
        category: NavigationFailureCategory,
    },
}

impl NavigationStage {
    /// Short machine-readable stage label for `aux-engine/trace@1`.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::FetchStarted { .. } => "fetch_started",
            Self::Redirected { .. } => "redirected",
            Self::ResponseReceived { .. } => "response_received",
            Self::ContentDecoded { .. } => "content_decoded",
            Self::Parsed => "parsed",
            Self::Committed { .. } => "committed",
            Self::FirstVisiblePaint { .. } => "first_visible_paint",
            Self::Cancelled { .. } => "cancelled",
            Self::Superseded { .. } => "superseded",
            Self::Failed { .. } => "failed",
        }
    }
}

/// One monotonic, redacted navigation trace record emitted by
/// [`NavigationCoordinator`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavigationTraceEvent {
    /// Microseconds elapsed since the coordinator's monotonic origin.
    pub ts_us: u64,
    /// Stable 1-based tab identifier.
    pub tab_id: u64,
    /// 1-based navigation generation.
    pub navigation_generation: u64,
    /// 1-based request identifier (`None` for local history / non-request events).
    pub request_id: Option<u64>,
    /// 1-based committed document identifier (`None` before commit).
    pub document_id: Option<u64>,
    /// Lifecycle stage.
    pub stage: NavigationStage,
    /// Redacted URL (userinfo/query/fragment stripped).
    pub url_redacted: String,
}

/// Why a navigation update or completion was rejected as stale.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StaleNavigation {
    /// The owning tab has been closed.
    TabClosed,
    /// The token belongs to a different tab ID.
    TabMismatch {
        /// Expected tab ID.
        expected_tab_id: u64,
        /// Received token tab ID.
        received_tab_id: u64,
    },
    /// A newer navigation (or cancellation) superseded this generation.
    Superseded {
        /// Current active generation on the coordinator.
        active_generation: u64,
        /// Stale generation carried by the token.
        token_generation: u64,
    },
    /// This generation has already committed (single-winner invariant).
    AlreadyCommitted {
        /// Generation that already committed.
        generation: u64,
    },
    /// This generation already terminated (failed or cancelled).
    AlreadyTerminal {
        /// Generation that already terminated.
        generation: u64,
    },
    /// The document ID does not match the currently committed document.
    StaleDocument {
        /// Currently committed document ID, if any.
        active_document_id: Option<u64>,
        /// Stale document ID provided by caller.
        received_document_id: u64,
    },
}

impl fmt::Display for StaleNavigation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TabClosed => f.write_str("navigation rejected: tab is closed"),
            Self::TabMismatch {
                expected_tab_id,
                received_tab_id,
            } => write!(
                f,
                "navigation rejected: token tab_id {received_tab_id} != {expected_tab_id}"
            ),
            Self::Superseded {
                active_generation,
                token_generation,
            } => write!(
                f,
                "navigation rejected: generation {token_generation} superseded by {active_generation}"
            ),
            Self::AlreadyCommitted { generation } => {
                write!(
                    f,
                    "navigation rejected: generation {generation} already committed"
                )
            }
            Self::AlreadyTerminal { generation } => {
                write!(
                    f,
                    "navigation rejected: generation {generation} already finished"
                )
            }
            Self::StaleDocument {
                active_document_id,
                received_document_id,
            } => write!(
                f,
                "paint rejected: document {received_document_id} != active {active_document_id:?}"
            ),
        }
    }
}

impl std::error::Error for StaleNavigation {}

/// Whether the user has explicitly confirmed replaying a non-idempotent request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryConsent {
    /// Automatic retry or standard reload without explicit resubmit confirmation.
    Implicit,
    /// User explicitly confirmed resubmission of a `POST`/non-idempotent request.
    ConfirmedResubmit,
}

/// Result of planning a reload or retry for the active or failed navigation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetryPlan {
    /// Safe to execute immediately (`GET`/`HEAD`, or `POST` with explicit consent).
    Execute {
        /// Target URL to request.
        url: String,
        /// HTTP method to issue.
        method: NavigationMethod,
        /// Whether this retry replaces a transient error/crash page rather than
        /// pushing a new history entry.
        replaces_error_page: bool,
    },
    /// Must NOT replay automatically — prompt the user before re-sending.
    RequiresResubmitConsent {
        /// Target URL of the non-idempotent request.
        url: String,
        /// Non-idempotent method (`POST`, etc.).
        method: NavigationMethod,
    },
}

/// One preserved session history record inside [`NavigationCoordinator`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryEntryRecord {
    /// Committed document URL.
    pub url: String,
    /// HTTP method that produced this entry.
    pub method: NavigationMethod,
    /// Committed document ID when this entry was loaded.
    pub document_id: u64,
}

/// Receipt returned when a navigation wins and commits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommittedNavigation {
    /// Winning correlation token.
    pub token: NavigationToken,
    /// Newly minted 1-based document identifier.
    pub document_id: u64,
    /// Final committed URL after any redirects.
    pub final_url: String,
    /// HTTP status code (or `200` for local/internal documents).
    pub status: u16,
    /// HTTP method of the committed navigation.
    pub method: NavigationMethod,
    /// Current 0-based index into preserved session history.
    pub history_index: usize,
    /// Trace event recorded for the commit.
    pub trace_event: NavigationTraceEvent,
}

/// Receipt returned when a navigation fails with a typed [`NavigationFailure`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedNavigation {
    /// Tab ID where the failure occurred.
    pub tab_id: u64,
    /// Generation that failed.
    pub navigation_generation: u64,
    /// Request ID if the failure came from a started request.
    pub request_id: Option<u64>,
    /// Typed failure reason constructed at the source.
    pub failure: NavigationFailure,
    /// Whether retrying this failed navigation requires explicit resubmit consent.
    pub requires_resubmit_consent: bool,
    /// Trace event recorded for the failure.
    pub trace_event: NavigationTraceEvent,
}

/// Structured payload passed to embedder error-page UI hooks (`@shell-ui`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavigationErrorView<'a> {
    /// Tab ID displaying the error or crash recovery page.
    pub tab_id: u64,
    /// Failed navigation generation.
    pub navigation_generation: u64,
    /// Typed failure reason.
    pub failure: &'a NavigationFailure,
    /// Whether the retry button must ask for resubmission consent.
    pub requires_resubmit_consent: bool,
    /// Whether Back navigation is still available from preserved history.
    pub can_go_back: bool,
}

/// Structured payload when a reload/retry requires explicit form-resubmission consent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResubmitPrompt<'a> {
    /// Tab ID requesting confirmation.
    pub tab_id: u64,
    /// Target URL that would be re-submitted.
    pub url: &'a str,
    /// Non-idempotent HTTP method.
    pub method: NavigationMethod,
}

/// Embedder UI hook interface for typed error/crash pages and resubmit prompts.
///
/// Spec: Aux Engine SPEC §21 — separates navigation state management in
/// `ae-embed` from headed shell chrome rendering in `ae-shell`.
pub trait NavigationErrorHook {
    /// Presents a typed error or renderer-crash recovery page for `view`.
    fn on_navigation_error(&mut self, view: &NavigationErrorView<'_>);

    /// Prompts the user before replaying a non-idempotent (`POST`, etc.) request.
    fn on_resubmit_consent_required(&mut self, prompt: &ResubmitPrompt<'_>);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveState {
    Idle,
    InFlight {
        generation: u64,
        request_id: u64,
        method: NavigationMethod,
    },
    Committed {
        generation: u64,
        document_id: u64,
    },
    Failed {
        generation: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RetryTarget {
    url: String,
    method: NavigationMethod,
    replaces_error_page: bool,
}

const MAX_TRACE_EVENTS: usize = 256;

/// Per-tab navigation coordinator enforcing single-winner commits, generation
/// monotonicity, history preservation across errors/crashes, and non-idempotent
/// retry protection.
///
/// Spec: WHATWG HTML §7.4.1–§7.4.2, RFC 9110 §9.2.2.
#[derive(Debug)]
pub struct NavigationCoordinator {
    tab_id: u64,
    origin: Instant,
    closed: bool,
    generation: u64,
    next_request_id: u64,
    next_document_id: u64,
    active_state: ActiveState,
    active_url: String,
    active_method: NavigationMethod,
    committed_document_id: Option<u64>,
    first_painted_document_id: Option<u64>,
    history: Vec<HistoryEntryRecord>,
    history_index: Option<usize>,
    pending_retry: Option<RetryTarget>,
    last_failure: Option<NavigationFailure>,
    in_renderer_loss: bool,
    trace_enabled: bool,
    trace_log: Vec<NavigationTraceEvent>,
}

impl NavigationCoordinator {
    /// Creates a coordinator for a tab with a stable 1-based `tab_id`.
    ///
    /// If `tab_id == 0`, it is clamped to `1` to uphold 1-based correlation IDs.
    #[must_use]
    pub fn new(tab_id: u64) -> Self {
        Self {
            tab_id: tab_id.max(1),
            origin: Instant::now(),
            closed: false,
            generation: 0,
            next_request_id: 0,
            next_document_id: 0,
            active_state: ActiveState::Idle,
            active_url: String::new(),
            active_method: NavigationMethod::Get,
            committed_document_id: None,
            first_painted_document_id: None,
            history: Vec::new(),
            history_index: None,
            pending_retry: None,
            last_failure: None,
            in_renderer_loss: false,
            trace_enabled: false,
            trace_log: Vec::new(),
        }
    }

    /// Enables or disables in-memory [`NavigationTraceEvent`] retention
    /// (off by default to match opt-in tracing).
    pub fn set_trace_enabled(&mut self, enabled: bool) {
        self.trace_enabled = enabled;
        if !enabled {
            self.trace_log.clear();
        }
    }

    /// Stable 1-based tab identifier (unchanged when moving a tab between windows).
    #[must_use]
    pub const fn tab_id(&self) -> u64 {
        self.tab_id
    }

    /// Current monotonic navigation generation (`0` before the first navigation).
    #[must_use]
    pub const fn navigation_generation(&self) -> u64 {
        self.generation
    }

    /// Currently committed 1-based document ID, if any.
    #[must_use]
    pub const fn committed_document_id(&self) -> Option<u64> {
        self.committed_document_id
    }

    /// Whether the tab has been closed.
    #[must_use]
    pub const fn is_closed(&self) -> bool {
        self.closed
    }

    /// Whether the tab is currently in renderer-loss recovery state.
    #[must_use]
    pub const fn is_in_renderer_loss(&self) -> bool {
        self.in_renderer_loss
    }

    /// Last typed failure recorded on this tab (cleared upon a winning commit).
    #[must_use]
    pub const fn last_failure(&self) -> Option<&NavigationFailure> {
        self.last_failure.as_ref()
    }

    /// Preserved session history entries (never polluted by transient error/crash pages).
    #[must_use]
    pub fn history(&self) -> &[HistoryEntryRecord] {
        &self.history
    }

    /// Current 0-based session history index.
    #[must_use]
    pub const fn history_index(&self) -> Option<usize> {
        self.history_index
    }

    /// Whether Back traversal is available in preserved history.
    #[must_use]
    pub fn can_go_back(&self) -> bool {
        self.history_index.is_some_and(|idx| idx > 0)
    }

    /// Whether Forward traversal is available in preserved history.
    #[must_use]
    pub fn can_go_forward(&self) -> bool {
        self.history_index
            .is_some_and(|idx| idx + 1 < self.history.len())
    }

    /// Retained redacted trace events (populated when [`Self::set_trace_enabled`] is `true`).
    #[must_use]
    pub fn trace_events(&self) -> &[NavigationTraceEvent] {
        &self.trace_log
    }

    /// Begins a new navigation, superseding any previously in-flight navigation.
    ///
    /// Spec: WHATWG HTML §7.4.2 — starting a new navigation aborts any ongoing
    /// navigation so delayed earlier responses can never commit late.
    ///
    /// # Errors
    /// Returns [`StaleNavigation::TabClosed`] if the tab has already been closed.
    pub fn begin(
        &mut self,
        url: &str,
        method: NavigationMethod,
    ) -> Result<NavigationToken, StaleNavigation> {
        if self.closed {
            return Err(StaleNavigation::TabClosed);
        }
        let next_gen = self.generation.saturating_add(1);
        if let ActiveState::InFlight {
            generation: prev_gen,
            request_id: prev_req,
            ..
        } = self.active_state
        {
            let prev_url = self.active_url.clone();
            let _ = self.push_trace(
                prev_gen,
                Some(prev_req),
                None,
                NavigationStage::Superseded {
                    by_generation: next_gen,
                },
                &prev_url,
            );
        }
        self.generation = next_gen;
        self.next_request_id = self.next_request_id.saturating_add(1);
        let request_id = self.next_request_id;
        self.active_state = ActiveState::InFlight {
            generation: self.generation,
            request_id,
            method,
        };
        url.clone_into(&mut self.active_url);
        self.active_method = method;
        let _ = self.push_trace(
            self.generation,
            Some(request_id),
            None,
            NavigationStage::FetchStarted { method },
            url,
        );
        Ok(NavigationToken {
            tab_id: self.tab_id,
            navigation_generation: self.generation,
            request_id,
        })
    }

    /// Cancels any active in-flight navigation (Stop, Back/Forward, fragment nav).
    ///
    /// Bumps `navigation_generation` so any racing async completion is guaranteed
    /// to be rejected as [`StaleNavigation::Superseded`].
    pub fn cancel_active(&mut self, reason: &str) {
        if self.closed {
            return;
        }
        if let ActiveState::InFlight {
            generation,
            request_id,
            ..
        } = self.active_state
        {
            let url = self.active_url.clone();
            let _ = self.push_trace(
                generation,
                Some(request_id),
                None,
                NavigationStage::Cancelled {
                    reason: reason.to_owned(),
                },
                &url,
            );
            self.generation = self.generation.saturating_add(1);
            self.active_state = ActiveState::Idle;
        }
    }

    /// Marks the tab closed, cancelling any in-flight navigation and rejecting
    /// all future commits, stage updates, failures, or paints.
    pub fn mark_tab_closed(&mut self) {
        if self.closed {
            return;
        }
        self.cancel_active("tab_closed");
        self.closed = true;
        self.generation = self.generation.saturating_add(1);
    }

    /// Validates `token` and records an intermediate navigation stage
    /// (`Redirected`, `ResponseReceived`, `ContentDecoded`, `Parsed`).
    ///
    /// # Errors
    /// Returns [`StaleNavigation`] if `token` is stale, superseded, already
    /// committed/terminated, mismatched, or from a closed tab.
    pub fn accept_stage(
        &mut self,
        token: NavigationToken,
        stage: NavigationStage,
        url: &str,
    ) -> Result<NavigationTraceEvent, StaleNavigation> {
        self.validate_in_flight(token)?;
        Ok(self.push_trace(
            token.navigation_generation,
            Some(token.request_id),
            None,
            stage,
            url,
        ))
    }

    /// Atomically commits the winning navigation for `token`.
    ///
    /// Enforces the single-winner invariant:
    /// - Rejects any superseded, cancelled, mismatched, or closed-tab token.
    /// - Rejects any duplicate commit attempt for the same generation.
    /// - Updates session history (truncating forward entries after the current
    ///   index per WHATWG HTML §7.4.1, unless replacing an error/crash page for
    ///   the same URL).
    ///
    /// # Errors
    /// Returns [`StaleNavigation`] if `token` is not the active in-flight winner.
    pub fn commit(
        &mut self,
        token: NavigationToken,
        final_url: &str,
        status: u16,
        method: NavigationMethod,
    ) -> Result<CommittedNavigation, StaleNavigation> {
        self.validate_in_flight(token)?;
        self.next_document_id = self.next_document_id.saturating_add(1);
        let document_id = self.next_document_id;
        self.active_state = ActiveState::Committed {
            generation: token.navigation_generation,
            document_id,
        };
        self.committed_document_id = Some(document_id);
        self.first_painted_document_id = None;
        self.last_failure = None;
        self.in_renderer_loss = false;
        self.pending_retry = None;
        final_url.clone_into(&mut self.active_url);
        self.active_method = method;

        let entry = HistoryEntryRecord {
            url: final_url.to_owned(),
            method,
            document_id,
        };
        let history_index = if let Some(idx) = self.history_index {
            if self
                .history
                .get(idx)
                .is_some_and(|cur| cur.url == final_url)
            {
                self.history[idx] = entry;
                idx
            } else {
                self.history.truncate(idx + 1);
                self.history.push(entry);
                idx + 1
            }
        } else {
            self.history.push(entry);
            0
        };
        self.history_index = Some(history_index);

        let trace_event = self.push_trace(
            token.navigation_generation,
            Some(token.request_id),
            Some(document_id),
            NavigationStage::Committed { document_id },
            final_url,
        );
        Ok(CommittedNavigation {
            token,
            document_id,
            final_url: final_url.to_owned(),
            status,
            method,
            history_index,
            trace_event,
        })
    }

    /// Traverses preserved session history (Back `-1` or Forward `+1`),
    /// cancelling any in-flight navigation and committing the target entry
    /// without truncating history.
    ///
    /// # Errors
    /// Returns [`StaleNavigation::TabClosed`] if closed, or `None` inside `Ok`
    /// when `delta` is out of bounds.
    pub fn traverse_history(
        &mut self,
        delta: isize,
    ) -> Result<Option<CommittedNavigation>, StaleNavigation> {
        if self.closed {
            return Err(StaleNavigation::TabClosed);
        }
        let Some(cur) = self.history_index else {
            return Ok(None);
        };
        let target_idx = cur.checked_add_signed(delta);
        let Some(target_idx) = target_idx.filter(|&i| i < self.history.len()) else {
            return Ok(None);
        };
        self.cancel_active("history_traversal");
        self.generation = self.generation.saturating_add(1);
        self.next_request_id = self.next_request_id.saturating_add(1);
        self.next_document_id = self.next_document_id.saturating_add(1);
        let token = NavigationToken {
            tab_id: self.tab_id,
            navigation_generation: self.generation,
            request_id: self.next_request_id,
        };
        let document_id = self.next_document_id;
        let target = self.history[target_idx].clone();
        self.history[target_idx].document_id = document_id;
        self.history_index = Some(target_idx);
        self.active_state = ActiveState::Committed {
            generation: token.navigation_generation,
            document_id,
        };
        self.committed_document_id = Some(document_id);
        self.first_painted_document_id = None;
        self.last_failure = None;
        self.in_renderer_loss = false;
        self.pending_retry = None;
        target.url.clone_into(&mut self.active_url);
        self.active_method = target.method;

        let trace_event = self.push_trace(
            token.navigation_generation,
            Some(token.request_id),
            Some(document_id),
            NavigationStage::Committed { document_id },
            &target.url,
        );
        Ok(Some(CommittedNavigation {
            token,
            document_id,
            final_url: target.url,
            status: 200,
            method: target.method,
            history_index: target_idx,
            trace_event,
        }))
    }

    /// Records the first visible paint for `document_id`.
    ///
    /// Rejects stale paints belonging to an older/superseded document or a
    /// closed tab.
    ///
    /// # Errors
    /// Returns [`StaleNavigation`] if closed or `document_id` is not active.
    pub fn record_first_visible_paint(
        &mut self,
        document_id: u64,
        presented_frame_id: u64,
    ) -> Result<NavigationTraceEvent, StaleNavigation> {
        if self.closed {
            return Err(StaleNavigation::TabClosed);
        }
        if self.committed_document_id != Some(document_id) {
            return Err(StaleNavigation::StaleDocument {
                active_document_id: self.committed_document_id,
                received_document_id: document_id,
            });
        }
        self.first_painted_document_id = Some(document_id);
        let url = self.active_url.clone();
        Ok(self.push_trace(
            self.generation,
            None,
            Some(document_id),
            NavigationStage::FirstVisiblePaint { presented_frame_id },
            &url,
        ))
    }

    /// Whether the currently committed document has recorded a first visible paint.
    #[must_use]
    pub fn has_first_visible_paint(&self) -> bool {
        self.committed_document_id.is_some()
            && self.committed_document_id == self.first_painted_document_id
    }

    /// Records a typed [`NavigationFailure`] for an in-flight `token`.
    ///
    /// Preserves the tab's existing session history stack untouched so Back
    /// continues to return to the last good document instead of an `about:error`
    /// entry. Also stores the retry target + method so non-idempotent requests
    /// require consent before replay.
    ///
    /// # Errors
    /// Returns [`StaleNavigation`] if `token` was superseded, cancelled,
    /// already committed, or from a closed tab.
    pub fn fail(
        &mut self,
        token: NavigationToken,
        failure: NavigationFailure,
    ) -> Result<FailedNavigation, StaleNavigation> {
        let method = self.validate_in_flight(token)?;
        self.active_state = ActiveState::Failed {
            generation: token.navigation_generation,
        };
        let category = failure.category();
        let failed_url = failure.url().to_owned();
        self.in_renderer_loss = failure.is_renderer_loss();
        self.pending_retry = Some(RetryTarget {
            url: failed_url.clone(),
            method,
            replaces_error_page: true,
        });
        self.last_failure = Some(failure.clone());
        let trace_event = self.push_trace(
            token.navigation_generation,
            Some(token.request_id),
            None,
            NavigationStage::Failed { category },
            &failed_url,
        );
        Ok(FailedNavigation {
            tab_id: self.tab_id,
            navigation_generation: token.navigation_generation,
            request_id: Some(token.request_id),
            failure,
            requires_resubmit_consent: method.requires_resubmit_consent(),
            trace_event,
        })
    }

    /// Records an asynchronous renderer process crash/exit outside of a fetch.
    ///
    /// Cancels any in-flight navigation, preserves session history, enters
    /// renderer-loss recovery state, and records the last active URL + method
    /// for safe recovery via [`Self::plan_retry`].
    pub fn record_renderer_loss(&mut self, url: &str, detail: &str) -> FailedNavigation {
        self.cancel_active("renderer_loss");
        self.generation = self.generation.saturating_add(1);
        let target_url = if url.is_empty() {
            self.active_url.clone()
        } else {
            url.to_owned()
        };
        let method = self.active_method;
        let failure = NavigationFailure::RendererLoss {
            url: target_url.clone(),
            detail: detail.to_owned(),
        };
        self.active_state = ActiveState::Failed {
            generation: self.generation,
        };
        self.in_renderer_loss = true;
        self.pending_retry = Some(RetryTarget {
            url: target_url.clone(),
            method,
            replaces_error_page: true,
        });
        self.last_failure = Some(failure.clone());
        let trace_event = self.push_trace(
            self.generation,
            None,
            self.committed_document_id,
            NavigationStage::Failed {
                category: NavigationFailureCategory::RendererLoss,
            },
            &target_url,
        );
        FailedNavigation {
            tab_id: self.tab_id,
            navigation_generation: self.generation,
            request_id: None,
            failure,
            requires_resubmit_consent: method.requires_resubmit_consent(),
            trace_event,
        }
    }

    /// Computes a safe [`RetryPlan`] for Reload / Retry on this tab.
    ///
    /// Spec: RFC 9110 §9.2.2 — non-idempotent requests (`POST`, etc.) return
    /// [`RetryPlan::RequiresResubmitConsent`] when `consent == RetryConsent::Implicit`,
    /// and only return [`RetryPlan::Execute`] once the caller supplies
    /// [`RetryConsent::ConfirmedResubmit`].
    #[must_use]
    pub fn plan_retry(&self, consent: RetryConsent) -> Option<RetryPlan> {
        if self.closed {
            return None;
        }
        let target = if let Some(retry) = &self.pending_retry {
            retry.clone()
        } else if let Some(entry) = self.history_index.and_then(|i| self.history.get(i)) {
            RetryTarget {
                url: entry.url.clone(),
                method: entry.method,
                replaces_error_page: false,
            }
        } else if !self.active_url.is_empty() {
            RetryTarget {
                url: self.active_url.clone(),
                method: self.active_method,
                replaces_error_page: false,
            }
        } else {
            return None;
        };

        if target.method.requires_resubmit_consent() && consent != RetryConsent::ConfirmedResubmit {
            Some(RetryPlan::RequiresResubmitConsent {
                url: target.url,
                method: target.method,
            })
        } else {
            Some(RetryPlan::Execute {
                url: target.url,
                method: target.method,
                replaces_error_page: target.replaces_error_page,
            })
        }
    }

    /// Invokes `hook` for the current failure state, if any.
    pub fn notify_error_hook(&self, hook: &mut dyn NavigationErrorHook) {
        if let Some(failure) = &self.last_failure {
            let requires_resubmit_consent = self
                .pending_retry
                .as_ref()
                .is_some_and(|r| r.method.requires_resubmit_consent());
            hook.on_navigation_error(&NavigationErrorView {
                tab_id: self.tab_id,
                navigation_generation: self.generation,
                failure,
                requires_resubmit_consent,
                can_go_back: self.can_go_back(),
            });
        }
    }

    /// Evaluates [`Self::plan_retry`] and invokes `hook` when explicit
    /// resubmission consent is required.
    pub fn plan_retry_with_hook(
        &self,
        consent: RetryConsent,
        hook: &mut dyn NavigationErrorHook,
    ) -> Option<RetryPlan> {
        let plan = self.plan_retry(consent)?;
        if let RetryPlan::RequiresResubmitConsent { url, method } = &plan {
            hook.on_resubmit_consent_required(&ResubmitPrompt {
                tab_id: self.tab_id,
                url,
                method: *method,
            });
        }
        Some(plan)
    }

    fn validate_in_flight(
        &self,
        token: NavigationToken,
    ) -> Result<NavigationMethod, StaleNavigation> {
        if self.closed {
            return Err(StaleNavigation::TabClosed);
        }
        if token.tab_id != self.tab_id {
            return Err(StaleNavigation::TabMismatch {
                expected_tab_id: self.tab_id,
                received_tab_id: token.tab_id,
            });
        }
        if token.navigation_generation != self.generation {
            return Err(StaleNavigation::Superseded {
                active_generation: self.generation,
                token_generation: token.navigation_generation,
            });
        }
        match self.active_state {
            ActiveState::InFlight {
                generation,
                request_id,
                method,
            } if generation == token.navigation_generation && request_id == token.request_id => {
                Ok(method)
            }
            ActiveState::Committed { generation, .. } => {
                Err(StaleNavigation::AlreadyCommitted { generation })
            }
            ActiveState::Failed { generation } => {
                Err(StaleNavigation::AlreadyTerminal { generation })
            }
            _ => Err(StaleNavigation::Superseded {
                active_generation: self.generation,
                token_generation: token.navigation_generation,
            }),
        }
    }

    fn push_trace(
        &mut self,
        navigation_generation: u64,
        request_id: Option<u64>,
        document_id: Option<u64>,
        stage: NavigationStage,
        url: &str,
    ) -> NavigationTraceEvent {
        let ts_us = u64::try_from(self.origin.elapsed().as_micros()).unwrap_or(u64::MAX);
        let event = NavigationTraceEvent {
            ts_us,
            tab_id: self.tab_id,
            navigation_generation,
            request_id,
            document_id,
            stage,
            url_redacted: redact_url_for_trace(url),
        };
        if self.trace_enabled {
            if self.trace_log.len() >= MAX_TRACE_EVENTS {
                let drop_count = self.trace_log.len() + 1 - MAX_TRACE_EVENTS;
                self.trace_log.drain(0..drop_count);
            }
            self.trace_log.push(event.clone());
        }
        event
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ContentFailureKind, NavigationCoordinator, NavigationErrorHook, NavigationErrorView,
        NavigationFailure, NavigationFailureCategory, NavigationMethod, NavigationStage,
        NetworkFailureKind, ResubmitPrompt, RetryConsent, RetryPlan, StaleNavigation,
        TimeoutStageKind, redact_url_for_trace,
    };

    #[derive(Default)]
    struct RecordingHook {
        errors: Vec<(&'static str, bool, bool)>,
        prompts: Vec<(String, NavigationMethod)>,
    }

    impl NavigationErrorHook for RecordingHook {
        fn on_navigation_error(&mut self, view: &NavigationErrorView<'_>) {
            self.errors.push((
                view.failure.category_str(),
                view.requires_resubmit_consent,
                view.can_go_back,
            ));
        }

        fn on_resubmit_consent_required(&mut self, prompt: &ResubmitPrompt<'_>) {
            self.prompts.push((prompt.url.to_owned(), prompt.method));
        }
    }

    #[test]
    fn delayed_a_followed_by_fast_b_guarantees_single_winner_and_rejects_late_a() {
        let mut coord = NavigationCoordinator::new(1);
        coord.set_trace_enabled(true);

        let token_a = coord.begin("https://slow.example/a?secret=1", NavigationMethod::Get);
        assert!(token_a.is_ok());
        let Ok(token_a) = token_a else { return };

        let token_b = coord.begin("https://fast.example/b", NavigationMethod::Get);
        assert!(token_b.is_ok());
        let Ok(token_b) = token_b else { return };
        assert_eq!(token_b.navigation_generation, 2);

        // Fast B wins and commits cleanly.
        let committed = coord.commit(
            token_b,
            "https://fast.example/b",
            200,
            NavigationMethod::Get,
        );
        assert!(committed.is_ok());
        let Ok(committed) = committed else { return };
        assert_eq!(committed.document_id, 1);

        // Duplicate commit on B is rejected.
        assert_eq!(
            coord.commit(
                token_b,
                "https://fast.example/b",
                200,
                NavigationMethod::Get
            ),
            Err(StaleNavigation::AlreadyCommitted { generation: 2 })
        );

        // Delayed A arriving late (either succeeding or failing) is rejected!
        assert_eq!(
            coord.commit(
                token_a,
                "https://slow.example/a",
                200,
                NavigationMethod::Get
            ),
            Err(StaleNavigation::Superseded {
                active_generation: 2,
                token_generation: 1,
            })
        );
        assert_eq!(
            coord.fail(
                token_a,
                NavigationFailure::Network {
                    kind: NetworkFailureKind::Timeout(TimeoutStageKind::Total),
                    url: "https://slow.example/a".to_owned(),
                    detail: "timed out".to_owned(),
                },
            ),
            Err(StaleNavigation::Superseded {
                active_generation: 2,
                token_generation: 1,
            })
        );
        assert_eq!(coord.history().len(), 1);
        assert_eq!(coord.history()[0].url, "https://fast.example/b");
        assert!(coord.last_failure().is_none());

        // Trace recorded supersession with redacted query!
        assert!(coord.trace_events().iter().any(|ev| {
            matches!(ev.stage, NavigationStage::Superseded { by_generation: 2 })
                && ev.url_redacted == "https://slow.example/a?[redacted]"
        }));
    }

    #[test]
    fn non_idempotent_post_requires_consent_before_replay_and_preserves_history() {
        let mut coord = NavigationCoordinator::new(2);
        let Ok(t1) = coord.begin("https://shop.example/cart", NavigationMethod::Get) else {
            return;
        };
        assert!(
            coord
                .commit(t1, "https://shop.example/cart", 200, NavigationMethod::Get)
                .is_ok()
        );

        let Ok(t2) = coord.begin("https://shop.example/checkout", NavigationMethod::Post) else {
            return;
        };
        let failed = coord.fail(
            t2,
            NavigationFailure::Network {
                kind: NetworkFailureKind::OfflineOrUnreachable,
                url: "https://shop.example/checkout".to_owned(),
                detail: "connection reset".to_owned(),
            },
        );
        assert!(failed.is_ok());
        let Ok(failed) = failed else { return };
        assert!(failed.requires_resubmit_consent);

        // History still points cleanly at `/cart` (never polluted by `about:error`).
        assert_eq!(coord.history().len(), 1);
        assert_eq!(coord.history()[0].url, "https://shop.example/cart");

        let mut hook = RecordingHook::default();
        coord.notify_error_hook(&mut hook);
        assert_eq!(hook.errors, vec![("network", true, false)]);

        // Implicit reload MUST refuse auto-replay and trigger resubmit prompt.
        let plan = coord.plan_retry_with_hook(RetryConsent::Implicit, &mut hook);
        assert_eq!(
            plan,
            Some(RetryPlan::RequiresResubmitConsent {
                url: "https://shop.example/checkout".to_owned(),
                method: NavigationMethod::Post,
            })
        );
        assert_eq!(
            hook.prompts,
            vec![(
                "https://shop.example/checkout".to_owned(),
                NavigationMethod::Post
            )]
        );

        // Explicit confirmation permits replay.
        assert_eq!(
            coord.plan_retry(RetryConsent::ConfirmedResubmit),
            Some(RetryPlan::Execute {
                url: "https://shop.example/checkout".to_owned(),
                method: NavigationMethod::Post,
                replaces_error_page: true,
            })
        );
    }

    #[test]
    fn typed_failure_never_confuses_url_words_with_renderer_loss() {
        // A network error on `https://kernel.org/renderer/channel` is strictly
        // `Network`, NEVER `RendererLoss`.
        let net_err = NavigationFailure::Network {
            kind: NetworkFailureKind::OfflineOrUnreachable,
            url: "https://kernel.org/renderer/channel".to_owned(),
            detail: "DNS failed for kernel.org/renderer/channel".to_owned(),
        };
        assert!(!net_err.is_renderer_loss());
        assert_eq!(net_err.category(), NavigationFailureCategory::Network);
        assert_eq!(net_err.category_str(), "network");

        let crash = NavigationFailure::RendererLoss {
            url: "https://example.com/".to_owned(),
            detail: "renderer pid=42 exited with status 11".to_owned(),
        };
        assert!(crash.is_renderer_loss());
        assert_eq!(crash.category(), NavigationFailureCategory::RendererLoss);
        assert_eq!(crash.category_str(), "renderer_loss");

        let decode = NavigationFailure::Content {
            kind: ContentFailureKind::ContentDecoding,
            url: "https://example.com/bad.html".to_owned(),
            detail: "gzip decode failed".to_owned(),
        };
        assert!(!decode.is_renderer_loss());
        assert_eq!(decode.category_str(), "content");
    }

    #[test]
    fn history_traversal_cancellation_and_tab_closure_block_late_updates() {
        let mut coord = NavigationCoordinator::new(7);
        let Ok(t1) = coord.begin("https://example.com/1", NavigationMethod::Get) else {
            return;
        };
        let Ok(c1) = coord.commit(t1, "https://example.com/1", 200, NavigationMethod::Get) else {
            return;
        };
        assert!(coord.record_first_visible_paint(c1.document_id, 10).is_ok());
        assert!(coord.has_first_visible_paint());

        let Ok(t2) = coord.begin("https://example.com/2", NavigationMethod::Get) else {
            return;
        };
        let Ok(c2) = coord.commit(t2, "https://example.com/2", 200, NavigationMethod::Get) else {
            return;
        };
        // Stale paint for document 1 is rejected once document 2 committed.
        assert_eq!(
            coord.record_first_visible_paint(c1.document_id, 11),
            Err(StaleNavigation::StaleDocument {
                active_document_id: Some(c2.document_id),
                received_document_id: c1.document_id,
            })
        );

        // Start a 3rd load, then press Back before it arrives.
        let Ok(t3) = coord.begin("https://example.com/3", NavigationMethod::Get) else {
            return;
        };
        let back = coord.traverse_history(-1);
        assert!(matches!(back, Ok(Some(ref c)) if c.final_url == "https://example.com/1"));
        assert!(coord.can_go_forward());
        // Late response from t3 is rejected.
        assert!(matches!(
            coord.commit(t3, "https://example.com/3", 200, NavigationMethod::Get),
            Err(StaleNavigation::Superseded { .. })
        ));

        // Closing the tab blocks any subsequent begin/commit/paint.
        let Ok(t4) = coord.begin("https://example.com/4", NavigationMethod::Get) else {
            return;
        };
        coord.mark_tab_closed();
        assert_eq!(
            coord.commit(t4, "https://example.com/4", 200, NavigationMethod::Get),
            Err(StaleNavigation::TabClosed)
        );
        assert_eq!(
            coord.begin("https://example.com/5", NavigationMethod::Get),
            Err(StaleNavigation::TabClosed)
        );
    }

    #[test]
    fn renderer_loss_preserves_history_and_recovers_cleanly() {
        let mut coord = NavigationCoordinator::new(3);
        let Ok(t1) = coord.begin("https://example.com/a", NavigationMethod::Get) else {
            return;
        };
        assert!(
            coord
                .commit(t1, "https://example.com/a", 200, NavigationMethod::Get)
                .is_ok()
        );
        let Ok(t2) = coord.begin("https://example.com/b", NavigationMethod::Get) else {
            return;
        };
        assert!(
            coord
                .commit(t2, "https://example.com/b", 200, NavigationMethod::Get)
                .is_ok()
        );

        let loss = coord.record_renderer_loss("https://example.com/b", "renderer exited: SIGSEGV");
        assert!(loss.failure.is_renderer_loss());
        assert!(coord.is_in_renderer_loss());
        assert!(coord.can_go_back());
        assert_eq!(coord.history().len(), 2);

        // Retry plan for GET executes immediately and replaces the crash page.
        assert_eq!(
            coord.plan_retry(RetryConsent::Implicit),
            Some(RetryPlan::Execute {
                url: "https://example.com/b".to_owned(),
                method: NavigationMethod::Get,
                replaces_error_page: true,
            })
        );
        let Ok(t_rec) = coord.begin("https://example.com/b", NavigationMethod::Get) else {
            return;
        };
        let Ok(recovered) =
            coord.commit(t_rec, "https://example.com/b", 200, NavigationMethod::Get)
        else {
            return;
        };
        assert!(!coord.is_in_renderer_loss());
        assert!(coord.last_failure().is_none());
        assert_eq!(recovered.final_url, "https://example.com/b");
        assert_eq!(coord.history().len(), 2);
    }

    #[test]
    fn trace_url_redaction_strips_sensitive_components() {
        assert_eq!(
            redact_url_for_trace("https://alice:hunter2@example.com:8443/pay?token=abc#sec"),
            "https://example.com:8443/pay?[redacted]#[redacted]"
        );
        assert_eq!(
            redact_url_for_trace("https://example.com/docs"),
            "https://example.com/docs"
        );
        assert_eq!(
            redact_url_for_trace("file:///var/docs/private/report.html"),
            "file://[redacted]/report.html"
        );
        assert_eq!(
            redact_url_for_trace("data:text/html;base64,PHNjcmlwdD4="),
            "data:text/html;[redacted]"
        );
        assert_eq!(redact_url_for_trace("about:newtab?foo=bar"), "about:newtab");
    }
}
