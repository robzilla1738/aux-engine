//! Multi-target CDP server state machine, flat-session routing, and `/json/*`
//! HTTP discovery endpoints shared by the WebSocket and pipe transports.
//!
//! Spec: Chrome `DevTools` Protocol 1.3.

use std::collections::BTreeMap;
use std::fmt;

use crate::json::{self, Json};
use crate::webdriver::{CookieRecord, WindowRect, base64_encode};
use crate::{
    INVALID_PARAMS, INVALID_REQUEST, METHOD_NOT_FOUND, PARSE_ERROR, SERVER_ERROR, browser_version,
    cdp::SESSION_NOT_FOUND, cdp::attach_session_id, cdp::protocol_spec::protocol_json,
    frame_navigated_event, frame_tree, missing_param, request_id, request_method, rpc_error,
    rpc_ok,
};

/// One mouse event from CDP `Input.dispatchMouseEvent`.
#[derive(Debug, Clone, PartialEq)]
pub struct CdpMouseEvent {
    /// `mousePressed`, `mouseReleased`, `mouseMoved`, or `mouseWheel`.
    pub event_type: String,
    /// Viewport X coordinate in CSS pixels.
    pub x: f64,
    /// Viewport Y coordinate in CSS pixels.
    pub y: f64,
    /// `left`, `right`, `middle`, `back`, `forward`, or `none`.
    pub button: String,
    /// Click multiplicity (`1` single, `2` double, ...).
    pub click_count: u32,
    /// Horizontal wheel delta (for `mouseWheel`).
    pub delta_x: f64,
    /// Vertical wheel delta (for `mouseWheel`).
    pub delta_y: f64,
}

/// One key event from CDP `Input.dispatchKeyEvent`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CdpKeyEvent {
    /// `keyDown`, `rawKeyDown`, `keyUp`, or `char`.
    pub event_type: String,
    /// DOM `KeyboardEvent.key` value.
    pub key: String,
    /// DOM `KeyboardEvent.code` value.
    pub code: String,
    /// Generated text for printable keys.
    pub text: String,
    /// Legacy virtual key code.
    pub windows_virtual_key_code: i64,
}

/// One history entry reported by `Page.getNavigationHistory`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CdpHistoryEntry {
    /// Entry URL.
    pub url: String,
    /// Entry title.
    pub title: String,
}

/// Live browser tab/page backend driven by [`CdpServerState`].
pub trait CdpTargetBackend: Send {
    /// Drains CDP notification events the backend session queued outside a
    /// forwarded command (for example execution-context events emitted when
    /// a navigation replaces the document). Backends without such a queue
    /// return nothing.
    fn drain_session_events(&mut self) -> Vec<String> {
        Vec::new()
    }

    /// Real HTTP metadata of the last committed navigation — `(status,
    /// mime type, decoded document bytes)` — or `None` when no network
    /// request was involved (`about:blank`, `data:`) or the backend does not
    /// record it. Network events for the navigation are only emitted when
    /// this is `Some`, so nothing is fabricated.
    fn navigation_response_meta(&self) -> Option<(u16, String, u64)> {
        None
    }

    /// Tells the backend which main frame id its session must report:
    /// protocol clients expect a page target's main frame id to equal the
    /// target id. Backends without a session ignore it.
    fn set_main_frame_id(&mut self, frame_id: &str) {
        let _ = frame_id;
    }

    /// Navigates the page to `url`.
    ///
    /// # Errors
    /// Returns a diagnostic message on fetch, read, or parse failure.
    fn navigate(&mut self, url: &str) -> Result<(), String>;
    /// Reloads the current page.
    ///
    /// # Errors
    /// Returns a diagnostic message on reload failure.
    fn reload(&mut self) -> Result<(), String>;
    /// Returns the current page URL.
    fn current_url(&self) -> String;
    /// Returns the current page title.
    fn title(&self) -> String;
    /// Returns `(current_index, entries)`.
    fn navigation_history(&self) -> (usize, Vec<CdpHistoryEntry>);
    /// Registers a preload script executed before document scripts on navigation.
    fn add_preload_script(&mut self, source: &str) -> String;
    /// Removes a previously registered preload script, returning whether it existed.
    fn remove_preload_script(&mut self, identifier: &str) -> bool;
    /// Returns the current viewport/window rect.
    fn window_rect(&self) -> WindowRect;
    /// Updates the viewport/window rect.
    ///
    /// # Errors
    /// Returns a diagnostic message if the rect is invalid.
    fn set_window_rect(&mut self, rect: WindowRect) -> Result<WindowRect, String>;
    /// Dispatches a mouse event at `(x, y)` in CSS pixels.
    ///
    /// # Errors
    /// Returns a diagnostic message if dispatch fails.
    fn dispatch_mouse_event(&mut self, event: &CdpMouseEvent) -> Result<(), String>;
    /// Dispatches a keyboard event.
    ///
    /// # Errors
    /// Returns a diagnostic message if dispatch fails.
    fn dispatch_key_event(&mut self, event: &CdpKeyEvent) -> Result<(), String>;
    /// Inserts text into the focused editable control.
    ///
    /// # Errors
    /// Returns a diagnostic message if text insertion fails.
    fn insert_text(&mut self, text: &str) -> Result<(), String>;
    /// Renders the current page to PNG bytes.
    ///
    /// # Errors
    /// Returns a diagnostic message if rendering or PNG encoding fails.
    fn capture_screenshot_png(&mut self) -> Result<Vec<u8>, String>;
    /// Lists cookies visible to the current document.
    fn cookies(&mut self) -> Vec<CookieRecord>;
    /// Adds or replaces a cookie.
    ///
    /// # Errors
    /// Returns a diagnostic message if the cookie is invalid.
    fn set_cookie(&mut self, cookie: CookieRecord) -> Result<(), String>;
    /// Deletes the cookie named `name`.
    ///
    /// # Errors
    /// Returns a diagnostic message if deletion fails.
    fn delete_cookie(&mut self, name: &str) -> Result<(), String>;
    /// Clears all cookies.
    fn clear_cookies(&mut self);
    /// Forwards a target-scoped CDP message (`Runtime.*`, `DOM.*`, `Accessibility.*`, etc.)
    /// to the live page session, returning `(response_json, event_jsons)`.
    fn forward_session_cdp(&mut self, message: &str) -> (String, Vec<String>);
    /// Releases target resources on close.
    fn close(&mut self) {}
}

/// Factory spawning fresh [`CdpTargetBackend`] instances for new page targets.
pub type CdpTargetFactory = Box<dyn FnMut() -> Result<Box<dyn CdpTargetBackend>, String> + Send>;

/// HTTP response produced by [`CdpServerState::handle_http`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    /// HTTP status code.
    pub status: u16,
    /// `Content-Type` header value.
    pub content_type: &'static str,
    /// UTF-8 response body.
    pub body: String,
}

/// Result of dispatching one CDP JSON-RPC message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CdpDispatchResult {
    /// Serialized JSON-RPC response message.
    pub response: String,
    /// Serialized JSON-RPC notification events to deliver before the response.
    pub events: Vec<String>,
    /// Events to deliver after the response. Chrome answers `Page.navigate`
    /// before the commit events, and protocol clients key their pending
    /// navigation on the response's loaderId, so order matters.
    pub late_events: Vec<String>,
    /// True after `Browser.close` succeeded so the transport shuts down cleanly.
    pub should_close_browser: bool,
}

struct TargetEntry {
    id: String,
    backend: Box<dyn CdpTargetBackend>,
    loader_seq: u64,
    page_enabled: bool,
    network_enabled: bool,
    lifecycle_events_enabled: bool,
    /// Browser context this target belongs to; the default context unless
    /// `Target.createTarget` named one made by `Target.createBrowserContext`.
    browser_context_id: String,
}

struct AttachedSession {
    target_id: String,
    flatten: bool,
    /// Registered client the session was attached for; `None` for the pipe
    /// transport and embedded callers.
    owner: Option<u64>,
}

/// The context every target starts in when none is named.
const DEFAULT_BROWSER_CONTEXT: &str = "aux-browser-context-1";

/// One registered protocol client and its notification channel.
struct Subscriber {
    id: u64,
    sender: std::sync::mpsc::Sender<String>,
    discover: bool,
    auto_attach: bool,
    flatten: bool,
}

impl std::fmt::Debug for Subscriber {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Subscriber")
            .field("id", &self.id)
            .field("discover", &self.discover)
            .field("auto_attach", &self.auto_attach)
            .finish_non_exhaustive()
    }
}

