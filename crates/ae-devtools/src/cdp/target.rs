use crate::{
    Json, SERVER_ERROR, Session, missing_param, page_target_info, rpc_error, rpc_ok,
    target_attached_event, target_created_event,
};

const STANDALONE_TARGET_ID: &str = "aux-target-1";

impl Session {
    #[allow(clippy::too_many_lines)]
    pub(super) fn dispatch_target(
        &mut self,
        method: &str,
        request: &Json,
        id: Json,
    ) -> Option<Json> {
        let reply = match method {
            "Target.setDiscoverTargets" => {
                let Some(discover) = request.params_field("discover").and_then(Json::as_bool)
                else {
                    return Some(missing_param(id, method, "discover"));
                };
                self.discover_targets = discover;
                if discover {
                    self.push_event(target_created_event(&self.current_url));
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
                self.auto_attach = auto_attach;
                self.auto_attach_flatten = flatten;
                if auto_attach {
                    let session_id = self.ensure_standalone_session();
                    self.push_event(target_attached_event(&session_id, &self.current_url, true));
                }
                rpc_ok(id, Json::object([]))
            }
            "Target.getTargets" => rpc_ok(
                id,
                Json::object([(
                    "targetInfos",
                    Json::Array(vec![page_target_info(
                        &self.current_url,
                        !self.attached_sessions.is_empty(),
                    )]),
                )]),
            ),
            "Target.getTargetInfo" => {
                if let Some(target_id) = request.params_field("targetId").and_then(Json::as_str)
                    && target_id != STANDALONE_TARGET_ID
                {
                    return Some(rpc_error(
                        id,
                        SERVER_ERROR,
                        &format!("Target.getTargetInfo: no target with id {target_id}"),
                    ));
                }
                rpc_ok(
                    id,
                    Json::object([(
                        "targetInfo",
                        page_target_info(&self.current_url, !self.attached_sessions.is_empty()),
                    )]),
                )
            }
            "Target.attachToTarget" => {
                let Some(target_id) = request.params_field("targetId").and_then(Json::as_str)
                else {
                    return Some(missing_param(id, method, "targetId"));
                };
                if target_id != STANDALONE_TARGET_ID {
                    return Some(rpc_error(
                        id,
                        SERVER_ERROR,
                        &format!("Target.attachToTarget: no target with id {target_id}"),
                    ));
                }
                let flatten = request
                    .params_field("flatten")
                    .and_then(Json::as_bool)
                    .unwrap_or(false);
                let session_id = self.allocate_standalone_session(target_id);
                if flatten {
                    self.push_event(target_attached_event(&session_id, &self.current_url, true));
                }
                rpc_ok(id, Json::object([("sessionId", Json::string(&session_id))]))
            }
            "Target.detachFromTarget" => {
                let session_id = request.params_field("sessionId").and_then(Json::as_str);
                let Some(session_id) = session_id else {
                    return Some(missing_param(id, method, "sessionId"));
                };
                if self.attached_sessions.remove(session_id).is_none() {
                    return Some(rpc_error(
                        id,
                        super::SESSION_NOT_FOUND,
                        &format!("Session with given id not found: {session_id}"),
                    ));
                }
                self.push_event(Json::object([
                    ("method", Json::string("Target.detachedFromTarget")),
                    (
                        "params",
                        Json::object([
                            ("sessionId", Json::string(session_id)),
                            ("targetId", Json::string(STANDALONE_TARGET_ID)),
                        ]),
                    ),
                ]));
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
                if !self.attached_sessions.contains_key(session_id) {
                    return Some(rpc_error(
                        id,
                        super::SESSION_NOT_FOUND,
                        &format!("Session with given id not found: {session_id}"),
                    ));
                }
                let inner_reply = self.cdp_message(inner);
                let serialized = crate::json::stringify(&inner_reply);
                self.push_event(Json::object([
                    ("method", Json::string("Target.receivedMessageFromTarget")),
                    (
                        "params",
                        Json::object([
                            ("sessionId", Json::string(session_id)),
                            ("message", Json::string(&serialized)),
                            ("targetId", Json::string(STANDALONE_TARGET_ID)),
                        ]),
                    ),
                ]));
                rpc_ok(id, Json::object([]))
            }
            "Target.attachToBrowserTarget"
            | "Target.activateTarget"
            | "Target.createTarget"
            | "Target.closeTarget" => self.unsupported_cdp(id, method),
            _ => return None,
        };
        Some(reply)
    }

    fn ensure_standalone_session(&mut self) -> String {
        if let Some(existing) = self.attached_sessions.keys().next() {
            return existing.clone();
        }
        self.allocate_standalone_session(STANDALONE_TARGET_ID)
    }

    fn allocate_standalone_session(&mut self, target_id: &str) -> String {
        self.next_session_id = self.next_session_id.saturating_add(1);
        let session_id = format!("aux-session-{}", self.next_session_id);
        self.attached_sessions
            .insert(session_id.clone(), target_id.to_owned());
        session_id
    }
}
