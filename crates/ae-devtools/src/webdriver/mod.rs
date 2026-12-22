//! W3C `WebDriver` Classic (HTTP/JSON) and `WebDriver` `BiDi` (WebSocket) server
//! shared by `ae-shell`, `ae-shell-headless`, and future `ae-browser` hosts.
//!
//! Spec: W3C `WebDriver` (Classic) Level 2, W3C `WebDriver` `BiDi`, RFC 6455.

#![allow(clippy::doc_markdown, clippy::missing_errors_doc)]

pub mod bidi;
pub mod classic;
pub mod server;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::fmt;

use crate::json::{self, Json};

/// W3C WebDriver §12.1 element reference JSON key.
pub const ELEMENT_KEY: &str = "element-6066-11e4-a52e-4f735466cecf";
/// W3C WebDriver §12.1 shadow root reference JSON key.
pub const SHADOW_KEY: &str = "shadow-6066-11e4-a52e-4f735466cecf";

/// Structured W3C WebDriver §6.6 error envelope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebDriverError {
    /// HTTP status code (`400`, `404`, `405`, `500`).
    pub status_code: u16,
    /// W3C WebDriver error code string.
    pub error: &'static str,
    /// Human-readable diagnostic message.
    pub message: String,
}

impl WebDriverError {
    /// Constructs an arbitrary W3C WebDriver error.
    #[must_use]
    pub fn new(status_code: u16, error: &'static str, message: impl Into<String>) -> Self {
        Self {
            status_code,
            error,
            message: message.into(),
        }
    }

    /// `400 invalid argument`.
    #[must_use]
    pub fn invalid_argument(message: impl Into<String>) -> Self {
        Self::new(400, "invalid argument", message)
    }

    /// `404 invalid session id`.
    #[must_use]
    pub fn invalid_session_id(message: impl Into<String>) -> Self {
        Self::new(404, "invalid session id", message)
    }

    /// `404 unknown command`.
    #[must_use]
    pub fn unknown_command(message: impl Into<String>) -> Self {
        Self::new(404, "unknown command", message)
    }

    /// `405 unknown method`.
    #[must_use]
    pub fn unknown_method(message: impl Into<String>) -> Self {
        Self::new(405, "unknown method", message)
    }

    /// `404 no such element`.
    #[must_use]
    pub fn no_such_element(message: impl Into<String>) -> Self {
        Self::new(404, "no such element", message)
    }

    /// `404 no such window`.
    #[must_use]
    pub fn no_such_window(message: impl Into<String>) -> Self {
        Self::new(404, "no such window", message)
    }

    /// `404 no such cookie`.
    #[must_use]
    pub fn no_such_cookie(message: impl Into<String>) -> Self {
        Self::new(404, "no such cookie", message)
    }

    /// `404 no such alert`.
    #[must_use]
    pub fn no_such_alert(message: impl Into<String>) -> Self {
        Self::new(404, "no such alert", message)
    }

    /// `400 invalid selector`.
    #[must_use]
    pub fn invalid_selector(message: impl Into<String>) -> Self {
        Self::new(400, "invalid selector", message)
    }

    /// `500 javascript error`.
    #[must_use]
    pub fn javascript_error(message: impl Into<String>) -> Self {
        Self::new(500, "javascript error", message)
    }

    /// `500 unsupported operation`.
    #[must_use]
    pub fn unsupported_operation(message: impl Into<String>) -> Self {
        Self::new(500, "unsupported operation", message)
    }

    /// `500 session not created`.
    #[must_use]
    pub fn session_not_created(message: impl Into<String>) -> Self {
        Self::new(500, "session not created", message)
    }

    /// `500 unknown error`.
    #[must_use]
    pub fn unknown_error(message: impl Into<String>) -> Self {
        Self::new(500, "unknown error", message)
    }

    /// Serializes this error as a W3C WebDriver §6.6 JSON body.
    #[must_use]
    pub fn to_json_body(&self) -> String {
        let value = Json::object([
            ("error", Json::string(self.error)),
            ("message", Json::string(&self.message)),
            ("stacktrace", Json::string("")),
        ]);
        json::stringify(&Json::object([("value", value)]))
    }
}