/// Shared multi-target CDP state serving WebSocket and pipe transports.
pub struct CdpServerState {
    factory: CdpTargetFactory,
    targets: BTreeMap<String, TargetEntry>,
    sessions: BTreeMap<String, AttachedSession>,
    next_target_id: u64,
    next_session_id: u64,
    active_target_id: Option<String>,
    discover_targets: bool,
    auto_attach: bool,
    auto_attach_flatten: bool,
    browser_id: String,
    ws_host_label: String,
    command_line: Vec<String>,
    /// Download disposition set by `Browser.setDownloadBehavior`; nothing in
    /// this server can start a download yet, so only "deny"/"default" are
    /// exercised.
    pub(super) download_behavior: String,
    /// Exact `scheme://host[:port]` origins allowed to open a WebSocket when
    /// the request carries an Origin header ("*" allows any). Empty by
    /// default: a connection that names an Origin is refused unless the
    /// launcher was told to allow it.
    allowed_origins: Vec<String>,
    /// Connected protocol clients that receive cross-client notifications
    /// (target discovery, auto-attach) outside their own command replies.
    subscribers: Vec<Subscriber>,
    next_subscriber_id: u64,
    /// Contexts made by `Target.createBrowserContext`, in creation order.
    created_browser_contexts: Vec<String>,
    next_browser_context_id: u64,
    /// Client on whose behalf the current dispatch runs; `None` for the
    /// pipe transport and embedded callers, which keep the state-global
    /// discovery flags.
    current_client: Option<u64>,
}

impl fmt::Debug for CdpServerState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CdpServerState")
            .field("targets", &self.targets.len())
            .field("sessions", &self.sessions.len())
            .field("browser_id", &self.browser_id)
            .field("ws_host_label", &self.ws_host_label)
            .finish_non_exhaustive()
    }
}

impl CdpServerState {
    /// Creates a CDP server state with one initial page target.
    ///
    /// # Errors
    /// Returns a diagnostic message if the initial target cannot be spawned.
    pub fn new(
        mut factory: CdpTargetFactory,
        browser_id: impl Into<String>,
        ws_host_label: impl Into<String>,
        command_line: Vec<String>,
    ) -> Result<Self, String> {
        let mut first = factory()?;
        first.set_main_frame_id("aux-target-1");
        let mut state = Self {
            factory,
            targets: BTreeMap::new(),
            sessions: BTreeMap::new(),
            next_target_id: 1,
            next_session_id: 0,
            active_target_id: Some("aux-target-1".to_owned()),
            discover_targets: false,
            auto_attach: false,
            auto_attach_flatten: false,
            browser_id: browser_id.into(),
            ws_host_label: ws_host_label.into(),
            command_line,
            download_behavior: "default".to_owned(),
            allowed_origins: Vec::new(),
            subscribers: Vec::new(),
            next_subscriber_id: 0,
            created_browser_contexts: Vec::new(),
            next_browser_context_id: 1,
            current_client: None,
        };
        state.targets.insert(
            "aux-target-1".to_owned(),
            TargetEntry {
                id: "aux-target-1".to_owned(),
                backend: first,
                loader_seq: 1,
                page_enabled: false,
                network_enabled: false,
                lifecycle_events_enabled: false,
                browser_context_id: DEFAULT_BROWSER_CONTEXT.to_owned(),
            },
        );
        Ok(state)
    }

    /// Updates the `host:port` label advertised in `/json/*` WebSocket URLs.
    pub fn set_ws_host_label(&mut self, label: impl Into<String>) {
        self.ws_host_label = label.into();
    }

    /// Returns the browser-level WebSocket debugger URL.
    #[must_use]
    pub fn browser_ws_url(&self) -> String {
        format!(
            "ws://{}/devtools/browser/{}",
            self.ws_host_label, self.browser_id
        )
    }

    /// Returns whether `target_id` exists.
    #[must_use]
    pub fn has_target(&self, target_id: &str) -> bool {
        self.targets.contains_key(target_id)
    }

    /// Replaces the exact-origin allowlist for WebSocket upgrades.
    pub fn set_allowed_origins(&mut self, origins: Vec<String>) {
        self.allowed_origins = origins
            .into_iter()
            .map(|origin| origin.trim().to_ascii_lowercase())
            .filter(|origin| !origin.is_empty())
            .collect();
    }

    /// Whether a WebSocket upgrade carrying `origin` may proceed: only an
    /// exact (case-insensitive) allowlist entry or a "*" entry admits it.
    #[must_use]
    pub fn origin_allowed(&self, origin: &str) -> bool {
        let normalized = origin.trim().to_ascii_lowercase();
        self.allowed_origins
            .iter()
            .any(|allowed| allowed == "*" || *allowed == normalized)
    }

    /// Registers a connected client for cross-client notifications and
    /// returns its id. Pass the id to [`Self::dispatch_message_as`].
    pub fn register_subscriber(&mut self, sender: std::sync::mpsc::Sender<String>) -> u64 {
        self.next_subscriber_id = self.next_subscriber_id.saturating_add(1);
        let id = self.next_subscriber_id;
        self.subscribers.push(Subscriber {
            id,
            sender,
            discover: false,
            auto_attach: false,
            flatten: false,
        });
        id
    }

    /// Drops a disconnected client's registration.
    pub fn unregister_subscriber(&mut self, id: u64) {
        self.subscribers.retain(|sub| sub.id != id);
    }

    /// Returns the browser debugger identifier path segment.
    #[must_use]
    pub fn browser_id(&self) -> &str {
        &self.browser_id
    }

    /// Navigates the initial target (used for optional CLI startup URL).
    ///
    /// # Errors
    /// Returns a diagnostic message if navigation fails.
    pub fn navigate_initial(&mut self, url: &str) -> Result<(), String> {
        let Some(target_id) = self.active_target_id.clone() else {
            return Err("no active target".to_owned());
        };
        let Some(entry) = self.targets.get_mut(&target_id) else {
            return Err("missing active target".to_owned());
        };
        entry.backend.navigate(url)
    }

    /// Handles HTTP `/json*` discovery endpoints matching Chrome 111+ conventions.
    #[allow(clippy::too_many_lines)]
    pub fn handle_http(&mut self, method: &str, raw_path: &str) -> HttpResponse {
        let (path, query) = raw_path
            .split_once('?')
            .map_or((raw_path, ""), |(p, q)| (p, q));
        // Chrome accepts one trailing slash on discovery endpoints
        // (Playwright requests `/json/version/`). Match that.
        let path = if path.len() > 1 {
            path.strip_suffix('/').unwrap_or(path)
        } else {
            path
        };
        match path {
            "/json/version" => {
                if method != "GET" {
                    return method_not_allowed("Only GET is supported for /json/version");
                }
                HttpResponse {
                    status: 200,
                    content_type: "application/json; charset=utf-8",
                    body: json::stringify(&Json::object([
                        ("Browser", Json::string("Aux Engine/0.1.0")),
                        ("Protocol-Version", Json::string("1.3")),
                        ("User-Agent", Json::string("Aux Engine/0.1.0")),
                        ("V8-Version", Json::string("ae-js-vm")),
                        ("WebKit-Version", Json::string("ae-page/0.1.0")),
                        ("webSocketDebuggerUrl", Json::string(&self.browser_ws_url())),
                    ])),
                }
            }
            "/json" | "/json/list" => {
                if method != "GET" {
                    return method_not_allowed("Only GET is supported for /json/list");
                }
                let list: Vec<Json> = self
                    .targets
                    .values()
                    .map(|entry| self.discovery_target_json(entry))
                    .collect();
                HttpResponse {
                    status: 200,
                    content_type: "application/json; charset=utf-8",
                    body: json::stringify(&Json::Array(list)),
                }
            }
            "/json/new" => {
                if method != "PUT" {
                    return HttpResponse {
                        status: 405,
                        content_type: "text/plain; charset=utf-8",
                        body: format!(
                            "Using unsafe HTTP verb {method} to invoke /json/new. This action supports only PUT verb."
                        ),
                    };
                }
                let url = if query.is_empty() {
                    "about:blank".to_owned()
                } else {
                    percent_decode(query)
                };
                match self.create_target(&url) {
                    Ok((target_id, _)) => {
                        let body = self
                            .targets
                            .get(&target_id)
                            .map(|entry| json::stringify(&self.discovery_target_json(entry)))
                            .unwrap_or_default();
                        HttpResponse {
                            status: 200,
                            content_type: "application/json; charset=utf-8",
                            body,
                        }
                    }
                    Err(err) => HttpResponse {
                        status: 500,
                        content_type: "text/plain; charset=utf-8",
                        body: err,
                    },
                }
            }
            "/json/protocol" => {
                if method != "GET" {
                    return method_not_allowed("Only GET is supported for /json/protocol");
                }
                HttpResponse {
                    status: 200,
                    content_type: "application/json; charset=utf-8",
                    body: protocol_json(),
                }
            }
            other if other.starts_with("/json/close/") => {
                let target_id = &other["/json/close/".len()..];
                if self.close_target(target_id).is_ok() {
                    HttpResponse {
                        status: 200,
                        content_type: "text/plain; charset=utf-8",
                        body: "Target is closing".to_owned(),
                    }
                } else {
                    HttpResponse {
                        status: 404,
                        content_type: "text/plain; charset=utf-8",
                        body: format!("No such target id: {target_id}"),
                    }
                }
            }
            other if other.starts_with("/json/activate/") => {
                let target_id = &other["/json/activate/".len()..];
                if self.targets.contains_key(target_id) {
                    self.active_target_id = Some(target_id.to_owned());
                    HttpResponse {
                        status: 200,
                        content_type: "text/plain; charset=utf-8",
                        body: "Target activated".to_owned(),
                    }
                } else {
                    HttpResponse {
                        status: 404,
                        content_type: "text/plain; charset=utf-8",
                        body: format!("No such target id: {target_id}"),
                    }
                }
            }
            _ => HttpResponse {
                status: 404,
                content_type: "text/plain; charset=utf-8",
                body: "Not Found".to_owned(),
            },
        }
    }

