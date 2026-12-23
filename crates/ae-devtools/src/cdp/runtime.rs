use crate::{Json, SERVER_ERROR, Session, cdp_remote, missing_param, rpc_error, rpc_ok};

impl Session {
    pub(super) fn dispatch_runtime(
        &mut self,
        method: &str,
        request: &Json,
        id: Json,
    ) -> Option<Json> {
        let reply = match method {
            "Runtime.evaluate" => self.cdp_evaluate_remote(request, id),
            "Runtime.enable" => {
                self.runtime_enabled = true;
                self.announce_all_contexts();
                rpc_ok(id, Json::object([]))
            }
            "Runtime.disable" => {
                self.runtime_enabled = false;
                rpc_ok(id, Json::object([]))
            }
            "Runtime.callFunctionOn" => self.cdp_call_function_on_remote(request, id),
            "Runtime.getProperties" => self.cdp_get_properties(request, id),
            "Runtime.releaseObject" => self.cdp_release_object(request, id),
            "Runtime.releaseObjectGroup" => self.cdp_release_object_group(request, id),
            "Runtime.addBinding" => self.cdp_add_binding(request, id),
            "Runtime.removeBinding" => self.cdp_remove_binding(request, id),
            "Runtime.compileScript" => {
                let Some(expression) = request.params_field("expression").and_then(Json::as_str)
                else {
                    return Some(missing_param(id, method, "expression"));
                };
                self.next_script_id = self.next_script_id.saturating_add(1);
                let script_id = format!("script-{}", self.next_script_id);
                self.compiled_scripts
                    .insert(script_id.clone(), expression.to_owned());
                if self.debugger_enabled {
                    self.push_event(script_parsed_event(&script_id, &self.current_url));
                }
                rpc_ok(id, Json::object([("scriptId", Json::string(&script_id))]))
            }
            "Runtime.runScript" => {
                let Some(script_id) = request.params_field("scriptId").and_then(Json::as_str)
                else {
                    return Some(missing_param(id, method, "scriptId"));
                };
                let Some(expression) = self.compiled_scripts.get(script_id).cloned() else {
                    return Some(rpc_error(
                        id,
                        SERVER_ERROR,
                        "Runtime.runScript: unknown scriptId",
                    ));
                };
                match self.evaluate(&expression) {
                    Ok(value) => rpc_ok(id, Json::object([("result", cdp_remote(&value))])),
                    Err(text) => exception_reply(id, &text),
                }
            }
            "Runtime.getIsolateId" => {
                rpc_ok(id, Json::object([("id", Json::string("aux-isolate-1"))]))
            }
            "Runtime.getHeapUsage" => rpc_ok(
                id,
                Json::object([
                    (
                        "usedSize",
                        Json::number(&self.realm.heap_stats().live_cells),
                    ),
                    (
                        "totalSize",
                        Json::number(&self.realm.heap_stats().live_cells),
                    ),
                ]),
            ),
            "Runtime.runIfWaitingForDebugger" => {
                // This server never pauses a fresh target: `Target.attachedToTarget`
                // always reports `waitingForDebugger: false`, so there is nothing
                // to resume and Chrome's empty success reply is the honest one.
                rpc_ok(id, Json::object([]))
            }
            "Runtime.globalLexicalScopeNames"
            | "Runtime.discardConsoleEntries"
            | "Runtime.setCustomObjectFormatterEnabled"
            | "Runtime.terminateExecution" => self.unsupported_cdp(id, method),
            _ => return None,
        };
        Some(reply)
    }
}

pub(super) fn script_parsed_event(script_id: &str, url: &str) -> Json {
    Json::object([
        ("method", Json::string("Debugger.scriptParsed")),
        (
            "params",
            Json::object([
                ("scriptId", Json::string(script_id)),
                ("url", Json::string(url)),
                ("startLine", Json::number(&0)),
                ("startColumn", Json::number(&0)),
                ("endLine", Json::number(&0)),
                ("endColumn", Json::number(&0)),
                ("executionContextId", Json::number(&1)),
                ("hash", Json::string("")),
            ]),
        ),
    ])
}

fn exception_reply(id: Json, text: &str) -> Json {
    rpc_ok(
        id,
        Json::object([
            (
                "result",
                Json::object([
                    ("type", Json::string("object")),
                    ("subtype", Json::string("error")),
                    ("description", Json::string(text)),
                ]),
            ),
            (
                "exceptionDetails",
                Json::object([("text", Json::string(text))]),
            ),
        ]),
    )
}