impl fmt::Display for WebDriverError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({}): {}", self.error, self.status_code, self.message)
    }
}

impl std::error::Error for WebDriverError {}

/// W3C WebDriver §8 session timeout configuration (milliseconds).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionTimeouts {
    /// Script execution timeout (`None` means no limit per spec).
    pub script_ms: Option<u64>,
    /// Page load timeout.
    pub page_load_ms: u64,
    /// Implicit element lookup wait timeout.
    pub implicit_ms: u64,
}

impl Default for SessionTimeouts {
    fn default() -> Self {
        Self {
            script_ms: Some(30_000),
            page_load_ms: 300_000,
            implicit_ms: 0,
        }
    }
}

impl SessionTimeouts {
    pub(crate) fn to_json(self) -> Json {
        let script = match self.script_ms {
            Some(ms) => Json::number(&ms),
            None => Json::Null,
        };
        Json::object([
            ("script", script),
            ("pageLoad", Json::number(&self.page_load_ms)),
            ("implicit", Json::number(&self.implicit_ms)),
        ])
    }
}

/// Top-level window geometry in CSS pixels (`GET`/`POST /window/rect`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowRect {
    /// Window X coordinate.
    pub x: i32,
    /// Window Y coordinate.
    pub y: i32,
    /// Window width in CSS pixels.
    pub width: u32,
    /// Window height in CSS pixels.
    pub height: u32,
}

impl Default for WindowRect {
    fn default() -> Self {
        Self {
            x: 0,
            y: 0,
            width: 1280,
            height: 720,
        }
    }
}

/// Element bounding rect in CSS pixels (`GET /element/{id}/rect`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ElementRect {
    /// Left offset.
    pub x: f64,
    /// Top offset.
    pub y: f64,
    /// Width.
    pub width: f64,
    /// Height.
    pub height: f64,
}

/// W3C WebDriver §14 cookie representation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CookieRecord {
    /// Cookie name.
    pub name: String,
    /// Cookie value.
    pub value: String,
    /// Cookie path.
    pub path: String,
    /// Cookie domain.
    pub domain: String,
    /// `Secure` attribute.
    pub secure: bool,
    /// `HttpOnly` attribute.
    pub http_only: bool,
    /// `SameSite` attribute (`Lax`, `Strict`, or `None`).
    pub same_site: String,
    /// Optional expiry as Unix epoch seconds.
    pub expiry: Option<u64>,
}

impl CookieRecord {
    pub(crate) fn to_json(&self) -> Json {
        let mut fields = vec![
            ("name".to_owned(), Json::string(&self.name)),
            ("value".to_owned(), Json::string(&self.value)),
            ("path".to_owned(), Json::string(&self.path)),
            ("domain".to_owned(), Json::string(&self.domain)),
            ("secure".to_owned(), Json::Bool(self.secure)),
            ("httpOnly".to_owned(), Json::Bool(self.http_only)),
            ("sameSite".to_owned(), Json::string(&self.same_site)),
        ];
        if let Some(exp) = self.expiry {
            fields.push(("expiry".to_owned(), Json::number(&exp)));
        }
        Json::Object(fields)
    }
}

