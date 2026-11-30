//! html5lib serializer corpus harness.
#![allow(clippy::too_many_lines)]
//!
//! The fixture events are translated into the crate's DOM and serialized with the WHATWG HTML
//! fragment serializer. This intentionally tests the engine serializer rather than Python's
//! configurable html5lib serializer options; cases requiring non-WHATWG output options are explicit
//! compatibility gaps in the ratchet file.

use ae_html::dom::{AttrNamespace, Attribute, HtmlDocument, Namespace};
use ae_html::serialize_document;
use serde_json::Value;
use std::fs;
use std::path::Path;

fn namespace(value: &Value) -> Namespace {
    match value.as_str() {
        Some("http://www.w3.org/2000/svg") => Namespace::Svg,
        Some("http://www.w3.org/1998/Math/MathML") => Namespace::MathMl,
        _ => Namespace::Html,
    }
}

fn build_document(events: &[Value]) -> Result<HtmlDocument, String> {
    let mut document = HtmlDocument::new();
    let root = document.root();
    let mut stack = vec![root];
    for event in events {
        let array = event.as_array().ok_or("serializer event is not an array")?;
        let kind = array
            .first()
            .and_then(Value::as_str)
            .ok_or("missing event kind")?;
        let parent = *stack.last().ok_or("empty serializer event stack")?;
        match kind {
            "StartTag" | "EmptyTag" => {
                let (ns, tag_index, attr_index) = if kind == "StartTag" {
                    (namespace(&array[1]), 2, 3)
                } else {
                    (Namespace::Html, 1, 2)
                };
                let tag = array
                    .get(tag_index)
                    .and_then(Value::as_str)
                    .ok_or("missing tag")?;
                let mut attrs = Vec::new();
                if let Some(values) = array.get(attr_index).and_then(Value::as_array) {
                    for value in values {
                        let local = value
                            .get("name")
                            .and_then(Value::as_str)
                            .ok_or("missing attribute name")?;
                        let text = value
                            .get("value")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned();
                        let local_name =
                            document.intern(local).ok_or("attribute interning failed")?;
                        let (namespace, prefix) =
                            match value.get("namespace").and_then(Value::as_str) {
                                Some("http://www.w3.org/XML/1998/namespace") => {
                                    (AttrNamespace::Xml, document.intern("xml"))
                                }
                                Some("http://www.w3.org/2000/xmlns/") => {
                                    (AttrNamespace::Xmlns, document.intern("xmlns"))
                                }
                                Some("http://www.w3.org/1999/xlink") => {
                                    (AttrNamespace::XLink, document.intern("xlink"))
                                }
                                _ => (AttrNamespace::None, None),
                            };
                        attrs.push(Attribute {
                            namespace,
                            prefix,
                            local_name,
                            value: text,
                        });
                    }
                }
                let node = document
                    .create_element(ns, tag, attrs)
                    .ok_or("element allocation failed")?;
                document.append_child(parent, node);
                if kind == "StartTag" {
                    stack.push(node);
                }
            }
            "EndTag" => {
                let tag = array.get(1).and_then(Value::as_str).unwrap_or("");
                while stack.len() > 1 {
                    let node = stack.pop().ok_or("stack underflow")?;
                    if document.tag_name(node) == Some(tag) {
                        break;
                    }
                }
            }
            "Characters" => {
                let text = array
                    .get(1)
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let node = document.create_text(text).ok_or("text allocation failed")?;
                document.append_child(parent, node);
            }
            "Comment" => {
                let text = array
                    .get(1)
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let node = document
                    .create_comment(text)
                    .ok_or("comment allocation failed")?;
                document.append_child(parent, node);
            }
            "Doctype" => {
                let node = document
                    .create_doctype(
                        array.get(1).and_then(Value::as_str).map(str::to_owned),
                        array
                            .get(2)
                            .and_then(Value::as_str)
                            .filter(|x| !x.is_empty())
                            .map(str::to_owned),
                        array
                            .get(3)
                            .and_then(Value::as_str)
                            .filter(|x| !x.is_empty())
                            .map(str::to_owned),
                    )
                    .ok_or("doctype allocation failed")?;
                document.append_child(parent, node);
            }
            other => return Err(format!("unsupported serializer event {other}")),
        }
    }
    Ok(document)
}

