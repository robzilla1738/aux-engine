//! CDP JSON-RPC routing, per-domain handlers, protocol descriptor, WebSocket server,
//! and fd 3/4 pipe transport.
//!
//! Spec: Chrome `DevTools` Protocol 1.3, RFC 6455.

mod browser;
mod domains;
mod page;
pub mod pipe;
pub mod protocol_spec;
mod runtime;
pub mod server;
mod target;
#[cfg(test)]
mod tests;
pub mod transport;

use super::{
    INVALID_REQUEST, Json, METHOD_NOT_FOUND, PARSE_ERROR, SERVER_ERROR, Session, json, request_id,
    request_method, rpc_error,
};

/// CDP error code returned when a command targets an unknown or detached `sessionId`.
pub const SESSION_NOT_FOUND: i64 = -32_001;

impl Session {
    pub(super) fn cdp_message(&mut self, message: &str) -> Json {
        let request = match json::parse(message) {
            Ok(value) => value,
            Err(error) => return rpc_error(Json::Null, PARSE_ERROR, &error.to_string()),
        };
        let id = request_id(&request);
        let Some(method) = request_method(&request) else {
            return rpc_error(id, INVALID_REQUEST, "method is missing");
        };
        if let Some(session_id) = request.field("sessionId").and_then(Json::as_str) {
            if !self.attached_sessions.contains_key(session_id) {
                return rpc_error(
                    id,
                    SESSION_NOT_FOUND,
                    &format!("Session with given id not found: {session_id}"),
                );
            }
            let response = self.dispatch_cdp_method(method, &request, id);
            return attach_session_id(response, session_id);
        }
        self.dispatch_cdp_method(method, &request, id)
    }

    pub(super) fn dispatch_cdp_method(&mut self, method: &str, request: &Json, id: Json) -> Json {
        if let Some(reply) = self.dispatch_browser(method, id.clone()) {
            return reply;
        }
        if let Some(reply) = self.dispatch_target(method, request, id.clone()) {
            return reply;
        }
        if let Some(reply) = self.dispatch_page(method, request, id.clone()) {
            return reply;
        }
        if let Some(reply) = self.dispatch_runtime(method, request, id.clone()) {
            return reply;
        }
        if let Some(reply) = self.dispatch_dom_and_a11y(method, request, id.clone()) {
            return reply;
        }
        if let Some(reply) = self.dispatch_network_and_misc(method, request, id.clone()) {
            return reply;
        }
        rpc_error(id, METHOD_NOT_FOUND, "method not found")
    }

    pub(super) fn unsupported_cdp(&self, id: Json, method: &str) -> Json {
        let _ = self;
        rpc_error(
            id,
            SERVER_ERROR,
            &format!("{method}: unsupported by this standalone session"),
        )
    }
}

pub(super) fn attach_session_id(message: Json, session_id: &str) -> Json {
    match message {
        Json::Object(mut fields) => {
            if !fields.iter().any(|(k, _)| k == "sessionId") {
                fields.push(("sessionId".to_owned(), Json::string(session_id)));
            }
            Json::Object(fields)
        }
        other => other,
    }
}
