//! Strict XML 1.0 and namespace well-formedness tests.

use ae_xml::{XmlEvent, XmlParser};
use std::fmt::Write as _;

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

#[test]
fn exponential_entity_graph_is_rejected_before_expansion_work() -> Result<(), String> {
    // Thirty-two doubling stages would produce more than four billion bytes if expanded.
    // A correct implementation must account the graph with memoization and reject before the
    // nested parser constructs the replacement tree.
    let mut declarations = String::from("<!ENTITY e0 'x'>");
    for index in 1..32 {
        let previous = index - 1;
        write!(
            declarations,
            "<!ENTITY e{index} '&e{previous};&e{previous};'>"
        )
        .map_err(|e| e.to_string())?;
    }
    let xml = format!("<!DOCTYPE r [{declarations}]><r>&e31;</r>");
    let mut parser = XmlParser::new(&xml);
    parser.set_entity_expansion_limit(1024);
    let mut error = None;
    loop {
        match parser.next_event() {
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(e) => {
                error = Some(e);
                break;
            }
        }
    }
    let error = error.ok_or("exponential entity expansion was accepted")?;
    if !error.message.contains("entity expansion limit") {
        return Err(format!("wrong entity error: {error}"));
    }
    Ok(())
}

#[test]
fn recursive_entities_are_rejected_during_preaccounting() {
    let xml = "<!DOCTYPE r [<!ENTITY a '&b;'><!ENTITY b '&a;'>]><r>&a;</r>";
    let error = XmlParser::parse_document(xml).err();
    assert!(
        error
            .as_ref()
            .is_some_and(|e| e.message.contains("recursive entity")),
        "{error:?}"
    );
}

#[test]
fn cumulative_entity_expansion_budget_is_enforced_across_references() {
    let xml = "<!DOCTYPE r [<!ENTITY x '0123456789'>]><r>&x;&x;</r>";
    let mut parser = XmlParser::new(xml);
    parser.set_entity_expansion_limit(15);
    let mut error = None;
    loop {
        match parser.next_event() {
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(e) => {
                error = Some(e);
                break;
            }
        }
    }
    assert!(
        error
            .as_ref()
            .is_some_and(|e| e.message.contains("entity expansion limit")),
        "{error:?}"
    );
}

#[test]
fn xmlfoo_pi_at_document_start_and_dtd_misc_do_not_leak() -> Result<(), String> {
    let xml = "<?xmlfoo start?><!DOCTYPE r [<!--dtd-comment--><?dtd-pi data?>]><r/>";
    let mut parser = XmlParser::new(xml);
    let mut events = Vec::new();
    while let Some(event) = parser.next_event().map_err(|e| e.to_string())? {
        events.push(event);
    }
    if !events.iter().any(|event| matches!(event, XmlEvent::ProcessingInstruction { target, .. } if target == "xmlfoo")) {
        return Err(format!("initial xmlfoo PI missing or misparsed: {events:?}"));
    }
    let leaked_comment = events
        .iter()
        .any(|event| matches!(event, XmlEvent::Comment(c) if c == "dtd-comment"));
    let leaked_pi = events.iter().any(|event| {
        matches!(event, XmlEvent::ProcessingInstruction { target, .. } if target == "dtd-pi")
    });
    if leaked_comment || leaked_pi {
        return Err(format!("DTD misc leaked into event stream: {events:?}"));
    }
    let doc = parser.document();
    if doc.children(0).iter().any(|n| {
        doc.comment(*n) == Some("dtd-comment")
            || doc
                .processing_instruction(*n)
                .is_some_and(|(target, _)| target == "dtd-pi")
    }) {
        return Err("DTD misc leaked into document tree".into());
    }
    Ok(())
}

#[test]
fn character_reference_newlines_and_entity_namespace_context_are_preserved() -> Result<(), String> {
    let xml = r#"<!DOCTYPE r [<!ENTITY x "<p:b/>">]><r xmlns:p="urn:p">a&#10;&#xD;<p:c/>&x;</r>"#;
    let doc = XmlParser::parse_document(xml).map_err(|e| e.to_string())?;
    let root = doc.root_element().ok_or("missing root")?;
    if !doc.string_value(root).contains("a\n\r") {
        return Err(format!(
            "referenced newline normalized away: {:?}",
            doc.string_value(root)
        ));
    }
    let entity_element = doc
        .children(root)
        .iter()
        .copied()
        .find(|n| doc.element(*n).is_some_and(|e| e.name.local == "b"))
        .ok_or("entity element missing")?;
    if doc
        .element(entity_element)
        .and_then(|e| e.name.namespace.as_deref())
        != Some("urn:p")
    {
        return Err("entity replacement did not inherit namespace context".into());
    }
    Ok(())
}

