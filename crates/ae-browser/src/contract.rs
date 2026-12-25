//! Thread-safe asynchronous embedding contract implementing Aux Engine SPEC §21.
//!
//! Unlike the single-threaded `!Send` `ae_embed::host::Host` and
//! `ae_embed::Embed` surfaces, every handle in this module (`AsyncEngine`,
//! `AsyncStoragePartition`, `AsyncWebView`, `FrameSink`, `AudioTap`,
//! `ExtensionManager`) is `Send + Sync` and backed by a pluggable
//! [`BrowserDriver`] (implemented by [`crate::BrowserRuntime`] over
//! `ae-kernel::BrowserKernel`, `ae-net::NetworkService`, and OS-sandboxed
//! `ae-renderer` children).
//!
//! This module is the shared embedding contract: `ae-embed` re-exports it as
//! `ae_embed::async_sdk` and adds the launch constructor, so applications
//! depend on `ae-embed` alone (SPEC §21; `xtask boundary`).
//!
//! CPU frames today and GPU shared-texture frames in `HOST-09b` arrive through
//! the exact same [`FrameSink`] trait via [`FramePayload`].
//!
//! Spec: Aux Engine SPEC §4.4 and §21 (`ae-embed`).

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::task::{Context, Poll, Waker};

use ae_a11y::SnapshotError;
pub use ae_agent::ReadOptions;
use ae_devtools::SessionError;
use ae_dom::DomError;

/// A snapshot, session, protocol, or evaluation failure.
#[derive(Debug)]
pub enum EmbedError {
    /// The devtools realm could not be created.
    Session(SessionError),
    /// The snapshot was not a valid accessibility tree input.
    Snapshot(SnapshotError),
    /// The runtime document could not be created.
    Document(DomError),
    /// CDP returned a protocol error. The value is the error message.
    Protocol(String),
    /// The expression threw or was rejected by the virtual machine.
    Exception(String),
    /// The CDP response was not a successful evaluation.
    Response(String),
}

impl fmt::Display for EmbedError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Session(error) => write!(formatter, "embed session: {error}"),
            Self::Snapshot(error) => write!(formatter, "embed snapshot: {error}"),
            Self::Document(error) => write!(formatter, "embed document: {error}"),
            Self::Protocol(message) => write!(formatter, "embed protocol error: {message}"),
            Self::Exception(message) => write!(formatter, "embed exception: {message}"),
            Self::Response(message) => write!(formatter, "embed response: {message}"),
        }
    }
}

impl std::error::Error for EmbedError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Session(error) => Some(error),
            Self::Snapshot(error) => Some(error),
            Self::Document(error) => Some(error),
            Self::Protocol(_) | Self::Exception(_) | Self::Response(_) => None,
        }
    }
}

/// A host-owned or offscreen surface a view renders into (`ae_embed::sdk::WebView`
/// and [`AsyncWebView`] both target one).
///
/// The Linux variant names the Wayland compositor socket; X11 has no variant
/// on purpose (see [`ae_sandbox::DisplayServer`]: the shell must refuse X11
/// loudly instead of mispainting). Every variant is alpha-capable for
/// translucent shells.
///
/// Spec: Aux Engine SPEC §21 (`HostSurface`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostSurface {
    /// Headless CPU/GPU offscreen target at `width` by `height` CSS pixels.
    Headless {
        /// Viewport width in CSS pixels.
        width: u32,
        /// Viewport height in CSS pixels.
        height: u32,
    },
    /// Linux Wayland surface.
    Wayland {
        /// Value of `WAYLAND_DISPLAY`, or `None` for the compositor default.
        display: Option<String>,
        /// Host compositor surface identifier.
        surface_id: u64,
    },
    /// macOS `CALayer`/`IOSurface` host surface.
    MacOS {
        /// Host layer identifier.
        layer_id: u64,
    },
    /// Windows `HWND`/`DirectComposition` host surface.
    Windows {
        /// Host window identifier.
        window_id: u64,
    },
    /// Android host surface.
    Android {
        /// Host surface identifier.
        surface_id: u64,
    },
    /// Headless GPU offscreen target at `width` by `height` device pixels.
    OffscreenGpu {
        /// Target width in device pixels.
        width: u32,
        /// Target height in device pixels.
        height: u32,
    },
}

impl HostSurface {
    /// Reports whether this surface needs no display server.
    #[must_use]
    pub const fn is_headless(&self) -> bool {
        match self {
            Self::Headless { .. } | Self::OffscreenGpu { .. } => true,
            Self::Wayland { .. }
            | Self::MacOS { .. }
            | Self::Windows { .. }
            | Self::Android { .. } => false,
        }
    }

    /// Picks the headed surface for this session, or a headless fallback.
    ///
    /// On Linux this returns [`HostSurface::Wayland`] when `WAYLAND_DISPLAY`
    /// (or `WAYLAND_SOCKET`) is set and a headless surface otherwise; on
    /// macOS it returns [`HostSurface::MacOS`] with layer `0` (the embedder
    /// replaces the placeholder with its real layer). X11 is never picked:
    /// it reports headless so the shell falls back to offscreen rendering
    /// instead of painting into an unsupported protocol.
    #[must_use]
    pub fn detect_or_headless(width: u32, height: u32) -> Self {
        match ae_sandbox::display_server() {
            ae_sandbox::DisplayServer::Wayland { socket } => Self::Wayland {
                display: socket,
                surface_id: 0,
            },
            ae_sandbox::DisplayServer::MacOS => Self::MacOS { layer_id: 0 },
            ae_sandbox::DisplayServer::X11 | ae_sandbox::DisplayServer::Headless => {
                Self::Headless { width, height }
            }
        }
    }
}
/// Theme, accent, and translucency configuration for a partition's views.
///
/// Spec: Aux Engine SPEC §21 (`StoragePartition::set_appearance`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppearanceConfig {
    /// Dark theme active.
    pub dark: bool,
    /// Accent colour as an `#rrggbb` string.
    pub accent: String,
    /// Translucent materials enabled.
    pub translucent: bool,
    /// Automatic darkening enabled.
    pub auto_dark: bool,
}

impl Default for AppearanceConfig {
    fn default() -> Self {
        Self {
            dark: false,
            accent: "#2563eb".to_owned(),
            translucent: false,
            auto_dark: false,
        }
    }
}
/// Describes one cookie/storage/cache/extension partition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartitionSpec {
    /// Human-readable partition name (for example a profile name).
    pub name: String,
    /// Whether the partition persists to disk.
    pub persistent: bool,
    /// Optional profile directory used by `ae_embed::sdk::Engine::open_partition`.
    pub profile_dir: Option<PathBuf>,
    /// Optional shared storage quota in bytes across all buckets.
    pub quota_bytes: Option<u64>,
}

impl PartitionSpec {
    /// Creates an ephemeral (in-memory) partition spec.
    #[must_use]
    pub fn ephemeral(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            persistent: false,
            profile_dir: None,
            quota_bytes: None,
        }
    }

    /// Creates a persistent (on-disk) partition spec.
    #[must_use]
    pub fn persistent(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            persistent: true,
            profile_dir: None,
            quota_bytes: None,
        }
    }

    /// Creates a persistent partition spec rooted at `profile_dir`.
    #[must_use]
    pub fn persistent_at(name: &str, profile_dir: impl Into<PathBuf>) -> Self {
        Self {
            name: name.to_owned(),
            persistent: true,
            profile_dir: Some(profile_dir.into()),
            quota_bytes: None,
        }
    }

    /// Overrides the shared storage quota (in bytes) for this partition.
    #[must_use]
    pub const fn with_quota(mut self, quota_bytes: u64) -> Self {
        self.quota_bytes = Some(quota_bytes);
        self
    }
}
/// Whether a navigation proceeds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavigationDecision {
    /// Load the requested document.
    Allow,
    /// Stay on the current document.
    Cancel,
}
/// Optional Safe Browsing-style URL reputation check (SPEC §21).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReputationCheck {
    /// URL the view is about to load.
    pub url: String,
}

