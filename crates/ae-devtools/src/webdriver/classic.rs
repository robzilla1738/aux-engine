//! W3C WebDriver Classic HTTP/JSON endpoint router.
//!
//! Spec: W3C WebDriver Level 2 §6–§16.

use crate::json::{self, Json};

use super::{
    CookieRecord, ELEMENT_KEY, SessionTimeouts, WebDriverError, WebDriverServerState, WindowRect,
    base64_encode,
};

/// HTTP response produced by the WebDriver Classic router.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    /// HTTP status code (`200`, `400`, `404`, `405`, `500`).
    pub status: u16,
    /// JSON response body.
    pub body: String,
}

impl HttpResponse {
    fn ok(value: Json) -> Self {
        Self {
            status: 200,
            body: json::stringify(&Json::object([("value", value)])),
        }
    }

    fn err(err: &WebDriverError) -> Self {
        Self {
            status: err.status_code,
            body: err.to_json_body(),
        }
    }
}

/// Dispatches one WebDriver Classic HTTP request against `state`.
#[allow(clippy::too_many_lines)]
pub fn dispatch(
    state: &mut WebDriverServerState,
    method: &str,
    path: &str,
    body: &str,
) -> HttpResponse {
    let result = dispatch_inner(state, method, path, body);
    match result {
        Ok(value) => HttpResponse::ok(value),
        Err(err) => HttpResponse::err(&err),
    }
}

#[allow(clippy::too_many_lines)]
fn dispatch_inner(
    state: &mut WebDriverServerState,
    method: &str,
    path: &str,
    body: &str,
) -> Result<Json, WebDriverError> {
    let clean_path = path.split('?').next().unwrap_or(path);
    let segments: Vec<&str> = clean_path.split('/').filter(|s| !s.is_empty()).collect();

    match segments.as_slice() {
        ["status"] => {
            require_method(method, "GET")?;
            Ok(Json::object([
                ("ready", Json::Bool(true)),
                ("message", Json::string("aux-engine webdriver ready")),
            ]))
        }
        ["session"] => {
            require_method(method, "POST")?;
            handle_new_session(state, body)
        }
        ["session", session_id] => {
            require_method(method, "DELETE")?;
            state.delete_session(session_id)?;
            Ok(Json::Null)
        }
        ["session", session_id, rest @ ..] => {
            handle_session_route(state, method, session_id, rest, body)
        }
        _ => Err(WebDriverError::unknown_command(format!(
            "unknown path {clean_path}"
        ))),
    }
}

fn require_method(actual: &str, expected: &str) -> Result<(), WebDriverError> {
    if actual.eq_ignore_ascii_case(expected) {
        Ok(())
    } else {
        Err(WebDriverError::unknown_method(format!(
            "expected {expected}, got {actual}"
        )))
    }
}

fn parse_body(body: &str) -> Result<Json, WebDriverError> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Ok(Json::object([]));
    }
    json::parse(trimmed)
        .map_err(|e| WebDriverError::invalid_argument(format!("invalid JSON body: {e}")))
}

fn handle_new_session(
    state: &mut WebDriverServerState,
    body: &str,
) -> Result<Json, WebDriverError> {
    let payload = parse_body(body)?;
    let caps = payload
        .field("capabilities")
        .ok_or_else(|| WebDriverError::invalid_argument("missing capabilities object"))?;
    let always = caps.field("alwaysMatch");
    let first_match = caps.field("firstMatch");

    let mut matched_bidi = false;
    let mut matched = false;
    if let Some(always_obj) = always {
        let Some(bidi_flag) = check_capabilities_match(always_obj, &state.browser_name) else {
            return Err(WebDriverError::session_not_created(
                "alwaysMatch capabilities do not match aux-engine",
            ));
        };
        matched_bidi |= bidi_flag;
    }
    if let Some(Json::Array(list)) = first_match {
        for candidate in list {
            if let Some(bidi_flag) = check_capabilities_match(candidate, &state.browser_name) {
                matched_bidi |= bidi_flag;
                matched = true;
                break;
            }
        }
        if !list.is_empty() && !matched {
            return Err(WebDriverError::session_not_created(
                "no firstMatch capability set matches aux-engine",
            ));
        }
    }

    let (session_id, ws_url) = state.create_session(matched_bidi)?;
    let mut resp_caps = vec![
        ("browserName".to_owned(), Json::string(&state.browser_name)),
        (
            "browserVersion".to_owned(),
            Json::string(&state.browser_version),
        ),
        (
            "platformName".to_owned(),
            Json::string(std::env::consts::OS),
        ),
        ("acceptInsecureCerts".to_owned(), Json::Bool(false)),
        ("pageLoadStrategy".to_owned(), Json::string("normal")),
        ("proxy".to_owned(), Json::object([])),
        ("setWindowRect".to_owned(), Json::Bool(true)),
        ("strictFileInteractability".to_owned(), Json::Bool(false)),
        ("timeouts".to_owned(), SessionTimeouts::default().to_json()),
        (
            "unhandledPromptBehavior".to_owned(),
            Json::string("dismiss and notify"),
        ),
    ];
    if let Some(url) = ws_url {
        resp_caps.push(("webSocketUrl".to_owned(), Json::string(&url)));
    }
    Ok(Json::object([
        ("sessionId", Json::string(&session_id)),
        ("capabilities", Json::Object(resp_caps)),
    ]))
}