    /// Dispatches one CDP JSON-RPC command against browser state or a target session.
    pub fn dispatch_message(
        &mut self,
        default_target_id: Option<&str>,
        raw: &str,
    ) -> CdpDispatchResult {
        self.dispatch_message_as(None, default_target_id, raw)
    }

    /// [`Self::dispatch_message`] on behalf of a registered client, so
    /// per-client discovery and auto-attach flags apply to it.
    pub fn dispatch_message_as(
        &mut self,
        client: Option<u64>,
        default_target_id: Option<&str>,
        raw: &str,
    ) -> CdpDispatchResult {
        let previous = self.current_client;
        self.current_client = client;
        let result = self.dispatch_message_inner(default_target_id, raw);
        self.current_client = previous;
        result
    }

    fn dispatch_message_inner(
        &mut self,
        default_target_id: Option<&str>,
        raw: &str,
    ) -> CdpDispatchResult {
        let mut events = Vec::new();
        let mut late_events = Vec::new();
        let mut should_close = false;
        let request = match json::parse(raw) {
            Ok(value) => value,
            Err(error) => {
                return CdpDispatchResult {
                    response: json::stringify(&rpc_error(
                        Json::Null,
                        PARSE_ERROR,
                        &error.to_string(),
                    )),
                    events,
                    late_events: Vec::new(),
                    should_close_browser: false,
                };
            }
        };
        let id = request_id(&request);
        let Some(method) = request_method(&request) else {
            return CdpDispatchResult {
                response: json::stringify(&rpc_error(id, INVALID_REQUEST, "method is missing")),
                events,
                late_events: Vec::new(),
                should_close_browser: false,
            };
        };

        let explicit_session_id = request
            .field("sessionId")
            .and_then(Json::as_str)
            .map(str::to_owned);
        let target_override = if let Some(sid) = explicit_session_id.as_deref() {
            let Some(session) = self.sessions.get(sid) else {
                return CdpDispatchResult {
                    response: json::stringify(&rpc_error(
                        id,
                        SESSION_NOT_FOUND,
                        &format!("Session with given id not found: {sid}"),
                    )),
                    events,
                    late_events: Vec::new(),
                    should_close_browser: false,
                };
            };
            Some(session.target_id.clone())
        } else {
            default_target_id.map(str::to_owned)
        };

        let reply = if let Some(reply) = self.dispatch_browser_or_target(
            method,
            &request,
            id.clone(),
            &mut events,
            &mut should_close,
            explicit_session_id.is_some(),
        ) {
            reply
        } else if let Some(target_id) = target_override.as_deref() {
            let target_id = target_id.to_owned();
            self.dispatch_target_command(
                &target_id,
                method,
                &request,
                id,
                &mut events,
                &mut late_events,
            )
        } else {
            rpc_error(
                id,
                METHOD_NOT_FOUND,
                &format!("'{method}' requires a target sessionId"),
            )
        };

        if let Some(target_id) = target_override.as_deref() {
            self.broadcast_target_events(target_id, &events, &late_events);
        }

        let reply = if let Some(sid) = explicit_session_id.as_deref() {
            events = events
                .into_iter()
                .map(|ev| attach_session_id_raw(&ev, sid))
                .collect();
            late_events = late_events
                .into_iter()
                .map(|ev| attach_session_id_raw(&ev, sid))
                .collect();
            attach_session_id(reply, sid)
        } else {
            reply
        };

        CdpDispatchResult {
            response: json::stringify(&reply),
            events,
            late_events,
            should_close_browser: should_close,
        }
    }

    /// A target's events belong to every client holding a session on it,
    /// not only to the one whose command produced them: copies tagged with
    /// each client's own session id go out on their channels. Enable state
    /// is per target here, which the module keeps documented: a second
    /// session sees the domains the first enabled.
    fn broadcast_target_events(&mut self, target_id: &str, events: &[String], late: &[String]) {
        if events.is_empty() && late.is_empty() {
            return;
        }
        let caller = self.current_client;
        let foreign: Vec<(u64, String)> = self
            .sessions
            .iter()
            .filter(|(_, session)| {
                session.target_id == target_id && session.owner.is_some() && session.owner != caller
            })
            .filter_map(|(sid, session)| session.owner.map(|owner| (owner, sid.clone())))
            .collect();
        for (owner, foreign_sid) in foreign {
            for event in events.iter().chain(late.iter()) {
                let tagged = attach_session_id_raw(event, &foreign_sid);
                self.send_to_subscriber(owner, &tagged);
            }
        }
    }

