//! W3C WebDriver BiDi command dispatcher wired to live [`WebDriverServerState`]
//! sessions over WebSocket.
//!
//! Spec: W3C WebDriver BiDi (`session`, `browsingContext`, `script`).

use crate::json::{self, Json};

use super::{WebDriverServerState, base64_encode};

/// Dispatches one WebDriver BiDi JSON command string and returns `(reply, events)`.
pub fn dispatch(
    state: &mut WebDriverServerState,
    default_session_id: Option<&str>,
    raw_message: &str,
) -> (String, Vec<String>) {
    let Ok(msg) = json::parse(raw_message) else {
        return (
            error_json(0, "invalid argument", "invalid JSON message"),
            Vec::new(),
        );
    };
    let id = msg
        .field("id")
        .and_then(Json::as_f64)
        .and_then(|v| {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            (v.is_finite() && v >= 0.0 && v.fract() == 0.0).then_some(v as u64)
        })
        .unwrap_or(0);
    let Some(method) = msg.field("method").and_then(Json::as_str) else {
        return (
            error_json(id, "invalid argument", "missing BiDi method"),
            Vec::new(),
        );
    };
    let params = msg.field("params");
    match method {
        "session.status" => (
            success_json(
                id,
                Json::object([
                    ("ready", Json::Bool(true)),
                    ("message", Json::string("aux-engine webdriver bidi ready")),
                ]),
            ),
            Vec::new(),
        ),
        "session.new" => match state.create_session(true) {
            Ok((sid, _ws)) => (
                success_json(
                    id,
                    Json::object([
                        ("sessionId", Json::string(&sid)),
                        (
                            "capabilities",
                            Json::object([
                                ("browserName", Json::string(&state.browser_name)),
                                ("browserVersion", Json::string(&state.browser_version)),
                                ("platformName", Json::string(std::env::consts::OS)),
                            ]),
                        ),
                    ]),
                ),
                Vec::new(),
            ),
            Err(err) => (error_json(id, err.error, &err.message), Vec::new()),
        },
        "session.end" => {
            if let Some(sid) = default_session_id {
                let _ = state.delete_session(sid);
            }
            (success_json(id, Json::object([])), Vec::new())
        }
        _ => dispatch_session_command(state, default_session_id, id, method, params),
    }
}