fn check_capabilities_match(caps: &Json, browser_name: &str) -> Option<bool> {
    let Json::Object(_) = caps else {
        return None;
    };
    if let Some(name) = caps.field("browserName").and_then(Json::as_str)
        && !name.is_empty()
        && !name.eq_ignore_ascii_case(browser_name)
    {
        return None;
    }
    let bidi = caps
        .field("webSocketUrl")
        .and_then(Json::as_bool)
        .unwrap_or(false);
    Some(bidi)
}

#[allow(clippy::too_many_lines)]
fn handle_session_route(
    state: &mut WebDriverServerState,
    method: &str,
    session_id: &str,
    subpath: &[&str],
    body: &str,
) -> Result<Json, WebDriverError> {
    match subpath {
        ["timeouts"] => {
            let session = state.session_mut(session_id)?;
            match method {
                "GET" => Ok(session.timeouts.to_json()),
                "POST" => {
                    let payload = parse_body(body)?;
                    if let Some(v) = payload.field("script") {
                        session.timeouts.script_ms = match v {
                            Json::Null => None,
                            other => Some(parse_u64(other, "script")?),
                        };
                    }
                    if let Some(v) = payload.field("pageLoad") {
                        session.timeouts.page_load_ms = parse_u64(v, "pageLoad")?;
                    }
                    if let Some(v) = payload.field("implicit") {
                        session.timeouts.implicit_ms = parse_u64(v, "implicit")?;
                    }
                    Ok(Json::Null)
                }
                _ => Err(WebDriverError::unknown_method(method)),
            }
        }
        ["url"] => {
            let session = state.session_mut(session_id)?;
            match method {
                "GET" => Ok(Json::string(&session.backend.current_url())),
                "POST" => {
                    let payload = parse_body(body)?;
                    let url = req_str(&payload, "url")?;
                    session.backend.navigate(url)?;
                    session.emit_bidi_event(
                        "browsingContext.load",
                        Json::object([
                            ("context", Json::string(&session.current_handle)),
                            ("url", Json::string(&session.backend.current_url())),
                        ]),
                    );
                    Ok(Json::Null)
                }
                _ => Err(WebDriverError::unknown_method(method)),
            }
        }
        ["back"] => {
            require_method(method, "POST")?;
            state.session_mut(session_id)?.backend.back()?;
            Ok(Json::Null)
        }
        ["forward"] => {
            require_method(method, "POST")?;
            state.session_mut(session_id)?.backend.forward()?;
            Ok(Json::Null)
        }
        ["refresh"] => {
            require_method(method, "POST")?;
            state.session_mut(session_id)?.backend.refresh()?;
            Ok(Json::Null)
        }
        ["title"] => {
            require_method(method, "GET")?;
            let title = state.session_mut(session_id)?.backend.title();
            Ok(Json::string(&title))
        }
        ["source"] => {
            require_method(method, "GET")?;
            let src = state.session_mut(session_id)?.backend.page_source();
            Ok(Json::string(&src))
        }
        ["window"] => {
            let session = state.session_mut(session_id)?;
            match method {
                "GET" => Ok(Json::string(&session.current_handle)),
                "POST" => {
                    let payload = parse_body(body)?;
                    let handle = req_str(&payload, "handle")?;
                    if !session.handles.iter().any(|h| h == handle) {
                        return Err(WebDriverError::no_such_window(format!(
                            "no window handle {handle}"
                        )));
                    }
                    handle.clone_into(&mut session.current_handle);
                    Ok(Json::Null)
                }
                "DELETE" => {
                    let cur = session.current_handle.clone();
                    session.handles.retain(|h| h != &cur);
                    if let Some(next) = session.handles.first().cloned() {
                        session.current_handle = next;
                        Ok(Json::Array(
                            session.handles.iter().map(|h| Json::string(h)).collect(),
                        ))
                    } else {
                        state.delete_session(session_id)?;
                        Ok(Json::Array(Vec::new()))
                    }
                }
                _ => Err(WebDriverError::unknown_method(method)),
            }
        }
        ["window", "handles"] => {
            require_method(method, "GET")?;
            let session = state.session_mut(session_id)?;
            Ok(Json::Array(
                session.handles.iter().map(|h| Json::string(h)).collect(),
            ))
        }
        ["window", "new"] => {
            require_method(method, "POST")?;
            let payload = parse_body(body)?;
            let kind = payload
                .field("type")
                .and_then(Json::as_str)
                .unwrap_or("tab");
            if kind != "tab" && kind != "window" {
                return Err(WebDriverError::invalid_argument(format!(
                    "invalid window type {kind}"
                )));
            }
            let session = state.session_mut(session_id)?;
            let handle = format!("aux-window-{}", session.next_handle);
            session.next_handle = session.next_handle.saturating_add(1);
            session.handles.push(handle.clone());
            Ok(Json::object([
                ("handle", Json::string(&handle)),
                ("type", Json::string(kind)),
            ]))
        }
        ["window", "rect"] => {
            let session = state.session_mut(session_id)?;
            match method {
                "GET" => Ok(window_rect_json(session.backend.window_rect())),
                "POST" => {
                    let payload = parse_body(body)?;
                    let mut rect = session.backend.window_rect();
                    if let Some(x) = payload.field("x").filter(|v| !matches!(v, Json::Null)) {
                        rect.x = parse_i32(x, "x")?;
                    }
                    if let Some(y) = payload.field("y").filter(|v| !matches!(v, Json::Null)) {
                        rect.y = parse_i32(y, "y")?;
                    }
                    if let Some(w) = payload.field("width").filter(|v| !matches!(v, Json::Null)) {
                        rect.width = u32::try_from(parse_u64(w, "width")?)
                            .map_err(|_| WebDriverError::invalid_argument("width out of range"))?;
                    }
                    if let Some(h) = payload.field("height").filter(|v| !matches!(v, Json::Null)) {
                        rect.height = u32::try_from(parse_u64(h, "height")?)
                            .map_err(|_| WebDriverError::invalid_argument("height out of range"))?;
                    }
                    let updated = session.backend.set_window_rect(rect)?;
                    Ok(window_rect_json(updated))
                }
                _ => Err(WebDriverError::unknown_method(method)),
            }
        }
        ["window", "maximize" | "minimize" | "fullscreen"] => {
            require_method(method, "POST")?;
            let rect = state.session_mut(session_id)?.backend.window_rect();
            Ok(window_rect_json(rect))
        }
        ["element"] => {
            require_method(method, "POST")?;
            let payload = parse_body(body)?;
            let using = req_str(&payload, "using")?;
            let value = req_str(&payload, "value")?;
            let id = state
                .session_mut(session_id)?
                .backend
                .find_element(using, value, None)?;
            Ok(element_ref(&id))
        }
        ["elements"] => {
            require_method(method, "POST")?;
            let payload = parse_body(body)?;
            let using = req_str(&payload, "using")?;
            let value = req_str(&payload, "value")?;
            let ids = state
                .session_mut(session_id)?
                .backend
                .find_elements(using, value, None)?;
            Ok(Json::Array(ids.iter().map(|id| element_ref(id)).collect()))
        }
        ["element", "active"] => {
            require_method(method, "GET")?;
            let id = state.session_mut(session_id)?.backend.active_element()?;
            Ok(element_ref(&id))
        }
        ["element", el, "element"] => {
            require_method(method, "POST")?;
            let payload = parse_body(body)?;
            let using = req_str(&payload, "using")?;
            let value = req_str(&payload, "value")?;
            let id = state
                .session_mut(session_id)?
                .backend
                .find_element(using, value, Some(el))?;
            Ok(element_ref(&id))
        }
        ["element", el, "elements"] => {
            require_method(method, "POST")?;
            let payload = parse_body(body)?;
            let using = req_str(&payload, "using")?;
            let value = req_str(&payload, "value")?;
            let ids =
                state
                    .session_mut(session_id)?
                    .backend
                    .find_elements(using, value, Some(el))?;
            Ok(Json::Array(ids.iter().map(|id| element_ref(id)).collect()))
        }
        ["element", el, "text"] => {
            require_method(method, "GET")?;
            let text = state.session_mut(session_id)?.backend.element_text(el)?;
            Ok(Json::string(&text))
        }
        ["element", el, "name"] => {
            require_method(method, "GET")?;
            let tag = state
                .session_mut(session_id)?
                .backend
                .element_tag_name(el)?;
            Ok(Json::string(&tag))
        }
        ["element", el, "attribute", name] => {
            require_method(method, "GET")?;
            let attr = state
                .session_mut(session_id)?
                .backend
                .element_attribute(el, name)?;
            Ok(attr.map_or(Json::Null, |v| Json::string(&v)))
        }
        ["element", el, "property", name] => {
            require_method(method, "GET")?;
            let raw = state
                .session_mut(session_id)?
                .backend
                .element_property(el, name)?;
            json::parse(&raw).map_err(|_| WebDriverError::unknown_error("invalid property JSON"))
        }
        ["element", el, "css", name] => {
            require_method(method, "GET")?;
            let val = state
                .session_mut(session_id)?
                .backend
                .element_css_value(el, name)?;
            Ok(Json::string(&val))
        }
        ["element", el, "enabled"] => {
            require_method(method, "GET")?;
            Ok(Json::Bool(
                state.session_mut(session_id)?.backend.element_enabled(el)?,
            ))
        }
        ["element", el, "selected"] => {
            require_method(method, "GET")?;
            Ok(Json::Bool(
                state
                    .session_mut(session_id)?
                    .backend
                    .element_selected(el)?,
            ))
        }
        ["element", el, "rect"] => {
            require_method(method, "GET")?;
            let r = state.session_mut(session_id)?.backend.element_rect(el)?;
            Ok(Json::object([
                ("x", Json::number(&r.x)),
                ("y", Json::number(&r.y)),
                ("width", Json::number(&r.width)),
                ("height", Json::number(&r.height)),
            ]))
        }
        ["element", el, "click"] => {
            require_method(method, "POST")?;
            state.session_mut(session_id)?.backend.element_click(el)?;
            Ok(Json::Null)
        }
        ["element", el, "clear"] => {
            require_method(method, "POST")?;
            state.session_mut(session_id)?.backend.element_clear(el)?;
            Ok(Json::Null)
        }
        ["element", el, "value"] => {
            require_method(method, "POST")?;
            let payload = parse_body(body)?;
            let text = req_str(&payload, "text")?;
            state
                .session_mut(session_id)?
                .backend
                .element_send_keys(el, text)?;
            Ok(Json::Null)
        }
        ["execute", "sync"] => {
            require_method(method, "POST")?;
            let payload = parse_body(body)?;
            let script = req_str(&payload, "script")?;
            let args_json = payload
                .field("args")
                .map_or_else(|| "[]".to_owned(), json::stringify);
            let raw = state
                .session_mut(session_id)?
                .backend
                .execute_script(script, &args_json)?;
            parse_script_json(&raw)
        }
        ["execute", "async"] => {
            require_method(method, "POST")?;
            let payload = parse_body(body)?;
            let script = req_str(&payload, "script")?;
            let args_json = payload
                .field("args")
                .map_or_else(|| "[]".to_owned(), json::stringify);
            let session = state.session_mut(session_id)?;
            let timeout = session.timeouts.script_ms;
            let raw = session
                .backend
                .execute_async_script(script, &args_json, timeout)?;
            parse_script_json(&raw)
        }
        ["cookie"] => {
            let session = state.session_mut(session_id)?;
            match method {
                "GET" => Ok(Json::Array(
                    session
                        .backend
                        .cookies()
                        .iter()
                        .map(CookieRecord::to_json)
                        .collect(),
                )),
                "POST" => {
                    let payload = parse_body(body)?;
                    let obj = payload
                        .field("cookie")
                        .ok_or_else(|| WebDriverError::invalid_argument("missing cookie object"))?;
                    let cookie = parse_cookie(obj)?;
                    session.backend.add_cookie(cookie)?;
                    Ok(Json::Null)
                }
                "DELETE" => {
                    session.backend.delete_all_cookies();
                    Ok(Json::Null)
                }
                _ => Err(WebDriverError::unknown_method(method)),
            }
        }
        ["cookie", name] => {
            let session = state.session_mut(session_id)?;
            match method {
                "GET" => {
                    let found = session
                        .backend
                        .cookies()
                        .into_iter()
                        .find(|c| c.name == *name)
                        .ok_or_else(|| {
                            WebDriverError::no_such_cookie(format!("cookie {name} not found"))
                        })?;
                    Ok(found.to_json())
                }
                "DELETE" => {
                    session.backend.delete_cookie(name)?;
                    Ok(Json::Null)
                }
                _ => Err(WebDriverError::unknown_method(method)),
            }
        }
        ["screenshot"] => {
            require_method(method, "GET")?;
            let png = state
                .session_mut(session_id)?
                .backend
                .take_screenshot_png()?;
            Ok(Json::string(&base64_encode(&png)))
        }
        ["alert", "text" | "accept" | "dismiss"] => {
            Err(WebDriverError::no_such_alert("no user prompt is open"))
        }
        ["actions"] => match method {
            "POST" | "DELETE" => Ok(Json::Null),
            _ => Err(WebDriverError::unknown_method(method)),
        },
        ["frame"] | ["frame", "parent"] => {
            require_method(method, "POST")?;
            Ok(Json::Null)
        }
        _ => Err(WebDriverError::unknown_command(format!(
            "unknown command /{}/{}",
            session_id,
            subpath.join("/")
        ))),
    }
}

