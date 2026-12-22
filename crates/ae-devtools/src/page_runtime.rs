use super::{
    EvalOutcome, INVALID_PARAMS, Json, ScriptValue, Session, json, missing_param, rpc_error, rpc_ok,
};

impl Session {
    pub(super) fn evaluate(&mut self, expression: &str) -> Result<ScriptValue, String> {
        ae_base::phase_trace::record_script_tier(self.script_tier.label());
        match ae_jit::eval_script(&mut self.realm, expression, self.script_tier) {
            Ok(outcome) => Ok(script_value(&outcome)),
            Err(error) => Err(error.to_string()),
        }
    }

    /// Evaluates `expression` in the live realm and returns the same value
    /// string `Runtime.evaluate` reports, without constructing or parsing CDP
    /// JSON for the round trip.
    ///
    /// Spec: CDP `Runtime.evaluate` (`result.value`/`description`).
    ///
    /// # Errors
    /// Returns the interpreter error text when evaluation throws or is rejected.
    pub fn evaluate_value(&mut self, expression: &str) -> Result<String, String> {
        ae_base::phase_trace::record_script_tier(self.script_tier.label());
        ae_jit::eval_script(&mut self.realm, expression, self.script_tier)
            .map(|outcome| outcome.value)
            .map_err(|error| error.to_string())
    }

    pub(super) fn cdp_page_navigate(&mut self, request: &Json, id: Json) -> Json {
        let Some(url) = request
            .params_field("url")
            .and_then(Json::as_str)
            .filter(|url| !url.is_empty())
        else {
            return missing_param(id, "Page.navigate", "url");
        };
        self.cdp_navigation = self.cdp_navigation.saturating_add(1);
        let loader_id = format!("aux-loader-{}", self.cdp_navigation);
        let frame_id = request
            .params_field("frameId")
            .and_then(Json::as_str)
            .unwrap_or("aux-frame-1")
            .to_owned();
        url.clone_into(&mut self.current_url);
        if let Some(context) = self
            .bidi_contexts
            .iter_mut()
            .find(|context| context.id == self.bidi_current_context)
        {
            url.clone_into(&mut context.url);
        }
        self.bidi_history.truncate(self.bidi_history_index + 1);
        self.bidi_history.push(url.to_owned());
        self.bidi_history_index = self.bidi_history.len().saturating_sub(1);
        self.push_event(Json::object([
            ("method", Json::string("Page.frameStartedLoading")),
            (
                "params",
                Json::object([("frameId", Json::string(&frame_id))]),
            ),
        ]));
        self.push_event(frame_navigated_event(url, &frame_id, &loader_id));
        for name in ["DOMContentLoaded", "load"] {
            self.push_event(Json::object([
                ("method", Json::string("Page.lifecycleEvent")),
                (
                    "params",
                    Json::object([
                        ("frameId", Json::string(&frame_id)),
                        ("loaderId", Json::string(&loader_id)),
                        ("name", Json::string(name)),
                        ("timestamp", Json::number(&0)),
                    ]),
                ),
            ]));
        }
        self.push_event(Json::object([
            ("method", Json::string("Page.domContentEventFired")),
            ("params", Json::object([("timestamp", Json::number(&0))])),
        ]));
        self.push_event(Json::object([
            ("method", Json::string("Page.loadEventFired")),
            ("params", Json::object([("timestamp", Json::number(&0))])),
        ]));
        if self.network_enabled.get() {
            self.push_event(Json::object([
                ("method", Json::string("Network.requestWillBeSent")),
                (
                    "params",
                    Json::object([
                        ("requestId", Json::string(&loader_id)),
                        ("loaderId", Json::string(&loader_id)),
                        ("documentURL", Json::string(url)),
                        (
                            "request",
                            Json::object([
                                ("url", Json::string(url)),
                                ("method", Json::string("GET")),
                                ("headers", Json::object([])),
                            ]),
                        ),
                        ("type", Json::string("Document")),
                        ("frameId", Json::string(&frame_id)),
                    ]),
                ),
            ]));
        }
        rpc_ok(
            id,
            Json::object([
                ("frameId", Json::string(&frame_id)),
                ("loaderId", Json::string(&loader_id)),
                ("isDownload", Json::Bool(false)),
            ]),
        )
    }