    #[allow(clippy::too_many_lines)]
    fn dispatch_browser_or_target(
        &mut self,
        method: &str,
        request: &Json,
        id: Json,
        events: &mut Vec<String>,
        should_close: &mut bool,
        session_scoped: bool,
    ) -> Option<Json> {
        let reply = match method {
            "Browser.getVersion" => rpc_ok(id, browser_version()),
            "Browser.getBrowserCommandLine" => rpc_ok(
                id,
                Json::object([(
                    "arguments",
                    Json::Array(self.command_line.iter().map(|a| Json::string(a)).collect()),
                )]),
            ),
            "Browser.getWindowForTarget" => {
                let target_id = request
                    .params_field("targetId")
                    .and_then(Json::as_str)
                    .or(self.active_target_id.as_deref());
                let Some(rect) = target_id
                    .and_then(|tid| self.targets.get(tid))
                    .map(|t| t.backend.window_rect())
                else {
                    return Some(rpc_error(id, SERVER_ERROR, "target not found"));
                };
                rpc_ok(
                    id,
                    Json::object([
                        ("windowId", Json::number(&1)),
                        ("bounds", window_bounds_from_rect(rect)),
                    ]),
                )
            }
            "Browser.getWindowBounds" => {
                let Some(rect) = self
                    .active_target_id
                    .as_deref()
                    .and_then(|tid| self.targets.get(tid))
                    .map(|t| t.backend.window_rect())
                else {
                    return Some(rpc_error(id, SERVER_ERROR, "no active target"));
                };
                rpc_ok(
                    id,
                    Json::object([("bounds", window_bounds_from_rect(rect))]),
                )
            }
            "Browser.setWindowBounds" => self.cmd_set_window_bounds(request, id),
            "Browser.setDownloadBehavior" => {
                let Some(behavior) = request.params_field("behavior").and_then(Json::as_str) else {
                    return Some(missing_param(id, method, "behavior"));
                };
                if !matches!(behavior, "deny" | "allow" | "allowAndName" | "default") {
                    return Some(rpc_error(
                        id,
                        INVALID_PARAMS,
                        &format!("Browser.setDownloadBehavior: unknown behavior {behavior}"),
                    ));
                }
                // Recorded for `/json`-visible state. No code path in this
                // server starts a download (`Page.navigate` always answers
                // `isDownload: false`), so "deny" and "default" describe the
                // live behaviour exactly, and an "allow" grant has nothing to
                // permit yet.
                behavior.clone_into(&mut self.download_behavior);
                rpc_ok(id, Json::object([]))
            }
            "Browser.close" => {
                let ids: Vec<String> = self.targets.keys().cloned().collect();
                for tid in ids {
                    let _ = self.close_target(&tid);
                }
                *should_close = true;
                rpc_ok(id, Json::object([]))
            }
            "SystemInfo.getInfo" => rpc_ok(
                id,
                Json::object([
                    ("gpu", Json::object([("devices", Json::Array(Vec::new()))])),
                    ("modelName", Json::string("")),
                    ("modelVersion", Json::string("")),
                    ("commandLine", Json::string(&self.command_line.join(" "))),
                    ("operatingSystem", Json::string(std::env::consts::OS)),
                ]),
            ),
            "Target.getBrowserContexts" => {
                // Only contexts made by Target.createBrowserContext are
                // listed; the default context never is (Chrome behaviour).
                rpc_ok(
                    id,
                    Json::object([(
                        "browserContextIds",
                        Json::Array(
                            self.created_browser_contexts
                                .iter()
                                .map(|context| Json::string(context))
                                .collect(),
                        ),
                    )]),
                )
            }
            "Target.createBrowserContext" => {
                // Each target runs in its own embed with its own cookie and
                // script state, so targets in different contexts genuinely
                // share nothing; the context id groups them for clients.
                self.next_browser_context_id = self.next_browser_context_id.saturating_add(1);
                let context = format!("aux-browser-context-{}", self.next_browser_context_id);
                self.created_browser_contexts.push(context.clone());
                rpc_ok(
                    id,
                    Json::object([("browserContextId", Json::string(&context))]),
                )
            }
            "Target.disposeBrowserContext" => {
                let Some(context) = request
                    .params_field("browserContextId")
                    .and_then(Json::as_str)
                    .map(str::to_owned)
                else {
                    return Some(missing_param(id, method, "browserContextId"));
                };
                let Some(position) = self
                    .created_browser_contexts
                    .iter()
                    .position(|existing| *existing == context)
                else {
                    return Some(rpc_error(
                        id,
                        SERVER_ERROR,
                        "Failed to find context with id",
                    ));
                };
                self.created_browser_contexts.remove(position);
                let doomed: Vec<String> = self
                    .targets
                    .values()
                    .filter(|entry| entry.browser_context_id == context)
                    .map(|entry| entry.id.clone())
                    .collect();
                for target_id in doomed {
                    if let Ok(destroyed) = self.close_target(&target_id) {
                        events.extend(destroyed);
                    }
                }
                rpc_ok(id, Json::object([]))
            }
            "Target.setDiscoverTargets" => {
                let Some(discover) = request.params_field("discover").and_then(Json::as_bool)
                else {
                    return Some(missing_param(id, method, "discover"));
                };
                let client = self.current_client;
                if let Some(sub) = self
                    .subscribers
                    .iter_mut()
                    .find(|sub| Some(sub.id) == client)
                {
                    sub.discover = discover;
                } else {
                    self.discover_targets = discover;
                }
                if discover {
                    for entry in self.targets.values() {
                        events.push(json::stringify(&Json::object([
                            ("method", Json::string("Target.targetCreated")),
                            (
                                "params",
                                Json::object([("targetInfo", self.target_info_json(entry))]),
                            ),
                        ])));
                    }
                }
                rpc_ok(id, Json::object([]))
            }
            "Target.setAutoAttach" => {
                let Some(auto_attach) = request.params_field("autoAttach").and_then(Json::as_bool)
                else {
                    return Some(missing_param(id, method, "autoAttach"));
                };
                let flatten = request
                    .params_field("flatten")
                    .and_then(Json::as_bool)
                    .unwrap_or(false);
                if session_scoped {
                    // On a target session this scopes auto-attach to that
                    // target's children (out-of-process frames, workers).
                    // No target here has children yet, so there is nothing
                    // to attach, and the top-level session must not be
                    // re-attached (Chrome never re-announces it either).
                    return Some(rpc_ok(id, Json::object([])));
                }
                let client = self.current_client;
                if let Some(sub) = self
                    .subscribers
                    .iter_mut()
                    .find(|sub| Some(sub.id) == client)
                {
                    sub.auto_attach = auto_attach;
                    sub.flatten = flatten;
                } else {
                    self.auto_attach = auto_attach;
                    self.auto_attach_flatten = flatten;
                }
                if auto_attach {
                    let target_ids: Vec<String> = self.targets.keys().cloned().collect();
                    for tid in target_ids {
                        let session_id = self.ensure_session_for(&tid, flatten);
                        if let Some(entry) = self.targets.get(&tid) {
                            events.push(json::stringify(&attached_event(
                                &session_id,
                                self.target_info_json(entry),
                            )));
                        }
                    }
                }
                rpc_ok(id, Json::object([]))
            }
            "Target.getTargets" => {
                let infos: Vec<Json> = self
                    .targets
                    .values()
                    .map(|entry| self.target_info_json(entry))
                    .collect();
                rpc_ok(id, Json::object([("targetInfos", Json::Array(infos))]))
            }
            "Target.getTargetInfo" => {
                let tid = request
                    .params_field("targetId")
                    .and_then(Json::as_str)
                    .or(self.active_target_id.as_deref());
                let Some(entry) = tid.and_then(|t| self.targets.get(t)) else {
                    return Some(rpc_error(
                        id,
                        SERVER_ERROR,
                        "Target.getTargetInfo: not found",
                    ));
                };
                rpc_ok(
                    id,
                    Json::object([("targetInfo", self.target_info_json(entry))]),
                )
            }
            "Target.createTarget" => {
                let url = request
                    .params_field("url")
                    .and_then(Json::as_str)
                    .unwrap_or("about:blank");
                let context = request
                    .params_field("browserContextId")
                    .and_then(Json::as_str)
                    .map(str::to_owned);
                if let Some(requested) = context.as_deref()
                    && requested != DEFAULT_BROWSER_CONTEXT
                    && !self
                        .created_browser_contexts
                        .iter()
                        .any(|existing| existing == requested)
                {
                    return Some(rpc_error(
                        id,
                        SERVER_ERROR,
                        "Failed to find browser context with id",
                    ));
                }
                match self.create_target_in(url, context.as_deref()) {
                    Ok((target_id, created_events)) => {
                        events.extend(created_events);
                        rpc_ok(id, Json::object([("targetId", Json::string(&target_id))]))
                    }
                    Err(err) => rpc_error(id, SERVER_ERROR, &err),
                }
            }
            "Target.closeTarget" => {
                let Some(target_id) = request.params_field("targetId").and_then(Json::as_str)
                else {
                    return Some(missing_param(id, method, "targetId"));
                };
                match self.close_target(target_id) {
                    Ok(destroyed_events) => {
                        events.extend(destroyed_events);
                        rpc_ok(id, Json::object([("success", Json::Bool(true))]))
                    }
                    Err(err) => rpc_error(id, SERVER_ERROR, &err),
                }
            }
            "Target.activateTarget" => {
                let Some(target_id) = request.params_field("targetId").and_then(Json::as_str)
                else {
                    return Some(missing_param(id, method, "targetId"));
                };
                if !self.targets.contains_key(target_id) {
                    return Some(rpc_error(
                        id,
                        SERVER_ERROR,
                        &format!("Target.activateTarget: no target {target_id}"),
                    ));
                }
                self.active_target_id = Some(target_id.to_owned());
                rpc_ok(id, Json::object([]))
            }
            "Target.attachToTarget" => {
                let Some(target_id) = request.params_field("targetId").and_then(Json::as_str)
                else {
                    return Some(missing_param(id, method, "targetId"));
                };
                if !self.targets.contains_key(target_id) {
                    return Some(rpc_error(
                        id,
                        SERVER_ERROR,
                        &format!("Target.attachToTarget: no target {target_id}"),
                    ));
                }
                let flatten = request
                    .params_field("flatten")
                    .and_then(Json::as_bool)
                    .unwrap_or(false);
                let session_id = self.allocate_session(target_id, flatten);
                if let Some(entry) = self.targets.get(target_id) {
                    events.push(json::stringify(&attached_event(
                        &session_id,
                        self.target_info_json(entry),
                    )));
                }
                rpc_ok(id, Json::object([("sessionId", Json::string(&session_id))]))
            }
            "Target.detachFromTarget" => {
                let Some(session_id) = request.params_field("sessionId").and_then(Json::as_str)
                else {
                    return Some(missing_param(id, method, "sessionId"));
                };
                let Some(removed) = self.sessions.remove(session_id) else {
                    return Some(rpc_error(
                        id,
                        SESSION_NOT_FOUND,
                        &format!("Session with given id not found: {session_id}"),
                    ));
                };
                events.push(json::stringify(&Json::object([
                    ("method", Json::string("Target.detachedFromTarget")),
                    (
                        "params",
                        Json::object([
                            ("sessionId", Json::string(session_id)),
                            ("targetId", Json::string(&removed.target_id)),
                        ]),
                    ),
                ])));
                rpc_ok(id, Json::object([]))
            }
            "Target.sendMessageToTarget" => {
                let Some(inner) = request.params_field("message").and_then(Json::as_str) else {
                    return Some(missing_param(id, method, "message"));
                };
                let Some(session_id) = request.params_field("sessionId").and_then(Json::as_str)
                else {
                    return Some(missing_param(id, method, "sessionId"));
                };
                let Some((target_id, flatten)) = self
                    .sessions
                    .get(session_id)
                    .map(|s| (s.target_id.clone(), s.flatten))
                else {
                    return Some(rpc_error(
                        id,
                        SESSION_NOT_FOUND,
                        &format!("Session with given id not found: {session_id}"),
                    ));
                };
                if flatten {
                    return Some(rpc_error(
                        id,
                        INVALID_PARAMS,
                        "Target.sendMessageToTarget cannot be used on a flattened session",
                    ));
                }
                let inner_res = self.dispatch_message(Some(&target_id), inner);
                for ev in inner_res.events {
                    events.push(json::stringify(&received_message_event(
                        session_id, &target_id, &ev,
                    )));
                }
                events.push(json::stringify(&received_message_event(
                    session_id,
                    &target_id,
                    &inner_res.response,
                )));
                for ev in inner_res.late_events {
                    events.push(json::stringify(&received_message_event(
                        session_id, &target_id, &ev,
                    )));
                }
                if inner_res.should_close_browser {
                    *should_close = true;
                }
                rpc_ok(id, Json::object([]))
            }
            _ => return None,
        };
        Some(reply)
    }

