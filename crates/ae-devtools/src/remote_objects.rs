//! Remote object handles, execution-context bookkeeping, and isolated-world
//! registration for the CDP `Runtime`, `Page`, and `DOM` domains.
//!
//! A handle (`objectId`) pins a live JavaScript value in a registry that the
//! session keeps inside the page realm, under one hidden non-enumerable
//! global property whose name carries a per-session random marker. Protocol
//! clients (Playwright, Puppeteer) drive pages through such handles. The
//! registry lives in the page's own realm, so a page that enumerates its
//! global's own property names while a debugging client is attached can
//! notice the hidden key; Chrome keeps its mirror on the C++ side instead.
//! Worlds registered through `Page.createIsolatedWorld` share this one realm
//! for now: their execution contexts are tracked and announced separately,
//! but global-scope isolation between them is not yet enforced, which this
//! comment states openly rather than hiding.
//!
//! Spec: CDP 1.3 `Runtime.RemoteObject`, `Runtime.evaluate`,
//! `Runtime.callFunctionOn`, `Runtime.getProperties`,
//! `Page.createIsolatedWorld`, `DOM.getContentQuads`.

use crate::{INVALID_PARAMS, Json, SERVER_ERROR, Session, json, missing_param, rpc_error, rpc_ok};

/// One announced execution context: the default world or a registered
/// isolated world. All share the session's single realm today.
#[derive(Debug, Clone)]
pub(crate) struct WorldContext {
    pub(crate) id: u32,
    /// Empty for the default world.
    pub(crate) name: String,
    pub(crate) is_default: bool,
}

/// Parsed outcome of one wrapped remote evaluation.
enum RemoteOutcome {
    /// Plain value (`type`, optional `value`, optional `unserializableValue`).
    Value(Json),
    /// Deep-serialized JSON for `returnByValue` (`None` means `undefined`).
    ByValue(Option<Json>),
    /// New handle descriptor.
    Handle(Json),
    /// The script threw; fields for `exceptionDetails`.
    Threw { text: String, class_name: String },
    /// The value was a promise that has not settled in this synchronous turn.
    Pending,
}

impl Session {
    /// Hidden global property name holding this session's handle registry.
    fn registry_key(&self) -> String {
        format!("__aux_devtools_cdp_{}__", self.cdp_marker)
    }

    /// String prefix that distinguishes wrapper replies from page strings.
    fn marker(&self) -> String {
        format!("@@aux:{}@@", self.cdp_marker)
    }