    pub(super) fn cdp_page_reload(&mut self, id: Json) -> Json {
        self.cdp_navigation = self.cdp_navigation.saturating_add(1);
        let loader_id = format!("aux-loader-{}", self.cdp_navigation);
        let url = self.current_url.clone();
        self.push_event(frame_navigated_event(&url, "aux-frame-1", &loader_id));
        rpc_ok(
            id,
            Json::object([
                ("frameId", Json::string("aux-frame-1")),
                ("loaderId", Json::string(&loader_id)),
            ]),
        )
    }

    pub(super) fn window_for_target() -> Json {
        Json::object([
            ("windowId", Json::number(&1)),
            ("bounds", window_bounds_json()),
        ])
    }

    pub(super) fn window_bounds() -> Json {
        Json::object([("bounds", window_bounds_json())])
    }

    pub(super) fn navigation_history(&self) -> Json {
        let entries = self
            .bidi_history
            .iter()
            .enumerate()
            .map(|(index, url)| {
                Json::object([
                    ("id", Json::number(&index)),
                    ("url", Json::string(url)),
                    ("userTypedURL", Json::string(url)),
                    ("title", Json::string("")),
                    ("transitionType", Json::string("typed")),
                ])
            })
            .collect();
        Json::object([
            ("currentIndex", Json::number(&self.bidi_history_index)),
            ("entries", Json::Array(entries)),
        ])
    }

    pub(super) fn cdp_call_function_on(&mut self, request: &Json, id: Json) -> Json {
        let Some(declaration) = request
            .params_field("functionDeclaration")
            .and_then(Json::as_str)
        else {
            return missing_param(id, "Runtime.callFunctionOn", "functionDeclaration");
        };
        let arguments = match request.params_field("arguments") {
            Some(Json::Array(items)) => items.clone(),
            Some(_) => {
                return rpc_error(
                    id,
                    INVALID_PARAMS,
                    "Runtime.callFunctionOn params.arguments must be an array",
                );
            }
            None => Vec::new(),
        };
        let mut literals = Vec::new();
        for argument in &arguments {
            let literal = if let Some(value) = argument.field("value") {
                json_to_js_literal(value)
            } else {
                argument
                    .field("unserializableValue")
                    .and_then(Json::as_str)
                    .map(str::to_owned)
            };
            let Some(literal) = literal else {
                return rpc_error(
                    id,
                    INVALID_PARAMS,
                    "Runtime.callFunctionOn argument must carry value or unserializableValue",
                );
            };
            literals.push(literal);
        }
        let source = format!("({declaration})({})", literals.join(","));
        match self.evaluate(&source) {
            Ok(value) => rpc_ok(id, Json::object([("result", cdp_remote(&value))])),
            Err(text) => rpc_ok(
                id,
                Json::object([
                    (
                        "result",
                        Json::object([
                            ("type", Json::string("object")),
                            ("subtype", Json::string("error")),
                            ("description", Json::string(&text)),
                        ]),
                    ),
                    (
                        "exceptionDetails",
                        Json::object([("text", Json::string(&text))]),
                    ),
                ]),
            ),
        }
    }
}

pub(super) fn script_value(outcome: &EvalOutcome) -> ScriptValue {
    match outcome.type_of.as_str() {
        "number" => number_value(&outcome.value),
        "string" => ScriptValue {
            type_name: "string".to_owned(),
            value: Some(Json::String(outcome.value.clone())),
            description: outcome.value.clone(),
            unserializable: None,
        },
        "boolean" => ScriptValue {
            type_name: "boolean".to_owned(),
            value: Some(Json::Bool(outcome.value == "true")),
            description: outcome.value.clone(),
            unserializable: None,
        },
        "undefined" => ScriptValue {
            type_name: "undefined".to_owned(),
            value: None,
            description: "undefined".to_owned(),
            unserializable: None,
        },
        "object" if outcome.value == "null" => ScriptValue {
            type_name: "null".to_owned(),
            value: Some(Json::Null),
            description: "null".to_owned(),
            unserializable: None,
        },
        "function" => described("function", &outcome.value),
        other => described(other, &outcome.value),
    }
}