    #[allow(clippy::too_many_lines)]
    #[allow(clippy::too_many_arguments)]
    fn dispatch_target_command(
        &mut self,
        target_id: &str,
        method: &str,
        request: &Json,
        id: Json,
        events: &mut Vec<String>,
        late_events: &mut Vec<String>,
    ) -> Json {
        let Some(entry) = self.targets.get_mut(target_id) else {
            return rpc_error(id, SERVER_ERROR, &format!("target not found: {target_id}"));
        };
        match method {
            "Page.enable" => {
                entry.page_enabled = true;
                rpc_ok(id, Json::object([]))
            }
            "Page.disable" => {
                entry.page_enabled = false;
                rpc_ok(id, Json::object([]))
            }
            "Page.setLifecycleEventsEnabled" => {
                let Some(enabled) = request.params_field("enabled").and_then(Json::as_bool) else {
                    return missing_param(id, method, "enabled");
                };
                entry.lifecycle_events_enabled = enabled;
                rpc_ok(id, Json::object([]))
            }
            "Page.navigate" => {
                let Some(url) = request
                    .params_field("url")
                    .and_then(Json::as_str)
                    .filter(|u| !u.is_empty())
                else {
                    return missing_param(id, method, "url");
                };
                if let Err(err) = entry.backend.navigate(url) {
                    return rpc_error(id, SERVER_ERROR, &format!("Page.navigate: {err}"));
                }
                entry.loader_seq = entry.loader_seq.saturating_add(1);
                let loader_id = format!("aux-loader-{}", entry.loader_seq);
                let final_url = entry.backend.current_url();
                let response_meta = entry.backend.navigation_response_meta();
                let frame_id = entry.id.clone();
                // The reply (with its loaderId) goes out first; commit and
                // lifecycle events follow it, as Chrome orders them.
                push_navigation_events(
                    late_events,
                    &NavigationAnnouncement {
                        url: &final_url,
                        frame_id: &frame_id,
                        loader_id: &loader_id,
                        page_enabled: entry.page_enabled,
                        network_enabled: entry.network_enabled,
                        lifecycle_events_enabled: entry.lifecycle_events_enabled,
                        response_meta: response_meta.as_ref(),
                    },
                );
                late_events.extend(entry.backend.drain_session_events());
                rpc_ok(
                    id,
                    Json::object([
                        ("frameId", Json::string(&frame_id)),
                        ("loaderId", Json::string(&loader_id)),
                        ("isDownload", Json::Bool(false)),
                    ]),
                )
            }
            "Page.reload" => {
                if let Err(err) = entry.backend.reload() {
                    return rpc_error(id, SERVER_ERROR, &format!("Page.reload: {err}"));
                }
                entry.loader_seq = entry.loader_seq.saturating_add(1);
                let loader_id = format!("aux-loader-{}", entry.loader_seq);
                let final_url = entry.backend.current_url();
                let response_meta = entry.backend.navigation_response_meta();
                let frame_id = entry.id.clone();
                // The reply (with its loaderId) goes out first; commit and
                // lifecycle events follow it, as Chrome orders them.
                push_navigation_events(
                    late_events,
                    &NavigationAnnouncement {
                        url: &final_url,
                        frame_id: &frame_id,
                        loader_id: &loader_id,
                        page_enabled: entry.page_enabled,
                        network_enabled: entry.network_enabled,
                        lifecycle_events_enabled: entry.lifecycle_events_enabled,
                        response_meta: response_meta.as_ref(),
                    },
                );
                late_events.extend(entry.backend.drain_session_events());
                rpc_ok(
                    id,
                    Json::object([
                        ("frameId", Json::string(&frame_id)),
                        ("loaderId", Json::string(&loader_id)),
                    ]),
                )
            }
            "Page.getFrameTree" | "Page.getResourceTree" => {
                let url = entry.backend.current_url();
                let loader_id = format!("aux-loader-{}", entry.loader_seq);
                rpc_ok(
                    id,
                    Json::object([("frameTree", frame_tree(&url, &loader_id, &entry.id))]),
                )
            }
            "Page.getNavigationHistory" => {
                let (idx, hist) = entry.backend.navigation_history();
                let entries = hist
                    .into_iter()
                    .enumerate()
                    .map(|(i, item)| {
                        Json::object([
                            ("id", Json::number(&i)),
                            ("url", Json::string(&item.url)),
                            ("userTypedURL", Json::string(&item.url)),
                            ("title", Json::string(&item.title)),
                            ("transitionType", Json::string("typed")),
                        ])
                    })
                    .collect();
                rpc_ok(
                    id,
                    Json::object([
                        ("currentIndex", Json::number(&idx)),
                        ("entries", Json::Array(entries)),
                    ]),
                )
            }
            "Page.getLayoutMetrics" => {
                let rect = entry.backend.window_rect();
                let viewport = Json::object([
                    ("pageX", Json::number(&0)),
                    ("pageY", Json::number(&0)),
                    ("clientWidth", Json::number(&rect.width)),
                    ("clientHeight", Json::number(&rect.height)),
                ]);
                let visual = Json::object([
                    ("offsetX", Json::number(&0)),
                    ("offsetY", Json::number(&0)),
                    ("pageX", Json::number(&0)),
                    ("pageY", Json::number(&0)),
                    ("clientWidth", Json::number(&rect.width)),
                    ("clientHeight", Json::number(&rect.height)),
                    ("scale", Json::number(&1)),
                    ("zoom", Json::number(&1)),
                ]);
                let content = Json::object([
                    ("x", Json::number(&0)),
                    ("y", Json::number(&0)),
                    ("width", Json::number(&rect.width)),
                    ("height", Json::number(&rect.height)),
                ]);
                rpc_ok(
                    id,
                    Json::object([
                        ("layoutViewport", viewport.clone()),
                        ("visualViewport", visual.clone()),
                        ("contentSize", content.clone()),
                        ("cssLayoutViewport", viewport),
                        ("cssVisualViewport", visual),
                        ("cssContentSize", content),
                    ]),
                )
            }
            "Page.addScriptToEvaluateOnNewDocument" => {
                let Some(source) = request.params_field("source").and_then(Json::as_str) else {
                    return missing_param(id, method, "source");
                };
                if request
                    .params_field("worldName")
                    .and_then(Json::as_str)
                    .is_some_and(|world| !world.is_empty())
                {
                    // The session owns world registration (and announces the
                    // world's execution context), so scripts aimed at a named
                    // world go through it too.
                    let (_, mut fwd_events) = entry
                        .backend
                        .forward_session_cdp(&strip_session_id(request));
                    events.append(&mut fwd_events);
                }
                let identifier = entry.backend.add_preload_script(source);
                rpc_ok(
                    id,
                    Json::object([("identifier", Json::string(&identifier))]),
                )
            }
            "Page.removeScriptToEvaluateOnNewDocument" => {
                let Some(identifier) = request.params_field("identifier").and_then(Json::as_str)
                else {
                    return missing_param(id, method, "identifier");
                };
                let _ = entry.backend.remove_preload_script(identifier);
                rpc_ok(id, Json::object([]))
            }
            "Page.captureScreenshot" => match entry.backend.capture_screenshot_png() {
                Ok(png) => rpc_ok(
                    id,
                    Json::object([("data", Json::string(&base64_encode(&png)))]),
                ),
                Err(err) => rpc_error(id, SERVER_ERROR, &format!("Page.captureScreenshot: {err}")),
            },
            "Emulation.setDeviceMetricsOverride" => {
                let width = request
                    .params_field("width")
                    .and_then(Json::as_f64)
                    .unwrap_or(0.0);
                let height = request
                    .params_field("height")
                    .and_then(Json::as_f64)
                    .unwrap_or(0.0);
                let scale = request
                    .params_field("deviceScaleFactor")
                    .and_then(Json::as_f64)
                    .unwrap_or(0.0);
                let mobile = request
                    .params_field("mobile")
                    .and_then(Json::as_bool)
                    .unwrap_or(false);
                if mobile {
                    return rpc_error(
                        id,
                        SERVER_ERROR,
                        "Emulation.setDeviceMetricsOverride: mobile emulation is not supported yet",
                    );
                }
                if scale != 0.0 && (scale - 1.0).abs() > f64::EPSILON {
                    return rpc_error(
                        id,
                        SERVER_ERROR,
                        "Emulation.setDeviceMetricsOverride: only deviceScaleFactor 1 is real here",
                    );
                }
                if width <= 0.0 && height <= 0.0 {
                    // Width and height 0 clear the override; this headless
                    // view applies sizes for real, so there is nothing to
                    // undo and the current size stays.
                    return rpc_ok(id, Json::object([]));
                }
                if width < 1.0 || height < 1.0 || width > 10_000.0 || height > 10_000.0 {
                    return rpc_error(id, INVALID_PARAMS, "width and height must be 1..10000");
                }
                let mut rect = entry.backend.window_rect();
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                {
                    rect.width = width as u32;
                    rect.height = height as u32;
                }
                // The embedded view genuinely resizes: screenshots and
                // layout metrics follow this size, so the override is real.
                match entry.backend.set_window_rect(rect) {
                    Ok(_) => rpc_ok(id, Json::object([])),
                    Err(err) => rpc_error(id, SERVER_ERROR, &err),
                }
            }
            "Emulation.clearDeviceMetricsOverride" => {
                // Sizes are applied to the real view rather than kept as an
                // overlay, so after clearing there is no hidden earlier
                // size to restore; the view keeps its current size.
                rpc_ok(id, Json::object([]))
            }
            "Input.dispatchMouseEvent" => {
                let reply = dispatch_mouse(entry.backend.as_mut(), request, id);
                // Page script may have run (click handlers): deliver any
                // events it queued, such as Runtime.bindingCalled.
                events.extend(entry.backend.drain_session_events());
                reply
            }
            "Input.dispatchKeyEvent" => {
                let reply = dispatch_key(entry.backend.as_mut(), request, id);
                events.extend(entry.backend.drain_session_events());
                reply
            }
            "Input.insertText" => {
                let Some(text) = request.params_field("text").and_then(Json::as_str) else {
                    return missing_param(id, method, "text");
                };
                match entry.backend.insert_text(text) {
                    Ok(()) => rpc_ok(id, Json::object([])),
                    Err(err) => rpc_error(id, SERVER_ERROR, &format!("Input.insertText: {err}")),
                }
            }
            "Network.enable" => {
                entry.network_enabled = true;
                let (reply, mut fwd_events) = entry
                    .backend
                    .forward_session_cdp(&strip_session_id(request));
                events.append(&mut fwd_events);
                json::parse(&reply).unwrap_or_else(|_| rpc_ok(id, Json::object([])))
            }
            "Network.disable" => {
                entry.network_enabled = false;
                let (reply, mut fwd_events) = entry
                    .backend
                    .forward_session_cdp(&strip_session_id(request));
                events.append(&mut fwd_events);
                json::parse(&reply).unwrap_or_else(|_| rpc_ok(id, Json::object([])))
            }
            "Network.getCookies" | "Network.getAllCookies" => {
                let cookies: Vec<Json> = entry
                    .backend
                    .cookies()
                    .iter()
                    .map(CookieRecord::to_json)
                    .collect();
                rpc_ok(id, Json::object([("cookies", Json::Array(cookies))]))
            }
            "Network.setCookie" => set_cookie_cmd(entry.backend.as_mut(), request, id),
            "Network.deleteCookie" => {
                let Some(name) = request.params_field("name").and_then(Json::as_str) else {
                    return missing_param(id, method, "name");
                };
                match entry.backend.delete_cookie(name) {
                    Ok(()) => rpc_ok(id, Json::object([])),
                    Err(err) => {
                        rpc_error(id, SERVER_ERROR, &format!("Network.deleteCookie: {err}"))
                    }
                }
            }
            "Network.clearBrowserCookies" => {
                entry.backend.clear_cookies();
                rpc_ok(id, Json::object([]))
            }
            _ => {
                let (reply, mut fwd_events) = entry
                    .backend
                    .forward_session_cdp(&strip_session_id(request));
                events.append(&mut fwd_events);
                json::parse(&reply)
                    .unwrap_or_else(|err| rpc_error(id, SERVER_ERROR, &err.to_string()))
            }
        }
    }

