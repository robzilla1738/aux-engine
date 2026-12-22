use crate::{
    INVALID_PARAMS, Json, SERVER_ERROR, Session, cdp_remote, execution_context_created_event,
    expression, missing_param, rpc_error, rpc_ok,
};

impl Session {
    pub(super) fn dispatch_runtime(
        &mut self,
        method: &str,
        request: &Json,
        id: Json,
    ) -> Option<Json> {
        let reply = match method {
            "Runtime.evaluate" => self.cdp_evaluate(request, id),
            "Runtime.enable" => {
                self.runtime_enabled = true;
                self.push_event(execution_context_created_event(&self.current_url));
                rpc_ok(id, Json::object([]))
            }
            "Runtime.disable" => {
                self.runtime_enabled = false;
                rpc_ok(id, Json::object([]))
            }
            "Runtime.callFunctionOn" => self.cdp_call_function_on(request, id),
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
            "Runtime.getProperties"
            | "Runtime.globalLexicalScopeNames"
            | "Runtime.releaseObject"
            | "Runtime.releaseObjectGroup"
            | "Runtime.discardConsoleEntries"
            | "Runtime.setCustomObjectFormatterEnabled"
            | "Runtime.runIfWaitingForDebugger"
            | "Runtime.terminateExecution"
            | "Runtime.addBinding"
            | "Runtime.removeBinding" => self.unsupported_cdp(id, method),
            _ => return None,
        };
        Some(reply)
    }

    fn cdp_evaluate(&mut self, request: &Json, id: Json) -> Json {
        let Some(expression) = expression(request) else {
            return rpc_error(
                id,
                INVALID_PARAMS,
                "Runtime.evaluate requires params.expression",
            );
        };
        match self.evaluate(expression) {
            Ok(value) => rpc_ok(id, Json::object([("result", cdp_remote(&value))])),
            Err(text) => exception_reply(id, &text),
        }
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