#[test]
fn entity_value_references_inside_eventual_comments_and_cdata_are_lexically_validated() {
    let valid = r#"<!DOCTYPE r [<!ENTITY x "<!-- a&amp;b --><![CDATA[c&amp;d]]>">]><r>&x;</r>"#;
    assert!(XmlParser::parse_document(valid).is_ok());
    let invalid = r#"<!DOCTYPE r [<!ENTITY x "<!-- a&b --><![CDATA[c&d]]>">]><r>&x;</r>"#;
    assert!(XmlParser::parse_document(invalid).is_err());
}

#[test]
fn xml_declaration_requires_whitespace_before_standalone() {
    assert!(XmlParser::parse_document("<?xml version=\"1.0\"standalone=\"yes\"?><r/>").is_err());
    assert!(XmlParser::parse_document("<?xml version=\"1.0\" standalone=\"yes\"?><r/>").is_ok());
    assert!(
        XmlParser::parse_document(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"standalone=\"no\"?><r/>"
        )
        .is_err()
    );
    assert!(
        XmlParser::parse_document(
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"no\"?><r/>"
        )
        .is_ok()
    );
}

#[test]
fn xml_name_start_char_ranges_reject_combining_marks_and_noncharacters() {
    for xml in [
        "<\u{0301}></\u{0301}>",
        "<\u{fffe}></\u{fffe}>",
        "<\u{ffff}></\u{ffff}>",
        "<\u{0001}></\u{0001}>",
    ] {
        assert!(XmlParser::parse_document(xml).is_err(), "{xml:?} accepted");
    }
    assert!(XmlParser::parse_document("<\u{00c0}x\u{0301}/>").is_ok());
}

#[test]
fn entity_character_references_are_replaced_before_markup_reparse() -> Result<(), String> {
    let xml = "<!DOCTYPE r [<!ENTITY x \"&#60;b&#62;ok&#60;/b&#62;\">]><r>&x;</r>";
    let doc = XmlParser::parse_document(xml).map_err(|e| e.to_string())?;
    let root = doc.root_element().ok_or("missing root")?;
    if !doc
        .children(root)
        .iter()
        .any(|n| doc.element(*n).is_some_and(|e| e.name.local == "b"))
    {
        return Err("character references did not construct replacement markup".into());
    }
    if doc.string_value(root) != "ok" {
        return Err(format!("wrong entity text: {:?}", doc.string_value(root)));
    }
    Ok(())
}

#[test]
fn parameter_entities_in_entity_values_are_included_in_literal_without_padding()
-> Result<(), String> {
    let xml = "<!DOCTYPE r [<!ENTITY % frag \"<b>ok</b>\"><!ENTITY x \"%frag;\">]><r>&x;</r>";
    let doc = XmlParser::parse_document(xml).map_err(|e| e.to_string())?;
    let root = doc.root_element().ok_or("missing root")?;
    if !doc
        .children(root)
        .iter()
        .any(|n| doc.element(*n).is_some_and(|e| e.name.local == "b"))
    {
        return Err("parameter entity replacement did not construct markup".into());
    }
    if doc.string_value(root) != "ok" {
        return Err(format!(
            "padding leaked into entity value: {:?}",
            doc.string_value(root)
        ));
    }
    Ok(())
}

#[test]
fn general_entity_references_are_bypassed_at_entity_declaration_time() -> Result<(), String> {
    let xml = "<!DOCTYPE r [<!ENTITY inner \"text\"><!ENTITY outer \"&inner;\">]><r>&outer;</r>";
    let doc = XmlParser::parse_document(xml).map_err(|e| e.to_string())?;
    let root = doc.root_element().ok_or("missing root")?;
    if doc.string_value(root) != "text" {
        return Err(format!(
            "nested general entity did not expand on inclusion: {:?}",
            doc.string_value(root)
        ));
    }
    Ok(())
}

#[test]
fn parameter_entity_exponential_expansion_is_bounded() {
    let pe_bomb = r#"<!DOCTYPE r [
        <!ENTITY % p0 "0123456789">
        <!ENTITY % p1 "%p0;%p0;%p0;%p0;%p0;%p0;%p0;%p0;%p0;%p0;">
        <!ENTITY % p2 "%p1;%p1;%p1;%p1;%p1;%p1;%p1;%p1;%p1;%p1;">
        <!ENTITY % p3 "%p2;%p2;%p2;%p2;%p2;%p2;%p2;%p2;%p2;%p2;">
        <!ENTITY % p4 "%p3;%p3;%p3;%p3;%p3;%p3;%p3;%p3;%p3;%p3;">
        <!ENTITY % p5 "%p4;%p4;%p4;%p4;%p4;%p4;%p4;%p4;%p4;%p4;">
    ]><r/>"#;
    let mut parser = XmlParser::new(pe_bomb);
    parser.set_entity_expansion_limit(100);
    let mut error = None;
    loop {
        match parser.next_event() {
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(e) => {
                error = Some(e);
                break;
            }
        }
    }
    assert!(
        error
            .as_ref()
            .is_some_and(|e| e.message.contains("entity expansion limit")),
        "{error:?}"
    );
}