    /// Installs the in-realm registry and serialization helpers if this
    /// realm's global does not carry them yet (idempotent; reruns after each
    /// navigation replaces the global).
    fn ensure_remote_prelude(&mut self) -> Result<(), String> {
        let key = self.registry_key();
        let mark = self.marker();
        let prelude = format!(
            r#"(function() {{
  "use strict";
  if (globalThis["{key}"]) return "ready";
  var s = {{ reg: new Map(), next: 1, groups: {{}}, pending: null,
             backendIds: new Map(), backendNodes: new Map(), nextBackend: 1,
             bindingQueue: [] }};
  s.mark = "{mark}";
  s.describe = function(v) {{
    var subtype;
    try {{
      if (v === null) subtype = "null";
      else if (Array.isArray(v)) subtype = "array";
      else if (typeof Node !== "undefined" && v instanceof Node) subtype = "node";
      else if (v instanceof Error) subtype = "error";
      else if (v instanceof Promise) subtype = "promise";
      else if (v instanceof RegExp) subtype = "regexp";
      else if (v instanceof Date) subtype = "date";
      else if (v instanceof Map) subtype = "map";
      else if (v instanceof Set) subtype = "set";
    }} catch (e) {{}}
    var cls = "Object";
    try {{
      if (typeof v === "function") cls = "Function";
      else if (v && v.constructor && v.constructor.name) cls = v.constructor.name;
    }} catch (e) {{}}
    var desc = cls;
    try {{
      if (typeof v === "function") desc = String(v).slice(0, 140);
      else if (subtype === "node" && v.nodeName) desc = String(v.nodeName).toLowerCase();
      else if (subtype === "array") desc = "Array(" + v.length + ")";
      else if (subtype === "error") desc = String(v.stack || v);
    }} catch (e) {{}}
    return {{ subtype: subtype, className: cls, description: desc }};
  }};
  s.finish = function(v, byValue, group) {{
    if (byValue) {{
      if (v === undefined) return s.mark + JSON.stringify({{ kind: "json" }});
      var j;
      try {{ j = JSON.stringify(v); }} catch (e) {{
        return s.mark + JSON.stringify({{ kind: "throw", text: "value is not JSON-serializable", className: "TypeError" }});
      }}
      if (j === undefined) return s.mark + JSON.stringify({{ kind: "json" }});
      return s.mark + '{{"kind":"json","json":' + j + "}}";
    }}
    if (v === null) return s.mark + JSON.stringify({{ kind: "value", type: "object", subtype: "null" }});
    var t = typeof v;
    if (t === "undefined") return s.mark + JSON.stringify({{ kind: "value", type: "undefined" }});
    if (t === "number") {{
      if (Number.isNaN(v)) return s.mark + JSON.stringify({{ kind: "value", type: "number", unserializable: "NaN" }});
      if (v === Infinity) return s.mark + JSON.stringify({{ kind: "value", type: "number", unserializable: "Infinity" }});
      if (v === -Infinity) return s.mark + JSON.stringify({{ kind: "value", type: "number", unserializable: "-Infinity" }});
      if (Object.is(v, -0)) return s.mark + JSON.stringify({{ kind: "value", type: "number", unserializable: "-0" }});
      return s.mark + JSON.stringify({{ kind: "value", type: "number", value: v }});
    }}
    if (t === "bigint") return s.mark + JSON.stringify({{ kind: "value", type: "bigint", unserializable: String(v) + "n" }});
    if (t === "string" || t === "boolean") return s.mark + JSON.stringify({{ kind: "value", type: t, value: v }});
    var id = "obj-" + s.next;
    s.next = s.next + 1;
    s.reg.set(id, v);
    if (group) {{
      if (!s.groups[group]) s.groups[group] = [];
      s.groups[group].push(id);
    }}
    var d = s.describe(v);
    return s.mark + JSON.stringify({{
      kind: "handle", objectId: id, type: t, subtype: d.subtype,
      className: d.className, description: d.description
    }});
  }};
  Object.defineProperty(globalThis, "{key}", {{ value: s, enumerable: false, writable: false, configurable: true }});
  return "ready";
}})()"#
        );
        self.evaluate(&prelude).map(|_| ())
    }

    /// Runs `body` (a JavaScript expression) through the handle-aware
    /// wrapper and returns the CDP reply payload for `Runtime.evaluate`-shaped
    /// commands: `{"result": ...}` plus `exceptionDetails` on throw.
    fn run_remote(
        &mut self,
        body: &str,
        by_value: bool,
        await_promise: bool,
        group: Option<&str>,
    ) -> Result<Json, String> {
        const MAX_EVENT_LOOP_STEPS: u32 = 2048;
        self.ensure_remote_prelude()?;
        let key = self.registry_key();
        let group_literal = group.map_or_else(|| "null".to_owned(), js_string_literal);
        let by_value_literal = if by_value { "true" } else { "false" };
        let await_literal = if await_promise { "true" } else { "false" };
        let script = format!(
            r#"(function() {{
  var s = globalThis["{key}"];
  try {{
    var __v = (
{body}
);
    if ({await_literal} && __v && typeof __v.then === "function") {{
      var p = {{ done: false }};
      s.pending = p;
      __v.then(function(r) {{ p.done = true; p.ok = true; p.v = r; }},
               function(e) {{ p.done = true; p.ok = false; p.v = e; }});
      return s.mark + JSON.stringify({{ kind: "pending" }});
    }}
    return s.finish(__v, {by_value_literal}, {group_literal});
  }} catch (e) {{
    var text; try {{ text = String((e && e.stack) || e); }} catch (x) {{ text = "Error"; }}
    var cn; try {{ cn = (e && e.constructor && e.constructor.name) || "Error"; }} catch (x) {{ cn = "Error"; }}
    return s.mark + JSON.stringify({{ kind: "throw", text: text, className: cn }});
  }}
}})()"#
        );
        let marker = self.marker();
        let reply = self.evaluate(&script);
        let mut outcome = Self::parse_remote_reply(&marker, reply)?;
        if matches!(outcome, RemoteOutcome::Pending) {
            // The settle handlers run when the microtask queue drains at the
            // end of a script, so a follow-up script observes an
            // already-resolved promise. A promise waiting on timers or
            // animation frames needs the event loop: between polls the
            // session's own loop is driven on virtual time (16 ms a step),
            // bounded below, so `requestAnimationFrame`-polled promises
            // (protocol clients' actionability checks) settle without a
            // real-time wait.
            let poll = format!(
                r#"(function() {{
  var s = globalThis["{key}"];
  var p = s.pending;
  if (!p || !p.done) return s.mark + JSON.stringify({{ kind: "unsettled" }});
  s.pending = null;
  if (p.ok) return s.finish(p.v, {by_value_literal}, {group_literal});
  var e = p.v;
  var text; try {{ text = String((e && e.stack) || e); }} catch (x) {{ text = "Error"; }}
  var cn; try {{ cn = (e && e.constructor && e.constructor.name) || "Error"; }} catch (x) {{ cn = "Error"; }}
  return s.mark + JSON.stringify({{ kind: "throw", text: text, className: cn }});
}})()"#
            );
            let mut steps = 0_u32;
            loop {
                let poll_reply = self.evaluate(&poll);
                outcome = Self::parse_remote_reply(&marker, poll_reply)?;
                if !matches!(outcome, RemoteOutcome::Pending) {
                    break;
                }
                if steps >= MAX_EVENT_LOOP_STEPS {
                    outcome = RemoteOutcome::Threw {
                        text: format!(
                            "Promise did not settle within {MAX_EVENT_LOOP_STEPS} \
                             event-loop steps; settlement that depends on later \
                             protocol commands is not supported by this session yet"
                        ),
                        class_name: "Error".to_owned(),
                    };
                    break;
                }
                steps += 1;
                let now = self.advance_virtual_time_ms();
                let _ = self.tick(now);
            }
        }
        Ok(remote_outcome_payload(outcome))
    }

    /// Decodes one wrapper reply string into a [`RemoteOutcome`].
    fn parse_remote_reply(
        marker: &str,
        reply: Result<crate::protocol::ScriptValue, String>,
    ) -> Result<RemoteOutcome, String> {
        let value = reply?;
        let Some(Json::String(text)) = value.value else {
            return Err("remote wrapper returned a non-string result".to_owned());
        };
        let Some(payload) = text.strip_prefix(marker) else {
            return Err("remote wrapper reply is missing its marker".to_owned());
        };
        let parsed = json::parse(payload).map_err(|error| error.to_string())?;
        let kind = parsed.field("kind").and_then(Json::as_str).unwrap_or("");
        match kind {
            "value" => {
                let mut fields = vec![(
                    "type".to_owned(),
                    Json::String(
                        parsed
                            .field("type")
                            .and_then(Json::as_str)
                            .unwrap_or("undefined")
                            .to_owned(),
                    ),
                )];
                if let Some(subtype) = parsed.field("subtype").and_then(Json::as_str) {
                    fields.push(("subtype".to_owned(), Json::string(subtype)));
                    if subtype == "null" {
                        fields.push(("value".to_owned(), Json::Null));
                    }
                }
                if let Some(value) = parsed.field("value") {
                    let description = match value {
                        Json::String(text) => text.clone(),
                        Json::Number(token) => token.clone(),
                        Json::Bool(true) => "true".to_owned(),
                        Json::Bool(false) => "false".to_owned(),
                        Json::Null | Json::Object(_) | Json::Array(_) => "null".to_owned(),
                    };
                    fields.push(("value".to_owned(), value.clone()));
                    fields.push(("description".to_owned(), Json::string(&description)));
                }
                if let Some(unserializable) = parsed.field("unserializable").and_then(Json::as_str)
                {
                    fields.push((
                        "unserializableValue".to_owned(),
                        Json::string(unserializable),
                    ));
                    fields.push(("description".to_owned(), Json::string(unserializable)));
                }
                Ok(RemoteOutcome::Value(Json::Object(fields)))
            }
            "json" => Ok(RemoteOutcome::ByValue(parsed.field("json").cloned())),
            "handle" => {
                let mut fields = Vec::new();
                for name in ["type", "subtype", "className", "description", "objectId"] {
                    if let Some(text) = parsed.field(name).and_then(Json::as_str) {
                        fields.push((name.to_owned(), Json::string(text)));
                    }
                }
                Ok(RemoteOutcome::Handle(Json::Object(fields)))
            }
            "throw" => Ok(RemoteOutcome::Threw {
                text: parsed
                    .field("text")
                    .and_then(Json::as_str)
                    .unwrap_or("Error")
                    .to_owned(),
                class_name: parsed
                    .field("className")
                    .and_then(Json::as_str)
                    .unwrap_or("Error")
                    .to_owned(),
            }),
            "pending" | "unsettled" => Ok(RemoteOutcome::Pending),
            other => Err(format!("remote wrapper returned unknown kind {other}")),
        }
    }

    /// `Runtime.evaluate` with handle support.
    pub(crate) fn cdp_evaluate_remote(&mut self, request: &Json, id: Json) -> Json {
        let Some(expression) = request.params_field("expression").and_then(Json::as_str) else {
            return rpc_error(
                id,
                INVALID_PARAMS,
                "Runtime.evaluate requires params.expression",
            );
        };
        if let Some(reply) = self.reject_unknown_context(request, &id) {
            return reply;
        }
        let by_value = request
            .params_field("returnByValue")
            .and_then(Json::as_bool)
            .unwrap_or(false);
        let await_promise = request
            .params_field("awaitPromise")
            .and_then(Json::as_bool)
            .unwrap_or(false);
        let group = request
            .params_field("objectGroup")
            .and_then(Json::as_str)
            .map(str::to_owned);
        let expression_text = expression.to_owned();
        // Protocol clients send whole scripts; an expression followed only by
        // semicolons or trailing comment lines (sourceURL markers, bundler
        // tails) still has a usable completion value once those are shed, and
        // only then can its result become a handle. Scripts that are real
        // statement lists fall back to plain script evaluation below.
        let wrappable = strip_trailing_statement_tail(&expression_text);
        match self.run_remote(wrappable, by_value, await_promise, group.as_deref()) {
            Ok(payload) => rpc_ok(id, payload),
            Err(text)
                if text.contains("SyntaxError")
                    || text.to_ascii_lowercase().contains("syntax error") =>
            {
                // Chrome evaluates the expression as a whole script, so
                // statement lists such as `let answer = 40` are legal even
                // though they cannot sit inside the handle wrapper's
                // parentheses. Run them as a plain script; a statement list's
                // completion value is primitive, so no handle is lost.
                match self.evaluate(&expression_text) {
                    Ok(value) => rpc_ok(
                        id,
                        Json::object([("result", crate::page_runtime::cdp_remote(&value))]),
                    ),
                    Err(thrown) => rpc_ok(id, script_exception_payload(&thrown)),
                }
            }
            Err(text) => rpc_error(id, SERVER_ERROR, &text),
        }
    }

    /// `Runtime.callFunctionOn` with handle support for the target and the
    /// arguments.
    pub(crate) fn cdp_call_function_on_remote(&mut self, request: &Json, id: Json) -> Json {
        let Some(declaration) = request
            .params_field("functionDeclaration")
            .and_then(Json::as_str)
        else {
            return missing_param(id, "Runtime.callFunctionOn", "functionDeclaration");
        };
        if let Some(reply) = self.reject_unknown_context(request, &id) {
            return reply;
        }
        let this_text = match request.params_field("objectId").and_then(Json::as_str) {
            Some(object_id) => match self.registry_lookup_expr(object_id) {
                Ok(expr) => expr,
                Err(text) => return rpc_error(id, SERVER_ERROR, &text),
            },
            None => "undefined".to_owned(),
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
            match self.call_argument_literal(argument) {
                Ok(literal) => literals.push(literal),
                Err(text) => return rpc_error(id, INVALID_PARAMS, &text),
            }
        }
        let by_value = request
            .params_field("returnByValue")
            .and_then(Json::as_bool)
            .unwrap_or(false);
        let await_promise = request
            .params_field("awaitPromise")
            .and_then(Json::as_bool)
            .unwrap_or(false);
        let group = request
            .params_field("objectGroup")
            .and_then(Json::as_str)
            .map(str::to_owned);
        let body = format!(
            "(\n{declaration}\n).apply({this_text}, [{}])",
            literals.join(",")
        );
        match self.run_remote(&body, by_value, await_promise, group.as_deref()) {
            Ok(payload) => rpc_ok(id, payload),
            Err(text) => rpc_error(id, SERVER_ERROR, &text),
        }
    }

    /// `Runtime.getProperties` over a held handle (own properties).
    pub(crate) fn cdp_get_properties(&mut self, request: &Json, id: Json) -> Json {
        let Some(object_id) = request.params_field("objectId").and_then(Json::as_str) else {
            return missing_param(id, "Runtime.getProperties", "objectId");
        };
        let lookup = match self.registry_lookup_expr(object_id) {
            Ok(expr) => expr,
            Err(text) => return rpc_error(id, SERVER_ERROR, &text),
        };
        let accessors_only = request
            .params_field("accessorPropertiesOnly")
            .and_then(Json::as_bool)
            .unwrap_or(false);
        if accessors_only {
            // Accessor descriptors are not mirrored into handles yet; an
            // empty list is the truthful answer for "accessors only".
            return rpc_ok(id, Json::object([("result", Json::Array(Vec::new()))]));
        }
        if let Err(text) = self.ensure_remote_prelude() {
            return rpc_error(id, SERVER_ERROR, &text);
        }
        let key = self.registry_key();
        let body = format!(
            r#"(function() {{
  var s = globalThis["{key}"];
  var o = {lookup};
  var out = [];
  var names = Object.getOwnPropertyNames(o);
  for (var i = 0; i < names.length; i++) {{
    var name = names[i];
    var desc;
    try {{ desc = Object.getOwnPropertyDescriptor(o, name); }} catch (e) {{ continue; }}
    if (!desc) continue;
    var entry = {{
      name: name,
      configurable: !!desc.configurable,
      enumerable: !!desc.enumerable,
      writable: !!desc.writable,
      isOwn: true
    }};
    if (Object.prototype.hasOwnProperty.call(desc, "value")) {{
      entry.value = s.finish(desc.value, false, null);
    }}
    out.push(entry);
  }}
  return JSON.stringify(out);
}})()"#
        );
        let evaluated = match self.evaluate(&body) {
            Ok(value) => value,
            Err(text) => return rpc_error(id, SERVER_ERROR, &text),
        };
        let Some(Json::String(text)) = evaluated.value else {
            return rpc_error(id, SERVER_ERROR, "Runtime.getProperties: bad reply");
        };
        let Ok(Json::Array(raw_entries)) = json::parse(&text) else {
            return rpc_error(id, SERVER_ERROR, "Runtime.getProperties: bad reply JSON");
        };
        let marker = self.marker();
        let mut entries = Vec::new();
        for raw in raw_entries {
            let mut fields = Vec::new();
            if let Some(text) = raw.field("name").and_then(Json::as_str) {
                fields.push(("name".to_owned(), Json::string(text)));
            }
            for name in ["configurable", "enumerable", "writable", "isOwn"] {
                if let Some(Json::Bool(flag)) = raw.field(name) {
                    fields.push((name.to_owned(), Json::Bool(*flag)));
                }
            }
            if let Some(Json::String(encoded)) = raw.field("value") {
                let decoded = Self::parse_remote_reply(&marker, Ok(string_script_value(encoded)))
                    .map(remote_outcome_payload);
                if let Ok(payload) = decoded
                    && let Some(result) = payload.field("result")
                {
                    fields.push(("value".to_owned(), result.clone()));
                }
            }
            entries.push(Json::Object(fields));
        }
        rpc_ok(id, Json::object([("result", Json::Array(entries))]))
    }

    /// `Runtime.releaseObject`: drops one handle from the in-realm registry.
    pub(crate) fn cdp_release_object(&mut self, request: &Json, id: Json) -> Json {
        let Some(object_id) = request.params_field("objectId").and_then(Json::as_str) else {
            return missing_param(id, "Runtime.releaseObject", "objectId");
        };
        if !valid_object_id(object_id) {
            return rpc_error(id, SERVER_ERROR, "Could not find object with given id");
        }
        if let Err(text) = self.ensure_remote_prelude() {
            return rpc_error(id, SERVER_ERROR, &text);
        }
        let key = self.registry_key();
        let script = format!(r#"(globalThis["{key}"].reg.delete("{object_id}"), "released")"#);
        match self.evaluate(&script) {
            Ok(_) => rpc_ok(id, Json::object([])),
            Err(text) => rpc_error(id, SERVER_ERROR, &text),
        }
    }

    /// `Runtime.releaseObjectGroup`: drops every handle made under `group`.
    pub(crate) fn cdp_release_object_group(&mut self, request: &Json, id: Json) -> Json {
        let Some(group) = request.params_field("objectGroup").and_then(Json::as_str) else {
            return missing_param(id, "Runtime.releaseObjectGroup", "objectGroup");
        };
        if let Err(text) = self.ensure_remote_prelude() {
            return rpc_error(id, SERVER_ERROR, &text);
        }
        let key = self.registry_key();
        let group_literal = js_string_literal(group);
        let script = format!(
            r#"(function() {{
  var s = globalThis["{key}"];
  var ids = s.groups[{group_literal}] || [];
  for (var i = 0; i < ids.length; i++) s.reg.delete(ids[i]);
  delete s.groups[{group_literal}];
  return "released";
}})()"#
        );
        match self.evaluate(&script) {
            Ok(_) => rpc_ok(id, Json::object([])),
            Err(text) => rpc_error(id, SERVER_ERROR, &text),
        }
    }

    /// `DOM.describeNode` for a held handle: assigns (or reuses) a stable
    /// backend node id for the node and reports its real DOM facts.
    pub(crate) fn cdp_describe_node_by_object(&mut self, request: &Json, id: Json) -> Json {
        let Some(object_id) = request.params_field("objectId").and_then(Json::as_str) else {
            return missing_param(id, "DOM.describeNode", "objectId");
        };
        let lookup = match self.registry_lookup_expr(object_id) {
            Ok(expr) => expr,
            Err(text) => return rpc_error(id, SERVER_ERROR, &text),
        };
        if let Err(text) = self.ensure_remote_prelude() {
            return rpc_error(id, SERVER_ERROR, &text);
        }
        let key = self.registry_key();
        let body = format!(
            r#"(function() {{
  var s = globalThis["{key}"];
  var node = {lookup};
  if (!node || typeof node.nodeType !== "number") throw new Error("Object id doesn't reference a Node");
  var backendId = s.backendIds.get(node);
  if (backendId === undefined) {{
    backendId = s.nextBackend;
    s.nextBackend = s.nextBackend + 1;
    s.backendIds.set(node, backendId);
    s.backendNodes.set(backendId, node);
  }}
  var attrs = [];
  if (node.attributes) {{
    for (var i = 0; i < node.attributes.length; i++) {{
      attrs.push(node.attributes[i].name, node.attributes[i].value);
    }}
  }}
  return JSON.stringify({{
    backendNodeId: backendId,
    nodeType: node.nodeType,
    nodeName: String(node.nodeName || ""),
    localName: String(node.localName || ""),
    nodeValue: String(node.nodeValue == null ? "" : node.nodeValue),
    childNodeCount: node.childNodes ? node.childNodes.length : 0,
    attributes: attrs
  }});
}})()"#
        );
        match self.evaluate_json_reply(&body) {
            Ok(node) => rpc_ok(id, Json::object([("node", node)])),
            Err(text) => rpc_error(id, SERVER_ERROR, &text),
        }
    }

    /// `DOM.resolveNode` for a backend node id minted by
    /// [`Self::cdp_describe_node_by_object`]: hands back a fresh object
    /// handle for the same live node.
    pub(crate) fn cdp_resolve_backend_node(&mut self, request: &Json, id: Json) -> Json {
        let Some(backend_id) = request.params_field("backendNodeId").and_then(Json::as_f64) else {
            return missing_param(id, "DOM.resolveNode", "backendNodeId");
        };
        if backend_id.fract() != 0.0 || backend_id < 0.0 {
            return rpc_error(
                id,
                INVALID_PARAMS,
                "backendNodeId must be a non-negative integer",
            );
        }
        if let Some(reply) = self.reject_unknown_context(request, &id) {
            return reply;
        }
        if let Err(text) = self.ensure_remote_prelude() {
            return rpc_error(id, SERVER_ERROR, &text);
        }
        let key = self.registry_key();
        let group = request
            .params_field("objectGroup")
            .and_then(Json::as_str)
            .map(str::to_owned);
        let body = format!(
            r#"(function() {{
  var s = globalThis["{key}"];
  var node = s.backendNodes.get({backend_id});
  if (node === undefined) throw new Error("No node with given id found");
  return node;
}})()"#
        );
        match self.run_remote(&body, false, false, group.as_deref()) {
            Ok(payload) => {
                if payload.field("exceptionDetails").is_some() {
                    return rpc_error(id, SERVER_ERROR, "No node with given id found");
                }
                match payload.field("result") {
                    Some(result) => rpc_ok(id, Json::object([("object", result.clone())])),
                    None => rpc_error(id, SERVER_ERROR, "DOM.resolveNode: no result"),
                }
            }
            Err(text) => rpc_error(id, SERVER_ERROR, &text),
        }
    }

    /// Evaluates `body`, expecting a JSON string result, and parses it.
    fn evaluate_json_reply(&mut self, body: &str) -> Result<Json, String> {
        let evaluated = self.evaluate(body)?;
        let Some(Json::String(text)) = evaluated.value else {
            return Err("expected a JSON string reply".to_owned());
        };
        json::parse(&text).map_err(|error| error.to_string())
    }

    /// `DOM.getContentQuads` for an element handle, from live layout
    /// geometry (`getBoundingClientRect`).
    pub(crate) fn cdp_content_quads(&mut self, request: &Json, id: Json) -> Json {
        let Some(object_id) = request.params_field("objectId").and_then(Json::as_str) else {
            return rpc_error(
                id,
                INVALID_PARAMS,
                "DOM.getContentQuads needs params.objectId on this session",
            );
        };
        let lookup = match self.registry_lookup_expr(object_id) {
            Ok(expr) => expr,
            Err(text) => return rpc_error(id, SERVER_ERROR, &text),
        };
        if let Err(text) = self.ensure_remote_prelude() {
            return rpc_error(id, SERVER_ERROR, &text);
        }
        let body = format!(
            r#"(function() {{
  var el = {lookup};
  if (!el || typeof el.getBoundingClientRect !== "function") return "[]";
  var r = el.getBoundingClientRect();
  if (!(r.width > 0) || !(r.height > 0)) return "[]";
  return JSON.stringify([[r.left, r.top, r.right, r.top, r.right, r.bottom, r.left, r.bottom]]);
}})()"#
        );
        let evaluated = match self.evaluate(&body) {
            Ok(value) => value,
            Err(text) => return rpc_error(id, SERVER_ERROR, &text),
        };
        let Some(Json::String(text)) = evaluated.value else {
            return rpc_error(id, SERVER_ERROR, "DOM.getContentQuads: bad reply");
        };
        let Ok(quads) = json::parse(&text) else {
            return rpc_error(id, SERVER_ERROR, "DOM.getContentQuads: bad reply JSON");
        };
        rpc_ok(id, Json::object([("quads", quads)]))
    }

    /// Validates an incoming `objectId` and renders the registry lookup
    /// expression for it.
    fn registry_lookup_expr(&self, object_id: &str) -> Result<String, String> {
        if !valid_object_id(object_id) {
            return Err("Could not find object with given id".to_owned());
        }
        let key = self.registry_key();
        Ok(format!(
            r#"(function() {{
  var reg = globalThis["{key}"] && globalThis["{key}"].reg;
  if (!reg || !reg.has("{object_id}")) throw new Error("Could not find object with given id");
  return reg.get("{object_id}");
}})()"#
        ))
    }

    /// Renders one `Runtime.CallArgument` as a JavaScript expression.
    fn call_argument_literal(&self, argument: &Json) -> Result<String, String> {
        if let Some(object_id) = argument.field("objectId").and_then(Json::as_str) {
            return self.registry_lookup_expr(object_id);
        }
        if let Some(token) = argument.field("unserializableValue").and_then(Json::as_str) {
            return Ok(token.to_owned());
        }
        if let Some(value) = argument.field("value") {
            return crate::page_runtime::json_to_js_literal(value)
                .ok_or_else(|| "argument value is not serializable".to_owned());
        }
        // An argument without value, unserializableValue, or objectId is
        // `undefined` per the CDP CallArgument contract.
        Ok("undefined".to_owned())
    }

    /// Rejects a request naming an execution context this session has not
    /// announced. Announced contexts all run in the one realm today.
    fn reject_unknown_context(&self, request: &Json, id: &Json) -> Option<Json> {
        if let Some(context_id) = request
            .params_field("contextId")
            .or_else(|| request.params_field("executionContextId"))
            .and_then(Json::as_f64)
        {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let context_id = context_id as u32;
            if !self.knows_context(context_id) {
                return Some(rpc_error(
                    id.clone(),
                    SERVER_ERROR,
                    "Cannot find context with specified id",
                ));
            }
        }
        if let Some(unique) = request
            .params_field("uniqueContextId")
            .and_then(Json::as_str)
            && !self.knows_unique_context(unique)
        {
            return Some(rpc_error(
                id.clone(),
                SERVER_ERROR,
                "Cannot find context with specified id",
            ));
        }
        None
    }

    pub(crate) fn knows_context(&self, context_id: u32) -> bool {
        self.worlds.iter().any(|world| world.id == context_id)
    }

    fn knows_unique_context(&self, unique: &str) -> bool {
        self.worlds
            .iter()
            .any(|world| unique_context_id(world.id) == unique)
    }

    /// `Runtime.addBinding`: installs a real page-callable global function
    /// that queues its string argument; queued calls are delivered as
    /// `Runtime.bindingCalled` events whenever this session next runs
    /// (after evaluations, input dispatch, or navigations).
    pub(crate) fn cdp_add_binding(&mut self, request: &Json, id: Json) -> Json {
        let Some(name) = request.params_field("name").and_then(Json::as_str) else {
            return missing_param(id, "Runtime.addBinding", "name");
        };
        if !valid_binding_name(name) {
            return rpc_error(id, INVALID_PARAMS, "binding names are identifiers");
        }
        if let Err(text) = self.install_binding_function(name) {
            return rpc_error(id, SERVER_ERROR, &text);
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let context_id = request
            .params_field("executionContextId")
            .and_then(Json::as_f64)
            .map_or_else(|| self.default_context_id(), |raw| raw as u32);
        self.bindings.insert(name.to_owned(), context_id);
        rpc_ok(id, Json::object([]))
    }

    /// `Runtime.removeBinding`: deletes the global function and stops
    /// reporting its calls.
    pub(crate) fn cdp_remove_binding(&mut self, request: &Json, id: Json) -> Json {
        let Some(name) = request.params_field("name").and_then(Json::as_str) else {
            return missing_param(id, "Runtime.removeBinding", "name");
        };
        if !valid_binding_name(name) {
            return rpc_error(id, INVALID_PARAMS, "binding names are identifiers");
        }
        self.bindings.remove(name);
        let script = format!(
            "(delete globalThis[{}], 'removed')",
            js_string_literal(name)
        );
        match self.evaluate(&script) {
            Ok(_) => rpc_ok(id, Json::object([])),
            Err(text) => rpc_error(id, SERVER_ERROR, &text),
        }
    }

    fn install_binding_function(&mut self, name: &str) -> Result<(), String> {
        self.ensure_remote_prelude()?;
        let key = self.registry_key();
        let name_literal = js_string_literal(name);
        let script = format!(
            r#"(function() {{
  var s = globalThis["{key}"];
  Object.defineProperty(globalThis, {name_literal}, {{
    value: function(payload) {{
      s.bindingQueue.push({{ name: {name_literal}, payload: String(payload) }});
    }},
    writable: true,
    configurable: true,
    enumerable: false
  }});
  return "bound";
}})()"#
        );
        self.evaluate(&script).map(|_| ())
    }

    /// Monotonic virtual time for driving the event loop between promise
    /// polls: at least real elapsed milliseconds, stepping 16 ms a call so
    /// timer- and animation-frame-based settlement runs without real waits.
    fn advance_virtual_time_ms(&mut self) -> i64 {
        let real = i64::try_from(self.started.elapsed().as_millis()).unwrap_or(i64::MAX);
        self.virtual_now_ms = self.virtual_now_ms.saturating_add(16).max(real);
        self.virtual_now_ms
    }

    /// The announced default world's current context id.
    pub(crate) fn default_context_id(&self) -> u32 {
        self.worlds
            .iter()
            .find(|world| world.is_default)
            .map_or(1, |world| world.id)
    }

    /// Reinstalls registered binding functions (used after a navigation
    /// replaced the global object) and queues `Runtime.bindingCalled` for
    /// every call pages made since the last pump.
    pub fn pump_binding_calls(&mut self) {
        if self.bindings.is_empty() {
            return;
        }
        let names: Vec<String> = self.bindings.keys().cloned().collect();
        for name in names {
            let _ = self.install_binding_function(&name);
        }
        let key = self.registry_key();
        let drain = format!(
            r#"(function() {{
  var s = globalThis["{key}"];
  var q = s.bindingQueue;
  s.bindingQueue = [];
  return JSON.stringify(q);
}})()"#
        );
        let Ok(parsed) = self.evaluate_json_reply(&drain) else {
            return;
        };
        let Json::Array(calls) = parsed else {
            return;
        };
        for call in calls {
            let Some(name) = call.field("name").and_then(Json::as_str) else {
                continue;
            };
            let payload = call.field("payload").and_then(Json::as_str).unwrap_or("");
            let context_id = self
                .bindings
                .get(name)
                .copied()
                .unwrap_or_else(|| self.default_context_id());
            self.push_event(Json::object([
                ("method", Json::string("Runtime.bindingCalled")),
                (
                    "params",
                    Json::object([
                        ("name", Json::string(name)),
                        ("payload", Json::string(payload)),
                        ("executionContextId", Json::number(&context_id)),
                    ]),
                ),
            ]));
        }
    }

    /// Registers an isolated world for `world_name` (or returns the existing
    /// context), announces its execution context, and answers
    /// `Page.createIsolatedWorld`.
    pub(crate) fn cdp_create_isolated_world(&mut self, request: &Json, id: Json) -> Json {
        let Some(frame_id) = request.params_field("frameId").and_then(Json::as_str) else {
            return missing_param(id, "Page.createIsolatedWorld", "frameId");
        };
        if frame_id != self.frame_id {
            return rpc_error(id, SERVER_ERROR, "No frame for given id found");
        }
        let world_name = request
            .params_field("worldName")
            .and_then(Json::as_str)
            .unwrap_or("")
            .to_owned();
        let context_id = self.ensure_world(&world_name, true);
        rpc_ok(
            id,
            Json::object([("executionContextId", Json::number(&context_id))]),
        )
    }

    /// Returns the context id for `world_name`, creating and announcing the
    /// world when it is new. `announce` controls whether a
    /// `Runtime.executionContextCreated` event is queued immediately (it is
    /// also queued on later `Runtime.enable` and after navigations).
    pub(crate) fn ensure_world(&mut self, world_name: &str, announce: bool) -> u32 {
        if let Some(existing) = self
            .worlds
            .iter()
            .find(|world| !world.is_default && world.name == world_name)
        {
            return existing.id;
        }
        let context_id = self.next_context_id;
        self.next_context_id = self.next_context_id.saturating_add(1);
        self.worlds.push(WorldContext {
            id: context_id,
            name: world_name.to_owned(),
            is_default: false,
        });
        if announce && self.runtime_enabled {
            let event = world_context_created_event(
                context_id,
                world_name,
                false,
                &self.current_url,
                &self.frame_id,
            );
            self.push_event(event);
        }
        context_id
    }

    /// Queues `Runtime.executionContextCreated` for every announced world,
    /// in creation order. Used by `Runtime.enable` and after navigations.
    pub(crate) fn announce_all_contexts(&mut self) {
        let worlds: Vec<WorldContext> = self.worlds.clone();
        for world in worlds {
            let event = world_context_created_event(
                world.id,
                &world.name,
                world.is_default,
                &self.current_url,
                &self.frame_id,
            );
            self.push_event(event);
        }
    }

    /// Records a committed navigation: stale contexts are cleared and fresh
    /// ones (default world plus every registered world) are announced with
    /// new ids, matching Chrome's per-document context lifetime. The handle
    /// registry died with the old document's global scope.
    pub fn did_navigate(&mut self, url: &str) {
        url.clone_into(&mut self.current_url);
        self.renumber_contexts_after_navigation();
    }

    /// Retires every announced context and re-announces the same worlds with
    /// fresh ids for the current document.
    pub(crate) fn renumber_contexts_after_navigation(&mut self) {
        let names: Vec<(String, bool)> = self
            .worlds
            .iter()
            .map(|world| (world.name.clone(), world.is_default))
            .collect();
        self.worlds.clear();
        for (name, is_default) in names {
            let context_id = self.next_context_id;
            self.next_context_id = self.next_context_id.saturating_add(1);
            self.worlds.push(WorldContext {
                id: context_id,
                name,
                is_default,
            });
        }
        if self.runtime_enabled {
            self.push_event(Json::object([(
                "method",
                Json::string("Runtime.executionContextsCleared"),
            )]));
            self.announce_all_contexts();
        }
    }
}

