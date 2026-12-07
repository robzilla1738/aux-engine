//! Integration coverage for serialization, preload scanning, fast path, templates, and DSD.

use ae_html::{
    HtmlFastPathParser, Namespace, NodeKind, PreloadKind, QuirksMode, parse_document,
    parse_fragment, scan_preloads, serialize_document,
};

#[test]
fn nonconforming_doctype_is_a_parse_error_and_selects_quirks() -> Result<(), String> {
    let conforming = parse_document("<!DOCTYPE html><p>").map_err(|err| err.to_string())?;
    if conforming
        .errors
        .iter()
        .any(|err| err.code == "unexpected-doctype")
    {
        return Err("a conforming html doctype was reported as unexpected".into());
    }
    if conforming.document.quirks_mode() != QuirksMode::NoQuirks {
        return Err("a conforming html doctype selected quirks mode".into());
    }

    let quirky = parse_document("<!DOCTYPE foo><p>").map_err(|err| err.to_string())?;
    if !quirky
        .errors
        .iter()
        .any(|err| err.code == "unexpected-doctype")
    {
        return Err("a non-html doctype did not record unexpected-doctype".into());
    }
    if quirky.document.quirks_mode() != QuirksMode::Quirks {
        return Err("a non-html doctype did not select quirks mode".into());
    }
    Ok(())
}

#[test]
fn serializer_escapes_and_preserves_raw_text() -> Result<(), String> {
    let parsed = parse_document(
        "<!doctype html><p title='a&amp;\"x'>A&lt;&nbsp;B</p><script>if(a<b){x=\"&\"}</script>",
    )
    .map_err(|e| e.to_string())?;
    let html = serialize_document(&parsed.document);
    if !html.contains("<p title=\"a&amp;&quot;x\">A&lt;&nbsp;B</p>") {
        return Err(format!("missing escaped paragraph in {html}"));
    }
    if !html.contains("<script>if(a<b){x=\"&\"}</script>") {
        return Err(format!("script text was not raw in {html}"));
    }
    Ok(())
}

#[test]
fn serializer_round_trips_template_contents() -> Result<(), String> {
    let parsed =
        parse_document("<template><div id=x>hello</div></template>").map_err(|e| e.to_string())?;
    let html = serialize_document(&parsed.document);
    if !html.contains("<template><div id=\"x\">hello</div></template>") {
        return Err(format!("template contents missing: {html}"));
    }
    Ok(())
}

#[test]
fn preload_scanner_finds_core_resources_without_fetching() -> Result<(), String> {
    let preloads = scan_preloads(
        r#"<link rel=stylesheet href=/app.css><script src=/app.js integrity=x></script>
           <img srcset="a.avif 1x, a.png 2x"><video poster=p.jpg src=v.mp4><iframe srcdoc=x src=f.html>"#,
    );
    let kinds: Vec<_> = preloads.iter().map(|p| (p.kind, p.url.as_str())).collect();
    let expected = [
        (PreloadKind::Style, "/app.css"),
        (PreloadKind::Script, "/app.js"),
        (PreloadKind::Image, "a.avif"),
        (PreloadKind::Media, "v.mp4"),
        (PreloadKind::Image, "p.jpg"),
        (PreloadKind::Document, "f.html"),
    ];
    if kinds != expected {
        return Err(format!("wrong preloads: {kinds:?}"));
    }
    Ok(())
}

#[test]
fn fast_path_matches_full_parser_on_simple_fragment() -> Result<(), String> {
    let input = "<div class=x>one <b>two<br></b> three</div><!--tail-->";
    let fast = HtmlFastPathParser::parse_fragment(input).map_err(|e| e.to_string())?;
    if !fast.used_fast_path {
        return Err("simple input did not use fast path".into());
    }
    let full = parse_fragment(Namespace::Html, "div", input).map_err(|e| e.to_string())?;
    let fast_dump = fast.result.document.html5lib_tree_dump();
    let full_dump = full.document.html5lib_tree_dump();
    if fast_dump != full_dump {
        return Err(format!("fast:\n{fast_dump}\nfull:\n{full_dump}"));
    }
    Ok(())
}

#[test]
fn fast_path_falls_back_before_mutation_for_complex_input() -> Result<(), String> {
    for input in [
        "<table><tr><td>x</td></tr></table>",
        "<svg><foreignObject><div>x</div></foreignObject></svg>",
        "<p>one<p>two",
        "<b><i>misnested</b></i>",
        "<template shadowrootmode=open><span>x</span></template>",
    ] {
        let fast = HtmlFastPathParser::parse_fragment(input).map_err(|e| e.to_string())?;
        if fast.used_fast_path {
            return Err(format!("complex input used fast path: {input}"));
        }
        let full = parse_fragment(Namespace::Html, "div", input).map_err(|e| e.to_string())?;
        if fast.result.document.html5lib_tree_dump() != full.document.html5lib_tree_dump() {
            return Err(format!("fallback mismatch for {input}"));
        }
    }
    Ok(())
}