    fn cmd_set_window_bounds(&mut self, request: &Json, id: Json) -> Json {
        let Some(bounds) = request.params_field("bounds") else {
            return missing_param(id, "Browser.setWindowBounds", "bounds");
        };
        let Some(tid) = self.active_target_id.clone() else {
            return rpc_error(id, SERVER_ERROR, "no active target");
        };
        let Some(entry) = self.targets.get_mut(&tid) else {
            return rpc_error(id, SERVER_ERROR, "target not found");
        };
        let mut rect = entry.backend.window_rect();
        if let Some(v) = bounds.field("left").and_then(Json::as_f64)
            && v.is_finite()
        {
            #[allow(clippy::cast_possible_truncation)]
            {
                rect.x = v as i32;
            }
        }
        if let Some(v) = bounds.field("top").and_then(Json::as_f64)
            && v.is_finite()
        {
            #[allow(clippy::cast_possible_truncation)]
            {
                rect.y = v as i32;
            }
        }
        if let Some(v) = bounds.field("width").and_then(Json::as_f64)
            && v.is_finite()
            && v > 0.0
        {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            {
                rect.width = v as u32;
            }
        }
        if let Some(v) = bounds.field("height").and_then(Json::as_f64)
            && v.is_finite()
            && v > 0.0
        {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            {
                rect.height = v as u32;
            }
        }
        match entry.backend.set_window_rect(rect) {
            Ok(_) => rpc_ok(id, Json::object([])),
            Err(err) => rpc_error(id, SERVER_ERROR, &err),
        }
    }

    fn create_target(&mut self, url: &str) -> Result<(String, Vec<String>), String> {
        self.create_target_in(url, None)
    }

    fn create_target_in(
        &mut self,
        url: &str,
        browser_context_id: Option<&str>,
    ) -> Result<(String, Vec<String>), String> {
        let mut backend = (self.factory)()?;
        if !url.is_empty() && url != "about:blank" {
            backend.navigate(url)?;
        }
        self.next_target_id = self.next_target_id.saturating_add(1);
        let id = format!("aux-target-{}", self.next_target_id);
        backend.set_main_frame_id(&id);
        self.targets.insert(
            id.clone(),
            TargetEntry {
                id: id.clone(),
                backend,
                loader_seq: 1,
                page_enabled: false,
                network_enabled: false,
                lifecycle_events_enabled: false,
                browser_context_id: browser_context_id
                    .unwrap_or(DEFAULT_BROWSER_CONTEXT)
                    .to_owned(),
            },
        );
        self.active_target_id = Some(id.clone());
        self.notify_subscribers_of_new_target(&id);
        let mut events = Vec::new();
        let (caller_discovers, caller_auto_attaches, caller_flatten) = self.caller_attach_prefs();
        if caller_discovers && let Some(entry) = self.targets.get(&id) {
            events.push(json::stringify(&Json::object([
                ("method", Json::string("Target.targetCreated")),
                (
                    "params",
                    Json::object([("targetInfo", self.target_info_json(entry))]),
                ),
            ])));
        }
        if caller_auto_attaches {
            let sid = self.allocate_session(&id, caller_flatten);
            if let Some(entry) = self.targets.get(&id) {
                events.push(json::stringify(&attached_event(
                    &sid,
                    self.target_info_json(entry),
                )));
            }
        }
        Ok((id, events))
    }