/// Protocol state one CDP target keeps when a navigation replaces its whole
/// embed/session pair: domain enables, the handle-registry marker, and the
/// names of registered isolated worlds. Context ids are renumbered by
/// [`Session::did_navigate`] right after restoration, matching Chrome's
/// per-document context lifetime.
#[derive(Debug, Clone)]
#[allow(clippy::struct_excessive_bools)] // mirrors the session's domain-enable flags
pub struct CdpNavigationCarry {
    runtime_enabled: bool,
    page_enabled: bool,
    dom_enabled: bool,
    accessibility_enabled: bool,
    debugger_enabled: bool,
    log_enabled: bool,
    performance_enabled: bool,
    audits_enabled: bool,
    network_enabled: bool,
    cdp_marker: String,
    world_names: Vec<String>,
    next_context_id: u32,
    cdp_navigation: u64,
    frame_id: String,
    bindings: Vec<(String, u32)>,
}

impl Session {
    /// Sets the main frame id this session reports in frame trees and
    /// events. The server passes the owning target's id, because protocol
    /// clients expect a page target's main frame id to equal the target id.
    pub fn set_main_frame_id(&mut self, frame_id: &str) {
        frame_id.clone_into(&mut self.frame_id);
    }

    /// Snapshots the protocol state to carry across a navigation.
    #[must_use]
    pub fn cdp_carry(&self) -> CdpNavigationCarry {
        CdpNavigationCarry {
            runtime_enabled: self.runtime_enabled,
            page_enabled: self.page_enabled,
            dom_enabled: self.dom_enabled,
            accessibility_enabled: self.accessibility_enabled,
            debugger_enabled: self.debugger_enabled,
            log_enabled: self.log_enabled,
            performance_enabled: self.performance_enabled,
            audits_enabled: self.audits_enabled,
            network_enabled: self.network_enabled.get(),
            cdp_marker: self.cdp_marker.clone(),
            world_names: self
                .worlds
                .iter()
                .filter(|world| !world.is_default)
                .map(|world| world.name.clone())
                .collect(),
            next_context_id: self.next_context_id,
            cdp_navigation: self.cdp_navigation,
            frame_id: self.frame_id.clone(),
            bindings: self
                .bindings
                .iter()
                .map(|(name, context)| (name.clone(), *context))
                .collect(),
        }
    }