#[test]
fn pi_containing_comment_markers_cannot_bypass_budget_or_recursion() {
    let pi_mask_bomb = r#"<!DOCTYPE r [
        <!ENTITY e0 "0123456789">
        <!ENTITY e1 "<?p <!-- ?>&e0;&e0;&e0;&e0;&e0;&e0;&e0;&e0;&e0;&e0;<?p --> ?>">
        <!ENTITY e2 "<?p <!-- ?>&e1;&e1;&e1;&e1;&e1;&e1;&e1;&e1;&e1;&e1;<?p --> ?>">
        <!ENTITY e3 "<?p <!-- ?>&e2;&e2;&e2;&e2;&e2;&e2;&e2;&e2;&e2;&e2;<?p --> ?>">
    ]><r>&e3;</r>"#;
    let mut parser = XmlParser::new(pi_mask_bomb);
    parser.set_entity_expansion_limit(500);
    let mut error = None;
    loop {
        match parser.next_event() {
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(e) => {
                error = Some(e);
                break;
            }
        }
    }
    assert!(
        error
            .as_ref()
            .is_some_and(|e| e.message.contains("entity expansion limit")),
        "{error:?}"
    );

    let pi_recursion = r#"<!DOCTYPE r [<!ENTITY a "<?p <!-- ?>&a;<?p --> ?>">]><r>&a;</r>"#;
    let err = XmlParser::parse_document(pi_recursion).err();
    assert!(
        err.as_ref()
            .is_some_and(|e| e.message.contains("recursive entity")),
        "{err:?}"
    );
}