    fn close_target(&mut self, target_id: &str) -> Result<Vec<String>, String> {
        let Some(mut entry) = self.targets.remove(target_id) else {
            return Err(format!("no target with id {target_id}"));
        };
        entry.backend.close();
        let detached: Vec<String> = self
            .sessions
            .iter()
            .filter(|(_, s)| s.target_id == target_id)
            .map(|(sid, _)| sid.clone())
            .collect();
        let mut events = Vec::new();
        for sid in detached {
            self.sessions.remove(&sid);
            events.push(json::stringify(&Json::object([
                ("method", Json::string("Target.detachedFromTarget")),
                (
                    "params",
                    Json::object([
                        ("sessionId", Json::string(&sid)),
                        ("targetId", Json::string(target_id)),
                    ]),
                ),
            ])));
        }
        if self.caller_discovers() {
            events.push(json::stringify(&Json::object([
                ("method", Json::string("Target.targetDestroyed")),
                (
                    "params",
                    Json::object([("targetId", Json::string(target_id))]),
                ),
            ])));
        }
        let destroyed = json::stringify(&Json::object([
            ("method", Json::string("Target.targetDestroyed")),
            (
                "params",
                Json::object([("targetId", Json::string(target_id))]),
            ),
        ]));
        self.notify_discover_subscribers(&destroyed);
        if self.active_target_id.as_deref() == Some(target_id) {
            self.active_target_id = self.targets.keys().next().cloned();
        }
        Ok(events)
    }

    fn ensure_session_for(&mut self, target_id: &str, flatten: bool) -> String {
        if let Some((sid, _)) = self
            .sessions
            .iter()
            .find(|(_, s)| s.target_id == target_id && s.flatten == flatten)
        {
            return sid.clone();
        }
        self.allocate_session(target_id, flatten)
    }

    fn allocate_session(&mut self, target_id: &str, flatten: bool) -> String {
        self.next_session_id = self.next_session_id.saturating_add(1);
        let sid = format!("aux-session-{}", self.next_session_id);
        let owner = self.current_client;
        self.sessions.insert(
            sid.clone(),
            AttachedSession {
                target_id: target_id.to_owned(),
                flatten,
                owner,
            },
        );
        sid
    }

    /// Whether the dispatching caller has target discovery on: its own
    /// subscriber flag when registered, else the state-global flag used by
    /// the pipe transport and embedded callers.
    fn caller_discovers(&self) -> bool {
        self.caller_attach_prefs().0
    }

    /// `(discover, auto_attach, flatten)` for the dispatching caller.
    fn caller_attach_prefs(&self) -> (bool, bool, bool) {
        self.current_client
            .and_then(|client| self.subscribers.iter().find(|sub| sub.id == client))
            .map_or(
                (
                    self.discover_targets,
                    self.auto_attach,
                    self.auto_attach_flatten,
                ),
                |sub| (sub.discover, sub.auto_attach, sub.flatten),
            )
    }

    /// Sends `event` to every registered client with discovery enabled,
    /// except the one the current dispatch runs for (it gets its copy in
    /// the command result). Dead channels are dropped.
    fn notify_discover_subscribers(&mut self, event: &str) {
        let caller = self.current_client;
        self.subscribers.retain(|sub| {
            if Some(sub.id) == caller || !sub.discover {
                return true;
            }
            sub.sender.send(event.to_owned()).is_ok()
        });
    }

    /// Announces a new target to every other registered client: discovery
    /// subscribers get `Target.targetCreated`; auto-attach subscribers get
    /// a fresh session and `Target.attachedToTarget`, as Chrome does.
    fn notify_subscribers_of_new_target(&mut self, target_id: &str) {
        let Some(entry) = self.targets.get(target_id) else {
            return;
        };
        let info = self.target_info_json(entry);
        let created = json::stringify(&Json::object([
            ("method", Json::string("Target.targetCreated")),
            ("params", Json::object([("targetInfo", info.clone())])),
        ]));
        let caller = self.current_client;
        let interested: Vec<(u64, bool, bool, bool)> = self
            .subscribers
            .iter()
            .filter(|sub| Some(sub.id) != caller)
            .map(|sub| (sub.id, sub.discover, sub.auto_attach, sub.flatten))
            .collect();
        for (sub_id, discover, auto_attach, flatten) in interested {
            if discover {
                self.send_to_subscriber(sub_id, &created);
            }
            if auto_attach {
                let session_id = self.allocate_session(target_id, flatten);
                let attached = json::stringify(&attached_event(&session_id, info.clone()));
                self.send_to_subscriber(sub_id, &attached);
            }
        }
    }

    fn send_to_subscriber(&mut self, sub_id: u64, event: &str) {
        if let Some(position) = self.subscribers.iter().position(|sub| sub.id == sub_id)
            && self.subscribers[position]
                .sender
                .send(event.to_owned())
                .is_err()
        {
            self.subscribers.remove(position);
        }
    }

    fn target_info_json(&self, entry: &TargetEntry) -> Json {
        let attached = self.sessions.values().any(|s| s.target_id == entry.id);
        Json::object([
            ("targetId", Json::string(&entry.id)),
            ("type", Json::string("page")),
            ("title", Json::string(&entry.backend.title())),
            ("url", Json::string(&entry.backend.current_url())),
            ("attached", Json::Bool(attached)),
            ("canAccessOpener", Json::Bool(false)),
            ("browserContextId", Json::string(&entry.browser_context_id)),
        ])
    }

    fn discovery_target_json(&self, entry: &TargetEntry) -> Json {
        Json::object([
            ("description", Json::string("")),
            ("devtoolsFrontendUrl", Json::string("")),
            ("id", Json::string(&entry.id)),
            ("title", Json::string(&entry.backend.title())),
            ("type", Json::string("page")),
            ("url", Json::string(&entry.backend.current_url())),
            (
                "webSocketDebuggerUrl",
                Json::string(&format!(
                    "ws://{}/devtools/page/{}",
                    self.ws_host_label, entry.id
                )),
            ),
        ])
    }
}

fn dispatch_mouse(backend: &mut dyn CdpTargetBackend, request: &Json, id: Json) -> Json {
    let Some(event_type) = request.params_field("type").and_then(Json::as_str) else {
        return missing_param(id, "Input.dispatchMouseEvent", "type");
    };
    let Some(x) = request.params_field("x").and_then(Json::as_f64) else {
        return missing_param(id, "Input.dispatchMouseEvent", "x");
    };
    let Some(y) = request.params_field("y").and_then(Json::as_f64) else {
        return missing_param(id, "Input.dispatchMouseEvent", "y");
    };
    if !x.is_finite() || !y.is_finite() {
        return rpc_error(id, INVALID_PARAMS, "mouse coordinates must be finite");
    }
    let button = request
        .params_field("button")
        .and_then(Json::as_str)
        .unwrap_or("none")
        .to_owned();
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let click_count = request
        .params_field("clickCount")
        .and_then(Json::as_f64)
        .filter(|v| v.is_finite() && *v >= 0.0)
        .map_or(0, |v| v as u32);
    let delta_x = request
        .params_field("deltaX")
        .and_then(Json::as_f64)
        .unwrap_or(0.0);
    let delta_y = request
        .params_field("deltaY")
        .and_then(Json::as_f64)
        .unwrap_or(0.0);
    let event = CdpMouseEvent {
        event_type: event_type.to_owned(),
        x,
        y,
        button,
        click_count,
        delta_x,
        delta_y,
    };
    match backend.dispatch_mouse_event(&event) {
        Ok(()) => rpc_ok(id, Json::object([])),
        Err(err) => rpc_error(
            id,
            SERVER_ERROR,
            &format!("Input.dispatchMouseEvent: {err}"),
        ),
    }
}

fn dispatch_key(backend: &mut dyn CdpTargetBackend, request: &Json, id: Json) -> Json {
    let Some(event_type) = request.params_field("type").and_then(Json::as_str) else {
        return missing_param(id, "Input.dispatchKeyEvent", "type");
    };
    let key = request
        .params_field("key")
        .and_then(Json::as_str)
        .unwrap_or("")
        .to_owned();
    let code = request
        .params_field("code")
        .and_then(Json::as_str)
        .unwrap_or("")
        .to_owned();
    let text = request
        .params_field("text")
        .and_then(Json::as_str)
        .unwrap_or("")
        .to_owned();
    #[allow(clippy::cast_possible_truncation)]
    let windows_virtual_key_code = request
        .params_field("windowsVirtualKeyCode")
        .and_then(Json::as_f64)
        .map_or(0, |v| v as i64);
    let event = CdpKeyEvent {
        event_type: event_type.to_owned(),
        key,
        code,
        text,
        windows_virtual_key_code,
    };
    match backend.dispatch_key_event(&event) {
        Ok(()) => rpc_ok(id, Json::object([])),
        Err(err) => rpc_error(id, SERVER_ERROR, &format!("Input.dispatchKeyEvent: {err}")),
    }
}