fn element_ref(id: &str) -> Json {
    Json::object([(ELEMENT_KEY, Json::string(id))])
}

fn window_rect_json(rect: WindowRect) -> Json {
    Json::object([
        ("x", Json::number(&rect.x)),
        ("y", Json::number(&rect.y)),
        ("width", Json::number(&rect.width)),
        ("height", Json::number(&rect.height)),
    ])
}

fn req_str<'a>(obj: &'a Json, key: &str) -> Result<&'a str, WebDriverError> {
    obj.field(key)
        .and_then(Json::as_str)
        .ok_or_else(|| WebDriverError::invalid_argument(format!("missing string field '{key}'")))
}

fn parse_u64(val: &Json, field: &str) -> Result<u64, WebDriverError> {
    let f = val
        .as_f64()
        .ok_or_else(|| WebDriverError::invalid_argument(format!("'{field}' must be a number")))?;
    if !f.is_finite() || f < 0.0 || f.fract() != 0.0 {
        return Err(WebDriverError::invalid_argument(format!(
            "'{field}' must be a non-negative integer"
        )));
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Ok(f as u64)
}

fn parse_i32(val: &Json, field: &str) -> Result<i32, WebDriverError> {
    let f = val
        .as_f64()
        .ok_or_else(|| WebDriverError::invalid_argument(format!("'{field}' must be a number")))?;
    if !f.is_finite() || f.fract() != 0.0 || f < f64::from(i32::MIN) || f > f64::from(i32::MAX) {
        return Err(WebDriverError::invalid_argument(format!(
            "'{field}' must be an int32"
        )));
    }
    #[allow(clippy::cast_possible_truncation)]
    Ok(f as i32)
}

fn parse_cookie(obj: &Json) -> Result<CookieRecord, WebDriverError> {
    let name = req_str(obj, "name")?.to_owned();
    let value = req_str(obj, "value")?.to_owned();
    if name.is_empty() {
        return Err(WebDriverError::invalid_argument(
            "cookie name must not be empty",
        ));
    }
    let path = obj
        .field("path")
        .and_then(Json::as_str)
        .unwrap_or("/")
        .to_owned();
    let domain = obj
        .field("domain")
        .and_then(Json::as_str)
        .unwrap_or("")
        .to_owned();
    let secure = obj.field("secure").and_then(Json::as_bool).unwrap_or(false);
    let http_only = obj
        .field("httpOnly")
        .and_then(Json::as_bool)
        .unwrap_or(false);
    let same_site = obj
        .field("sameSite")
        .and_then(Json::as_str)
        .unwrap_or("Lax")
        .to_owned();
    let expiry = match obj.field("expiry") {
        Some(v) if !matches!(v, Json::Null) => Some(parse_u64(v, "expiry")?),
        _ => None,
    };
    Ok(CookieRecord {
        name,
        value,
        path,
        domain,
        secure,
        http_only,
        same_site,
        expiry,
    })
}

fn parse_script_json(raw: &str) -> Result<Json, WebDriverError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "undefined" {
        return Ok(Json::Null);
    }
    json::parse(trimmed).map_err(|e| WebDriverError::javascript_error(e.to_string()))
}
