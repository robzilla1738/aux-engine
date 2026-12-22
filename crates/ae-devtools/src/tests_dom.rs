#![allow(clippy::too_many_lines)]
use super::tests::{contains_string, number_at, parsed, session, string_at};
use super::{DocumentBridge, Json, RuntimeNode, Session};
use ae_js_vm::DomHostError;
use std::collections::BTreeMap;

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
        let node = self.get(handle)?;
        Ok(RuntimeNode {
            node_type: node.node_type,
            node_name: node.name.clone(),
            local_name: node.local_name.clone(),
            node_value: node.value.clone(),
            attributes: node.attributes.clone(),
            children: node.children.clone(),
        })
    }

    fn query_selector(&mut self, scope: u64, selector: &str) -> Result<Option<u64>, DomHostError> {
        Ok(self.query(scope, selector)?.into_iter().next())
    }

    fn query_selector_all(&mut self, scope: u64, selector: &str) -> Result<Vec<u64>, DomHostError> {
        self.query(scope, selector)
    }

    fn outer_html(&mut self, handle: u64) -> Result<String, DomHostError> {
        self.serialize(handle)
    }

    fn set_attribute(&mut self, handle: u64, name: &str, value: &str) -> Result<(), DomHostError> {
        let node = self
            .nodes
            .get_mut(&handle)
            .ok_or_else(|| DomHostError::NotFound(format!("node {handle}")))?;
        if node.node_type != 1 {
            return Err(DomHostError::TypeMismatch(format!("node {handle}")));
        }
        match node
            .attributes
            .iter_mut()
            .find(|(key, _)| key.as_str() == name)
        {
            Some((_, existing)) => *existing = value.to_owned(),
            None => node.attributes.push((name.to_owned(), value.to_owned())),
        }
        Ok(())
    }

    fn parent(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
        self.get(handle)?;
        Ok(self.parent_of(handle))
    }

    fn remove_child(&mut self, parent: u64, child: u64) -> Result<(), DomHostError> {
        let parent_node = self
            .nodes
            .get_mut(&parent)
            .ok_or_else(|| DomHostError::NotFound(format!("node {parent}")))?;
        let index = parent_node
            .children
            .iter()
            .position(|candidate| *candidate == child)
            .ok_or_else(|| DomHostError::NotFound(format!("child {child} of {parent}")))?;
        parent_node.children.remove(index);
        Ok(())
    }
}

impl FakeDocument {
    fn get(&self, handle: u64) -> Result<&FakeNode, DomHostError> {
        self.nodes
            .get(&handle)
            .ok_or_else(|| DomHostError::NotFound(format!("node {handle}")))
    }

    fn parent_of(&self, handle: u64) -> Option<u64> {
        self.nodes
            .values()
            .find(|node| node.children.contains(&handle))
            .map(|node| node.handle)
    }

    fn attribute<'node>(node: &'node FakeNode, name: &str) -> Option<&'node str> {
        node.attributes
            .iter()
            .find(|(key, _)| key.as_str() == name)
            .map(|(_, value)| value.as_str())
    }

    /// Descendant elements in tree order, the scope itself excluded.
    fn descendants(&self, scope: u64) -> Result<Vec<u64>, DomHostError> {
        let mut order = Vec::new();
        let mut stack: Vec<u64> = self.get(scope)?.children.iter().rev().copied().collect();
        while let Some(handle) = stack.pop() {
            let node = self.get(handle)?;
            order.push(handle);
            for child in node.children.iter().rev() {
                stack.push(*child);
            }
        }
        Ok(order)
    }

    fn query(&self, scope: u64, selector: &str) -> Result<Vec<u64>, DomHostError> {
        let compound = Compound::parse(selector)?;
        let mut found = Vec::new();
        for handle in self.descendants(scope)? {
            if self.matches(handle, &compound)? {
                found.push(handle);
            }
        }
        Ok(found)
    }

    fn matches(&self, handle: u64, compound: &Compound) -> Result<bool, DomHostError> {
        let node = self.get(handle)?;
        if node.node_type != 1 {
            return Ok(false);
        }
        let name = node.local_name.as_deref().unwrap_or_default();
        if let Some(tag) = &compound.tag
            && tag != "*"
            && !tag.eq_ignore_ascii_case(name)
        {
            return Ok(false);
        }
        if let Some(id) = &compound.id
            && Self::attribute(node, "id") != Some(id.as_str())
        {
            return Ok(false);
        }
        let classes = Self::attribute(node, "class").unwrap_or_default();
        Ok(compound.classes.iter().all(|class| {
            classes
                .split_ascii_whitespace()
                .any(|candidate| candidate == class.as_str())
        }))
    }

    fn serialize(&self, handle: u64) -> Result<String, DomHostError> {
        let node = self.get(handle)?;
        match node.node_type {
            1 => {
                let name = node.local_name.as_deref().unwrap_or_default();
                let mut out = format!("<{name}");
                for (key, value) in &node.attributes {
                    out.push(' ');
                    out.push_str(key);
                    out.push_str("=\"");
                    out.push_str(&escape(value, true));
                    out.push('"');
                }
                out.push('>');
                for child in &node.children {
                    out.push_str(&self.serialize(*child)?);
                }
                out.push_str("</");
                out.push_str(name);
                out.push('>');
                Ok(out)
            }
            3 | 8 => Ok(escape(node.value.as_deref().unwrap_or_default(), false)),
            9 | 11 => {
                let mut out = String::new();
                for child in &node.children {
                    out.push_str(&self.serialize(*child)?);
                }
                Ok(out)
            }
            _ => Err(DomHostError::NotSupported(format!("node {handle}"))),
        }
    }
}

