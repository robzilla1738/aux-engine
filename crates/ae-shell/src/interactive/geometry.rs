//! What interaction reports about a frame, and the URL checks journeys use.

use ae_a11y::Role;
use ae_base::{FrameId, NodeSlot, ProcessId};
use ae_url::Url;

/// Axis-aligned CSS-pixel bounding rectangle in viewport coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct A11yBounds {
    /// Left edge in CSS pixels.
    pub x: f32,
    /// Top edge in CSS pixels.
    pub y: f32,
    /// Width in CSS pixels.
    pub width: f32,
    /// Height in CSS pixels.
    pub height: f32,
}

impl A11yBounds {
    /// Empty zero-origin rectangle.
    pub const ZERO: Self = Self {
        x: 0.0,
        y: 0.0,
        width: 0.0,
        height: 0.0,
    };

    /// Whether `(px, py)` falls inside the half-open rectangle.
    #[must_use]
    pub fn contains(self, px: f32, py: f32) -> bool {
        px >= self.x && py >= self.y && px < self.x + self.width && py < self.y + self.height
    }

    /// Area in square CSS pixels.
    #[must_use]
    pub fn area(self) -> f32 {
        self.width.max(0.0) * self.height.max(0.0)
    }

    /// Translates the rectangle by `(dx, dy)`.
    #[must_use]
    pub fn offset(self, dx: f32, dy: f32) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
            width: self.width,
            height: self.height,
        }
    }
}

/// One node in the OOPIF-stitched accessibility tree with root-viewport bounds.
#[derive(Debug, Clone, PartialEq)]
pub struct StitchedA11yNode {
    /// Frame owning this accessible object.
    pub frame_id: FrameId,
    /// Sandboxed renderer process owning `frame_id`.
    pub process_id: ProcessId,
    /// Frame-local accessible node id.
    pub node_id: u32,
    /// Computed WAI-ARIA / HTML-AAM role.
    pub role: Role,
    /// Computed `AccName` accessible name.
    pub name: String,
    /// Computed accessible description.
    pub description: String,
    /// Whether this node is the active keyboard focus target.
    pub focused: bool,
    /// Bounding box converted into root-viewport CSS pixels.
    pub bounds_in_root: A11yBounds,
}

/// Result of hit-testing a root-viewport coordinate down to a frame's DOM element.
#[derive(Debug, Clone, PartialEq)]
pub struct DomHit {
    /// Frame containing the hit element.
    pub frame_id: FrameId,
    /// Renderer process owning `frame_id`.
    pub process_id: ProcessId,
    /// Frame-local DOM element slot when the shadow document still has the
    /// element (the child reports ids, the host resolves them for its own
    /// selection model).
    pub element: Option<NodeSlot>,
    /// Child-reported element `id`, when it has one.
    pub dom_id: Option<String>,
    /// Nearest enclosing link `href`, when the hit is inside a link.
    pub href: Option<String>,
    /// Matched element local tag name (for example `"input"` or `"button"`).
    pub tag_name: Option<String>,
    /// Matched element `id` attribute, if present.
    pub element_id: Option<String>,
    /// Matched element bounding box in root-viewport CSS pixels.
    pub bounds_in_root: Option<A11yBounds>,
    /// Content-space point inside `frame_id`.
    pub frame_content_x: f32,
    /// Content-space point inside `frame_id`.
    pub frame_content_y: f32,
    /// Viewport-space point inside `frame_id`.
    pub frame_viewport_x: f32,
    /// Viewport-space point inside `frame_id`.
    pub frame_viewport_y: f32,
}

/// Rasterized live frame plus paint metrics, from
/// [`InteractiveBrowser::frame_raster`](super::InteractiveBrowser::frame_raster).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameRaster {
    /// Canvas width in pixels.
    pub width: u32,
    /// Canvas height in pixels.
    pub height: u32,
    /// Pixels differing from the white canvas background.
    pub non_background_pixels: usize,
    /// Text fragments marked with active selection highlight in the display list.
    pub selected_fragments: usize,
    /// Tightly packed RGBA8 pixels.
    pub pixels: Vec<u8>,
}

