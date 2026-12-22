use super::{
    BTreeSet, BidiContextState, Json, Session, bidi_remote, frame_navigated_event, json,
    request_id, request_method,
};

impl Session {
    pub(super) fn bidi_message(&mut self, message: &str) -> Json {
        let request = match json::parse(message) {
            Ok(value) => value,
            Err(error) => return bidi_error(Json::Null, "invalid argument", &error.to_string()),
        };
        let id = request_id(&request);
        let Some(method) = request_method(&request) else {
            return bidi_error(id, "invalid argument", "method is missing");
        };
        match self.bidi_command(method, &request) {
            Ok(result) => bidi_ok(id, result),
            Err((error, message)) => bidi_error(id, error, message),
        }
    }

    #[allow(
        clippy::too_many_lines,
        clippy::match_same_arms,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    fn bidi_command(
        &mut self,
        method: &str,
        request: &Json,
    ) -> Result<Json, (&'static str, &'static str)> {
        let params = request.field("params");
        match method {
            "session.status" => Ok(Json::object([
                ("ready", Json::Bool(true)),
                ("message", Json::string("")),
            ])),
            "session.new" => Ok(Json::object([
                ("sessionId", Json::string("aux-bidi-session-1")),
                (
                    "capabilities",
                    Json::object([
                        ("acceptInsecureCerts", Json::Bool(false)),
                        ("browserName", Json::string("aux-engine")),
                        ("browserVersion", Json::string("0.1.0")),
                        ("platformName", Json::string(std::env::consts::OS)),
                        ("setWindowRect", Json::Bool(true)),
                        ("userAgent", Json::string("Aux Engine/0.1.0")),
                        ("proxy", Json::object([])),
                    ]),
                ),
            ])),
            "session.end" => Ok(Json::object([])),
            "session.subscribe" => {
                let events = params
                    .and_then(|params| params.field("events"))
                    .and_then(json_string_array)
                    .filter(|events| !events.is_empty())
                    .ok_or((
                        "invalid argument",
                        "params.events must be a non-empty array",
                    ))?;
                self.next_bidi_id = self.next_bidi_id.saturating_add(1);
                let subscription = format!("sub-{}", self.next_bidi_id);
                let set: BTreeSet<String> = events.into_iter().collect();
                for event in &set {
                    self.bidi_subscriptions.insert(event.clone());
                }
                self.bidi_subscription_ids.insert(subscription.clone(), set);
                Ok(Json::object([(
                    "subscription",
                    Json::string(&subscription),
                )]))
            }
            "session.unsubscribe" => {
                let ids = params
                    .and_then(|params| params.field("subscriptions"))
                    .and_then(json_string_array);
                if let Some(ids) = ids {
                    for id in ids {
                        self.bidi_subscription_ids.remove(&id);
                    }
                } else if let Some(events) = params
                    .and_then(|params| params.field("events"))
                    .and_then(json_string_array)
                {
                    for event in &events {
                        self.bidi_subscriptions.remove(event);
                        for set in self.bidi_subscription_ids.values_mut() {
                            set.remove(event);
                        }
                    }
                } else {
                    return Err((
                        "invalid argument",
                        "session.unsubscribe requires subscriptions or events",
                    ));
                }
                self.bidi_subscriptions = self
                    .bidi_subscription_ids
                    .values()
                    .flat_map(|set| set.iter().cloned())
                    .collect();
                Ok(Json::object([]))
            }
            "browsingContext.getTree" => {
                let root = params
                    .and_then(|params| params.field("root"))
                    .and_then(Json::as_str);
                if let Some(root) = root
                    && !self.bidi_contexts.iter().any(|context| context.id == root)
                {
                    return Err(("no such frame", "unknown browsing context"));
                }
                let max_depth = params
                    .and_then(|params| params.field("maxDepth"))
                    .and_then(Json::as_f64)
                    .map(|value| value.max(0.0) as usize);
                let roots: Vec<&BidiContextState> = match root {
                    Some(root) => self
                        .bidi_contexts
                        .iter()
                        .filter(|context| context.id == root)
                        .collect(),
                    None => self
                        .bidi_contexts
                        .iter()
                        .filter(|context| context.parent.is_none())
                        .collect(),
                };
                let contexts = roots
                    .into_iter()
                    .map(|context| self.bidi_context_tree(context, max_depth, 0))
                    .collect();
                Ok(Json::object([("contexts", Json::Array(contexts))]))
            }
            "browsingContext.create" => {
                let kind = params
                    .and_then(|params| params.field("type"))
                    .and_then(Json::as_str)
                    .unwrap_or("tab");
                if !matches!(kind, "tab" | "window") {
                    return Err(("invalid argument", "params.type must be tab or window"));
                }
                self.next_bidi_id = self.next_bidi_id.saturating_add(1);
                let id = format!("aux-context-{}", self.next_bidi_id + 1);
                self.bidi_contexts.push(BidiContextState {
                    id: id.clone(),
                    url: "about:blank".to_owned(),
                    parent: None,
                    children: Vec::new(),
                    width: 800.0,
                    height: 600.0,
                });
                let context = self
                    .bidi_context_info(&id)
                    .unwrap_or_else(|| Json::Object(Vec::new()));
                self.push_bidi_event(
                    "browsingContext.contextCreated",
                    Json::object([("context", context)]),
                );
                Ok(Json::object([("context", Json::string(&id))]))
            }
            "browsingContext.close" => {
                let context = bidi_required_context(params)?;
                if !self.bidi_contexts.iter().any(|entry| entry.id == context) {
                    return Err(("no such frame", "unknown browsing context"));
                }
                self.bidi_contexts.retain(|entry| entry.id != context);
                for entry in &mut self.bidi_contexts {
                    entry.children.retain(|child| child != context);
                }
                self.push_bidi_event(
                    "browsingContext.contextDestroyed",
                    Json::object([
                        ("context", Json::string(context)),
                        ("url", Json::string("about:blank")),
                    ]),
                );
                Ok(Json::object([]))
            }
            "browsingContext.navigate" => {
                let context = bidi_required_context(params)?;
                let url = params
                    .and_then(|params| params.field("url"))
                    .and_then(Json::as_str)
                    .filter(|url| !url.is_empty())
                    .ok_or(("invalid argument", "params.url must be a non-empty string"))?;
                let wait = params
                    .and_then(|params| params.field("wait"))
                    .and_then(Json::as_str)
                    .unwrap_or("none");
                if !matches!(wait, "none" | "interactive" | "complete") {
                    return Err((
                        "invalid argument",
                        "params.wait must be none, interactive, or complete",
                    ));
                }
                let context_index = self
                    .bidi_contexts
                    .iter()
                    .position(|entry| entry.id == context)
                    .ok_or(("no such frame", "unknown browsing context"))?;
                self.bidi_navigation = self.bidi_navigation.saturating_add(1);
                let navigation = format!("nav-{}", self.bidi_navigation);
                url.clone_into(&mut self.bidi_contexts[context_index].url);
                url.clone_into(&mut self.current_url);
                self.bidi_history.truncate(self.bidi_history_index + 1);
                self.bidi_history.push(url.to_owned());
                self.bidi_history_index = self.bidi_history.len().saturating_sub(1);
                self.push_bidi_event(
                    "browsingContext.navigationStarted",
                    Json::object([
                        ("context", Json::string(context)),
                        ("navigation", Json::string(&navigation)),
                        ("url", Json::string(url)),
                        ("timestamp", Json::number(&0)),
                    ]),
                );
                if wait != "none" {
                    self.push_bidi_event(
                        "browsingContext.domContentLoaded",
                        Json::object([
                            ("context", Json::string(context)),
                            ("navigation", Json::string(&navigation)),
                            ("url", Json::string(url)),
                            ("timestamp", Json::number(&0)),
                        ]),
                    );
                }
                if wait == "complete" {
                    self.push_bidi_event(
                        "browsingContext.load",
                        Json::object([
                            ("context", Json::string(context)),
                            ("navigation", Json::string(&navigation)),
                            ("url", Json::string(url)),
                            ("timestamp", Json::number(&0)),
                        ]),
                    );
                }
                if self.page_enabled {
                    let loader_id = format!("aux-loader-{}", self.cdp_navigation.max(1));
                    self.push_event(frame_navigated_event(
                        &self.current_url,
                        "aux-frame-1",
                        &loader_id,
                    ));
                }
                Ok(Json::object([
                    ("navigation", Json::string(&navigation)),
                    ("url", Json::string(url)),
                ]))
            }
            "browsingContext.reload" => {
                let context = bidi_required_context(params)?;
                let index = self
                    .bidi_contexts
                    .iter()
                    .position(|entry| entry.id == context)
                    .ok_or(("no such frame", "unknown browsing context"))?;
                let url = self.bidi_contexts[index].url.clone();
                self.bidi_navigation = self.bidi_navigation.saturating_add(1);
                let navigation = format!("nav-{}", self.bidi_navigation);
                self.push_bidi_event(
                    "browsingContext.navigationStarted",
                    Json::object([
                        ("context", Json::string(context)),
                        ("navigation", Json::string(&navigation)),
                        ("url", Json::string(&url)),
                        ("timestamp", Json::number(&0)),
                    ]),
                );
                Ok(Json::object([
                    ("navigation", Json::string(&navigation)),
                    ("url", Json::string(&url)),
                ]))
            }
            "browsingContext.back" | "browsingContext.forward" => {
                let context = bidi_required_context(params)?;
                if !self.bidi_contexts.iter().any(|entry| entry.id == context) {
                    return Err(("no such frame", "unknown browsing context"));
                }
                let go_back = method == "browsingContext.back";
                if go_back {
                    if self.bidi_history_index > 0 {
                        self.bidi_history_index -= 1;
                    }
                } else if self.bidi_history_index + 1 < self.bidi_history.len() {
                    self.bidi_history_index += 1;
                }
                let url = self
                    .bidi_history
                    .get(self.bidi_history_index)
                    .cloned()
                    .unwrap_or_else(|| "about:blank".to_owned());
                if let Some(entry) = self
                    .bidi_contexts
                    .iter_mut()
                    .find(|entry| entry.id == context)
                {
                    entry.url.clone_from(&url);
                }
                self.current_url.clone_from(&url);
                self.bidi_navigation = self.bidi_navigation.saturating_add(1);
                let navigation = format!("nav-{}", self.bidi_navigation);
                Ok(Json::object([
                    ("navigation", Json::string(&navigation)),
                    ("url", Json::string(&url)),
                ]))
            }
            "browsingContext.setViewport" => {
                let context = bidi_required_context(params)?;
                let viewport = params
                    .and_then(|params| params.field("viewport"))
                    .ok_or(("invalid argument", "params.viewport is required"))?;
                let width = viewport
                    .field("width")
                    .and_then(Json::as_f64)
                    .filter(|width| *width > 0.0)
                    .ok_or(("invalid argument", "viewport.width must be positive"))?;
                let height = viewport
                    .field("height")
                    .and_then(Json::as_f64)
                    .filter(|height| *height > 0.0)
                    .ok_or(("invalid argument", "viewport.height must be positive"))?;
                let entry = self
                    .bidi_contexts
                    .iter_mut()
                    .find(|entry| entry.id == context)
                    .ok_or(("no such frame", "unknown browsing context"))?;
                entry.width = width;
                entry.height = height;
                Ok(Json::object([]))
            }
            "browsingContext.captureScreenshot"
            | "browsingContext.setBypassCSP"
            | "browsingContext.handleUserPrompt" => {
                Err(("unsupported operation", "command is not implemented"))
            }
            "script.evaluate" => {
                let expression = bidi_expression(params)
                    .ok_or(("invalid argument", "params.expression is required"))?;
                if let Some(target) = params.and_then(|params| params.field("target"))
                    && let Some(context) = target.field("context").and_then(Json::as_str)
                    && !self.bidi_contexts.iter().any(|entry| entry.id == context)
                {
                    return Err(("no such frame", "unknown browsing context"));
                }
                match self.evaluate(&expression) {
                    Ok(value) => Ok(bidi_remote(&value)),
                    Err(text) => Ok(Json::object([
                        ("type", Json::string("exception")),
                        (
                            "exceptionDetails",
                            Json::object([("text", Json::string(&text))]),
                        ),
                    ])),
                }
            }
            "script.callFunction" => {
                let declaration = params
                    .and_then(|params| params.field("functionDeclaration"))
                    .and_then(Json::as_str)
                    .ok_or(("invalid argument", "params.functionDeclaration is required"))?;
                let arguments = params
                    .and_then(|params| params.field("arguments"))
                    .and_then(|arguments| match arguments {
                        Json::Array(items) => Some(items.clone()),
                        _ => None,
                    })
                    .unwrap_or_default();
                let mut rendered = Vec::new();
                for argument in &arguments {
                    rendered.push(bidi_argument_literal(argument).ok_or((
                        "invalid argument",
                        "unsupported script.callFunction argument",
                    ))?);
                }
                let source = format!("({declaration})({})", rendered.join(","));
                match self.evaluate(&source) {
                    Ok(value) => Ok(bidi_remote(&value)),
                    Err(text) => Ok(Json::object([
                        ("type", Json::string("exception")),
                        (
                            "exceptionDetails",
                            Json::object([("text", Json::string(&text))]),
                        ),
                    ])),
                }
            }
            "script.getRealms" => Ok(Json::object([(
                "realms",
                Json::Array(vec![Json::object([
                    ("realm", Json::string("aux-realm-1")),
                    ("origin", Json::string("null")),
                    ("type", Json::string("window")),
                    ("context", Json::string(&self.bidi_current_context)),
                ])]),
            )])),
            "script.disown"
            | "script.removePreloadScript"
            | "script.getPreloadScripts"
            | "input.performActions"
            | "input.releaseActions"
            | "input.setFiles"
            | "network.addIntercept"
            | "network.removeIntercept"
            | "network.continueRequest"
            | "network.continueResponse"
            | "network.failRequest"
            | "network.provideResponse"
            | "network.setCacheBehavior"
            | "storage.getCookies"
            | "storage.setCookie"
            | "storage.deleteCookies"
            | "browser.close" => Err(("unsupported operation", "command is not implemented")),
            _ => Err(("unknown command", "method not found")),
        }
    }