pub(super) fn number_value(display: &str) -> ScriptValue {
    if json::parse(display).is_ok_and(|value| matches!(value, Json::Number(_))) {
        return ScriptValue {
            type_name: "number".to_owned(),
            value: Some(Json::Number(display.to_owned())),
            description: display.to_owned(),
            unserializable: None,
        };
    }
    ScriptValue {
        type_name: "number".to_owned(),
        value: None,
        description: display.to_owned(),
        unserializable: Some(display.to_owned()),
    }
}

pub(super) fn described(type_name: &str, description: &str) -> ScriptValue {
    ScriptValue {
        type_name: type_name.to_owned(),
        value: None,
        description: description.to_owned(),
        unserializable: None,
    }
}

pub(super) fn cdp_remote(value: &ScriptValue) -> Json {
    let mut fields = Vec::new();
    if value.type_name == "null" {
        fields.push(("type".to_owned(), Json::string("object")));
        fields.push(("subtype".to_owned(), Json::string("null")));
    } else {
        fields.push(("type".to_owned(), Json::String(value.type_name.clone())));
    }
    if let Some(inner) = &value.value {
        fields.push(("value".to_owned(), inner.clone()));
    }
    if let Some(token) = &value.unserializable {
        fields.push((
            "unserializableValue".to_owned(),
            Json::String(token.clone()),
        ));
    }
    fields.push((
        "description".to_owned(),
        Json::String(value.description.clone()),
    ));
    Json::Object(fields)
}

pub(super) fn bidi_remote(value: &ScriptValue) -> Json {
    let mut fields = vec![("type".to_owned(), Json::String(value.type_name.clone()))];
    if value.type_name != "null"
        && let Some(inner) = &value.value
    {
        fields.push(("value".to_owned(), inner.clone()));
    }
    if let Some(token) = &value.unserializable {
        fields.push(("value".to_owned(), Json::String(token.clone())));
    }
    Json::Object(fields)
}

pub(super) fn browser_version() -> Json {
    Json::object([
        ("protocolVersion", Json::string("1.3")),
        ("product", Json::string("Aux Engine/0.1.0")),
        ("revision", Json::string("0.1.0")),
        ("userAgent", Json::string("Aux Engine/0.1.0")),
        ("jsVersion", Json::string("ae-js-vm")),
    ])
}

pub(super) fn window_bounds_json() -> Json {
    Json::object([
        ("left", Json::number(&0)),
        ("top", Json::number(&0)),
        ("width", Json::number(&800)),
        ("height", Json::number(&600)),
        ("windowState", Json::string("normal")),
    ])
}

pub(super) fn frame_tree(url: &str, loader_id: &str) -> Json {
    let frame = Json::object([
        ("id", Json::string("aux-frame-1")),
        ("loaderId", Json::string(loader_id)),
        ("url", Json::string(url)),
        ("domainAndRegistry", Json::string("")),
        ("securityOrigin", Json::string(&url_origin(url))),
        ("mimeType", Json::string("text/html")),
        ("secureContext", Json::Bool(is_secure_context(url))),
        ("isInMainFrame", Json::Bool(true)),
    ]);
    Json::object([("frame", frame), ("childFrames", Json::Array(Vec::new()))])
}

pub(super) fn layout_metrics() -> Json {
    let viewport = Json::object([
        ("pageX", Json::number(&0)),
        ("pageY", Json::number(&0)),
        ("clientWidth", Json::number(&800)),
        ("clientHeight", Json::number(&600)),
    ]);
    let visual = Json::object([
        ("offsetX", Json::number(&0)),
        ("offsetY", Json::number(&0)),
        ("pageX", Json::number(&0)),
        ("pageY", Json::number(&0)),
        ("clientWidth", Json::number(&800)),
        ("clientHeight", Json::number(&600)),
        ("scale", Json::number(&1)),
        ("zoom", Json::number(&1)),
    ]);
    let content = Json::object([
        ("x", Json::number(&0)),
        ("y", Json::number(&0)),
        ("width", Json::number(&800)),
        ("height", Json::number(&600)),
    ]);
    Json::object([
        ("layoutViewport", viewport.clone()),
        ("visualViewport", visual.clone()),
        ("contentSize", content.clone()),
        ("cssLayoutViewport", viewport),
        ("cssVisualViewport", visual),
        ("cssContentSize", content),
    ])
}

