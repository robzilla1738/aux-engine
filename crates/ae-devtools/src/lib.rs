#![forbid(unsafe_code)]

//! CDP and `WebDriver` `BiDi` session over an explicit snapshot and `ae-js-vm`.
//!
//! Spec: Aux Engine SPEC §20. The session answers `Browser.getVersion`,
//! `Runtime.evaluate`, `DOM.getDocument`, and `BiDi` `script.evaluate`.
//! Unknown methods return a protocol error instead of panicking.
//!
//! `DOM.getDocument` reports the accessibility [`Snapshot`] by default. Attach a
//! live runtime document with [`Session::attach_document`] and the same command
//! reports that tree instead, mapped from WHATWG DOM node accessors
//! (`w3c.github.io/dom/` §4.4 and §4.6) to CDP `DOM.Node` fields.
//!
//! `WebDriver` Classic, Perfetto, and the rest of CDP are absent.

mod json;

use std::collections::BTreeMap;
use std::fmt;

use ae_a11y::{Snapshot, SnapshotNode};
use ae_gc::GcConfig;
use ae_js_vm::{DomHost, DomHostError, EvalOutcome, Realm, VmError};

use json::Json;

const PARSE_ERROR: i64 = -32_700;
const INVALID_REQUEST: i64 = -32_600;
const METHOD_NOT_FOUND: i64 = -32_601;
const INVALID_PARAMS: i64 = -32_602;
/// CDP server error, used when the runtime document cannot be read.
const SERVER_ERROR: i64 = -32_000;

/// One devtools session. `JavaScript` state survives across evaluations.
pub struct Session {
    snapshot: Snapshot,
    realm: Realm,
    document: Option<Box<dyn DocumentBridge>>,
}

/// One runtime node as CDP `DOM.getDocument` needs it.
///
/// Spec: WHATWG DOM §4.4 (`nodeType`, `nodeName`, `nodeValue`, `childNodes`) and
/// §4.6 (`localName`, attributes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeNode {
    /// `Node.nodeType`, WHATWG DOM §4.4.
    pub node_type: u16,
    /// `Node.nodeName`, WHATWG DOM §4.4, already qualified per the interface.
    pub node_name: String,
    /// `Element.localName`, WHATWG DOM §4.6; `None` for a non-element.
    pub local_name: Option<String>,
    /// `Node.nodeValue`, WHATWG DOM §4.4; `None` where the interface is null.
    pub node_value: Option<String>,
    /// Element attributes in source order; empty for a non-element.
    pub attributes: Vec<(String, String)>,
    /// `Node.childNodes` in tree order, WHATWG DOM §4.4.
    pub children: Vec<u64>,
}

/// Live runtime document behind CDP `DOM.getDocument`.
///
/// Spec: CDP `DOM.getDocument` reports the inspected document's `DOM.Node` tree.
/// Handles are opaque to devtools and meaningful only to the bridge; an embedder
/// whose runtime already implements `ae_js_vm::DomHost` adapts it here, so this
/// crate never reads the `JavaScript` heap itself.
pub trait DocumentBridge {
    /// The runtime `Document` node.
    fn document(&mut self) -> u64;
    /// Read `handle` through the runtime node accessors.
    ///
    /// # Errors
    /// The runtime rejected `handle`; `DOM.getDocument` then answers with a
    /// CDP server error.
    fn node(&mut self, handle: u64) -> Result<RuntimeNode, DomHostError>;
}

impl fmt::Debug for Session {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Session")
            .field("snapshot", &self.snapshot)
            .field("realm", &self.realm)
            .field("document_attached", &self.document.is_some())
            .finish()
    }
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
        Ok(Self {
            snapshot,
            realm,
            document: None,
        })
    }

    /// Report the live runtime document from `bridge` in `DOM.getDocument`
    /// instead of the accessibility snapshot.
    ///
    /// Spec: CDP `DOM.getDocument` returns the `DOM.Node` tree of the inspected
    /// document, which is the runtime tree, not the accessibility projection.
    pub fn attach_document(&mut self, bridge: Box<dyn DocumentBridge>) {
        self.document = Some(bridge);
    }

    /// Install `host` as the session realm's `document`, so evaluated scripts
    /// and `DOM.getDocument` see the same tree.
    ///
    /// # Errors
    /// The realm already has a document, or platform installation failed.
    pub fn install_dom(&mut self, host: Box<dyn DomHost>) -> Result<(), SessionError> {
        self.realm.install_dom(host).map_err(SessionError::Realm)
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
            "DOM.getDocument" => match self.document_root() {
                Ok(root) => rpc_ok(id, Json::object([("root", root)])),
                Err(error) => rpc_error(id, SERVER_ERROR, &error.to_string()),
            },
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

    fn document_root(&mut self) -> Result<Json, DomHostError> {
        match &mut self.document {
            Some(bridge) => {
                let root = bridge.document();
                bridge_node(bridge.as_mut(), root)
            }
            None => Ok(snapshot_document(&self.snapshot)),
        }
    }
}