    fn bidi_context_info(&self, id: &str) -> Option<Json> {
        let context = self.bidi_contexts.iter().find(|entry| entry.id == id)?;
        let mut fields = vec![
            ("context".to_owned(), Json::string(&context.id)),
            ("url".to_owned(), Json::string(&context.url)),
            ("children".to_owned(), Json::Array(Vec::new())),
            ("clientWindow".to_owned(), Json::string("aux-window-1")),
            ("originalOpener".to_owned(), Json::Null),
            ("userPromptHandler".to_owned(), Json::object([])),
        ];
        if let Some(parent) = &context.parent {
            fields.push(("parent".to_owned(), Json::string(parent)));
        }
        Some(Json::Object(fields))
    }

    fn bidi_context_tree(
        &self,
        context: &BidiContextState,
        max_depth: Option<usize>,
        depth: usize,
    ) -> Json {
        let children = if max_depth.is_some_and(|limit| depth >= limit) {
            Vec::new()
        } else {
            context
                .children
                .iter()
                .filter_map(|child| self.bidi_contexts.iter().find(|entry| &entry.id == child))
                .map(|child| self.bidi_context_tree(child, max_depth, depth + 1))
                .collect()
        };
        let mut fields = vec![
            ("context".to_owned(), Json::string(&context.id)),
            ("url".to_owned(), Json::string(&context.url)),
            ("children".to_owned(), Json::Array(children)),
            ("clientWindow".to_owned(), Json::string("aux-window-1")),
            ("originalOpener".to_owned(), Json::Null),
            ("userPromptHandler".to_owned(), Json::object([])),
        ];
        if let Some(parent) = &context.parent {
            fields.push(("parent".to_owned(), Json::string(parent)));
        }
        Json::Object(fields)
    }
}