pub(super) fn page_target_info(url: &str, attached: bool) -> Json {
    Json::object([
        ("targetId", Json::string("aux-target-1")),
        ("type", Json::string("page")),
        ("title", Json::string("")),
        ("url", Json::string(url)),
        ("attached", Json::Bool(attached)),
        ("canAccessOpener", Json::Bool(false)),
        ("browserContextId", Json::string("aux-browser-context-1")),
    ])
}

pub(super) fn target_created_event(url: &str) -> Json {
    Json::object([
        ("method", Json::string("Target.targetCreated")),
        (
            "params",
            Json::object([("targetInfo", page_target_info(url, false))]),
        ),
    ])
}

pub(super) fn target_attached_event(session_id: &str, url: &str, attached: bool) -> Json {
    Json::object([
        ("method", Json::string("Target.attachedToTarget")),
        (
            "params",
            Json::object([
                ("sessionId", Json::string(session_id)),
                ("targetInfo", page_target_info(url, attached)),
                ("waitingForDebugger", Json::Bool(false)),
            ]),
        ),
    ])
}

pub(super) fn execution_context_created_event(url: &str) -> Json {
    Json::object([
        ("method", Json::string("Runtime.executionContextCreated")),
        (
            "params",
            Json::object([(
                "context",
                Json::object([
                    ("id", Json::number(&1)),
                    ("origin", Json::string(url)),
                    ("name", Json::string("")),
                    ("uniqueId", Json::string("aux-context-unique-1")),
                    (
                        "auxData",
                        Json::object([
                            ("isDefault", Json::Bool(true)),
                            ("type", Json::string("default")),
                            ("frameId", Json::string("aux-frame-1")),
                        ]),
                    ),
                ]),
            )]),
        ),
    ])
}

pub(super) fn json_to_js_literal(value: &Json) -> Option<String> {
    match value {
        Json::Null => Some("null".to_owned()),
        Json::Bool(true) => Some("true".to_owned()),
        Json::Bool(false) => Some("false".to_owned()),
        Json::Number(token) => Some(token.clone()),
        Json::String(text) => Some(json::stringify(&Json::String(text.clone()))),
        Json::Array(items) => {
            let mut rendered = Vec::new();
            for item in items {
                rendered.push(json_to_js_literal(item)?);
            }
            Some(format!("[{}]", rendered.join(",")))
        }
        Json::Object(fields) => {
            let mut rendered = Vec::new();
            for (key, item) in fields {
                let key_literal = json::stringify(&Json::String(key.clone()));
                rendered.push(format!("{key_literal}:{}", json_to_js_literal(item)?));
            }
            Some(format!("{{{}}}", rendered.join(",")))
        }
    }
}

pub(super) fn frame_navigated_event(url: &str, frame_id: &str, loader_id: &str) -> Json {
    Json::object([
        ("method", Json::string("Page.frameNavigated")),
        (
            "params",
            Json::object([(
                "frame",
                Json::object([
                    ("id", Json::string(frame_id)),
                    ("loaderId", Json::string(loader_id)),
                    ("url", Json::string(url)),
                    ("domainAndRegistry", Json::string("")),
                    ("securityOrigin", Json::string(&url_origin(url))),
                    ("mimeType", Json::string("text/html")),
                    ("secureContext", Json::Bool(is_secure_context(url))),
                    ("isInMainFrame", Json::Bool(true)),
                ]),
            )]),
        ),
    ])
}

fn url_origin(url: &str) -> String {
    if let Some((scheme, rest)) = url.split_once("://")
        && matches!(scheme, "http" | "https" | "ws" | "wss")
    {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        return format!("{scheme}://{authority}");
    }
    "null".to_owned()
}

fn is_secure_context(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.starts_with("https://")
        || lower.starts_with("http://127.0.0.1")
        || lower.starts_with("http://localhost")
        || lower.starts_with("http://[::1]")
        || lower.starts_with("file://")
}