    /// Restores a snapshot taken by [`Self::cdp_carry`] into this fresh
    /// session. Call [`Self::did_navigate`] afterwards to renumber and
    /// announce the carried worlds for the new document.
    pub fn restore_cdp_carry(&mut self, carry: CdpNavigationCarry) {
        self.runtime_enabled = carry.runtime_enabled;
        self.page_enabled = carry.page_enabled;
        self.dom_enabled = carry.dom_enabled;
        self.accessibility_enabled = carry.accessibility_enabled;
        self.debugger_enabled = carry.debugger_enabled;
        self.log_enabled = carry.log_enabled;
        self.performance_enabled = carry.performance_enabled;
        self.audits_enabled = carry.audits_enabled;
        self.network_enabled.set(carry.network_enabled);
        self.cdp_marker = carry.cdp_marker;
        self.next_context_id = carry.next_context_id;
        self.cdp_navigation = carry.cdp_navigation;
        self.frame_id = carry.frame_id;
        self.bindings = carry.bindings.into_iter().collect();
        self.worlds = vec![WorldContext {
            id: 1,
            name: String::new(),
            is_default: true,
        }];
        for name in carry.world_names {
            let id = self.next_context_id;
            self.next_context_id = self.next_context_id.saturating_add(1);
            self.worlds.push(WorldContext {
                id,
                name,
                is_default: false,
            });
        }
    }
}