/// Reputation verdict returned by `ae_embed::sdk::ViewDelegate::on_url_reputation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReputationDecision {
    /// URL is allowed.
    Allow,
    /// URL is blocked before any request is sent.
    Block,
}

/// Opaque identifier for a navigation issued on an [`AsyncWebView`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NavigationId(pub u64);

/// Opaque identifier for an installed extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ExtensionId(pub u64);

/// Wall-clock timestamp in milliseconds since the Unix epoch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Timestamp {
    /// Milliseconds since `1970-01-01T00:00:00Z`.
    pub unix_ms: u64,
}

impl Timestamp {
    /// Creates a timestamp representing the Unix epoch.
    #[must_use]
    pub const fn epoch() -> Self {
        Self { unix_ms: 0 }
    }

    /// Creates a timestamp from epoch milliseconds.
    #[must_use]
    pub const fn from_unix_ms(unix_ms: u64) -> Self {
        Self { unix_ms }
    }
}

/// Bitmask selecting which browsing data categories [`AsyncStoragePartition::clear_data`] removes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct DataKinds(u32);

impl DataKinds {
    /// Cookies (including partitioned cookies).
    pub const COOKIES: Self = Self(1 << 0);
    /// `localStorage` and `sessionStorage`.
    pub const STORAGE: Self = Self(1 << 1);
    /// HTTP and subresource cache entries.
    pub const CACHE: Self = Self(1 << 2);
    /// `IndexedDB` databases.
    pub const INDEXED_DB: Self = Self(1 << 3);
    /// All supported browsing data categories.
    pub const ALL: Self = Self(0b1111);

    /// Combines two category sets.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Reports whether all flags in `other` are present.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Raw bit representation.
    #[must_use]
    pub const fn bits(self) -> u32 {
        self.0
    }
}

/// Request parameters for [`AsyncWebView::navigate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavigationRequest {
    /// Target URL (`https://`, `http://`, `about:`, `data:`, or `file://`).
    pub url: String,
    /// HTTP method (`GET`, `POST`, etc.).
    pub method: String,
    /// Additional request headers.
    pub headers: Vec<(String, String)>,
    /// Optional request body bytes.
    pub body: Option<Vec<u8>>,
    /// Optional HTTP `Referer`.
    pub referrer: Option<String>,
    /// Replace the current history entry instead of pushing a new one.
    pub replace: bool,
    /// Optional caller-supplied HTML body (skips network fetch when present).
    pub html_override: Option<String>,
}

impl NavigationRequest {
    /// Builds a simple `GET` navigation to `url`.
    #[must_use]
    pub fn get(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            method: "GET".to_owned(),
            headers: Vec::new(),
            body: None,
            referrer: None,
            replace: false,
            html_override: None,
        }
    }

    /// Builds a navigation installing caller-supplied `html` for `url`.
    #[must_use]
    pub fn html(url: impl Into<String>, html: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            method: "GET".to_owned(),
            headers: Vec::new(),
            body: None,
            referrer: None,
            replace: false,
            html_override: Some(html.into()),
        }
    }
}

/// Execution realm selector for [`AsyncWebView::evaluate`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ScriptWorld {
    /// The page's primary JavaScript realm.
    Main,
    /// An isolated extension/automation world identified by name.
    Isolated(String),
}

/// Typed value returned from [`AsyncWebView::evaluate`].
#[derive(Debug, Clone, PartialEq)]
pub enum JsValue {
    /// JavaScript `undefined` or `null`.
    Null,
    /// JavaScript boolean.
    Bool(bool),
    /// JavaScript IEEE 754 number.
    Number(f64),
    /// Stringified JavaScript value.
    String(String),
}

impl JsValue {
    /// Parses a stringified renderer eval result into a [`JsValue`].
    #[must_use]
    pub fn from_renderer_string(raw: String) -> Self {
        match raw.as_str() {
            "null" | "undefined" => Self::Null,
            "true" => Self::Bool(true),
            "false" => Self::Bool(false),
            _ => raw
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite() && !raw.is_empty() && raw.trim() == raw)
                .map_or(Self::String(raw), Self::Number),
        }
    }

    /// Renders this value as text for callers expecting a string representation.
    #[must_use]
    pub fn as_display_string(&self) -> String {
        match self {
            Self::Null => "null".to_owned(),
            Self::Bool(b) => b.to_string(),
            Self::Number(n) => n.to_string(),
            Self::String(s) => s.clone(),
        }
    }
}

/// Format magic header for [`PageSnapshotBlob`].
const SNAPSHOT_MAGIC: &[u8; 4] = b"AEBS";
/// Format version for [`PageSnapshotBlob`].
pub const SNAPSHOT_FORMAT_VERSION: u16 = 1;
/// Hard upper bound on decoded snapshot size (32 MiB).
pub const MAX_SNAPSHOT_BYTES: usize = 32 * 1024 * 1024;

/// Serialized cold snapshot produced by [`AsyncWebView::serialize_state`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageSnapshotBlob {
    /// Snapshot wire format version.
    pub format_version: u16,
    /// Serialized document URL.
    pub url: String,
    /// Raw encoded payload bytes (`AEBS` magic, version, then the length-prefixed
    /// URL, HTML and, when the document had one, `Content-Security-Policy`).
    pub bytes: Vec<u8>,
}

impl PageSnapshotBlob {
    /// Encodes `(url, html)` into a bounded, versioned [`PageSnapshotBlob`].
    ///
    /// # Errors
    /// Returns [`EmbedError::Response`] if the payload exceeds [`MAX_SNAPSHOT_BYTES`].
    pub fn encode(url: &str, html: &str) -> Result<Self, EmbedError> {
        Self::encode_document(url, html, "")
    }

    /// [`Self::encode`] for a document served with a policy, which has to come
    /// back with it: the scripts it blocked are still in the markup.
    pub(crate) fn encode_document(url: &str, html: &str, policy: &str) -> Result<Self, EmbedError> {
        let url_bytes = url.as_bytes();
        let html_bytes = html.as_bytes();
        let total = 4_usize
            .saturating_add(2)
            .saturating_add(4)
            .saturating_add(url_bytes.len())
            .saturating_add(4)
            .saturating_add(html_bytes.len())
            .saturating_add(4)
            .saturating_add(policy.len());
        if total > MAX_SNAPSHOT_BYTES {
            return Err(EmbedError::Response("page snapshot exceeds 32 MiB".into()));
        }
        let url_len = u32::try_from(url_bytes.len())
            .map_err(|_| EmbedError::Response("snapshot URL too long".into()))?;
        let html_len = u32::try_from(html_bytes.len())
            .map_err(|_| EmbedError::Response("snapshot HTML too long".into()))?;
        let mut bytes = Vec::with_capacity(total);
        bytes.extend_from_slice(SNAPSHOT_MAGIC);
        bytes.extend_from_slice(&SNAPSHOT_FORMAT_VERSION.to_le_bytes());
        bytes.extend_from_slice(&url_len.to_le_bytes());
        bytes.extend_from_slice(url_bytes);
        bytes.extend_from_slice(&html_len.to_le_bytes());
        bytes.extend_from_slice(html_bytes);
        if !policy.is_empty() {
            let policy_len = u32::try_from(policy.len())
                .map_err(|_| EmbedError::Response("snapshot policy too long".into()))?;
            bytes.extend_from_slice(&policy_len.to_le_bytes());
            bytes.extend_from_slice(policy.as_bytes());
        }
        Ok(Self {
            format_version: SNAPSHOT_FORMAT_VERSION,
            url: url.to_owned(),
            bytes,
        })
    }