fn session_cage() -> GcConfig {
    GcConfig {
        reserved_bytes: 64 * ae_gc::cage::CAGE_CHUNK_SIZE,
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

fn snapshot_document(snapshot: &Snapshot) -> Json {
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
    attribute_pairs(
        node.attributes
            .iter()
            .map(|attribute| (attribute.name.clone(), attribute.value.clone())),
    )
}

/// `DOM.Node` for one runtime handle. The bridge answers acyclic handles reached
/// from the document, so the walk needs no cycle guard.
fn bridge_node(bridge: &mut dyn DocumentBridge, handle: u64) -> Result<Json, DomHostError> {
    let node = bridge.node(handle)?;
    let mut children = Vec::new();
    for child in node.children {
        children.push(bridge_node(bridge, child)?);
    }
    let mut fields = vec![
        ("nodeId".to_owned(), Json::number(&handle)),
        ("backendNodeId".to_owned(), Json::number(&handle)),
        ("nodeType".to_owned(), Json::number(&node.node_type)),
        ("nodeName".to_owned(), Json::string(&node.node_name)),
        (
            "localName".to_owned(),
            Json::string(&node.local_name.unwrap_or_default()),
        ),
        (
            "nodeValue".to_owned(),
            Json::string(&node.node_value.unwrap_or_default()),
        ),
    ];
    if node.node_type == 1 {
        fields.push(("attributes".to_owned(), attribute_pairs(node.attributes)));
    }
    fields.push(("childNodeCount".to_owned(), Json::number(&children.len())));
    fields.push(("children".to_owned(), Json::Array(children)));
    Ok(Json::Object(fields))
}

/// CDP `attributes`: a flat name, value array.
fn attribute_pairs(attributes: impl IntoIterator<Item = (String, String)>) -> Json {
    let mut pairs = Vec::new();
    for (name, value) in attributes {
        pairs.push(Json::String(name));
        pairs.push(Json::String(value));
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
    use super::{DocumentBridge, Json, RuntimeNode, Session, json};
    use ae_a11y::{Attribute, Snapshot, SnapshotNode};
    use ae_js_vm::DomHostError;
    use std::collections::BTreeMap;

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

    #[derive(Debug)]
    struct FakeNode {
        handle: u64,
        node_type: u16,
        name: String,
        local_name: Option<String>,
        value: Option<String>,
        attributes: Vec<(String, String)>,
        children: Vec<u64>,
    }

    #[derive(Debug)]
    struct FakeDocument {
        document: u64,
        nodes: BTreeMap<u64, FakeNode>,
    }

    impl DocumentBridge for FakeDocument {
        fn document(&mut self) -> u64 {
            self.document
        }

        fn node(&mut self, handle: u64) -> Result<RuntimeNode, DomHostError> {
            let node = self
                .nodes
                .get(&handle)
                .ok_or_else(|| DomHostError::NotFound(format!("node {handle}")))?;
            Ok(RuntimeNode {
                node_type: node.node_type,
                node_name: node.name.clone(),
                local_name: node.local_name.clone(),
                node_value: node.value.clone(),
                attributes: node.attributes.clone(),
                children: node.children.clone(),
            })
        }
    }

    fn fake_document(document: u64, nodes: Vec<FakeNode>) -> FakeDocument {
        FakeDocument {
            document,
            nodes: nodes.into_iter().map(|node| (node.handle, node)).collect(),
        }
    }

    fn document_node(handle: u64, children: &[u64]) -> FakeNode {
        FakeNode {
            handle,
            node_type: 9,
            name: "#document".to_owned(),
            local_name: None,
            value: None,
            attributes: Vec::new(),
            children: children.to_vec(),
        }
    }

    fn element_node(
        handle: u64,
        name: &str,
        attributes: &[(&str, &str)],
        children: &[u64],
    ) -> FakeNode {
        FakeNode {
            handle,
            node_type: 1,
            name: name.to_ascii_uppercase(),
            local_name: Some(name.to_owned()),
            value: None,
            attributes: attributes
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
            children: children.to_vec(),
        }
    }

    fn text_node(handle: u64, data: &str) -> FakeNode {
        FakeNode {
            handle,
            node_type: 3,
            name: "#text".to_owned(),
            local_name: None,
            value: Some(data.to_owned()),
            attributes: Vec::new(),
            children: Vec::new(),
        }
    }

    fn array_at<'value>(value: &'value Json, path: &[&str]) -> Result<&'value [Json], String> {
        let mut cursor = value;
        for key in path {
            cursor = cursor.field(key).ok_or_else(|| format!("missing {key}"))?;
        }
        match cursor {
            Json::Array(items) => Ok(items),
            other => Err(format!("expected an array, got {other:?}")),
        }
    }

    fn only_child<'value>(value: &'value Json, path: &[&str]) -> Result<&'value Json, String> {
        let items = array_at(value, path)?;
        match items {
            [child] => Ok(child),
            other => Err(format!("expected one child, got {}", other.len())),
        }
    }

    #[test]
    fn dom_get_document_reports_the_attached_runtime_document() -> Result<(), String> {
        let mut session = session()?;
        session.attach_document(Box::new(fake_document(
            10,
            vec![
                document_node(10, &[11]),
                element_node(11, "html", &[], &[12]),
                element_node(12, "body", &[("id", "live")], &[13]),
                element_node(13, "p", &[("class", "copy"), ("data-live", "yes")], &[14]),
                text_node(14, "Live"),
            ],
        )));
        let response = parsed(&session.cdp(r#"{"id":21,"method":"DOM.getDocument"}"#))?;
        let root = response
            .field("result")
            .and_then(|result| result.field("root"))
            .ok_or("missing document root")?;

        assert_eq!(number_at(root, &["nodeId"])?, "10");
        assert_eq!(number_at(root, &["backendNodeId"])?, "10");
        assert_eq!(number_at(root, &["nodeType"])?, "9");
        assert_eq!(string_at(root, &["nodeName"])?, "#document");
        assert_eq!(string_at(root, &["localName"])?, "");
        assert_eq!(string_at(root, &["nodeValue"])?, "");
        assert_eq!(number_at(root, &["childNodeCount"])?, "1");
        assert!(root.field("attributes").is_none());

        let html = only_child(root, &["children"])?;
        assert_eq!(number_at(html, &["nodeId"])?, "11");
        assert_eq!(string_at(html, &["nodeName"])?, "HTML");
        assert_eq!(string_at(html, &["localName"])?, "html");
        assert_eq!(array_at(html, &["attributes"])?, []);

        let body = only_child(html, &["children"])?;
        assert_eq!(number_at(body, &["nodeId"])?, "12");
        assert_eq!(
            array_at(body, &["attributes"])?,
            [
                Json::String("id".to_owned()),
                Json::String("live".to_owned()),
            ]
        );

        let paragraph = only_child(body, &["children"])?;
        assert_eq!(number_at(paragraph, &["nodeId"])?, "13");
        assert_eq!(
            array_at(paragraph, &["attributes"])?,
            [
                Json::String("class".to_owned()),
                Json::String("copy".to_owned()),
                Json::String("data-live".to_owned()),
                Json::String("yes".to_owned()),
            ]
        );

        let text = only_child(paragraph, &["children"])?;
        assert_eq!(number_at(text, &["nodeId"])?, "14");
        assert_eq!(number_at(text, &["nodeType"])?, "3");
        assert_eq!(string_at(text, &["nodeName"])?, "#text");
        assert_eq!(string_at(text, &["localName"])?, "");
        assert_eq!(string_at(text, &["nodeValue"])?, "Live");
        assert_eq!(number_at(text, &["childNodeCount"])?, "0");
        assert_eq!(array_at(text, &["children"])?, []);
        assert!(text.field("attributes").is_none());

        assert!(!contains_string(root, "BUTTON"), "snapshot node leaked");
        assert!(!contains_string(root, "Go"), "snapshot text leaked");
        Ok(())
    }

    #[test]
    fn dom_get_document_keeps_an_empty_runtime_document_empty() -> Result<(), String> {
        let mut session = session()?;
        session.attach_document(Box::new(fake_document(1, vec![document_node(1, &[])])));
        let response = parsed(&session.cdp(r#"{"id":22,"method":"DOM.getDocument"}"#))?;
        let root = response
            .field("result")
            .and_then(|result| result.field("root"))
            .ok_or("missing document root")?;
        assert_eq!(number_at(root, &["nodeId"])?, "1");
        assert_eq!(number_at(root, &["nodeType"])?, "9");
        assert_eq!(number_at(root, &["childNodeCount"])?, "0");
        assert_eq!(array_at(root, &["children"])?, []);
        assert!(!contains_string(root, "BUTTON"), "snapshot node leaked");
        Ok(())
    }

    #[test]
    fn dom_get_document_reports_a_broken_bridge_as_a_server_error() -> Result<(), String> {
        let mut session = session()?;
        session.attach_document(Box::new(fake_document(1, vec![document_node(1, &[99])])));
        let response = parsed(&session.cdp(r#"{"id":23,"method":"DOM.getDocument"}"#))?;
        assert!(response.field("result").is_none());
        assert_eq!(number_at(&response, &["error", "code"])?, "-32000");
        let message = string_at(&response, &["error", "message"])?;
        assert!(message.contains("99"), "{message}");
        Ok(())
    }
}