/// The stable `uniqueId` string announced for a context id.
pub(crate) fn unique_context_id(context_id: u32) -> String {
    format!("aux-context-unique-{context_id}")
}

/// Builds `Runtime.executionContextCreated` for one world.
pub(crate) fn world_context_created_event(
    context_id: u32,
    name: &str,
    is_default: bool,
    origin: &str,
    frame_id: &str,
) -> Json {
    let world_type = if is_default { "default" } else { "isolated" };
    Json::object([
        ("method", Json::string("Runtime.executionContextCreated")),
        (
            "params",
            Json::object([(
                "context",
                Json::object([
                    ("id", Json::number(&context_id)),
                    ("origin", Json::string(origin)),
                    ("name", Json::string(name)),
                    ("uniqueId", Json::string(&unique_context_id(context_id))),
                    (
                        "auxData",
                        Json::object([
                            ("isDefault", Json::Bool(is_default)),
                            ("type", Json::string(world_type)),
                            ("frameId", Json::string(frame_id)),
                        ]),
                    ),
                ]),
            )]),
        ),
    ])
}

/// Sheds trailing semicolons, whitespace, and whole trailing line comments
/// from a script so a pure-expression script can sit inside parentheses.
/// The script's leading text is never altered.
fn strip_trailing_statement_tail(script: &str) -> &str {
    let mut tail = script.trim_end();
    loop {
        if let Some(shorter) = tail.strip_suffix(';') {
            tail = shorter.trim_end();
            continue;
        }
        if let Some(newline) = tail.rfind('\n') {
            let last_line = tail[newline..].trim_start();
            if last_line.starts_with("//") {
                tail = tail[..newline].trim_end();
                continue;
            }
        }
        break;
    }
    tail
}