fn set_cookie_cmd(backend: &mut dyn CdpTargetBackend, request: &Json, id: Json) -> Json {
    let Some(name) = request.params_field("name").and_then(Json::as_str) else {
        return missing_param(id, "Network.setCookie", "name");
    };
    let Some(value) = request.params_field("value").and_then(Json::as_str) else {
        return missing_param(id, "Network.setCookie", "value");
    };
    let cookie = CookieRecord {
        name: name.to_owned(),
        value: value.to_owned(),
        path: request
            .params_field("path")
            .and_then(Json::as_str)
            .unwrap_or("/")
            .to_owned(),
        domain: request
            .params_field("domain")
            .and_then(Json::as_str)
            .unwrap_or("")
            .to_owned(),
        secure: request
            .params_field("secure")
            .and_then(Json::as_bool)
            .unwrap_or(false),
        http_only: request
            .params_field("httpOnly")
            .and_then(Json::as_bool)
            .unwrap_or(false),
        same_site: request
            .params_field("sameSite")
            .and_then(Json::as_str)
            .unwrap_or("Lax")
            .to_owned(),
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        expiry: request
            .params_field("expires")
            .and_then(Json::as_f64)
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|v| v as u64),
    };
    match backend.set_cookie(cookie) {
        Ok(()) => rpc_ok(id, Json::object([("success", Json::Bool(true))])),
        Err(err) => rpc_error(id, SERVER_ERROR, &format!("Network.setCookie: {err}")),
    }
}

/// Seconds since this process first asked, as CDP `MonotonicTime` (the base
/// is arbitrary; only differences are meaningful).
fn monotonic_now() -> f64 {
    use std::sync::OnceLock;
    static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
    EPOCH
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_secs_f64()
}

/// The document request and its real response, announced before the commit.
fn push_navigation_request_events(
    events: &mut Vec<String>,
    url: &str,
    frame_id: &str,
    loader_id: &str,
    timestamp: &str,
    network_enabled: bool,
    response_meta: Option<&(u16, String, u64)>,
) {
    if network_enabled && let Some((status, mime_type, _)) = response_meta {
        events.push(json::stringify(&Json::object([
            ("method", Json::string("Network.requestWillBeSent")),
            (
                "params",
                Json::object([
                    ("requestId", Json::string(loader_id)),
                    ("loaderId", Json::string(loader_id)),
                    ("documentURL", Json::string(url)),
                    (
                        "request",
                        Json::object([
                            ("url", Json::string(url)),
                            ("method", Json::string("GET")),
                            ("headers", Json::object([])),
                        ]),
                    ),
                    ("timestamp", Json::Number(timestamp.to_owned())),
                    ("wallTime", Json::number(&0)),
                    ("initiator", Json::object([("type", Json::string("other"))])),
                    ("type", Json::string("Document")),
                    ("frameId", Json::string(frame_id)),
                ]),
            ),
        ])));
        events.push(json::stringify(&Json::object([
            ("method", Json::string("Network.responseReceived")),
            (
                "params",
                Json::object([
                    ("requestId", Json::string(loader_id)),
                    ("loaderId", Json::string(loader_id)),
                    ("timestamp", Json::Number(timestamp.to_owned())),
                    ("type", Json::string("Document")),
                    (
                        "response",
                        Json::object([
                            ("url", Json::string(url)),
                            ("status", Json::number(status)),
                            ("statusText", Json::string("")),
                            (
                                "headers",
                                Json::object([("content-type", Json::string(mime_type))]),
                            ),
                            ("mimeType", Json::string(mime_type)),
                            ("charset", Json::string("utf-8")),
                        ]),
                    ),
                    ("frameId", Json::string(frame_id)),
                ]),
            ),
        ])));
    }
}

/// Closes the request/response pair once the document body is complete.
fn push_navigation_finish_event(
    events: &mut Vec<String>,
    loader_id: &str,
    timestamp: &str,
    network_enabled: bool,
    response_meta: Option<&(u16, String, u64)>,
) {
    // The document body is complete once these are queued; the finish event
    // closes the request/response pair emitted before the commit above.
    if network_enabled && let Some((_, _, body_bytes)) = response_meta {
        events.push(json::stringify(&Json::object([
            ("method", Json::string("Network.loadingFinished")),
            (
                "params",
                Json::object([
                    ("requestId", Json::string(loader_id)),
                    ("timestamp", Json::Number(timestamp.to_owned())),
                    // Decoded document bytes: this backend decodes before it
                    // stores, so the on-wire encoded length is not retained.
                    ("encodedDataLength", Json::number(body_bytes)),
                ]),
            ),
        ])));
    }
}

/// What one committed navigation needs to announce.
struct NavigationAnnouncement<'a> {
    url: &'a str,
    frame_id: &'a str,
    loader_id: &'a str,
    page_enabled: bool,
    network_enabled: bool,
    lifecycle_events_enabled: bool,
    response_meta: Option<&'a (u16, String, u64)>,
}

fn push_navigation_events(events: &mut Vec<String>, nav: &NavigationAnnouncement<'_>) {
    let NavigationAnnouncement {
        url,
        frame_id,
        loader_id,
        page_enabled,
        network_enabled,
        lifecycle_events_enabled,
        response_meta,
    } = *nav;
    // The navigation already happened by the time these are queued, so one
    // real monotonic reading is the honest emission time for all of them.
    // Order matches Chrome: the document request and its response precede
    // the commit (frameNavigated); clients re-arm their pending-navigation
    // state from requestWillBeSent and clear it at the commit.
    let timestamp = format!("{:.6}", monotonic_now());
    if page_enabled {
        events.push(json::stringify(&Json::object([
            ("method", Json::string("Page.frameStartedLoading")),
            (
                "params",
                Json::object([("frameId", Json::string(frame_id))]),
            ),
        ])));
    }
    push_navigation_request_events(
        events,
        url,
        frame_id,
        loader_id,
        &timestamp,
        network_enabled,
        response_meta,
    );
    if page_enabled {
        events.push(json::stringify(&frame_navigated_event(
            url, frame_id, loader_id,
        )));
    }
    for name in ["init", "commit", "DOMContentLoaded", "load", "networkIdle"] {
        if !lifecycle_events_enabled {
            break;
        }
        events.push(json::stringify(&Json::object([
            ("method", Json::string("Page.lifecycleEvent")),
            (
                "params",
                Json::object([
                    ("frameId", Json::string(frame_id)),
                    ("loaderId", Json::string(loader_id)),
                    ("name", Json::string(name)),
                    ("timestamp", Json::Number(timestamp.clone())),
                ]),
            ),
        ])));
    }
    if page_enabled {
        events.push(json::stringify(&Json::object([
            ("method", Json::string("Page.domContentEventFired")),
            (
                "params",
                Json::object([("timestamp", Json::Number(timestamp.clone()))]),
            ),
        ])));
        events.push(json::stringify(&Json::object([
            ("method", Json::string("Page.loadEventFired")),
            (
                "params",
                Json::object([("timestamp", Json::Number(timestamp.clone()))]),
            ),
        ])));
    }
    push_navigation_finish_event(
        events,
        loader_id,
        &timestamp,
        network_enabled,
        response_meta,
    );
}

fn attached_event(session_id: &str, target_info: Json) -> Json {
    Json::object([
        ("method", Json::string("Target.attachedToTarget")),
        (
            "params",
            Json::object([
                ("sessionId", Json::string(session_id)),
                ("targetInfo", target_info),
                ("waitingForDebugger", Json::Bool(false)),
            ]),
        ),
    ])
}

fn received_message_event(session_id: &str, target_id: &str, message: &str) -> Json {
    Json::object([
        ("method", Json::string("Target.receivedMessageFromTarget")),
        (
            "params",
            Json::object([
                ("sessionId", Json::string(session_id)),
                ("message", Json::string(message)),
                ("targetId", Json::string(target_id)),
            ]),
        ),
    ])
}

fn strip_session_id(request: &Json) -> String {
    match request {
        Json::Object(fields) => {
            let filtered: Vec<(String, Json)> = fields
                .iter()
                .filter(|(k, _)| k != "sessionId")
                .cloned()
                .collect();
            json::stringify(&Json::Object(filtered))
        }
        other => json::stringify(other),
    }
}

fn attach_session_id_raw(raw: &str, session_id: &str) -> String {
    match json::parse(raw) {
        Ok(parsed) => json::stringify(&attach_session_id(parsed, session_id)),
        Err(_) => raw.to_owned(),
    }
}

fn window_bounds_from_rect(rect: WindowRect) -> Json {
    Json::object([
        ("left", Json::number(&rect.x)),
        ("top", Json::number(&rect.y)),
        ("width", Json::number(&rect.width)),
        ("height", Json::number(&rect.height)),
        ("windowState", Json::string("normal")),
    ])
}

fn method_not_allowed(message: &str) -> HttpResponse {
    HttpResponse {
        status: 405,
        content_type: "text/plain; charset=utf-8",
        body: message.to_owned(),
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        {
            out.push(val);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}