    /// Validates and decodes `(url, html)` from this blob.
    ///
    /// # Errors
    /// Returns [`EmbedError::Response`] on malformed headers, versions, or bounds.
    pub fn decode(&self) -> Result<(String, String), EmbedError> {
        self.decode_document().map(|(url, html, _)| (url, html))
    }

    /// `(url, html, policy)` of this blob.
    pub(crate) fn decode_document(&self) -> Result<(String, String, String), EmbedError> {
        if self.bytes.len() < 14 || self.bytes.len() > MAX_SNAPSHOT_BYTES {
            return Err(EmbedError::Response("invalid snapshot blob length".into()));
        }
        if &self.bytes[..4] != SNAPSHOT_MAGIC {
            return Err(EmbedError::Response("invalid snapshot blob magic".into()));
        }
        let ver = u16::from_le_bytes([self.bytes[4], self.bytes[5]]);
        if ver != SNAPSHOT_FORMAT_VERSION {
            return Err(EmbedError::Response(format!(
                "unsupported snapshot blob version {ver}"
            )));
        }
        let url_len = usize::try_from(u32::from_le_bytes([
            self.bytes[6],
            self.bytes[7],
            self.bytes[8],
            self.bytes[9],
        ]))
        .map_err(|_| EmbedError::Response("snapshot URL length overflow".into()))?;
        let url_end = 10_usize
            .checked_add(url_len)
            .filter(|&end| end <= self.bytes.len())
            .ok_or_else(|| EmbedError::Response("snapshot URL truncated".into()))?;
        let url = std::str::from_utf8(&self.bytes[10..url_end])
            .map_err(|_| EmbedError::Response("snapshot URL is not UTF-8".into()))?
            .to_owned();
        let html_len_end = url_end
            .checked_add(4)
            .filter(|&end| end <= self.bytes.len())
            .ok_or_else(|| EmbedError::Response("snapshot HTML length truncated".into()))?;
        let html_len = usize::try_from(u32::from_le_bytes([
            self.bytes[url_end],
            self.bytes[url_end + 1],
            self.bytes[url_end + 2],
            self.bytes[url_end + 3],
        ]))
        .map_err(|_| EmbedError::Response("snapshot HTML length overflow".into()))?;
        let html_end = html_len_end
            .checked_add(html_len)
            .filter(|&end| end <= self.bytes.len())
            .ok_or_else(|| EmbedError::Response("snapshot HTML length mismatch".into()))?;
        let html = std::str::from_utf8(&self.bytes[html_len_end..html_end])
            .map_err(|_| EmbedError::Response("snapshot HTML is not UTF-8".into()))?
            .to_owned();
        Ok((url, html, snapshot_policy(&self.bytes[html_end..])?))
    }
}

/// The optional policy segment that ends a snapshot.
fn snapshot_policy(rest: &[u8]) -> Result<String, EmbedError> {
    if rest.is_empty() {
        return Ok(String::new());
    }
    let malformed = || EmbedError::Response("snapshot policy is malformed".into());
    let (length, policy) = rest.split_at_checked(4).ok_or_else(malformed)?;
    let length = u32::from_le_bytes(length.try_into().map_err(|_| malformed())?);
    if usize::try_from(length).map_err(|_| malformed())? != policy.len() {
        return Err(malformed());
    }
    String::from_utf8(policy.to_vec()).map_err(|_| malformed())
}

/// Options controlling [`AsyncWebView::semantic_tree`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TreeOptions {
    /// Maximum number of nodes returned.
    pub max_nodes: usize,
    /// Return only landmarks, headings, and interactive controls.
    pub outline_only: bool,
    /// Optional previous revision for delta filtering.
    pub since_revision: Option<u64>,
}

impl Default for TreeOptions {
    fn default() -> Self {
        Self {
            max_nodes: 4096,
            outline_only: false,
            since_revision: None,
        }
    }
}

/// One accessibility/semantic node returned across the isolated child IPC boundary.
#[derive(Debug, Clone, PartialEq)]
pub struct SemanticTreeNode {
    /// Accessibility role name.
    pub role: String,
    /// Accessible name.
    pub name: String,
    /// Optional value (input text, heading level, etc.).
    pub value: String,
    /// Bounds X in CSS pixels.
    pub x: f32,
    /// Bounds Y in CSS pixels.
    pub y: f32,
    /// Bounds width in CSS pixels.
    pub width: f32,
    /// Bounds height in CSS pixels.
    pub height: f32,
    /// Whether the node accepts keyboard focus.
    pub focusable: bool,
}

/// Revision-stamped semantic tree produced by [`AsyncWebView::semantic_tree`].
#[derive(Debug, Clone, PartialEq)]
pub struct SemanticTree {
    /// Monotonic revision of this snapshot.
    pub revision: u64,
    /// Nodes in document order.
    pub nodes: Vec<SemanticTreeNode>,
}

/// Structured page extraction returned by [`AsyncWebView::read_page`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedPage {
    /// Page URL.
    pub url: String,
    /// Extracted title (from the accessibility tree when available).
    pub title: String,
    /// Visible rendered text extracted from the isolated child.
    pub text: String,
}

/// Engine-native agent action dispatched by [`AsyncWebView::perform`].
#[derive(Debug, Clone, PartialEq)]
pub enum AgentAction {
    /// Click at `(x, y)` in CSS pixels.
    Click {
        /// Horizontal coordinate.
        x: f32,
        /// Vertical coordinate.
        y: f32,
    },
    /// Send printable key text to the focused control.
    TypeText {
        /// UTF-8 printable text.
        text: String,
    },
    /// Scroll the root viewport by `(dx, dy)` CSS pixels.
    Scroll {
        /// Horizontal delta.
        dx: i32,
        /// Vertical delta.
        dy: i32,
    },
    /// Wait until pending child work completes.
    WaitIdle,
}

/// Result returned by [`AsyncWebView::perform`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionResult {
    /// Whether the action completed successfully.
    pub ok: bool,
    /// Current view URL after the action.
    pub url: String,
    /// Whether the action reported a DOM mutation.
    pub dom_changed: bool,
    /// Concise summary of the action.
    pub summary: String,
}

/// Options for [`AsyncWebView::atomic_snapshot`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnapshotOptions {
    /// Include the latest frame payload alongside the semantic tree.
    pub include_pixels: bool,
    /// Request Set-of-Mark annotations when supported.
    pub draw_set_of_mark: bool,
}

impl Default for SnapshotOptions {
    fn default() -> Self {
        Self {
            include_pixels: true,
            draw_set_of_mark: false,
        }
    }
}