#[test]
fn fast_path_differential_corpus_positive_and_negative() -> Result<(), String> {
    let positive = [
        "",
        "plain &amp; text",
        "<div>one</div>",
        "<div a=1 a=2>x</div>",
        "<div><span title='&copy;'>x</span><br></div><!--c-->",
        "<b><i><u>deep</u></i></b>",
        "<div><img src=x alt='a&amp;b'><input disabled><wbr></div>",
        "<font color=red>x</font><tt>y</tt>",
    ];
    let negative = [
        "<p>paragraph</p>",
        "<div><span>x</div></span>",
        "<div><b>x",
        "</div>",
        "<table><tr><td>x</td></tr></table>",
        "<select><option>x</option></select>",
        "<script>if(a<b)x()</script>",
        "<template><div>x</div></template>",
        "<?pi data?>",
        "<!doctype html>",
        "<div/>x",
        "<svg><circle/></svg>",
        "<div>\0</div>",
    ];
    for input in positive.iter().chain(&negative) {
        let fast = HtmlFastPathParser::parse_fragment(input).map_err(|e| e.to_string())?;
        let full = parse_fragment(Namespace::Html, "div", input).map_err(|e| e.to_string())?;
        let fast_dump = fast.result.document.html5lib_tree_dump();
        let full_dump = full.document.html5lib_tree_dump();
        if fast_dump != full_dump {
            return Err(format!(
                "differential mismatch for {input:?}\nfast:\n{fast_dump}\nfull:\n{full_dump}"
            ));
        }
    }
    for input in positive {
        let fast = HtmlFastPathParser::parse_fragment(input).map_err(|e| e.to_string())?;
        if !fast.used_fast_path {
            return Err(format!("positive corpus input fell back: {input:?}"));
        }
    }
    for input in negative {
        let fast = HtmlFastPathParser::parse_fragment(input).map_err(|e| e.to_string())?;
        if fast.used_fast_path {
            return Err(format!("negative corpus input used fast path: {input:?}"));
        }
    }
    Ok(())
}

#[test]
fn template_fragment_forms_and_customizable_select_match_current_html() -> Result<(), String> {
    let form = parse_fragment(
        Namespace::Html,
        "template",
        "<br>BC<form>D<div>E</form>F</div>G",
    )
    .map_err(|e| e.to_string())?;
    let dump = form.document.html5lib_tree_dump();
    if !dump.contains("| <form>\n|   \"D\"\n|   <div>\n|     \"E\"\n| \"FG\"") {
        return Err(format!("template form fragment mismatch:\n{dump}"));
    }

    let select =
        parse_document("<select><button><selectedcontent></button><option>x<i>i<b>ib</i>b")
            .map_err(|e| e.to_string())?;
    let dump = select.document.html5lib_tree_dump();
    if !dump.contains("<selectedcontent>") || !dump.contains("|           <b>\n|             \"b\"")
    {
        return Err(format!("selectedcontent mirror mismatch:\n{dump}"));
    }
    Ok(())
}

fn count_shadow_roots(document: &ae_html::HtmlDocument, slot: ae_base::NodeSlot) -> usize {
    let own = match &document.node(slot).map(|node| &node.kind) {
        Some(NodeKind::Element(el)) if el.shadow_root.is_some() => 1,
        _ => 0,
    };
    own + document
        .children(slot)
        .iter()
        .map(|child| count_shadow_roots(document, *child))
        .sum::<usize>()
}

#[test]
fn declarative_shadow_dom_attaches_open_and_closed_roots() -> Result<(), String> {
    let parsed = parse_document(
        "<div id=o><template shadowrootmode=open><span>open</span></template></div><div id=c><template shadowrootmode=closed shadowrootdelegatesfocus><b>closed</b></template></div>",
    ).map_err(|e| e.to_string())?;
    let seen = count_shadow_roots(&parsed.document, parsed.document.root());
    if seen != 2 {
        return Err(format!("expected two declarative shadow roots, saw {seen}"));
    }
    Ok(())
}

#[test]
fn declarative_shadow_dom_validates_hosts_and_ascii_case_insensitive_mode() -> Result<(), String> {
    let parsed = parse_document(
        "<em><template shadowrootmode=open><b>invalid</b></template></em><div><template shadowrootmode=OPEN><b>valid</b></template></div><x-host><template shadowrootmode=CLOSED></template></x-host>",
    )
    .map_err(|e| e.to_string())?;
    if count_shadow_roots(&parsed.document, parsed.document.root()) != 2 {
        return Err(format!(
            "wrong shadow root count:\n{}",
            parsed.document.html5lib_tree_dump()
        ));
    }
    let html = serialize_document(&parsed.document);
    if !html.contains("<em><template shadowrootmode=\"open\"><b>invalid</b></template></em>") {
        return Err(format!(
            "invalid em host did not remain an ordinary template: {html}"
        ));
    }
    Ok(())
}

#[test]
fn noscript_parser_and_serializer_use_consistent_scripting_mode() -> Result<(), String> {
    let scripted = parse_document("<noscript><b>x</b></noscript>").map_err(|e| e.to_string())?;
    let html = serialize_document(&scripted.document);
    if !html.contains("<noscript><b>x</b></noscript>") {
        return Err(format!(
            "scripting-enabled noscript was not raw round-trip: {html}"
        ));
    }
    let reparsed = parse_document(&html).map_err(|e| e.to_string())?;
    if serialize_document(&reparsed.document) != html {
        return Err("scripting-enabled noscript round-trip was not stable".into());
    }

    let options = ae_html::HtmlParserOptions {
        scripting_enabled: false,
        ..ae_html::HtmlParserOptions::default()
    };
    let unscripted = ae_html::parse_document_with_options("<noscript><b>x</b></noscript>", options)
        .map_err(|e| e.to_string())?;
    let html = serialize_document(&unscripted.document);
    if !unscripted.document.html5lib_tree_dump().contains("<b>") {
        return Err("scripting-disabled noscript did not parse child markup".into());
    }
    let reparsed =
        ae_html::parse_document_with_options(&html, options).map_err(|e| e.to_string())?;
    if serialize_document(&reparsed.document) != html {
        return Err(format!(
            "scripting-disabled noscript tree was not stable: {html}"
        ));
    }
    Ok(())
}
