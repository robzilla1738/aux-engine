#![forbid(unsafe_code)]

//! CDP and `WebDriver` `BiDi` session over an explicit snapshot and `ae-js-vm`.
//!
//! Spec: Aux Engine SPEC §20. The session answers `Browser.getVersion`,
//! `Runtime.evaluate`, `DOM.getDocument`, and `BiDi` `script.evaluate`.
//! Unknown methods return a protocol error instead of panicking.
//!
//! `WebDriver` Classic, Perfetto, and the rest of CDP are absent.

mod json;

use std::collections::BTreeMap;
use std::fmt;

use ae_a11y::{Snapshot, SnapshotNode};
use ae_gc::GcConfig;
use ae_js_vm::{EvalOutcome, Realm, VmError};

use json::Json;

const PARSE_ERROR: i64 = -32_700;
const INVALID_REQUEST: i64 = -32_600;
const METHOD_NOT_FOUND: i64 = -32_601;
const INVALID_PARAMS: i64 = -32_602;

/// One devtools session. `JavaScript` state survives across evaluations.
#[derive(Debug)]
pub struct Session {
    snapshot: Snapshot,
    realm: Realm,
}

/// The `JavaScript` realm could not be created.
#[derive(Debug)]
pub enum SessionError {
    /// `ae-js-vm` rejected the cage or bootstrap.
    Realm(VmError),
}

impl fmt::Display for SessionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Realm(error) => write!(formatter, "devtools realm: {error}"),
        }
    }
}

impl std::error::Error for SessionError {}

impl Session {
    /// Session bound to `snapshot`. Evaluations use the small embedder cage,
    /// not the 32 GiB production cage.
    ///
    /// # Errors
    /// The `JavaScript` realm could not be constructed.
    pub fn new(snapshot: Snapshot) -> Result<Self, SessionError> {
        let realm = Realm::with_config(session_cage()).map_err(SessionError::Realm)?;
        Ok(Self { snapshot, realm })
    }

    /// Answer one CDP JSON-RPC message. Protocol failures are JSON errors.
    #[must_use]
    pub fn cdp(&mut self, message: &str) -> String {
        json::stringify(&self.cdp_message(message))
    }

    /// Answer one `WebDriver` `BiDi` command. `script.evaluate` uses the same
    /// `JavaScript` value as [`Self::cdp`] `Runtime.evaluate`.
    #[must_use]
    pub fn bidi(&mut self, message: &str) -> String {
        json::stringify(&self.bidi_message(message))
    }