/// Payload carried by [`DeliveredFrame`].
///
/// CPU frames arrive today via [`FramePayload::CpuRgba8`]; GPU shared-texture
/// frames from `HOST-09b` arrive through this exact same enum and [`FrameSink`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FramePayload {
    /// Straight RGBA8 pixel buffer copied once from the isolated child frame.
    CpuRgba8 {
        /// Shared immutable pixel bytes (`stride * height`).
        bytes: Arc<[u8]>,
        /// Row stride in bytes.
        stride: usize,
    },
    /// Exportable GPU texture handle + timeline fence (`HOST-09b`).
    GpuHandle {
        /// Platform handle identifier (`IOSurfaceID`, `dmabuf` token, or D3D handle).
        handle_id: u64,
        /// Timeline fence value the consumer waits on before sampling.
        fence_value: u64,
    },
}

/// A frame delivered asynchronously to an embedder's [`FrameSink`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveredFrame {
    /// Owning view identifier.
    pub view_id: u64,
    /// Monotonic frame sequence number.
    pub sequence: u64,
    /// Frame width in device pixels.
    pub width: u32,
    /// Frame height in device pixels.
    pub height: u32,
    /// Device pixels per CSS pixel, in thousandths.
    pub scale_milli: u32,
    /// What changed since the frame with the sequence number before this one.
    pub damage: FrameDamage,
    /// Document URL associated with this frame.
    pub document_url: String,
    /// CPU pixel buffer or GPU shared-texture handle.
    pub payload: FramePayload,
}

/// Embedder frame receiver for both CPU frames and future `HOST-09b` GPU handles.
pub trait FrameSink: Send + Sync + fmt::Debug {
    /// Delivers the next frame for a view. Must be non-blocking.
    fn on_frame(&self, frame: DeliveredFrame);
}

/// Atomic visual + semantic snapshot paired at one frame sequence.
#[derive(Debug, Clone, PartialEq)]
pub struct FrameAtomicSnapshot {
    /// Frame sequence or semantic revision.
    pub revision: u64,
    /// Current URL.
    pub url: String,
    /// Semantic tree sampled from the same child document.
    pub tree: SemanticTree,
    /// Visual frame sampled alongside `tree` when requested.
    pub frame: Option<DeliveredFrame>,
}

/// Read-only PCM audio tap receiver (`SPEC.md §21`).
pub trait AudioTap: Send + Sync + fmt::Debug {
    /// Receives interleaved `f32` PCM samples.
    fn on_pcm_f32(&self, sample_rate_hz: u32, channels: u16, samples: &[f32]);
}

/// Thread-safe registry backing [`AsyncWebView::attach_audio_tap`].
#[derive(Debug, Default, Clone)]
pub struct AudioTapRegistry {
    next_id: Arc<AtomicU64>,
    taps: Arc<Mutex<BTreeMap<u64, Arc<dyn AudioTap>>>>,
}

impl AudioTapRegistry {
    /// Registers `sink` and returns an RAII [`TapGuard`] that removes it on drop.
    pub fn register(&self, sink: Arc<dyn AudioTap>) -> TapGuard {
        let id = self
            .next_id
            .fetch_add(1, Ordering::Relaxed)
            .saturating_add(1);
        if let Ok(mut guard) = self.taps.lock() {
            guard.insert(id, sink);
        }
        TapGuard {
            id,
            taps: Arc::clone(&self.taps),
        }
    }

    /// Number of currently active audio taps.
    #[must_use]
    pub fn active_count(&self) -> usize {
        self.taps.lock().map_or(0, |guard| guard.len())
    }

    /// Broadcasts one PCM buffer to all attached taps.
    pub fn broadcast(&self, sample_rate_hz: u32, channels: u16, samples: &[f32]) {
        let snapshot: Vec<Arc<dyn AudioTap>> = self
            .taps
            .lock()
            .map(|guard| guard.values().cloned().collect())
            .unwrap_or_default();
        for tap in snapshot {
            tap.on_pcm_f32(sample_rate_hz, channels, samples);
        }
    }
}

/// RAII handle that detaches an [`AudioTap`] when dropped.
#[derive(Debug)]
pub struct TapGuard {
    id: u64,
    taps: Arc<Mutex<BTreeMap<u64, Arc<dyn AudioTap>>>>,
}

impl Drop for TapGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.taps.lock() {
            guard.remove(&self.id);
        }
    }
}

/// Whether a view can step back or forward in its history.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HistoryState {
    /// There is an earlier entry.
    pub can_go_back: bool,
    /// There is a later entry.
    pub can_go_forward: bool,
}

/// One step in the life of a navigation.
///
/// A navigation reports `Started`, then `Committed` when its document replaces
/// the old one, and exactly one of `Finished`, `Failed` and `Stopped` at the end.
/// The old document stays when a navigation fails or stops before it commits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadEvent {
    /// The load began.
    Started {
        /// Requested URL.
        url: String,
    },
    /// The new document is live and its first frame is on its way.
    Committed {
        /// URL after redirects.
        url: String,
        /// Where the entry sits in the view's history.
        history: HistoryState,
    },
    /// The document loaded.
    Finished,
    /// The load could not produce a document.
    Failed {
        /// Requested URL.
        url: String,
        /// Why, for a person to read.
        reason: String,
    },
    /// [`AsyncWebView::stop`] or a newer navigation ended the load.
    Stopped,
}

/// The focused element of a page.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FocusedElement {
    /// Element id attribute, when it has one.
    pub id: String,
    /// Lower-case tag name.
    pub tag: String,
    /// Whether typed text goes into it.
    pub accepts_text: bool,
    /// Whether it is a password field.
    pub is_password: bool,
    /// Current value of a form control.
    pub value: String,
}

/// What a view's live document says about itself.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PageState {
    /// Current URL, including same-document changes.
    pub url: String,
    /// Document title.
    pub title: String,
    /// Element that receives keys.
    pub focused: Option<FocusedElement>,
    /// Scroll offset in CSS pixels.
    pub scroll: (i32, i32),
}

/// What a pointer did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerPhase {
    /// A button went down.
    Down,
    /// A button went up.
    Up,
    /// The pointer moved.
    Move,
    /// The wheel turned; the deltas say how far.
    Wheel,
}

/// One input for a page, in CSS pixels of its viewport.
#[derive(Debug, Clone, PartialEq)]
pub enum ViewInput {
    /// A mouse or trackpad event.
    Pointer {
        /// What happened.
        phase: PointerPhase,
        /// Distance from the left edge.
        x: f32,
        /// Distance from the top edge.
        y: f32,
        /// Horizontal wheel distance.
        dx: f32,
        /// Vertical wheel distance.
        dy: f32,
        /// DOM button number.
        button: u8,
        /// Clicks in this sequence.
        clicks: u8,
        /// Modifier bits: shift 1, control 2, alt 4, meta 8.
        modifiers: u8,
    },
    /// A key went down or up.
    Key {
        /// Whether it went down.
        down: bool,
        /// DOM `key`.
        key: String,
        /// DOM `code`.
        code: String,
        /// Text the key types.
        text: String,
        /// Modifier bits, as for a pointer.
        modifiers: u8,
        /// Whether the key repeats.
        repeat: bool,
    },
    /// An input method changed its marked text.
    Preedit(String),
    /// An input method committed text.
    Commit(String),
    /// An input method gave up its marked text.
    CancelComposition,
}

/// What a page did with a [`ViewInput`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct InputReply {
    /// The document changed.
    pub changed: bool,
    /// No listener called `preventDefault`.
    pub allowed: bool,
}

/// `DevTools` endpoint descriptor exposed by [`AsyncWebView::devtools_endpoint`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DevToolsEndpoint {
    /// Whether a CDP/BiDi endpoint is currently listening.
    pub enabled: bool,
    /// Chrome `DevTools` Protocol WebSocket or HTTP base URL.
    pub cdp_url: Option<String>,
    /// `WebDriver` `BiDi` WebSocket URL.
    pub bidi_url: Option<String>,
}