pub(super) fn json_string_array(value: &Json) -> Option<Vec<String>> {
    match value {
        Json::Array(items) => items
            .iter()
            .map(|item| item.as_str().map(str::to_owned))
            .collect(),
        _ => None,
    }
}

pub(super) fn bidi_required_context(
    params: Option<&Json>,
) -> Result<&str, (&'static str, &'static str)> {
    params
        .and_then(|params| params.field("context"))
        .and_then(Json::as_str)
        .filter(|context| !context.is_empty())
        .ok_or(("invalid argument", "params.context is required"))
}

pub(super) fn bidi_expression(params: Option<&Json>) -> Option<String> {
    let expression = params?.field("expression")?;
    match expression {
        Json::String(value) => Some(value.clone()),
        Json::Object(_) => {
            let kind = expression.field("type")?.as_str()?;
            match kind {
                "string" => expression
                    .field("value")
                    .and_then(Json::as_str)
                    .map(str::to_owned),
                "undefined" => Some("undefined".to_owned()),
                "number" => expression
                    .field("value")
                    .and_then(Json::as_f64)
                    .map(|value| value.to_string()),
                _ => None,
            }
        }
        _ => None,
    }
}

pub(super) fn bidi_argument_literal(argument: &Json) -> Option<String> {
    let kind = argument.field("type")?.as_str()?;
    match kind {
        "string" => {
            let value = argument.field("value")?.as_str()?;
            Some(json::stringify(&Json::String(value.to_owned())))
        }
        "number" => {
            let value = argument.field("value")?;
            match value {
                Json::Number(token) => Some(token.clone()),
                _ => None,
            }
        }
        "boolean" => {
            let value = argument.field("value")?.as_bool()?;
            Some(if value { "true" } else { "false" }.to_owned())
        }
        "null" => Some("null".to_owned()),
        "undefined" => Some("undefined".to_owned()),
        _ => None,
    }
}

pub(super) fn bidi_ok(id: Json, result: Json) -> Json {
    Json::object([
        ("id", id),
        ("type", Json::string("success")),
        ("result", result),
    ])
}

pub(super) fn bidi_error(id: Json, error: &str, message: &str) -> Json {
    Json::object([
        ("id", id),
        ("type", Json::string("error")),
        ("error", Json::string(error)),
        ("message", Json::string(message)),
    ])
}