/// Binding names become global function identifiers; restrict them so the
/// installer script cannot be escaped.
fn valid_binding_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'$')
}

/// Accepts only ids this session's registry mints.
fn valid_object_id(object_id: &str) -> bool {
    object_id
        .strip_prefix("obj-")
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
}

/// Renders `text` as a double-quoted JavaScript string literal.
fn js_string_literal(text: &str) -> String {
    json::stringify(&Json::String(text.to_owned()))
}

/// Builds the payload for a decoded [`RemoteOutcome`].
fn remote_outcome_payload(outcome: RemoteOutcome) -> Json {
    match outcome {
        RemoteOutcome::Value(result) | RemoteOutcome::Handle(result) => {
            Json::object([("result", result)])
        }
        RemoteOutcome::ByValue(Some(value)) => Json::object([(
            "result",
            Json::object([
                ("type", Json::string(json_type_name(&value))),
                ("value", value),
            ]),
        )]),
        RemoteOutcome::ByValue(None) | RemoteOutcome::Pending => Json::object([(
            "result",
            Json::object([("type", Json::string("undefined"))]),
        )]),
        RemoteOutcome::Threw { text, class_name } => Json::object([
            (
                "result",
                Json::object([
                    ("type", Json::string("object")),
                    ("subtype", Json::string("error")),
                    ("className", Json::string(&class_name)),
                    ("description", Json::string(&text)),
                ]),
            ),
            (
                "exceptionDetails",
                Json::object([
                    ("exceptionId", Json::number(&1)),
                    ("text", Json::string(&text)),
                    ("lineNumber", Json::number(&0)),
                    ("columnNumber", Json::number(&0)),
                    (
                        "exception",
                        Json::object([
                            ("type", Json::string("object")),
                            ("subtype", Json::string("error")),
                            ("className", Json::string(&class_name)),
                            ("description", Json::string(&text)),
                        ]),
                    ),
                ]),
            ),
        ]),
    }
}

/// Exception payload for a script that failed outside the handle wrapper.
fn script_exception_payload(text: &str) -> Json {
    remote_outcome_payload(RemoteOutcome::Threw {
        text: text.to_owned(),
        class_name: "Error".to_owned(),
    })
}

/// CDP `type` string for a deep-serialized JSON value.
fn json_type_name(value: &Json) -> &'static str {
    match value {
        Json::Null | Json::Object(_) | Json::Array(_) => "object",
        Json::Bool(_) => "boolean",
        Json::Number(_) => "number",
        Json::String(_) => "string",
    }
}

/// Wraps an encoded wrapper reply string back into a `ScriptValue` so the
/// shared decoder can be reused for nested values.
fn string_script_value(encoded: &str) -> crate::protocol::ScriptValue {
    crate::protocol::ScriptValue {
        type_name: "string".to_owned(),
        value: Some(Json::String(encoded.to_owned())),
        description: encoded.to_owned(),
        unserializable: None,
    }
}