/// A navigation requested by an activation (click or implicit submission).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClickNavigation {
    /// Load this URL: a followed link, or a form `GET` whose query the
    /// submission already wrote into the URL.
    Load(String),
    /// Same-document `#fragment` navigation (scroll without full document reload).
    Fragment(String),
    /// Open this URL in a new browsing context (`target="_blank"`).
    NewTab(String),
    /// Submit a form entity body: a form `POST`.
    Post {
        /// Resolved action URL, with any query it already had.
        url: String,
        /// Encoded entry list.
        body: Vec<u8>,
        /// `application/x-www-form-urlencoded` or `text/plain`.
        content_type: String,
    },
}

/// Result of clicking a root-viewport coordinate on a live document.
#[derive(Debug, Clone, PartialEq)]
pub struct ClickOutcome {
    /// The element the click hit, with its frame and process.
    pub hit: DomHit,
    /// The navigation an activation requests. `None` when no element activated
    /// or a listener canceled the click.
    pub navigation: Option<ClickNavigation>,
    /// Whether the click's default action ran (no listener canceled it).
    pub activated: bool,
    /// Whether the child reported any observable change. A `false` answer is
    /// an ignored click (nothing changed, nothing activated).
    pub applied: bool,
}

/// Output of painting and compositing one frame's live document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameRenderReceipt {
    /// Frame rendered.
    pub frame_id: FrameId,
    /// Process owning `frame_id`.
    pub process_id: ProcessId,
    /// Rasterized canvas width in device pixels.
    pub width: u32,
    /// Rasterized canvas height in device pixels.
    pub height: u32,
    /// Encoded PNG byte length.
    pub png_bytes: usize,
    /// Pixels differing from the white canvas background.
    pub non_background_pixels: usize,
    /// Display-list items recorded from the live document.
    pub display_items: usize,
    /// Text fragments marked with active selection highlight in the display list.
    pub selected_fragments: usize,
    /// Compositor tiles covering the frame viewport and marked ready.
    pub ready_tiles: usize,
    /// Whether an offscreen GPU frame pass ran for this composite step.
    pub gpu_presented: bool,
    /// Wall-clock render + composite time in microseconds.
    pub render_us: u64,
}

/// Returns the normalized origin (`scheme://host[:port]`) of an HTTP(S) URL.
pub(super) fn url_origin(raw: &str) -> Option<String> {
    let parsed = Url::parse(raw).ok()?;
    let proto = parsed.protocol();
    if !matches!(proto.as_str(), "http:" | "https:") {
        return None;
    }
    let host = parsed.hostname();
    if host.is_empty() {
        return None;
    }
    match parsed.port() {
        Some(port) => Some(format!("{proto}//{host}:{port}")),
        None => Some(format!("{proto}//{host}")),
    }
}

pub(super) fn is_unsafe_journey_href(href_lower: &str) -> bool {
    let path_lower = href_lower.split(['?', '#']).next().unwrap_or(href_lower);
    let has_binary_extension = [
        ".pdf", ".dmg", ".pkg", ".zip", ".exe", ".msi", ".tar.gz", ".tar", ".gz", ".bz2", ".xz",
        ".7z", ".rar", ".doc", ".docx", ".xls", ".xlsx", ".ppt", ".pptx", ".csv", ".iso", ".apk",
        ".deb", ".rpm", ".mp4", ".mp3", ".wav", ".mov", ".avi", ".png", ".jpg", ".jpeg", ".gif",
        ".webp", ".svg",
    ]
    .iter()
    .any(|ext| path_lower.ends_with(ext));
    if has_binary_extension {
        return true;
    }
    [
        "/download",
        "/logout",
        "/signout",
        "/sign-out",
        "/login",
        "/signin",
        "/sign-in",
        "/signup",
        "/sign-up",
        "/register",
        "/onboarding",
        "/checkout",
        "/auth",
        "/account/",
        "/accounts/",
        "createaccount",
        "create-account",
        "create_account",
        "userlogin",
        "userlogout",
        "action=edit",
        "action=submit",
        "returnto=",
        "/pong/click",
        "/adclick",
        "/ad-click",
        "/ads/click",
        "/ad/click",
        "/sponsored/",
        "/track/click",
        "doubleclick",
    ]
    .iter()
    .any(|token| href_lower.contains(token))
}

pub(super) fn normalized_pathname(raw: &str) -> Option<String> {
    let parsed = Url::parse(raw).ok()?;
    let pathname = parsed.pathname();
    let trimmed = pathname.trim_end_matches('/');
    Some(if trimmed.is_empty() {
        "/".to_owned()
    } else {
        trimmed.to_owned()
    })
}