#[test]
fn missing_root_missing_whitespace_and_namespace_wellformedness_are_enforced() {
    for bad in [
        "",
        "   \n\t  ",
        "<?xml version=\"1.0\"?><!-- hi -->",
        "<!DOCTYPE r>",
        r#"<r a="1"b="2"/>"#,
        r#"<r><?p"data"?></r>"#,
        r#"<!DOCTYPE r [<?p"data"?>]><r/>"#,
        r#"<r xmlns:a="urn:x"><c xmlns:a=""/></r>"#,
        r#"<r xmlns:a="http://www.w3.org/2000/xmlns/"/>"#,
        r#"<r xmlns="http://www.w3.org/2000/xmlns/"/>"#,
        r#"<r xmlns:xmlns="urn:x"/>"#,
        r#"<r xmlns:a="http://www.w3.org/XML/1998/namespace"/>"#,
    ] {
        assert!(XmlParser::parse_document(bad).is_err(), "{bad:?} accepted");
    }
    assert!(XmlParser::parse_document("<r><?p?></r>").is_ok());
    assert!(XmlParser::parse_document("<r><?p data?></r>").is_ok());
    assert!(XmlParser::parse_document(r#"<r xmlns="urn:x"><c xmlns=""/></r>"#).is_ok());
    assert!(XmlParser::parse_document(r#"<r xml:lang="en"/>"#).is_ok());
}

#[test]
fn predefined_lt_indirection_in_attribute_value_is_allowed() -> Result<(), String> {
    let xml = r#"<!DOCTYPE r [<!ENTITY lt_ent "&lt;">]><r a="&lt_ent;"/>"#;
    let doc = XmlParser::parse_document(xml).map_err(|e| e.to_string())?;
    let root = doc.root_element().ok_or("missing root")?;
    if doc.attribute(root, None, "a") != Some("<") {
        return Err(format!(
            "unexpected attribute value: {:?}",
            doc.attribute(root, None, "a")
        ));
    }
    // Literal '<' inside entity replacement text (directly or via char ref &#60;) remains illegal.
    assert!(XmlParser::parse_document(r#"<!DOCTYPE r [<!ENTITY x "<">]><r a="&x;"/>"#).is_err());
    assert!(
        XmlParser::parse_document(r#"<!DOCTYPE r [<!ENTITY x "&#60;">]><r a="&x;"/>"#).is_err()
    );
    Ok(())
}

#[test]
fn default_expansion_ceiling_stops_billion_laughs_and_allows_ordinary_entities()
-> Result<(), String> {
    let ordinary = format!(
        "<!DOCTYPE r [<!ENTITY e '0123456789'>]><r>{}</r>",
        "&e;".repeat(200)
    );
    assert!(
        XmlParser::parse_document(&ordinary).is_ok(),
        "ordinary entity use was rejected"
    );

    // Ten-wide, nine-deep nesting of a 10-byte seed is 10^10 bytes if materialized.
    let mut declarations = String::from("<!ENTITY e0 '0123456789'>");
    for index in 1..=9 {
        let previous = index - 1;
        let body = format!("&e{previous};").repeat(10);
        write!(declarations, "<!ENTITY e{index} '{body}'>").map_err(|e| e.to_string())?;
    }
    let bomb = format!("<!DOCTYPE r [{declarations}]><r>&e9;</r>");
    let error = XmlParser::parse_document(&bomb).err();
    assert!(
        error
            .as_ref()
            .is_some_and(|e| e.message.contains("entity expansion limit")),
        "{error:?}"
    );
    Ok(())
}

#[test]
fn unparsed_entities_record_the_system_identifier() -> Result<(), String> {
    let xml = r#"<!DOCTYPE r [
        <!ENTITY logo SYSTEM "logo.gif" NDATA gif>
        <!ENTITY pic PUBLIC "-//example//pic" "pic.png" NDATA png>
        <!ENTITY parsed SYSTEM "parsed.xml">
        <!ENTITY logo SYSTEM "second.gif" NDATA gif>
    ]><r/>"#;
    let doc = XmlParser::parse_document(xml).map_err(|error| error.to_string())?;
    if doc.unparsed_entity_uri("logo") != Some("logo.gif") {
        return Err(format!("logo: {:?}", doc.unparsed_entity_uri("logo")));
    }
    if doc.unparsed_entity_uri("pic") != Some("pic.png") {
        return Err(format!("pic: {:?}", doc.unparsed_entity_uri("pic")));
    }
    if doc.unparsed_entity_uri("parsed").is_some() || doc.unparsed_entity_uri("absent").is_some() {
        return Err("invented an unparsed entity URI".into());
    }
    Ok(())
}

#[test]
fn xhtml_doctype_enables_the_standard_entity_catalog() -> Result<(), String> {
    let xhtml = r#"<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.0 Strict//EN" "http://www.w3.org/TR/xhtml1/DTD/xhtml1-strict.dtd"><html xmlns="http://www.w3.org/1999/xhtml"><p title="a&nbsp;b">&nbsp;&Alpha;&euro;</p></html>"#;
    let doc = XmlParser::parse_xhtml(xhtml).map_err(|error| error.to_string())?;
    let root = doc.root_element().ok_or("missing root")?;
    let paragraph = doc.children(root).first().copied().ok_or("missing p")?;
    if doc.attribute(paragraph, None, "title") != Some("a\u{a0}b") {
        return Err(format!(
            "wrong attribute expansion: {:?}",
            doc.attribute(paragraph, None, "title")
        ));
    }
    if doc.string_value(paragraph) != "\u{a0}\u{391}\u{20ac}" {
        return Err(format!(
            "wrong text expansion: {:?}",
            doc.string_value(paragraph)
        ));
    }

    let plain_xml = r#"<!DOCTYPE html PUBLIC "-//EXAMPLE//DTD other//EN" "http://example.test/other.dtd"><html><p>&nbsp;</p></html>"#;
    if XmlParser::parse_document(plain_xml).is_ok() {
        return Err("non-XHTML doctype unexpectedly enabled the catalog".into());
    }
    Ok(())
}

#[test]
fn character_reference_production_is_lexically_strict() {
    // Spec: XML 1.0 §4.1 [66] CharRef ::= '&#' [0-9]+ ';' | '&#x' [0-9a-fA-F]+ ';'.
    for bad in [
        "<r>&#+65;</r>",
        "<r>&#x+41;</r>",
        "<r>&#X41;</r>",
        "<r>&#;</r>",
        "<r>&#x;</r>",
        "<r>&#xG0;</r>",
    ] {
        assert!(XmlParser::parse_document(bad).is_err(), "{bad:?} accepted");
    }
    assert!(XmlParser::parse_document("<r>&#65;&#x41;</r>").is_ok());
}

#[test]
fn strip_text_nodes_removes_only_whitespace_text_from_the_tree() -> Result<(), String> {
    let mut doc = XmlParser::parse_document("<r> <a/> </r>").map_err(|e| e.to_string())?;
    let root = doc.root_element().ok_or("missing root")?;
    let text_nodes: Vec<usize> = doc
        .children(root)
        .iter()
        .copied()
        .filter(|node| doc.text(*node).is_some())
        .collect();
    if text_nodes.len() != 2 {
        return Err(format!("expected two text nodes, got {text_nodes:?}"));
    }
    doc.strip_text_nodes(&text_nodes);
    if !doc.string_value(root).is_empty() {
        return Err(format!(
            "stripped text remains: {:?}",
            doc.string_value(root)
        ));
    }
    if doc.children(root).len() != 1 {
        return Err(format!("children after strip: {:?}", doc.children(root)));
    }
    for node in text_nodes {
        if doc.node_kind(node).is_some() || doc.text(node).is_some() {
            return Err("removed node still visible".into());
        }
    }
    Ok(())
}