/// Embedder-agnostic browser session backend driven by WebDriver Classic & BiDi.
///
/// Implemented by `ae-shell-headless`, `ae-shell`, and later `ae-browser` (`HOST-11b`).
pub trait WebDriverBackend {
    /// Navigates the current browsing context to `url`.
    fn navigate(&mut self, url: &str) -> Result<(), WebDriverError>;
    /// Current document URL.
    fn current_url(&self) -> String;
    /// Current document title.
    fn title(&self) -> String;
    /// Serialized document HTML source.
    fn page_source(&self) -> String;
    /// Navigates back one history entry.
    fn back(&mut self) -> Result<(), WebDriverError>;
    /// Navigates forward one history entry.
    fn forward(&mut self) -> Result<(), WebDriverError>;
    /// Reloads the current document.
    fn refresh(&mut self) -> Result<(), WebDriverError>;
    /// Executes synchronous script `script` with JSON array `args_json`, returning JSON value text.
    fn execute_script(&mut self, script: &str, args_json: &str) -> Result<String, WebDriverError>;
    /// Executes asynchronous script `script` with JSON array `args_json`, returning JSON value text.
    fn execute_async_script(
        &mut self,
        script: &str,
        args_json: &str,
        _timeout_ms: Option<u64>,
    ) -> Result<String, WebDriverError> {
        self.execute_script(script, args_json)
    }
    /// Finds the first element matching `(using, value)` under optional `root` element id.
    fn find_element(
        &mut self,
        using: &str,
        value: &str,
        root: Option<&str>,
    ) -> Result<String, WebDriverError>;
    /// Finds all elements matching `(using, value)` under optional `root` element id.
    fn find_elements(
        &mut self,
        using: &str,
        value: &str,
        root: Option<&str>,
    ) -> Result<Vec<String>, WebDriverError>;
    /// Returns the currently focused element id.
    fn active_element(&mut self) -> Result<String, WebDriverError>;
    /// Returns visible/text content of element `id`.
    fn element_text(&mut self, id: &str) -> Result<String, WebDriverError>;
    /// Returns lowercase tag name of element `id`.
    fn element_tag_name(&mut self, id: &str) -> Result<String, WebDriverError>;
    /// Returns attribute `name` of element `id`.
    fn element_attribute(&mut self, id: &str, name: &str)
    -> Result<Option<String>, WebDriverError>;
    /// Returns DOM property `name` of element `id` as JSON text.
    fn element_property(&mut self, id: &str, name: &str) -> Result<String, WebDriverError>;
    /// Returns computed CSS value `name` of element `id`.
    fn element_css_value(&mut self, id: &str, name: &str) -> Result<String, WebDriverError>;
    /// Returns whether element `id` is enabled.
    fn element_enabled(&mut self, id: &str) -> Result<bool, WebDriverError>;
    /// Returns whether element `id` is selected/checked.
    fn element_selected(&mut self, id: &str) -> Result<bool, WebDriverError>;
    /// Returns bounding box rect of element `id`.
    fn element_rect(&mut self, id: &str) -> Result<ElementRect, WebDriverError>;
    /// Dispatches click activation on element `id`.
    fn element_click(&mut self, id: &str) -> Result<(), WebDriverError>;
    /// Clears an editable element `id`.
    fn element_clear(&mut self, id: &str) -> Result<(), WebDriverError>;
    /// Sends text input `text` to element `id`.
    fn element_send_keys(&mut self, id: &str, text: &str) -> Result<(), WebDriverError>;
    /// Current window rectangle.
    fn window_rect(&self) -> WindowRect;
    /// Updates window rectangle and returns the resulting rectangle.
    fn set_window_rect(&mut self, rect: WindowRect) -> Result<WindowRect, WebDriverError>;
    /// Lists visible cookies for the current document.
    fn cookies(&mut self) -> Vec<CookieRecord>;
    /// Adds or replaces a cookie.
    fn add_cookie(&mut self, cookie: CookieRecord) -> Result<(), WebDriverError>;
    /// Deletes the cookie named `name`.
    fn delete_cookie(&mut self, name: &str) -> Result<(), WebDriverError>;
    /// Deletes all cookies.
    fn delete_all_cookies(&mut self);
    /// Renders the current page to PNG bytes.
    fn take_screenshot_png(&mut self) -> Result<Vec<u8>, WebDriverError>;
    /// Closes this backend session and releases resources.
    fn close(&mut self) {}
}

/// Factory creating fresh [`WebDriverBackend`] instances per WebDriver session.
pub type BackendFactory =
    Box<dyn FnMut() -> Result<Box<dyn WebDriverBackend + Send>, WebDriverError> + Send>;