/// Manifest metadata for an extension registered with [`ExtensionManager`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionManifest {
    /// Human-readable extension name.
    pub name: String,
    /// Semver or version string.
    pub version: String,
    /// Declared capability/permission tokens.
    pub permissions: Vec<String>,
}

/// Snapshot of one installed extension.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionInfo {
    /// Unique extension id.
    pub id: ExtensionId,
    /// Extension manifest.
    pub manifest: ExtensionManifest,
    /// Whether the extension is currently enabled.
    pub enabled: bool,
}

/// Extension registry owned by [`AsyncEngine`] (`SPEC.md §21`).
///
/// The engine runs no extension yet, so it installs none (`EXT-01`).
#[derive(Debug, Default, Clone)]
pub struct ExtensionManager {}

impl ExtensionManager {
    /// Installs an extension described by `manifest`.
    ///
    /// # Errors
    /// Returns [`EmbedError::Response`]: extensions are not run yet.
    pub fn install(&self, manifest: ExtensionManifest) -> Result<ExtensionId, EmbedError> {
        let ExtensionManifest { name, .. } = manifest;
        Err(EmbedError::Response(format!(
            "cannot install '{name}': the engine does not run extensions yet (EXT-01)"
        )))
    }

    /// Installed extensions, in id order.
    #[must_use]
    pub fn list(&self) -> Vec<ExtensionInfo> {
        Vec::new()
    }

    /// Enables or disables `id`.
    ///
    /// # Errors
    /// Returns [`EmbedError::Response`] for an unknown `id`.
    pub fn set_enabled(&self, id: ExtensionId, _enabled: bool) -> Result<(), EmbedError> {
        Err(EmbedError::Response(format!("unknown extension {}", id.0)))
    }

    /// Uninstalls `id`, returning `true` when it existed.
    #[must_use]
    pub fn remove(&self, _id: ExtensionId) -> bool {
        false
    }
}

/// Process-pool telemetry exposed by [`AsyncEngine::stats`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EngineStats {
    /// Total live tabs managed by the engine.
    pub tabs: usize,
    /// Distinct live renderer processes.
    pub live_renderers: usize,
    /// Idle pre-warmed spare renderers.
    pub idle_spares: usize,
    /// Tabs satisfied from a pre-warmed spare.
    pub spare_hits: u64,
    /// Tabs that required a synchronous fallback spawn.
    pub sync_spawns: u64,
    /// Tabs that reused an existing `(partition, site)` renderer.
    pub site_reuses: u64,
}

/// Whether a permission request is granted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionDecision {
    /// Grant the requested capability.
    Granted,
    /// Deny the requested capability.
    Denied,
}

/// A navigation event delivered to the embedder before loading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavigationEvent {
    /// The requested URL.
    pub url: String,
}

/// One permission request with origin and capability (SPEC §21).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionRequest {
    /// Capability name such as `"geolocation"` or `"camera"`.
    pub capability: String,
    /// Origin requesting the capability.
    pub origin: String,
}

/// HTTP authentication challenge (SPEC §21).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthChallenge {
    /// Origin presenting the challenge.
    pub origin: String,
    /// Authentication realm.
    pub realm: String,
}

/// Credentials or cancellation for an [`AuthChallenge`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthDecision {
    /// Cancel the request without credentials.
    Cancel,
    /// Provide a username and password.
    Provide {
        /// Username.
        username: String,
        /// Password.
        password: String,
    },
}

/// One download request (SPEC §21).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadRequest {
    /// Source URL.
    pub url: String,
    /// Suggested file name, if any.
    pub suggested_name: Option<String>,
}

/// Whether a download is accepted (SPEC §21).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadDecision {
    /// Accept the download.
    Accept,
    /// Discard the download.
    Discard,
}

/// A page request to open a new window or tab (SPEC §21).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewWindowRequest {
    /// Requested URL.
    pub url: String,
}

/// A context-menu request from the page (SPEC §21).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextMenuRequest {
    /// Target node or element identifier.
    pub target: String,
    /// Click coordinates in CSS pixels.
    pub x: i32,
    /// Click coordinates in CSS pixels.
    pub y: i32,
}

/// Result of `window.find()` / find-in-page (SPEC §21).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindResult {
    /// Number of matches found.
    pub matches: u32,
    /// Index of the active match.
    pub active_match: Option<u32>,
}

/// Crash information delivered to [`AsyncViewDelegate::on_crash`] (SPEC §21).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrashInfo {
    /// URLs or frame description associated with the crash.
    pub url: String,
    /// Human-readable crash detail.
    pub detail: String,
}

/// Device pixels of a frame that differ from the one before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FrameDamage {
    /// Left edge.
    pub x: u32,
    /// Top edge.
    pub y: u32,
    /// Width.
    pub width: u32,
    /// Height.
    pub height: u32,
}

/// Thread-safe delegate callbacks, the `Send + Sync` form of SPEC §21's
/// `ViewDelegate`.
pub trait AsyncViewDelegate: Send + Sync + fmt::Debug {
    /// Decides whether `url` may load.
    fn on_navigation(&self, url: &str) -> NavigationDecision {
        let _ = url;
        NavigationDecision::Allow
    }

    /// Optional URL reputation check before any network request leaves the process.
    fn on_url_reputation(&self, req: &ReputationCheck) -> ReputationDecision {
        let _ = req;
        ReputationDecision::Allow
    }

    /// Permission prompt callback. No web API asks for a capability yet
    /// (UI-02, API-05), so it is not called.
    fn on_permission(&self, req: &PermissionRequest) -> PermissionDecision {
        let _ = req;
        PermissionDecision::Denied
    }

    /// HTTP authentication challenge callback.
    fn on_auth_challenge(&self, req: &AuthChallenge) -> AuthDecision {
        let _ = req;
        AuthDecision::Cancel
    }

    /// Download decision callback.
    fn on_download(&self, req: &DownloadRequest) -> DownloadDecision {
        let _ = req;
        DownloadDecision::Accept
    }

    /// Observes a context-menu request.
    fn on_context_menu(&self, req: &ContextMenuRequest) {
        let _ = req;
    }

    /// Observes a find-in-page result. The engine has no find API yet (UI-01),
    /// so it is not called.
    fn on_find_result(&self, res: &FindResult) {
        let _ = res;
    }

    /// Reports a renderer crash for this view. Its last frame stays valid;
    /// [`AsyncWebView::reload`] brings the page back in a new process.
    fn on_crash(&self, info: &CrashInfo) {
        let _ = info;
    }

    /// Follows a navigation.
    fn on_load(&self, navigation: NavigationId, event: &LoadEvent) {
        let _ = (navigation, event);
    }

    /// Reports a changed title, URL, focus or scroll offset.
    fn on_page_state(&self, state: &PageState) {
        let _ = state;
    }

    /// Observes a page that asks for a new window.
    fn on_new_window(&self, req: &NewWindowRequest) {
        let _ = req;
    }

    /// Reports that a page stopped answering, and later that it answers again.
    fn on_responsive(&self, responsive: bool) {
        let _ = responsive;
    }
}

/// Default permissive [`AsyncViewDelegate`] allowing navigations and denying prompts.
#[derive(Debug, Clone, Copy, Default)]
pub struct DefaultAsyncDelegate;

impl AsyncViewDelegate for DefaultAsyncDelegate {}