#[allow(clippy::too_many_lines)]
fn dispatch_session_command(
    state: &mut WebDriverServerState,
    default_session_id: Option<&str>,
    id: u64,
    method: &str,
    params: Option<&Json>,
) -> (String, Vec<String>) {
    let session_id = match default_session_id {
        Some(s) => s.to_owned(),
        None => match state.sessions.keys().next().cloned() {
            Some(s) => s,
            None => match state.create_session(true) {
                Ok((sid, _)) => sid,
                Err(err) => return (error_json(id, err.error, &err.message), Vec::new()),
            },
        },
    };
    let Ok(session) = state.session_mut(&session_id) else {
        return (
            error_json(id, "invalid session id", "unknown BiDi session"),
            Vec::new(),
        );
    };

    let result = match method {
        "session.subscribe" => {
            if let Some(Json::Array(events)) = params.and_then(|p| p.field("events")) {
                for ev in events {
                    if let Some(name) = ev.as_str() {
                        session.bidi_subscriptions.insert(name.to_owned());
                    }
                }
            }
            Ok(Json::object([("subscription", Json::string("aux-sub-1"))]))
        }
        "session.unsubscribe" => {
            if let Some(Json::Array(events)) = params.and_then(|p| p.field("events")) {
                for ev in events {
                    if let Some(name) = ev.as_str() {
                        session.bidi_subscriptions.remove(name);
                    }
                }
            }
            Ok(Json::object([]))
        }
        "browsingContext.getTree" => {
            let url = session.backend.current_url();
            let contexts: Vec<Json> = session
                .handles
                .iter()
                .map(|handle| {
                    Json::object([
                        ("context", Json::string(handle)),
                        ("url", Json::string(&url)),
                        ("children", Json::Array(Vec::new())),
                        ("parent", Json::Null),
                    ])
                })
                .collect();
            Ok(Json::object([("contexts", Json::Array(contexts))]))
        }
        "browsingContext.create" => {
            let handle = format!("aux-window-{}", session.next_handle);
            session.next_handle = session.next_handle.saturating_add(1);
            session.handles.push(handle.clone());
            session.emit_bidi_event(
                "browsingContext.contextCreated",
                Json::object([
                    ("context", Json::string(&handle)),
                    ("url", Json::string("about:blank")),
                    ("children", Json::Array(Vec::new())),
                    ("parent", Json::Null),
                ]),
            );
            Ok(Json::object([("context", Json::string(&handle))]))
        }
        "browsingContext.navigate" => {
            let Some(url) = params.and_then(|p| p.field("url")).and_then(Json::as_str) else {
                return (
                    error_json(id, "invalid argument", "missing url"),
                    Vec::new(),
                );
            };
            let ctx = params
                .and_then(|p| p.field("context"))
                .and_then(Json::as_str)
                .unwrap_or(&session.current_handle)
                .to_owned();
            session.emit_bidi_event(
                "browsingContext.navigationStarted",
                Json::object([("context", Json::string(&ctx)), ("url", Json::string(url))]),
            );
            match session.backend.navigate(url) {
                Ok(()) => {
                    let final_url = session.backend.current_url();
                    session.emit_bidi_event(
                        "browsingContext.domContentLoaded",
                        Json::object([
                            ("context", Json::string(&ctx)),
                            ("url", Json::string(&final_url)),
                        ]),
                    );
                    session.emit_bidi_event(
                        "browsingContext.load",
                        Json::object([
                            ("context", Json::string(&ctx)),
                            ("url", Json::string(&final_url)),
                        ]),
                    );
                    Ok(Json::object([
                        ("navigation", Json::string("aux-nav-1")),
                        ("url", Json::string(&final_url)),
                    ]))
                }
                Err(err) => Err((err.error, err.message)),
            }
        }
        "browsingContext.reload" => match session.backend.refresh() {
            Ok(()) => Ok(Json::object([
                ("navigation", Json::string("aux-nav-reload")),
                ("url", Json::string(&session.backend.current_url())),
            ])),
            Err(err) => Err((err.error, err.message)),
        },
        "browsingContext.captureScreenshot" => match session.backend.take_screenshot_png() {
            Ok(png) => Ok(Json::object([("data", Json::string(&base64_encode(&png)))])),
            Err(err) => Err((err.error, err.message)),
        },
        "script.evaluate" => {
            let Some(expr) = params
                .and_then(|p| p.field("expression"))
                .and_then(Json::as_str)
            else {
                return (
                    error_json(id, "invalid argument", "missing expression"),
                    Vec::new(),
                );
            };
            let script = format!("return ({expr});");
            match session.backend.execute_script(&script, "[]") {
                Ok(raw) => Ok(Json::object([
                    ("type", Json::string("success")),
                    ("realm", Json::string(&session.current_handle)),
                    ("result", remote_value_from_json(&raw)),
                ])),
                Err(err) => Err((err.error, err.message)),
            }
        }
        "script.callFunction" => {
            let Some(decl) = params
                .and_then(|p| p.field("functionDeclaration"))
                .and_then(Json::as_str)
            else {
                return (
                    error_json(id, "invalid argument", "missing functionDeclaration"),
                    Vec::new(),
                );
            };
            let script = format!("return ({decl}).apply(null, arguments);");
            let args_json = params
                .and_then(|p| p.field("arguments"))
                .map_or_else(|| "[]".to_owned(), json::stringify);
            match session.backend.execute_script(&script, &args_json) {
                Ok(raw) => Ok(Json::object([
                    ("type", Json::string("success")),
                    ("realm", Json::string(&session.current_handle)),
                    ("result", remote_value_from_json(&raw)),
                ])),
                Err(err) => Err((err.error, err.message)),
            }
        }
        "script.getRealms" => {
            let realm = Json::object([
                ("realm", Json::string(&session.current_handle)),
                ("origin", Json::string(&session.backend.current_url())),
                ("type", Json::string("window")),
                ("context", Json::string(&session.current_handle)),
            ]);
            Ok(Json::object([("realms", Json::Array(vec![realm]))]))
        }
        _ => Err(("unknown command", format!("unknown BiDi method {method}"))),
    };

    let events = std::mem::take(&mut session.bidi_events);
    let reply = match result {
        Ok(val) => success_json(id, val),
        Err((code, msg)) => error_json(id, code, &msg),
    };
    (reply, events)
}

fn remote_value_from_json(raw: &str) -> Json {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "undefined" {
        return Json::object([("type", Json::string("undefined"))]);
    }
    match json::parse(trimmed) {
        Ok(Json::Null) => Json::object([("type", Json::string("null"))]),
        Ok(Json::Bool(b)) => {
            Json::object([("type", Json::string("boolean")), ("value", Json::Bool(b))])
        }
        Ok(Json::Number(n)) => {
            Json::object([("type", Json::string("number")), ("value", Json::Number(n))])
        }
        Ok(Json::String(s)) => {
            Json::object([("type", Json::string("string")), ("value", Json::String(s))])
        }
        Ok(other) => Json::object([("type", Json::string("object")), ("value", other)]),
        Err(_) => Json::object([
            ("type", Json::string("string")),
            ("value", Json::string(trimmed)),
        ]),
    }
}

fn success_json(id: u64, result: Json) -> String {
    json::stringify(&Json::object([
        ("type", Json::string("success")),
        ("id", Json::number(&id)),
        ("result", result),
    ]))
}

fn error_json(id: u64, code: &str, message: &str) -> String {
    json::stringify(&Json::object([
        ("type", Json::string("error")),
        ("id", Json::number(&id)),
        ("error", Json::string(code)),
        ("message", Json::string(message)),
    ]))
}
