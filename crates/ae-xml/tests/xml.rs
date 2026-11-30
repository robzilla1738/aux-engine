//! Strict XML 1.0 and namespace well-formedness tests.

use ae_xml::{XmlEvent, XmlParser};

#[test]
fn parses_namespaced_document_and_entity() -> Result<(), String> {
    let xml = r#"<?xml version="1.0"?><!DOCTYPE r [<!ENTITY x "expanded">]><r xmlns="urn:default" xmlns:p="urn:p" p:a="v"><p:c>&x;&#x41;</p:c><![CDATA[z]]></r>"#;
    let doc = XmlParser::parse_document(xml).map_err(|e| e.to_string())?;
    let root = doc.root_element().ok_or("missing root")?;
    let root_el = doc.element(root).ok_or("root is not element")?;
    if root_el.name.namespace.as_deref() != Some("urn:default") {
        return Err(format!("wrong root ns: {:?}", root_el.name));
    }
    if doc.attribute(root, Some("urn:p"), "a") != Some("v") {
        return Err("missing namespaced attribute".into());
    }
    let child = doc.children(root).first().copied().ok_or("missing child")?;
    if doc.string_value(child) != "expandedA" {
        return Err(format!("wrong text: {}", doc.string_value(child)));
    }
    Ok(())
}

#[test]
fn strict_wellformedness_failures() -> Result<(), String> {
    for input in [
        "<a><b></a></b>",
        "<a x='1' x='2'/>",
        "<p:a/>",
        "<a>&undefined;</a>",
        "<!-- -- --><a/>",
        "<a>text</a><b/>",
        "<a>\0</a>",
    ] {
        if XmlParser::parse_document(input).is_ok() {
            return Err(format!("accepted malformed XML: {input:?}"));
        }
    }
    Ok(())
}

#[test]
fn pull_events_are_streaming_and_balanced() -> Result<(), String> {
    let mut parser = XmlParser::new("<r><a/>text<!--c--><?pi data?></r>");
    let mut events = Vec::new();
    while let Some(event) = parser.next_event().map_err(|e| e.to_string())? {
        events.push(event);
    }
    if !matches!(events.first(), Some(XmlEvent::StartDocument)) {
        return Err("missing start document".into());
    }
    if !matches!(events.last(), Some(XmlEvent::EndDocument)) {
        return Err("missing end document".into());
    }
    let starts = events
        .iter()
        .filter(|e| matches!(e, XmlEvent::StartElement { .. }))
        .count();
    let ends = events
        .iter()
        .filter(|e| matches!(e, XmlEvent::EndElement { .. }))
        .count();
    if starts != ends {
        return Err(format!("unbalanced events {starts}/{ends}"));
    }
    Ok(())
}

#[test]
fn entity_expansion_is_bounded() -> Result<(), String> {
    let xml = "<!DOCTYPE r [<!ENTITY a '1234567890'><!ENTITY b '&a;&a;&a;&a;'><!ENTITY c '&b;&b;&b;&b;'>]><r>&c;</r>";
    let mut parser = XmlParser::new(xml);
    parser.set_entity_expansion_limit(50);
    let mut hit_error = false;
    loop {
        match parser.next_event() {
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(_) => {
                hit_error = true;
                break;
            }
        }
    }
    if !hit_error {
        return Err("entity expansion was not bounded".into());
    }
    Ok(())
}

#[test]
fn general_entities_reparse_as_markup_and_stream_tree_events_match() -> Result<(), String> {
    let xml = r#"<!DOCTYPE r [<!ENTITY x "<b>ok</b>">]><r>pre&x;post</r>"#;
    let mut parser = XmlParser::new(xml);
    let mut events = Vec::new();
    while let Some(event) = parser.next_event().map_err(|e| e.to_string())? {
        events.push(event);
    }
    if !events
        .iter()
        .any(|event| matches!(event, XmlEvent::StartElement { name, .. } if name.local == "b"))
    {
        return Err(format!(
            "entity markup was flattened or missing: {events:?}"
        ));
    }
    let doc = parser.document();
    let root = doc.root_element().ok_or("missing root")?;
    let root_children = doc.children(root);
    if root_children.len() != 3
        || doc
            .element(root_children[1])
            .is_none_or(|e| e.name.local != "b")
    {
        return Err(format!("wrong entity tree shape: {root_children:?}"));
    }
    Ok(())
}

#[test]
fn content_whitespace_comments_and_pis_are_not_dropped() -> Result<(), String> {
    let xml = "<r>  <!--inside--><?xmlfoo data?>  <a/> tail</r><!--epilog-->";
    let mut parser = XmlParser::new(xml);
    let mut events = Vec::new();
    while let Some(event) = parser.next_event().map_err(|e| e.to_string())? {
        events.push(event);
    }
    if !events
        .iter()
        .any(|event| matches!(event, XmlEvent::Text(t) if t == "  "))
    {
        return Err(format!("leading content whitespace missing: {events:?}"));
    }
    if !events
        .iter()
        .any(|event| matches!(event, XmlEvent::Comment(c) if c == "inside"))
    {
        return Err(format!("inside comment missing: {events:?}"));
    }
    if !events.iter().any(|event| matches!(event, XmlEvent::ProcessingInstruction { target, .. } if target == "xmlfoo")) {
        return Err(format!("xmlfoo PI missing: {events:?}"));
    }
    if !events
        .iter()
        .any(|event| matches!(event, XmlEvent::Comment(c) if c == "epilog"))
    {
        return Err(format!("epilog comment missing: {events:?}"));
    }
    let doc = parser.document();
    let root = doc.root_element().ok_or("missing root")?;
    if doc.string_value(root) != "     tail" {
        return Err(format!("wrong text content {:?}", doc.string_value(root)));
    }
    Ok(())
}

#[test]
fn character_reference_whitespace_survives_attribute_normalization() -> Result<(), String> {
    let doc = XmlParser::parse_document("<r a=\"x&#9;y&#xD;z w\"/>").map_err(|e| e.to_string())?;
    let root = doc.root_element().ok_or("missing root")?;
    let value = doc.attribute(root, None, "a").ok_or("missing attr")?;
    if value != "x\ty\rz w" {
        return Err(format!("wrong attribute normalization {value:?}"));
    }
    let literal = XmlParser::parse_document("<r a=\"x\ty\nz\"/>").map_err(|e| e.to_string())?;
    let root = literal.root_element().ok_or("missing root")?;
    if literal.attribute(root, None, "a") != Some("x y z") {
        return Err("literal attribute whitespace was not normalized".into());
    }
    Ok(())
}

#[test]
fn invalid_chars_pi_targets_and_xml_declarations_are_strict() {
    for bad in [
        "<r><!--\0--></r>",
        "<r><?xml version=\"1.0\"?></r>",
        "<?xml version=\"1.0\" junk=\"x\"?><r/>",
        "<?xml encoding=\"UTF-8\" version=\"1.0\"?><r/>",
        "<r><![CDATA[\0]]></r>",
    ] {
        assert!(XmlParser::parse_document(bad).is_err(), "{bad:?} accepted");
    }
    assert!(XmlParser::parse_document("<r><?xmlfoo data?></r>").is_ok());
    assert!(
        XmlParser::parse_document(
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"no\"?><r/>"
        )
        .is_ok()
    );
}

#[test]
fn entity_introducing_markup_into_attribute_is_rejected() {
    let xml = r#"<!DOCTYPE r [<!ENTITY x "<">]><r a="&x;"/>"#;
    assert!(XmlParser::parse_document(xml).is_err());
}