struct SlotInner<T> {
    value: Option<Result<T, EmbedError>>,
    waker: Option<Waker>,
}

/// Resolver side of a [`PendingResult`].
pub struct ResultSender<T> {
    shared: Arc<(Mutex<SlotInner<T>>, Condvar)>,
    answered: bool,
}

impl<T> fmt::Debug for ResultSender<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ResultSender(..)")
    }
}

/// A request that nobody can answer any more ends instead of hanging.
impl<T> Drop for ResultSender<T> {
    fn drop(&mut self) {
        self.complete(Err(EmbedError::Response(
            "the engine ended before it answered".to_owned(),
        )));
    }
}

impl<T> ResultSender<T> {
    /// Completes the associated [`PendingResult`] and wakes any polling task or waiter.
    pub fn send(mut self, value: Result<T, EmbedError>) {
        self.complete(value);
    }

    /// Stores the first answer; later ones have no reader.
    fn complete(&mut self, value: Result<T, EmbedError>) {
        if std::mem::replace(&mut self.answered, true) {
            return;
        }
        if let Ok(mut guard) = self.shared.0.lock() {
            guard.value = Some(value);
            let waker = guard.waker.take();
            self.shared.1.notify_all();
            drop(guard);
            if let Some(waker) = waker {
                waker.wake();
            }
        }
    }
}

/// Runtime-agnostic async future resolved by a [`BrowserDriver`] worker thread.
pub struct PendingResult<T> {
    shared: Arc<(Mutex<SlotInner<T>>, Condvar)>,
}

impl<T> fmt::Debug for PendingResult<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PendingResult(..)")
    }
}

impl<T> PendingResult<T> {
    /// Creates a `(PendingResult, ResultSender)` pair.
    #[must_use]
    pub fn pair() -> (Self, ResultSender<T>) {
        let shared = Arc::new((
            Mutex::new(SlotInner {
                value: None,
                waker: None,
            }),
            Condvar::new(),
        ));
        (
            Self {
                shared: Arc::clone(&shared),
            },
            ResultSender {
                shared,
                answered: false,
            },
        )
    }

    /// Creates an already-completed [`PendingResult`].
    #[must_use]
    pub fn ready(value: Result<T, EmbedError>) -> Self {
        Self {
            shared: Arc::new((
                Mutex::new(SlotInner {
                    value: Some(value),
                    waker: None,
                }),
                Condvar::new(),
            )),
        }
    }

    /// Blocks the calling thread until the result resolves.
    ///
    /// # Errors
    /// Returns [`EmbedError::Response`] if the mutex is poisoned or the result failed.
    pub fn wait(self) -> Result<T, EmbedError> {
        let mut guard = self
            .shared
            .0
            .lock()
            .map_err(|_| EmbedError::Response("async result lock poisoned".into()))?;
        while guard.value.is_none() {
            guard = self
                .shared
                .1
                .wait(guard)
                .map_err(|_| EmbedError::Response("async result condvar poisoned".into()))?;
        }
        guard
            .value
            .take()
            .unwrap_or_else(|| Err(EmbedError::Response("async result missing".into())))
    }
}

impl<T> Future for PendingResult<T> {
    type Output = Result<T, EmbedError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let Ok(mut guard) = self.shared.0.lock() else {
            return Poll::Ready(Err(EmbedError::Response(
                "async result lock poisoned".into(),
            )));
        };
        if let Some(value) = guard.value.take() {
            return Poll::Ready(value);
        }
        guard.waker = Some(cx.waker().clone());
        Poll::Pending
    }
}

/// Pluggable multi-process backend driving [`AsyncEngine`], [`AsyncStoragePartition`],
/// and [`AsyncWebView`] (implemented by `ae-browser::BrowserRuntime`).
pub trait BrowserDriver: Send + Sync + fmt::Debug {
    /// Creates a new storage partition returning its engine-unique id.
    ///
    /// # Errors
    /// Returns [`EmbedError`] when the partition cannot be initialized.
    fn create_partition(&self, spec: &PartitionSpec) -> Result<u64, EmbedError>;

    /// Steps `delta` entries through the view's history; zero reloads.
    fn traverse(&self, view_id: u64, delta: i32, tx: ResultSender<NavigationId>);

    /// Stops the view's navigation and whatever script it is running.
    fn stop(&self, view_id: u64);

    /// Delivers one input event.
    fn send_input(&self, view_id: u64, input: ViewInput, tx: ResultSender<InputReply>);

    /// Says whether anybody can see the view.
    fn set_visible(&self, view_id: u64, visible: bool);

    /// Updates theme/appearance settings for `partition_id`.
    ///
    /// # Errors
    /// Returns [`EmbedError`] when the settings cannot be applied to pages.
    fn set_appearance(&self, partition_id: u64, config: AppearanceConfig)
    -> Result<(), EmbedError>;

    /// Clears selected browsing data in `partition_id` since `since`.
    ///
    /// # Errors
    /// Returns [`EmbedError`] on backend failure.
    fn clear_data(
        &self,
        partition_id: u64,
        what: DataKinds,
        since: Timestamp,
    ) -> Result<(), EmbedError>;

    /// Creates a view inside `partition_id`, returning its unique view id.
    ///
    /// # Errors
    /// Returns [`EmbedError`] when view allocation fails.
    fn create_view(
        &self,
        partition_id: u64,
        surface: HostSurface,
        delegate: Arc<dyn AsyncViewDelegate>,
        sink: Arc<dyn FrameSink>,
    ) -> Result<u64, EmbedError>;

    /// Schedules a navigation and resolves `tx` with the assigned [`NavigationId`].
    fn navigate(&self, view_id: u64, req: NavigationRequest, tx: ResultSender<NavigationId>);

    /// Schedules JS evaluation in `world` and resolves `tx`.
    fn evaluate(&self, view_id: u64, world: ScriptWorld, source: String, tx: ResultSender<JsValue>);

    /// Forks `view_id` into a new ephemeral partition and resolves `tx` with `(partition_id, new_view_id)`.
    fn fork_ephemeral(
        &self,
        view_id: u64,
        delegate: Arc<dyn AsyncViewDelegate>,
        sink: Arc<dyn FrameSink>,
        tx: ResultSender<(u64, u64)>,
    );

    /// Captures a cold [`PageSnapshotBlob`] from `view_id`.
    fn serialize_state(&self, view_id: u64, tx: ResultSender<PageSnapshotBlob>);

    /// Restores a cold [`PageSnapshotBlob`] into `view_id`.
    fn restore_state(&self, view_id: u64, blob: PageSnapshotBlob, tx: ResultSender<()>);

    /// Captures the isolated child's accessibility/semantic tree.
    fn semantic_tree(&self, view_id: u64, opts: TreeOptions, tx: ResultSender<SemanticTree>);

    /// Extracts visible text and metadata from the isolated child.
    fn read_page(&self, view_id: u64, opts: ReadOptions, tx: ResultSender<ExtractedPage>);

    /// Dispatches an engine-native [`AgentAction`] to the isolated child.
    fn perform(&self, view_id: u64, action: AgentAction, tx: ResultSender<ActionResult>);

    /// Captures an atomic semantic + visual snapshot from the isolated child.
    fn atomic_snapshot(
        &self,
        view_id: u64,
        opts: SnapshotOptions,
        tx: ResultSender<FrameAtomicSnapshot>,
    );

    /// Resizes the view's logical viewport and backing scale.
    ///
    /// # Errors
    /// Returns [`EmbedError`] when the view is closed.
    fn resize(&self, view_id: u64, width: u32, height: u32, scale: f64) -> Result<(), EmbedError>;