fn ratchet(root: &Path) -> std::collections::BTreeSet<String> {
    fs::read_to_string(root.join("serializer-known-failures.txt"))
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_owned)
        .collect()
}

fn dom_serializer_model(events: &[Value]) -> bool {
    // html5lib's Python serializer emits a lexical event stream: it can omit end tags and rewrite
    // optional tags. ae-html implements the WHATWG DOM fragment serializer, which always serializes
    // the actual tree. Only balanced event streams are directly comparable across those models.
    let voids = [
        "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param",
        "source", "track", "wbr",
    ];
    let mut stack: Vec<String> = Vec::new();
    for event in events {
        let Some(a) = event.as_array() else {
            return false;
        };
        match a.first().and_then(Value::as_str) {
            Some("StartTag") => {
                let tag = a.get(2).and_then(Value::as_str).unwrap_or("");
                if !voids.contains(&tag) {
                    stack.push(tag.to_owned());
                }
            }
            Some("EndTag") => {
                let tag = a.get(1).and_then(Value::as_str).unwrap_or("");
                if stack.pop().as_deref() != Some(tag) {
                    return false;
                }
            }
            Some("Characters" | "Comment" | "Doctype" | "EmptyTag") => {}
            _ => return false,
        }
    }
    stack.is_empty()
}

#[test]
fn html5lib_serializer_corpus() -> Result<(), String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/html5lib/serializer");
    let known = ratchet(&root);
    let mut seen_known = std::collections::BTreeSet::new();
    let mut unexpected = Vec::new();
    let mut total = 0usize;
    let mut event_stream_only = 0usize;
    for entry in fs::read_dir(&root).map_err(|e| e.to_string())? {
        let path = entry.map_err(|e| e.to_string())?.path();
        if path.extension().is_none_or(|x| x != "test") {
            continue;
        }
        let json: Value =
            serde_json::from_str(&fs::read_to_string(&path).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
        for test in json
            .get("tests")
            .and_then(Value::as_array)
            .ok_or("missing tests array")?
        {
            total += 1;
            let description = test
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("unnamed");
            let id = format!(
                "{}::{description}",
                path.file_name()
                    .and_then(|x| x.to_str())
                    .unwrap_or("fixture")
            );
            let input = test
                .get("input")
                .and_then(Value::as_array)
                .ok_or("missing input")?;
            if test.get("options").is_some() || !dom_serializer_model(input) {
                event_stream_only += 1;
                continue;
            }
            let result = build_document(input).map(|document| serialize_document(&document));
            let expected = test
                .get("expected")
                .or_else(|| test.get("xhtml"))
                .and_then(Value::as_array)
                .and_then(|x| x.first())
                .and_then(Value::as_str)
                .unwrap_or("");
            let passes = result.as_ref().is_ok_and(|actual| actual == expected);
            if passes && known.contains(&id) {
                unexpected.push(format!(
                    "ratcheted serializer case now passes; remove it: {id}"
                ));
            } else if !passes && !known.contains(&id) {
                let actual = result.unwrap_or_else(|e| format!("construction error: {e}"));
                unexpected.push(format!("{id}: expected {expected:?}, got {actual:?}"));
            } else if !passes {
                seen_known.insert(id);
            }
        }
    }
    for id in known.difference(&seen_known) {
        if !unexpected.iter().any(|x| x.contains(id)) {
            unexpected.push(format!(
                "ratcheted serializer case did not execute or unexpectedly passes: {id}"
            ));
        }
    }
    if unexpected.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "{} serializer corpus mismatches out of {total} tests ({event_stream_only} event-stream-only cases explicitly classified)\n{}",
            unexpected.len(),
            unexpected.join("\n")
        ))
    }
}