/// One compound selector (`tag`, `#id`, `.class`, `*`) for the fake host.
#[derive(Debug, Default)]
struct Compound {
    tag: Option<String>,
    id: Option<String>,
    classes: Vec<String>,
}

impl Compound {
    fn parse(selector: &str) -> Result<Self, DomHostError> {
        let selector = selector.trim();
        if selector.is_empty() {
            return Err(DomHostError::Syntax("empty selector".to_owned()));
        }
        if selector.contains(char::is_whitespace) {
            return Err(DomHostError::Syntax(format!(
                "unsupported combinator in {selector}"
            )));
        }
        let mut compound = Self::default();
        let mut rest = selector;
        if !rest.starts_with(is_selector_marker) {
            let end = rest.find(is_selector_marker).unwrap_or(rest.len());
            compound.tag = Some(rest[..end].to_ascii_lowercase());
            rest = &rest[end..];
        }
        while let Some(marker) = rest.chars().next() {
            let end = rest[1..]
                .find(is_selector_marker)
                .map_or(rest.len(), |offset| offset + 1);
            let name = &rest[1..end];
            if name.is_empty() {
                return Err(DomHostError::Syntax(format!("bad selector {selector}")));
            }
            match marker {
                '#' => compound.id = Some(name.to_owned()),
                '.' => compound.classes.push(name.to_owned()),
                _ => {
                    return Err(DomHostError::Syntax(format!(
                        "unsupported selector {selector}"
                    )));
                }
            }
            rest = &rest[end..];
        }
        Ok(compound)
    }
}

fn is_selector_marker(character: char) -> bool {
    character == '#' || character == '.'
}

fn escape(text: &str, attribute: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if attribute => out.push_str("&quot;"),
            other => out.push(other),
        }
    }
    out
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

/// One document for the `DOM` domain tests: mixed elements, text, nesting.
fn live_document() -> FakeDocument {
    fake_document(
        10,
        vec![
            document_node(10, &[11]),
            element_node(11, "html", &[], &[12]),
            element_node(12, "body", &[("id", "root")], &[13, 15, 19, 18]),
            element_node(13, "p", &[("id", "live"), ("class", "copy intro")], &[14]),
            text_node(14, "Live"),
            element_node(15, "div", &[("class", "item")], &[16]),
            element_node(16, "span", &[("class", "badge")], &[17]),
            text_node(17, "Badge"),
            element_node(18, "p", &[("class", "tail")], &[]),
            element_node(19, "em", &[], &[20]),
            text_node(20, "1 < 2 & 3"),
        ],
    )
}

fn attached() -> Result<Session, String> {
    let mut session = session()?;
    session.attach_document(Box::new(live_document()));
    Ok(session)
}

pub(super) fn array_at<'value>(
    value: &'value Json,
    path: &[&str],
) -> Result<&'value [Json], String> {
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

fn child_at<'value>(
    value: &'value Json,
    path: &[&str],
    index: usize,
) -> Result<&'value Json, String> {
    array_at(value, path)?
        .get(index)
        .ok_or_else(|| format!("missing child {index}"))
}