    /// Returns the live OS PID of the view's root sandboxed renderer, if running.
    fn renderer_os_pid(&self, view_id: u64) -> Option<u32>;

    /// Returns the current `DevTools` endpoint descriptor for this engine.
    ///
    /// # Errors
    /// Returns [`EmbedError`] when the engine serves no endpoint.
    fn devtools_endpoint(&self, view_id: u64) -> Result<DevToolsEndpoint, EmbedError>;

    /// Returns current process-pool telemetry.
    fn stats(&self) -> EngineStats;

    /// Closes `view_id`, releasing its frame without disturbing sibling tabs on shared renderers.
    ///
    /// # Errors
    /// Returns [`EmbedError`] when closing fails.
    fn close_view(&self, view_id: u64) -> Result<(), EmbedError>;

    /// Shuts down all live renderers and background workers owned by the driver.
    ///
    /// # Errors
    /// Returns [`EmbedError`] when shutdown fails.
    fn shutdown(&self) -> Result<(), EmbedError>;
}

/// Thread-safe multi-process browser engine handle (`SPEC.md §21`).
#[derive(Debug, Clone)]
pub struct AsyncEngine {
    driver: Arc<dyn BrowserDriver>,
    extensions: ExtensionManager,
}

impl AsyncEngine {
    /// Wraps a [`BrowserDriver`] (such as `ae-browser::BrowserRuntime`).
    #[must_use]
    pub fn new(driver: Arc<dyn BrowserDriver>) -> Self {
        Self {
            driver,
            extensions: ExtensionManager::default(),
        }
    }

    /// Creates a new storage partition described by `spec`.
    ///
    /// # Errors
    /// Returns [`EmbedError`] if the backend rejects `spec`.
    pub fn partition(&self, spec: PartitionSpec) -> Result<AsyncStoragePartition, EmbedError> {
        let id = self.driver.create_partition(&spec)?;
        Ok(AsyncStoragePartition {
            driver: Arc::clone(&self.driver),
            id,
            spec,
            appearance: Arc::new(Mutex::new(AppearanceConfig::default())),
            audio_taps: AudioTapRegistry::default(),
        })
    }

    /// Returns the engine's thread-safe [`ExtensionManager`].
    #[must_use]
    pub const fn extensions(&self) -> &ExtensionManager {
        &self.extensions
    }

    /// Returns current renderer-pool statistics.
    #[must_use]
    pub fn stats(&self) -> EngineStats {
        self.driver.stats()
    }

    /// Shuts down the backend kernel, network service, and spare pool.
    ///
    /// # Errors
    /// Returns [`EmbedError`] if shutdown fails.
    pub fn shutdown(&self) -> Result<(), EmbedError> {
        self.driver.shutdown()
    }
}

/// Thread-safe storage partition minted by [`AsyncEngine::partition`].
#[derive(Debug, Clone)]
pub struct AsyncStoragePartition {
    driver: Arc<dyn BrowserDriver>,
    id: u64,
    spec: PartitionSpec,
    appearance: Arc<Mutex<AppearanceConfig>>,
    audio_taps: AudioTapRegistry,
}

impl AsyncStoragePartition {
    /// Unique partition identifier.
    #[must_use]
    pub const fn id(&self) -> u64 {
        self.id
    }

    /// Partition spec passed at creation time.
    #[must_use]
    pub const fn spec(&self) -> &PartitionSpec {
        &self.spec
    }

    /// Creates an [`AsyncWebView`] delivering CPU or GPU frames to `sink`.
    ///
    /// # Errors
    /// Returns [`EmbedError`] if the backend cannot allocate the view.
    pub fn create_view(
        &self,
        surface: HostSurface,
        delegate: Arc<dyn AsyncViewDelegate>,
        sink: Arc<dyn FrameSink>,
    ) -> Result<AsyncWebView, EmbedError> {
        let view_id = self.driver.create_view(
            self.id,
            surface.clone(),
            Arc::clone(&delegate),
            Arc::clone(&sink),
        )?;
        Ok(AsyncWebView {
            driver: Arc::clone(&self.driver),
            partition_id: self.id,
            view_id,
            surface,
            delegate,
            sink,
            audio_taps: self.audio_taps.clone(),
        })
    }

    /// Sets theme/accent/translucency settings for views in this partition.
    ///
    /// # Errors
    /// Returns [`EmbedError`] when the settings cannot be applied to pages; the
    /// partition keeps its previous ones.
    pub fn set_appearance(&self, cfg: AppearanceConfig) -> Result<(), EmbedError> {
        self.driver.set_appearance(self.id, cfg.clone())?;
        if let Ok(mut guard) = self.appearance.lock() {
            *guard = cfg;
        }
        Ok(())
    }

    /// Returns the partition's current appearance settings.
    #[must_use]
    pub fn appearance(&self) -> AppearanceConfig {
        self.appearance
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// Clears selected browsing data since `since`.
    ///
    /// # Errors
    /// Returns [`EmbedError`] if clearing fails.
    pub fn clear_data(&self, what: DataKinds, since: Timestamp) -> Result<(), EmbedError> {
        self.driver.clear_data(self.id, what, since)
    }
}

/// Thread-safe handle to one tab or frame tree backed by isolated renderer children.
#[derive(Debug, Clone)]
pub struct AsyncWebView {
    driver: Arc<dyn BrowserDriver>,
    partition_id: u64,
    view_id: u64,
    surface: HostSurface,
    delegate: Arc<dyn AsyncViewDelegate>,
    sink: Arc<dyn FrameSink>,
    audio_taps: AudioTapRegistry,
}

impl AsyncWebView {
    /// Engine-unique view identifier.
    #[must_use]
    pub const fn view_id(&self) -> u64 {
        self.view_id
    }

    /// Owning partition identifier.
    #[must_use]
    pub const fn partition_id(&self) -> u64 {
        self.partition_id
    }

    /// Surface bound to this view.
    #[must_use]
    pub const fn surface(&self) -> &HostSurface {
        &self.surface
    }

    /// Schedules navigation `req` asynchronously on the backend worker.
    #[must_use]
    pub fn navigate(&self, req: NavigationRequest) -> PendingResult<NavigationId> {
        let (rx, tx) = PendingResult::pair();
        self.driver.navigate(self.view_id, req, tx);
        rx
    }

    /// Evaluates `source` inside `world` in the isolated child renderer.
    #[must_use]
    pub fn evaluate(&self, world: ScriptWorld, source: &str) -> PendingResult<JsValue> {
        let (rx, tx) = PendingResult::pair();
        self.driver
            .evaluate(self.view_id, world, source.to_owned(), tx);
        rx
    }

    /// Forks this view into an ephemeral copy-on-write partition (`SPEC.md §21`).
    ///
    /// Not built yet: the result is an error naming `AGENT-02` rather than a
    /// copy that reloads the document.
    #[must_use]
    pub fn fork_ephemeral(&self) -> PendingResult<Self> {
        let (raw_rx, raw_tx) = PendingResult::pair();
        let driver = Arc::clone(&self.driver);
        let surface = self.surface.clone();
        let delegate = Arc::clone(&self.delegate);
        let sink = Arc::clone(&self.sink);
        let audio_taps = self.audio_taps.clone();
        let (out_rx, out_tx) = PendingResult::pair();
        self.driver.fork_ephemeral(
            self.view_id,
            Arc::clone(&delegate),
            Arc::clone(&sink),
            raw_tx,
        );
        let _ = std::thread::Builder::new()
            .name("ae-embed-fork-wrap".to_owned())
            .spawn(move || {
                let mapped = raw_rx.wait().map(|(partition_id, view_id)| Self {
                    driver,
                    partition_id,
                    view_id,
                    surface,
                    delegate,
                    sink,
                    audio_taps,
                });
                out_tx.send(mapped);
            });
        out_rx
    }