/// One active WebDriver Classic/BiDi session.
pub(crate) struct SessionState {
    pub(crate) backend: Box<dyn WebDriverBackend + Send>,
    pub(crate) timeouts: SessionTimeouts,
    pub(crate) handles: Vec<String>,
    pub(crate) current_handle: String,
    pub(crate) next_handle: u64,
    pub(crate) bidi_subscriptions: std::collections::BTreeSet<String>,
    pub(crate) bidi_events: Vec<String>,
}

impl SessionState {
    pub(crate) fn new(backend: Box<dyn WebDriverBackend + Send>) -> Self {
        let handle = "aux-window-1".to_owned();
        Self {
            backend,
            timeouts: SessionTimeouts::default(),
            handles: vec![handle.clone()],
            current_handle: handle,
            next_handle: 2,
            bidi_subscriptions: std::collections::BTreeSet::new(),
            bidi_events: Vec::new(),
        }
    }

    pub(crate) fn emit_bidi_event(&mut self, method: &str, params: Json) {
        let domain = method.split('.').next().unwrap_or("");
        if self.bidi_subscriptions.contains(method) || self.bidi_subscriptions.contains(domain) {
            let msg = Json::object([
                ("type", Json::string("event")),
                ("method", Json::string(method)),
                ("params", params),
            ]);
            self.bidi_events.push(json::stringify(&msg));
        }
    }
}

/// Shared state for a running WebDriver Classic + BiDi server.
pub struct WebDriverServerState {
    factory: BackendFactory,
    pub(crate) sessions: BTreeMap<String, SessionState>,
    next_session_id: u64,
    pub(crate) browser_name: String,
    pub(crate) browser_version: String,
    pub(crate) bind_addr_label: String,
}

impl fmt::Debug for WebDriverServerState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebDriverServerState")
            .field("sessions", &self.sessions.len())
            .field("browser_name", &self.browser_name)
            .field("browser_version", &self.browser_version)
            .finish_non_exhaustive()
    }
}

impl WebDriverServerState {
    /// Creates server state backed by `factory`.
    #[must_use]
    pub fn new(
        factory: BackendFactory,
        browser_name: impl Into<String>,
        browser_version: impl Into<String>,
        bind_addr_label: impl Into<String>,
    ) -> Self {
        Self {
            factory,
            sessions: BTreeMap::new(),
            next_session_id: 1,
            browser_name: browser_name.into(),
            browser_version: browser_version.into(),
            bind_addr_label: bind_addr_label.into(),
        }
    }

    pub(crate) fn create_session(
        &mut self,
        requested_bidi: bool,
    ) -> Result<(String, Option<String>), WebDriverError> {
        let id = format!("aux-session-{}", self.next_session_id);
        self.next_session_id = self.next_session_id.saturating_add(1);
        let backend = (self.factory)()?;
        let ws_url = requested_bidi.then(|| format!("ws://{}/session/{id}", self.bind_addr_label));
        let session = SessionState::new(backend);
        self.sessions.insert(id.clone(), session);
        Ok((id, ws_url))
    }

    pub(crate) fn delete_session(&mut self, id: &str) -> Result<(), WebDriverError> {
        let mut session = self
            .sessions
            .remove(id)
            .ok_or_else(|| WebDriverError::invalid_session_id(format!("unknown session {id}")))?;
        session.backend.close();
        Ok(())
    }

    pub(crate) fn session_mut(&mut self, id: &str) -> Result<&mut SessionState, WebDriverError> {
        self.sessions
            .get_mut(id)
            .ok_or_else(|| WebDriverError::invalid_session_id(format!("unknown session {id}")))
    }
}

/// Encodes bytes as standard RFC 4648 base64 (used for PNG screenshots).
#[must_use]
pub fn base64_encode(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(char::from(
            TABLE[usize::try_from((n >> 18) & 63).unwrap_or(0)],
        ));
        out.push(char::from(
            TABLE[usize::try_from((n >> 12) & 63).unwrap_or(0)],
        ));
        if chunk.len() > 1 {
            out.push(char::from(
                TABLE[usize::try_from((n >> 6) & 63).unwrap_or(0)],
            ));
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(char::from(TABLE[usize::try_from(n & 63).unwrap_or(0)]));
        } else {
            out.push('=');
        }
    }
    out
}