/// The `p#live` element under `html > body`.
fn live_paragraph(root: &Json) -> Result<&Json, String> {
    let html = only_child(root, &["children"])?;
    let body = only_child(html, &["children"])?;
    child_at(body, &["children"], 0)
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

#[test]
fn dom_query_selectors_delegate_to_the_bridge() -> Result<(), String> {
    let mut session = attached()?;

    let found = parsed(&session.cdp(
        r##"{"id":31,"method":"DOM.querySelector","params":{"nodeId":10,"selector":"#live"}}"##,
    ))?;
    assert_eq!(number_at(&found, &["result", "nodeId"])?, "13");

    // Spec: WHATWG DOM §4.2.6 — the scope's descendants only.
    let scoped = parsed(&session.cdp(
        r##"{"id":32,"method":"DOM.querySelector","params":{"nodeId":15,"selector":"#live"}}"##,
    ))?;
    assert_eq!(number_at(&scoped, &["result", "nodeId"])?, "0");

    let compound = parsed(&session.cdp(
        r#"{"id":33,"method":"DOM.querySelector","params":{"nodeId":15,"selector":"span.badge"}}"#,
    ))?;
    assert_eq!(number_at(&compound, &["result", "nodeId"])?, "16");

    let all = parsed(&session.cdp(
        r#"{"id":34,"method":"DOM.querySelectorAll","params":{"nodeId":12,"selector":"p"}}"#,
    ))?;
    assert_eq!(
        array_at(&all, &["result", "nodeIds"])?,
        [Json::Number("13".to_owned()), Json::Number("18".to_owned())]
    );

    let tagged = parsed(&session.cdp(
        r#"{"id":35,"method":"DOM.querySelectorAll","params":{"nodeId":10,"selector":"*"}}"#,
    ))?;
    let tagged = array_at(&tagged, &["result", "nodeIds"])?;
    assert_eq!(tagged.len(), 7, "{tagged:?}");

    // An invalid selector is a bridge `SyntaxError`, reported as a CDP error.
    let invalid = parsed(&session.cdp(
        r#"{"id":36,"method":"DOM.querySelector","params":{"nodeId":10,"selector":"div > p"}}"#,
    ))?;
    assert_eq!(number_at(&invalid, &["error", "code"])?, "-32000");
    let message = string_at(&invalid, &["error", "message"])?;
    assert!(message.contains("DOM.querySelector"), "{message}");
    assert!(message.contains("unsupported"), "{message}");

    let unknown = parsed(&session.cdp(
        r#"{"id":37,"method":"DOM.querySelectorAll","params":{"nodeId":99,"selector":"p"}}"#,
    ))?;
    assert_eq!(number_at(&unknown, &["error", "code"])?, "-32000");
    let message = string_at(&unknown, &["error", "message"])?;
    assert!(message.contains("99"), "{message}");
    Ok(())
}

#[test]
fn dom_query_selectors_require_params_and_a_document() -> Result<(), String> {
    let mut detached = session()?;
    let no_document = parsed(
        &detached
            .cdp(r#"{"id":41,"method":"DOM.querySelector","params":{"nodeId":10,"selector":"p"}}"#),
    )?;
    assert_eq!(number_at(&no_document, &["error", "code"])?, "-32000");
    assert_eq!(
        string_at(&no_document, &["error", "message"])?,
        "no runtime document attached"
    );

    let mut session = attached()?;
    let no_selector = parsed(
        &session.cdp(r#"{"id":42,"method":"DOM.querySelectorAll","params":{"nodeId":10}}"#),
    )?;
    assert_eq!(number_at(&no_selector, &["error", "code"])?, "-32602");
    assert_eq!(
        string_at(&no_selector, &["error", "message"])?,
        "DOM.querySelectorAll requires params.selector"
    );

    let no_node = parsed(
        &session.cdp(r#"{"id":43,"method":"DOM.querySelector","params":{"selector":"p"}}"#),
    )?;
    assert_eq!(number_at(&no_node, &["error", "code"])?, "-32602");
    assert_eq!(
        string_at(&no_node, &["error", "message"])?,
        "DOM.querySelector requires params.nodeId"
    );
    Ok(())
}

#[test]
fn dom_get_outer_html_reports_the_bridge_serialization() -> Result<(), String> {
    let mut session = attached()?;

    let element =
        parsed(&session.cdp(r#"{"id":51,"method":"DOM.getOuterHTML","params":{"nodeId":13}}"#))?;
    assert_eq!(
        string_at(&element, &["result", "outerHTML"])?,
        r#"<p id="live" class="copy intro">Live</p>"#
    );

    // Spec: CDP accepts `backendNodeId` where `nodeId` is accepted; both map
    // to the same bridge handle.
    let backend = parsed(
        &session.cdp(r#"{"id":52,"method":"DOM.getOuterHTML","params":{"backendNodeId":15}}"#),
    )?;
    assert_eq!(
        string_at(&backend, &["result", "outerHTML"])?,
        r#"<div class="item"><span class="badge">Badge</span></div>"#
    );

    let text =
        parsed(&session.cdp(r#"{"id":53,"method":"DOM.getOuterHTML","params":{"nodeId":14}}"#))?;
    assert_eq!(string_at(&text, &["result", "outerHTML"])?, "Live");

    let escaped =
        parsed(&session.cdp(r#"{"id":54,"method":"DOM.getOuterHTML","params":{"nodeId":19}}"#))?;
    assert_eq!(
        string_at(&escaped, &["result", "outerHTML"])?,
        "<em>1 &lt; 2 &amp; 3</em>"
    );

    let unknown =
        parsed(&session.cdp(r#"{"id":55,"method":"DOM.getOuterHTML","params":{"nodeId":99}}"#))?;
    assert_eq!(number_at(&unknown, &["error", "code"])?, "-32000");

    let missing = parsed(&session.cdp(r#"{"id":56,"method":"DOM.getOuterHTML","params":{}}"#))?;
    assert_eq!(number_at(&missing, &["error", "code"])?, "-32602");
    Ok(())
}

#[test]
fn dom_set_attribute_value_mutates_the_tree() -> Result<(), String> {
    let mut session = attached()?;

    let set = parsed(
            &session.cdp(
                r#"{"id":61,"method":"DOM.setAttributeValue","params":{"nodeId":13,"name":"data-live","value":"yes"}}"#,
            ),
        )?;
    assert_eq!(set.field("result"), Some(&Json::Object(Vec::new())));

    let document = parsed(&session.cdp(r#"{"id":62,"method":"DOM.getDocument"}"#))?;
    let root = document
        .field("result")
        .and_then(|result| result.field("root"))
        .ok_or("missing document root")?;
    let paragraph = live_paragraph(root)?;
    assert_eq!(
        array_at(paragraph, &["attributes"])?,
        [
            Json::String("id".to_owned()),
            Json::String("live".to_owned()),
            Json::String("class".to_owned()),
            Json::String("copy intro".to_owned()),
            Json::String("data-live".to_owned()),
            Json::String("yes".to_owned()),
        ]
    );

    // An existing attribute keeps its position and only its value changes.
    let replaced = parsed(
            &session.cdp(
                r#"{"id":63,"method":"DOM.setAttributeValue","params":{"nodeId":13,"name":"class","value":"hero"}}"#,
            ),
        )?;
    assert!(replaced.field("error").is_none(), "{replaced:?}");
    let document = parsed(&session.cdp(r#"{"id":64,"method":"DOM.getDocument"}"#))?;
    let root = document
        .field("result")
        .and_then(|result| result.field("root"))
        .ok_or("missing document root")?;
    let paragraph = live_paragraph(root)?;
    assert_eq!(
        array_at(paragraph, &["attributes"])?,
        [
            Json::String("id".to_owned()),
            Json::String("live".to_owned()),
            Json::String("class".to_owned()),
            Json::String("hero".to_owned()),
            Json::String("data-live".to_owned()),
            Json::String("yes".to_owned()),
        ]
    );

    let text = parsed(
            &session.cdp(
                r#"{"id":65,"method":"DOM.setAttributeValue","params":{"nodeId":14,"name":"id","value":"x"}}"#,
            ),
        )?;
    assert_eq!(number_at(&text, &["error", "code"])?, "-32000");

    let no_value =
        parsed(&session.cdp(
            r#"{"id":66,"method":"DOM.setAttributeValue","params":{"nodeId":13,"name":"id"}}"#,
        ))?;
    assert_eq!(number_at(&no_value, &["error", "code"])?, "-32602");
    assert_eq!(
        string_at(&no_value, &["error", "message"])?,
        "DOM.setAttributeValue requires params.value"
    );
    Ok(())
}

#[test]
fn dom_remove_node_detaches_the_subtree() -> Result<(), String> {
    let mut session = attached()?;

    let before = parsed(&session.cdp(r#"{"id":71,"method":"DOM.getDocument"}"#))?;
    assert!(contains_string(&before, "tail"));

    let removed =
        parsed(&session.cdp(r#"{"id":72,"method":"DOM.removeNode","params":{"nodeId":18}}"#))?;
    assert_eq!(removed.field("result"), Some(&Json::Object(Vec::new())));

    let after = parsed(&session.cdp(r#"{"id":73,"method":"DOM.getDocument"}"#))?;
    let root = after
        .field("result")
        .and_then(|result| result.field("root"))
        .ok_or("missing document root")?;
    assert!(!contains_string(root, "tail"));
    let body = only_child(only_child(root, &["children"])?, &["children"])?;
    assert_eq!(number_at(body, &["childNodeCount"])?, "3");

    // A detached node has no parent, so a second removal fails.
    let twice =
        parsed(&session.cdp(r#"{"id":74,"method":"DOM.removeNode","params":{"nodeId":18}}"#))?;
    assert_eq!(number_at(&twice, &["error", "code"])?, "-32000");
    let message = string_at(&twice, &["error", "message"])?;
    assert!(message.contains("no parent"), "{message}");

    // The document is not removable.
    let document =
        parsed(&session.cdp(r#"{"id":75,"method":"DOM.removeNode","params":{"nodeId":10}}"#))?;
    assert_eq!(number_at(&document, &["error", "code"])?, "-32000");

    let unknown =
        parsed(&session.cdp(r#"{"id":76,"method":"DOM.removeNode","params":{"nodeId":99}}"#))?;
    assert_eq!(number_at(&unknown, &["error", "code"])?, "-32000");
    Ok(())
}

#[test]
fn dom_request_child_nodes_emits_set_child_nodes() -> Result<(), String> {
    let mut session = attached()?;

    let requested = parsed(
        &session.cdp(r#"{"id":81,"method":"DOM.requestChildNodes","params":{"nodeId":12}}"#),
    )?;
    assert_eq!(requested.field("result"), Some(&Json::Object(Vec::new())));

    let events = session.take_events();
    assert_eq!(events.len(), 1);
    let event = parsed(&events[0])?;
    assert_eq!(string_at(&event, &["method"])?, "DOM.setChildNodes");
    assert_eq!(number_at(&event, &["params", "parentId"])?, "12");
    let nodes = array_at(&event, &["params", "nodes"])?;
    assert_eq!(
        nodes
            .iter()
            .map(|node| number_at(node, &["nodeId"]))
            .collect::<Result<Vec<String>, String>>()?,
        ["13", "15", "19", "18"]
    );
    assert_eq!(number_at(&nodes[0], &["childNodeCount"])?, "1");
    assert_eq!(number_at(&nodes[3], &["childNodeCount"])?, "0");
    assert!(nodes[0].field("children").is_none());
    assert_eq!(
        array_at(&nodes[0], &["attributes"])?,
        [
            Json::String("id".to_owned()),
            Json::String("live".to_owned()),
            Json::String("class".to_owned()),
            Json::String("copy intro".to_owned()),
        ]
    );

    // Events drain: nothing is reported twice.
    assert_eq!(session.take_events().len(), 0);

    // Spec: CDP `depth` counts levels below the requested node, `-1` is all.
    let shallow = parsed(
        &session
            .cdp(r#"{"id":82,"method":"DOM.requestChildNodes","params":{"nodeId":12,"depth":2}}"#),
    )?;
    assert!(shallow.field("error").is_none(), "{shallow:?}");
    let event = parsed(&session.take_events()[0])?;
    let nodes = array_at(&event, &["params", "nodes"])?;
    assert_eq!(
        nodes
            .iter()
            .map(|node| number_at(node, &["nodeId"]))
            .collect::<Result<Vec<String>, String>>()?,
        ["13", "14", "15", "16", "19", "20", "18"]
    );

    let deep = parsed(
            &session.cdp(
                r#"{"id":83,"method":"DOM.requestChildNodes","params":{"nodeId":15,"depth":-1,"pierce":false}}"#,
            ),
        )?;
    assert!(deep.field("error").is_none(), "{deep:?}");
    let event = parsed(&session.take_events()[0])?;
    let nodes = array_at(&event, &["params", "nodes"])?;
    assert_eq!(
        nodes
            .iter()
            .map(|node| number_at(node, &["nodeId"]))
            .collect::<Result<Vec<String>, String>>()?,
        ["16", "17"]
    );

    let zero = parsed(
        &session
            .cdp(r#"{"id":84,"method":"DOM.requestChildNodes","params":{"nodeId":12,"depth":0}}"#),
    )?;
    assert_eq!(number_at(&zero, &["error", "code"])?, "-32602");

    let negative = parsed(
        &session
            .cdp(r#"{"id":85,"method":"DOM.requestChildNodes","params":{"nodeId":12,"depth":-2}}"#),
    )?;
    assert_eq!(number_at(&negative, &["error", "code"])?, "-32602");

    let unknown = parsed(
        &session.cdp(r#"{"id":86,"method":"DOM.requestChildNodes","params":{"nodeId":99}}"#),
    )?;
    assert_eq!(number_at(&unknown, &["error", "code"])?, "-32000");
    assert_eq!(session.take_events().len(), 0);
    Ok(())
}

#[test]
fn noop_commands_return_explicit_errors() -> Result<(), String> {
    let mut session = session()?;
    let cdp_noops = [
        r#"{"id":1,"method":"Browser.setWindowBounds","params":{"windowId":1,"bounds":{"width":800}}}"#,
        r#"{"id":2,"method":"Browser.close"}"#,
        r#"{"id":3,"method":"Target.detachFromTarget","params":{"sessionId":"s1"}}"#,
        r#"{"id":4,"method":"Target.activateTarget","params":{"targetId":"t1"}}"#,
        r#"{"id":5,"method":"Target.sendMessageToTarget","params":{"targetId":"t1","message":"{}"}}"#,
        r#"{"id":6,"method":"Page.setLifecycleEventsEnabled","params":{"enabled":true}}"#,
        r#"{"id":7,"method":"Page.setBypassCSP","params":{"enabled":true}}"#,
        r#"{"id":8,"method":"Page.bringToFront"}"#,
        r#"{"id":9,"method":"Page.handleJavaScriptDialog","params":{"accept":true}}"#,
        r#"{"id":10,"method":"Page.stopLoading"}"#,
        r#"{"id":11,"method":"Page.startScreencast"}"#,
        r#"{"id":12,"method":"Page.stopScreencast"}"#,
        r#"{"id":13,"method":"Page.setDownloadBehavior","params":{"behavior":"deny"}}"#,
        r#"{"id":14,"method":"Page.setDocumentContent","params":{"frameId":"f1","html":"<p>x</p>"}}"#,
        r#"{"id":15,"method":"Page.captureScreenshot"}"#,
        r#"{"id":16,"method":"Page.createIsolatedWorld","params":{"frameId":"f1"}}"#,
        r#"{"id":17,"method":"Runtime.releaseObject","params":{"objectId":"o1"}}"#,
        r#"{"id":19,"method":"Runtime.discardConsoleEntries"}"#,
        r#"{"id":20,"method":"Runtime.setCustomObjectFormatterEnabled","params":{"enabled":true}}"#,
        r#"{"id":22,"method":"Runtime.terminateExecution"}"#,
        r#"{"id":23,"method":"Runtime.addBinding","params":{"name":"b"}}"#,
        r#"{"id":24,"method":"Runtime.removeBinding","params":{"name":"b"}}"#,
        r#"{"id":25,"method":"DOM.hideHighlight"}"#,
        r#"{"id":26,"method":"DOM.showHighlight"}"#,
        r#"{"id":28,"method":"Network.setBypassServiceWorker","params":{"bypass":true}}"#,
        r#"{"id":29,"method":"Network.setBlockedURLs","params":{"urls":[]}}"#,
        r#"{"id":30,"method":"Network.setExtraHTTPHeaders","params":{"headers":{}}}"#,
        r#"{"id":31,"method":"Network.setUserAgentOverride","params":{"userAgent":"x"}}"#,
        r#"{"id":32,"method":"Network.emulateNetworkConditions","params":{"offline":false}}"#,
        r#"{"id":33,"method":"Network.setCookie","params":{"name":"a","value":"b"}}"#,
        r#"{"id":34,"method":"Network.deleteCookie","params":{"name":"a"}}"#,
        r#"{"id":35,"method":"Network.clearBrowserCache"}"#,
        r#"{"id":36,"method":"Network.clearBrowserCookies"}"#,
        r#"{"id":37,"method":"Network.getCookies","params":{"urls":["https://example.test"]}}"#,
        r#"{"id":38,"method":"Network.getAllCookies"}"#,
        r#"{"id":39,"method":"Network.setRequestInterception","params":{"patterns":[]}}"#,
        r#"{"id":40,"method":"Network.setAttachDebugStack","params":{"enabled":true}}"#,
        r#"{"id":41,"method":"Network.getRequestPostData","params":{"requestId":"r1"}}"#,
        r#"{"id":42,"method":"Fetch.enable"}"#,
        r#"{"id":44,"method":"Fetch.continueRequest","params":{"requestId":"r1"}}"#,
        r#"{"id":45,"method":"Fetch.continueWithAuth","params":{"requestId":"r1"}}"#,
        r#"{"id":46,"method":"Fetch.continueResponse","params":{"requestId":"r1"}}"#,
        r#"{"id":47,"method":"Fetch.fulfillRequest","params":{"requestId":"r1"}}"#,
        r#"{"id":48,"method":"Fetch.failRequest","params":{"requestId":"r1"}}"#,
        r#"{"id":49,"method":"Emulation.setDeviceMetricsOverride","params":{"width":800,"height":600}}"#,
        r#"{"id":50,"method":"Emulation.setEmulatedMedia","params":{"media":"print"}}"#,
        r#"{"id":51,"method":"Emulation.setUserAgentOverride","params":{"userAgent":"x"}}"#,
        r#"{"id":52,"method":"Emulation.setCPUThrottlingRate","params":{"rate":4}}"#,
        r#"{"id":53,"method":"Input.dispatchMouseEvent","params":{"type":"mousePressed","x":4,"y":5,"button":"left"}}"#,
        r#"{"id":54,"method":"Input.dispatchKeyEvent","params":{"type":"keyDown","key":"Enter"}}"#,
        r#"{"id":55,"method":"Input.insertText","params":{"text":"hello"}}"#,
        r#"{"id":56,"method":"Input.dispatchTouchEvent","params":{"type":"touchStart","touchPoints":[]}}"#,
        r#"{"id":57,"method":"Input.synthesizeScrollGesture","params":{"x":1,"y":2}}"#,
        r#"{"id":58,"method":"Input.setIgnoreInputEvents","params":{"ignore":true}}"#,
        r#"{"id":59,"method":"Input.dispatchDragEvent","params":{"type":"dragEnter"}}"#,
        r#"{"id":60,"method":"Debugger.setBreakpoint","params":{}}"#,
        r#"{"id":61,"method":"Debugger.setBreakpointByUrl","params":{}}"#,
        r#"{"id":62,"method":"Debugger.removeBreakpoint","params":{"breakpointId":"bp-1"}}"#,
        r#"{"id":63,"method":"Debugger.getScriptSource","params":{"scriptId":"s1"}}"#,
        r#"{"id":64,"method":"Debugger.getPossibleBreakpoints","params":{}}"#,
        r#"{"id":65,"method":"Debugger.setScriptSource","params":{}}"#,
        r#"{"id":66,"method":"Debugger.setBreakpointsActive","params":{"active":false}}"#,
        r#"{"id":67,"method":"Debugger.setSkipAllPauses","params":{"skip":true}}"#,
        r#"{"id":68,"method":"Debugger.setPauseOnExceptions","params":{"state":"all"}}"#,
        r#"{"id":69,"method":"Debugger.setBlackboxPatterns","params":{"patterns":[]}}"#,
        r#"{"id":70,"method":"Debugger.setAsyncCallStackDepth","params":{"maxDepth":8}}"#,
        r#"{"id":71,"method":"Debugger.continueToLocation","params":{}}"#,
        r#"{"id":72,"method":"Debugger.restartFrame","params":{}}"#,
        r#"{"id":75,"method":"Performance.setTimeDomain","params":{"timeDomain":"threadTicks"}}"#,
        r#"{"id":80,"method":"Log.startViolationsReport","params":{"config":[]}}"#,
        r#"{"id":81,"method":"Security.enable"}"#,
        r#"{"id":82,"method":"Security.disable"}"#,
        r#"{"id":83,"method":"Security.setIgnoreCertificateErrors","params":{"ignore":true}}"#,
        r#"{"id":84,"method":"Tracing.start"}"#,
        r#"{"id":85,"method":"Tracing.end"}"#,
        r#"{"id":86,"method":"Tracing.getCategories"}"#,
        r#"{"id":87,"method":"Tracing.requestMemoryDump"}"#,
        r#"{"id":88,"method":"HeapProfiler.enable"}"#,
        r#"{"id":89,"method":"HeapProfiler.disable"}"#,
        r#"{"id":90,"method":"HeapProfiler.collectGarbage"}"#,
        r#"{"id":91,"method":"HeapProfiler.startTrackingHeapObjects"}"#,
        r#"{"id":92,"method":"HeapProfiler.stopTrackingHeapObjects"}"#,
        r#"{"id":93,"method":"ServiceWorker.enable"}"#,
        r#"{"id":94,"method":"ServiceWorker.disable"}"#,
        r#"{"id":95,"method":"ServiceWorker.skipWaiting"}"#,
        r#"{"id":96,"method":"ServiceWorker.stopAllWorkers"}"#,
        r#"{"id":97,"method":"Overlay.enable"}"#,
        r#"{"id":98,"method":"Overlay.disable"}"#,
        r#"{"id":99,"method":"Overlay.hideHighlight"}"#,
        r#"{"id":100,"method":"Inspector.enable"}"#,
        r#"{"id":101,"method":"Inspector.disable"}"#,
        r#"{"id":102,"method":"Storage.getUsageAndQuota","params":{"origin":"https://example.test"}}"#,
        r#"{"id":103,"method":"Storage.clearDataForOrigin","params":{"origin":"https://example.test"}}"#,
        r#"{"id":104,"method":"Target.createTarget","params":{"url":"https://example.test"}}"#,
        r#"{"id":105,"method":"Target.closeTarget","params":{"targetId":"aux-target-1"}}"#,
        r#"{"id":106,"method":"Debugger.resume"}"#,
        r#"{"id":107,"method":"Debugger.stepOver"}"#,
        r#"{"id":108,"method":"Debugger.stepInto"}"#,
        r#"{"id":109,"method":"Debugger.stepOut"}"#,
        r#"{"id":110,"method":"Debugger.pause"}"#,
    ];
    for req in cdp_noops {
        let resp = parsed(&session.cdp(req))?;
        assert!(
            resp.field("error").is_some(),
            "expected explicit error for no-op CDP command {req}, got {resp:?}"
        );
    }

    let bidi_noops = [
        r#"{"id":1,"method":"browsingContext.captureScreenshot","params":{"context":"aux-context-1"}}"#,
        r#"{"id":2,"method":"browsingContext.setBypassCSP","params":{"context":"aux-context-1"}}"#,
        r#"{"id":3,"method":"browsingContext.handleUserPrompt","params":{"context":"aux-context-1"}}"#,
        r#"{"id":4,"method":"input.performActions","params":{"context":"aux-context-1","actions":[]}}"#,
        r#"{"id":5,"method":"input.releaseActions","params":{"context":"aux-context-1"}}"#,
        r#"{"id":6,"method":"input.setFiles","params":{"context":"aux-context-1","files":[]}}"#,
        r#"{"id":7,"method":"script.disown","params":{"handles":[]}}"#,
        r#"{"id":8,"method":"script.removePreloadScript","params":{"script":"preload-1"}}"#,
        r#"{"id":9,"method":"script.getPreloadScripts","params":{}}"#,
        r#"{"id":10,"method":"network.addIntercept","params":{"phases":["beforeRequestSent"]}}"#,
        r#"{"id":11,"method":"network.removeIntercept","params":{"intercept":"i1"}}"#,
        r#"{"id":12,"method":"network.continueRequest","params":{"request":"r1"}}"#,
        r#"{"id":13,"method":"network.continueResponse","params":{"request":"r1"}}"#,
        r#"{"id":14,"method":"network.failRequest","params":{"request":"r1"}}"#,
        r#"{"id":15,"method":"network.provideResponse","params":{"request":"r1"}}"#,
        r#"{"id":16,"method":"network.setCacheBehavior","params":{"cacheBehavior":"bypass"}}"#,
        r#"{"id":17,"method":"storage.getCookies","params":{}}"#,
        r#"{"id":18,"method":"storage.setCookie","params":{}}"#,
        r#"{"id":19,"method":"storage.deleteCookies","params":{}}"#,
        r#"{"id":20,"method":"browser.close","params":{}}"#,
    ];
    for req in bidi_noops {
        let resp = parsed(&session.bidi(req))?;
        assert_eq!(
            string_at(&resp, &["type"])?,
            "error",
            "expected explicit error for no-op BiDi command {req}, got {resp:?}"
        );
    }
    Ok(())
}

/// `Runtime.runIfWaitingForDebugger`, `Log.*` and `Performance.*` used to be
/// in the explicit-error list above; they are real now, so this asserts their
/// observable behaviour instead (no silent no-op: `Log.clear` still errors
/// while the domain is off, and `Performance.getMetrics` reports values only
/// while enabled).
#[test]
fn debugger_resume_log_and_performance_are_real() -> Result<(), String> {
    let mut session = session()?;
    let run = parsed(&session.cdp(r#"{"id":1,"method":"Runtime.runIfWaitingForDebugger"}"#))?;
    assert!(
        run.field("error").is_none(),
        "nothing waits, so this succeeds"
    );

    let clear_off = parsed(&session.cdp(r#"{"id":2,"method":"Log.clear"}"#))?;
    assert!(
        clear_off.field("error").is_some(),
        "Log.clear needs Log.enable"
    );
    let enable = parsed(&session.cdp(r#"{"id":3,"method":"Log.enable"}"#))?;
    assert!(enable.field("error").is_none());
    let clear_on = parsed(&session.cdp(r#"{"id":4,"method":"Log.clear"}"#))?;
    assert!(clear_on.field("error").is_none());
    let disable = parsed(&session.cdp(r#"{"id":5,"method":"Log.disable"}"#))?;
    assert!(disable.field("error").is_none());

    let cache =
        parsed(&session.cdp(
            r#"{"id":30,"method":"Network.setCacheDisabled","params":{"cacheDisabled":true}}"#,
        ))?;
    assert!(cache.field("error").is_none(), "no cache exists to disable");
    let cache_missing = parsed(&session.cdp(r#"{"id":31,"method":"Network.setCacheDisabled"}"#))?;
    assert!(
        cache_missing.field("error").is_some(),
        "cacheDisabled is required"
    );
    let fetch_off = parsed(&session.cdp(r#"{"id":32,"method":"Fetch.disable"}"#))?;
    assert!(
        fetch_off.field("error").is_none(),
        "interception is already off"
    );
    let fetch_on = parsed(&session.cdp(r#"{"id":33,"method":"Fetch.enable"}"#))?;
    assert!(
        fetch_on.field("error").is_some(),
        "interception cannot be enabled yet"
    );

    let disabled = parsed(&session.cdp(r#"{"id":6,"method":"Performance.getMetrics"}"#))?;
    let empty = metric_names(&disabled)?;
    assert!(empty.is_empty(), "no metrics before Performance.enable");
    let enable = parsed(&session.cdp(r#"{"id":7,"method":"Performance.enable"}"#))?;
    assert!(enable.field("error").is_none());
    let enabled = parsed(&session.cdp(r#"{"id":8,"method":"Performance.getMetrics"}"#))?;
    let names = metric_names(&enabled)?;
    for expected in ["Timestamp", "Documents", "JSHeapTotalSize"] {
        assert!(
            names.iter().any(|n| n == expected),
            "missing metric {expected}"
        );
    }
    Ok(())
}

fn metric_names(reply: &Json) -> Result<Vec<String>, String> {
    let metrics = reply
        .field("result")
        .and_then(|r| r.field("metrics"))
        .ok_or_else(|| "Performance.getMetrics must return result.metrics".to_owned())?;
    let Json::Array(items) = metrics else {
        return Err("result.metrics must be an array".to_owned());
    };
    Ok(items
        .iter()
        .filter_map(|m| m.field("name").and_then(Json::as_str).map(str::to_owned))
        .collect())
}