    /// Serializes the live view state into a cold [`PageSnapshotBlob`].
    ///
    /// Not built yet: the result is an error naming `AGENT-02` rather than a
    /// snapshot of the live state.
    #[must_use]
    pub fn serialize_state(&self) -> PendingResult<PageSnapshotBlob> {
        let (rx, tx) = PendingResult::pair();
        self.driver.serialize_state(self.view_id, tx);
        rx
    }

    /// Restores a previously serialized [`PageSnapshotBlob`].
    ///
    /// Not built yet: the result is an error naming `AGENT-02` rather than a
    /// document reloaded from the blob.
    #[must_use]
    pub fn restore_state(&self, blob: PageSnapshotBlob) -> PendingResult<()> {
        let (rx, tx) = PendingResult::pair();
        self.driver.restore_state(self.view_id, blob, tx);
        rx
    }

    /// Fetches the semantic/accessibility tree from the isolated child renderer.
    #[must_use]
    pub fn semantic_tree(&self, opts: TreeOptions) -> PendingResult<SemanticTree> {
        let (rx, tx) = PendingResult::pair();
        self.driver.semantic_tree(self.view_id, opts, tx);
        rx
    }

    /// Extracts visible text from the isolated child renderer.
    ///
    /// With the default options, CSS-hidden subtrees are omitted. Asking to
    /// include hidden provenance is not built yet (`AGENT-01`) and resolves
    /// with an error naming it.
    #[must_use]
    pub fn read_page(&self, opts: ReadOptions) -> PendingResult<ExtractedPage> {
        let (rx, tx) = PendingResult::pair();
        self.driver.read_page(self.view_id, opts, tx);
        rx
    }

    /// Executes an engine-native [`AgentAction`] in the isolated child renderer.
    #[must_use]
    pub fn perform(&self, action: AgentAction) -> PendingResult<ActionResult> {
        let (rx, tx) = PendingResult::pair();
        self.driver.perform(self.view_id, action, tx);
        rx
    }

    /// Captures a frame-synchronized visual + semantic snapshot.
    #[must_use]
    pub fn atomic_snapshot(&self, opts: SnapshotOptions) -> PendingResult<FrameAtomicSnapshot> {
        let (rx, tx) = PendingResult::pair();
        self.driver.atomic_snapshot(self.view_id, opts, tx);
        rx
    }

    /// Attaches a read-only PCM audio tap detached automatically when [`TapGuard`] drops.
    ///
    /// # Errors
    /// Returns [`EmbedError`]: the engine plays no audio yet (`MEDIA-01`), so a
    /// tap would never hear anything.
    pub fn attach_audio_tap(&self, _sink: Arc<dyn AudioTap>) -> Result<TapGuard, EmbedError> {
        Err(EmbedError::Response(
            "the engine has no audio output to tap yet (MEDIA-01)".into(),
        ))
    }

    /// Number of currently attached audio taps on this view's partition.
    #[must_use]
    pub fn active_audio_taps(&self) -> usize {
        self.audio_taps.active_count()
    }

    /// Returns the `DevTools` CDP/`BiDi` endpoint for this view.
    ///
    /// # Errors
    /// Returns [`EmbedError`] when the engine serves no endpoint.
    pub fn devtools_endpoint(&self) -> Result<DevToolsEndpoint, EmbedError> {
        self.driver.devtools_endpoint(self.view_id)
    }

    /// Reloads the current history entry; also the way back after a crash.
    #[must_use]
    pub fn reload(&self) -> PendingResult<NavigationId> {
        self.traverse(0)
    }

    /// Goes back one history entry.
    #[must_use]
    pub fn go_back(&self) -> PendingResult<NavigationId> {
        self.traverse(-1)
    }

    /// Goes forward one history entry.
    #[must_use]
    pub fn go_forward(&self) -> PendingResult<NavigationId> {
        self.traverse(1)
    }

    fn traverse(&self, delta: i32) -> PendingResult<NavigationId> {
        let (pending, tx) = PendingResult::pair();
        self.driver.traverse(self.view_id, delta, tx);
        pending
    }

    /// Stops the navigation in flight, or the script a page is stuck in.
    pub fn stop(&self) {
        self.driver.stop(self.view_id);
    }

    /// Delivers one input event to the page. Links, form controls and forms act
    /// on it the way they do for a person.
    #[must_use]
    pub fn send_input(&self, input: ViewInput) -> PendingResult<InputReply> {
        let (pending, tx) = PendingResult::pair();
        self.driver.send_input(self.view_id, input, tx);
        pending
    }

    /// Says whether anybody can see this view. A hidden page's timers slow down
    /// and it draws nothing.
    pub fn set_visible(&self, visible: bool) {
        self.driver.set_visible(self.view_id, visible);
    }

    /// Resizes this view's surface to `width` by `height` device pixels at
    /// `scale` device pixels per CSS pixel. The page lays out again and delivers
    /// a new frame.
    ///
    /// # Errors
    /// Returns [`EmbedError`] if the view is closed.
    pub fn resize(&self, width: u32, height: u32, scale: f64) -> Result<(), EmbedError> {
        self.driver.resize(self.view_id, width, height, scale)
    }

    /// Returns the OS PID of the isolated sandboxed renderer currently backing this view.
    #[must_use]
    pub fn renderer_os_pid(&self) -> Option<u32> {
        self.driver.renderer_os_pid(self.view_id)
    }

    /// Closes this view without shutting down sibling views sharing a renderer.
    ///
    /// # Errors
    /// Returns [`EmbedError`] if close fails.
    pub fn close(&self) -> Result<(), EmbedError> {
        self.driver.close_view(self.view_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_send_sync<T: Send + Sync>() {}

    #[test]
    fn async_sdk_handles_are_send_and_sync() {
        assert_send_sync::<AsyncEngine>();
        assert_send_sync::<AsyncStoragePartition>();
        assert_send_sync::<AsyncWebView>();
        assert_send_sync::<ExtensionManager>();
        assert_send_sync::<AudioTapRegistry>();
        assert_send_sync::<DeliveredFrame>();
        assert_send_sync::<PageSnapshotBlob>();
    }

    #[test]
    fn snapshot_blob_round_trips_and_rejects_corruption() -> Result<(), EmbedError> {
        let blob = PageSnapshotBlob::encode("https://example.com/", "<h1>ok</h1>")?;
        assert_eq!(
            blob.decode()?,
            ("https://example.com/".to_owned(), "<h1>ok</h1>".to_owned())
        );
        let mut corrupt = blob;
        corrupt.bytes[0] = b'X';
        assert!(corrupt.decode().is_err());
        Ok(())
    }

    #[test]
    fn audio_tap_guard_lifecycle() {
        #[derive(Debug)]
        struct NoopTap;
        impl AudioTap for NoopTap {
            fn on_pcm_f32(&self, _rate: u32, _ch: u16, _samples: &[f32]) {}
        }

        let taps = AudioTapRegistry::default();
        let guard = taps.register(Arc::new(NoopTap));
        assert_eq!(taps.active_count(), 1);
        drop(guard);
        assert_eq!(taps.active_count(), 0);
    }
}