    fn cdp_message(&mut self, message: &str) -> Json {
        let request = match json::parse(message) {
            Ok(value) => value,
            Err(error) => return rpc_error(Json::Null, PARSE_ERROR, &error.to_string()),
        };
        let id = request_id(&request);
        let Some(method) = request_method(&request) else {
            return rpc_error(id, INVALID_REQUEST, "method is missing");
        };
        match method {
            "Browser.getVersion" => rpc_ok(id, browser_version()),
            "Runtime.evaluate" => self.cdp_evaluate(&request, id),
            "DOM.getDocument" => {
                rpc_ok(id, Json::object([("root", document_json(&self.snapshot))]))
            }
            _ => rpc_error(id, METHOD_NOT_FOUND, "method not found"),
        }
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

    fn bidi_message(&mut self, message: &str) -> Json {
        let request = match json::parse(message) {
            Ok(value) => value,
            Err(error) => return bidi_error(Json::Null, "invalid argument", &error.to_string()),
        };
        let id = request_id(&request);
        let Some(method) = request_method(&request) else {
            return bidi_error(id, "invalid argument", "method is missing");
        };
        if method != "script.evaluate" {
            return bidi_error(id, "unknown command", "method not found");
        }
        let Some(expression) = expression(&request) else {
            return bidi_error(
                id,
                "invalid argument",
                "script.evaluate requires params.expression",
            );
        };
        match self.evaluate(expression) {
            Ok(value) => bidi_ok(id, bidi_remote(&value)),
            Err(text) => bidi_ok(
                id,
                Json::object([
                    ("type", Json::string("exception")),
                    (
                        "exceptionDetails",
                        Json::object([("text", Json::string(&text))]),
                    ),
                ]),
            ),
        }
    }

    fn evaluate(&mut self, expression: &str) -> Result<ScriptValue, String> {
        match self.realm.eval(expression) {
            Ok(outcome) => Ok(script_value(&outcome)),
            Err(error) => Err(error.to_string()),
        }
    }
}

fn session_cage() -> GcConfig {
    GcConfig {
        reserved_bytes: 16 * ae_gc::cage::CAGE_CHUNK_SIZE,
        nursery_semi_space_bytes: ae_gc::cage::CAGE_CHUNK_SIZE,
        tenure_age: 2,
    }
}

struct ScriptValue {
    type_name: String,
    value: Option<Json>,
    description: String,
    unserializable: Option<String>,
}

fn script_value(outcome: &EvalOutcome) -> ScriptValue {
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

fn number_value(display: &str) -> ScriptValue {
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

fn described(type_name: &str, description: &str) -> ScriptValue {
    ScriptValue {
        type_name: type_name.to_owned(),
        value: None,
        description: description.to_owned(),
        unserializable: None,
    }
}

fn cdp_remote(value: &ScriptValue) -> Json {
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

fn bidi_remote(value: &ScriptValue) -> Json {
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

fn browser_version() -> Json {
    Json::object([
        ("protocolVersion", Json::string("1.3")),
        ("product", Json::string("Aux Engine/0.1.0")),
        ("revision", Json::string("0.1.0")),
        ("userAgent", Json::string("Aux Engine/0.1.0")),
        ("jsVersion", Json::string("ae-js-vm")),
    ])
}

fn document_json(snapshot: &Snapshot) -> Json {
    let mut children: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    let mut roots = Vec::new();
    let mut by_id = BTreeMap::new();
    for node in snapshot.nodes() {
        by_id.insert(node.id, node);
        if let Some(parent) = node.parent {
            children.entry(parent).or_default().push(node.id);
        } else {
            roots.push(node.id);
        }
    }
    let order = preorder(&roots, &children);
    let mut built = BTreeMap::<u32, Json>::new();
    for id in order.into_iter().rev() {
        let Some(node) = by_id.get(&id) else {
            continue;
        };
        let mut nested = Vec::new();
        for child in children.get(&id).into_iter().flatten() {
            if let Some(json) = built.remove(child) {
                nested.push(json);
            }
        }
        built.insert(id, dom_node(node, nested));
    }
    let mut root_children = Vec::new();
    for id in roots {
        if let Some(json) = built.remove(&id) {
            root_children.push(json);
        }
    }
    dom_document(root_children)
}

fn preorder(roots: &[u32], children: &BTreeMap<u32, Vec<u32>>) -> Vec<u32> {
    let mut order = Vec::new();
    let mut stack: Vec<u32> = roots.iter().rev().copied().collect();
    while let Some(id) = stack.pop() {
        order.push(id);
        if let Some(kids) = children.get(&id) {
            for kid in kids.iter().rev() {
                stack.push(*kid);
            }
        }
    }
    order
}

fn dom_document(children: Vec<Json>) -> Json {
    let count = children.len();
    Json::object([
        ("nodeId", Json::number(&0)),
        ("backendNodeId", Json::number(&0)),
        ("nodeType", Json::number(&9)),
        ("nodeName", Json::string("#document")),
        ("localName", Json::string("")),
        ("nodeValue", Json::string("")),
        ("childNodeCount", Json::number(&count)),
        ("children", Json::Array(children)),
    ])
}

fn dom_node(node: &SnapshotNode, children: Vec<Json>) -> Json {
    if node.local_name.eq_ignore_ascii_case("#text") {
        return Json::object([
            ("nodeId", Json::number(&node.id)),
            ("backendNodeId", Json::number(&node.id)),
            ("nodeType", Json::number(&3)),
            ("nodeName", Json::string("#text")),
            ("localName", Json::string("")),
            ("nodeValue", Json::String(node.text.clone())),
            ("childNodeCount", Json::number(&0)),
            ("children", Json::Array(Vec::new())),
        ]);
    }
    let count = children.len();
    Json::object([
        ("nodeId", Json::number(&node.id)),
        ("backendNodeId", Json::number(&node.id)),
        ("nodeType", Json::number(&1)),
        (
            "nodeName",
            Json::string(&node.local_name.to_ascii_uppercase()),
        ),
        (
            "localName",
            Json::string(&node.local_name.to_ascii_lowercase()),
        ),
        ("nodeValue", Json::string("")),
        ("attributes", attribute_list(node)),
        ("childNodeCount", Json::number(&count)),
        ("children", Json::Array(children)),
    ])
}

fn attribute_list(node: &SnapshotNode) -> Json {
    let mut pairs = Vec::new();
    for attribute in &node.attributes {
        pairs.push(Json::String(attribute.name.clone()));
        pairs.push(Json::String(attribute.value.clone()));
    }
    Json::Array(pairs)
}

fn expression(request: &Json) -> Option<&str> {
    request
        .field("params")
        .and_then(|params| params.field("expression"))
        .and_then(Json::as_str)
}

fn request_id(request: &Json) -> Json {
    request.field("id").cloned().unwrap_or(Json::Null)
}

fn request_method(request: &Json) -> Option<&str> {
    request.field("method").and_then(Json::as_str)
}

fn rpc_ok(id: Json, result: Json) -> Json {
    Json::object([("id", id), ("result", result)])
}

fn rpc_error(id: Json, code: i64, message: &str) -> Json {
    Json::object([
        ("id", id),
        (
            "error",
            Json::object([
                ("code", Json::number(&code)),
                ("message", Json::string(message)),
            ]),
        ),
    ])
}

fn bidi_ok(id: Json, result: Json) -> Json {
    Json::object([
        ("id", id),
        ("type", Json::string("success")),
        ("result", result),
    ])
}

fn bidi_error(id: Json, error: &str, message: &str) -> Json {
    Json::object([
        ("id", id),
        ("type", Json::string("error")),
        ("error", Json::string(error)),
        ("message", Json::string(message)),
    ])
}

#[cfg(test)]
mod tests {
    use super::{Json, Session, json};
    use ae_a11y::{Attribute, Snapshot, SnapshotNode};

    fn element(
        id: u32,
        parent: Option<u32>,
        local_name: &str,
        text_value: &str,
    ) -> Vec<SnapshotNode> {
        let mut nodes = vec![SnapshotNode {
            id,
            parent,
            local_name: local_name.to_owned(),
            attributes: vec![Attribute {
                name: "id".to_owned(),
                value: "go".to_owned(),
            }],
            text: String::new(),
        }];
        if !text_value.is_empty() {
            nodes.push(SnapshotNode {
                id: id + 1,
                parent: Some(id),
                local_name: "#text".to_owned(),
                attributes: Vec::new(),
                text: text_value.to_owned(),
            });
        }
        nodes
    }

    fn session() -> Result<Session, String> {
        let snapshot =
            Snapshot::new(element(1, None, "button", "Go")).map_err(|error| error.to_string())?;
        Session::new(snapshot).map_err(|error| error.to_string())
    }

    fn parsed(message: &str) -> Result<Json, String> {
        json::parse(message).map_err(|error| error.to_string())
    }

    fn number_at(value: &Json, path: &[&str]) -> Result<String, String> {
        let mut cursor = value;
        for key in path {
            cursor = cursor.field(key).ok_or_else(|| format!("missing {key}"))?;
        }
        match cursor {
            Json::Number(token) => Ok(token.clone()),
            other => Err(format!("expected a number, got {other:?}")),
        }
    }

    fn string_at<'value>(value: &'value Json, path: &[&str]) -> Result<&'value str, String> {
        let mut cursor = value;
        for key in path {
            cursor = cursor.field(key).ok_or_else(|| format!("missing {key}"))?;
        }
        cursor
            .as_str()
            .ok_or_else(|| format!("expected a string at {path:?}"))
    }

    fn contains_string(value: &Json, needle: &str) -> bool {
        match value {
            Json::String(text) => text == needle,
            Json::Array(items) => items.iter().any(|item| contains_string(item, needle)),
            Json::Object(fields) => fields.iter().any(|(_, item)| contains_string(item, needle)),
            Json::Null | Json::Bool(_) | Json::Number(_) => false,
        }
    }

    #[test]
    fn version_document_and_unknown_commands() -> Result<(), String> {
        let mut session = session()?;
        let version = parsed(&session.cdp(r#"{"id":8,"method":"Browser.getVersion"}"#))?;
        assert_eq!(
            string_at(&version, &["result", "product"])?,
            "Aux Engine/0.1.0"
        );
        assert_eq!(string_at(&version, &["result", "jsVersion"])?, "ae-js-vm");
        assert_eq!(number_at(&version, &["id"])?, "8");

        let document = parsed(&session.cdp(r#"{"id":9,"method":"DOM.getDocument"}"#))?;
        let root = document
            .field("result")
            .and_then(|result| result.field("root"))
            .ok_or("missing document root")?;
        assert!(contains_string(root, "BUTTON"));
        assert!(contains_string(root, "Go"));
        assert_eq!(string_at(root, &["nodeName"])?, "#document");

        let unknown =
            parsed(&session.cdp(
                r#"{"id":6,"method":"Page.navigate","params":{"url":"https://example.test"}}"#,
            ))?;
        assert_eq!(number_at(&unknown, &["error", "code"])?, "-32601");

        let broken = parsed(&session.cdp("{"))?;
        assert_eq!(number_at(&broken, &["error", "code"])?, "-32700");

        let missing = parsed(&session.cdp(r#"{"id":10,"method":"Runtime.evaluate","params":{}}"#))?;
        assert_eq!(number_at(&missing, &["error", "code"])?, "-32602");

        let bidi_unknown =
            parsed(&session.bidi(r#"{"id":7,"method":"browsingContext.navigate","params":{}}"#))?;
        assert_eq!(string_at(&bidi_unknown, &["type"])?, "error");
        assert_eq!(string_at(&bidi_unknown, &["error"])?, "unknown command");

        let mut deep = String::new();
        for _ in 0..70 {
            deep.push('[');
        }
        deep.push('1');
        for _ in 0..70 {
            deep.push(']');
        }
        let nested = parsed(&session.cdp(&deep))?;
        assert_eq!(number_at(&nested, &["error", "code"])?, "-32700");
        Ok(())
    }

    #[test]
    fn cdp_and_bidi_evaluate_the_same_value() -> Result<(), String> {
        let mut session = session()?;
        let cdp = parsed(
            &session.cdp(r#"{"id":1,"method":"Runtime.evaluate","params":{"expression":"1+2*3"}}"#),
        )?;
        let bidi = parsed(
            &session.bidi(r#"{"id":2,"method":"script.evaluate","params":{"expression":"1+2*3"}}"#),
        )?;
        assert_eq!(number_at(&cdp, &["result", "result", "value"])?, "7");
        assert_eq!(string_at(&cdp, &["result", "result", "type"])?, "number");
        assert_eq!(number_at(&bidi, &["result", "value"])?, "7");
        assert_eq!(string_at(&bidi, &["result", "type"])?, "number");

        let assigned = session.cdp(
            r#"{"id":3,"method":"Runtime.evaluate","params":{"expression":"let answer = 40"}}"#,
        );
        assert!(assigned.contains("\"id\":3"));
        let cdp_later =
            parsed(&session.cdp(
                r#"{"id":4,"method":"Runtime.evaluate","params":{"expression":"answer + 2"}}"#,
            ))?;
        let bidi_later =
            parsed(&session.bidi(
                r#"{"id":5,"method":"script.evaluate","params":{"expression":"answer + 2"}}"#,
            ))?;
        let value = number_at(&cdp_later, &["result", "result", "value"])?;
        assert_eq!(value, "42");
        assert_eq!(number_at(&bidi_later, &["result", "value"])?, value);

        let text = parsed(
            &session.cdp(r#"{"id":11,"method":"Runtime.evaluate","params":{"expression":"'hi'"}}"#),
        )?;
        let bidi_text = parsed(
            &session.bidi(r#"{"id":12,"method":"script.evaluate","params":{"expression":"'hi'"}}"#),
        )?;
        assert_eq!(string_at(&text, &["result", "result", "value"])?, "hi");
        assert_eq!(string_at(&bidi_text, &["result", "value"])?, "hi");

        let thrown = parsed(
            &session.cdp(r#"{"id":13,"method":"Runtime.evaluate","params":{"expression":"nope"}}"#),
        )?;
        let details = string_at(&thrown, &["result", "exceptionDetails", "text"])?;
        assert!(details.contains("ReferenceError"), "{details}");
        assert!(thrown.field("error").is_none());
        Ok(())
    }
}
