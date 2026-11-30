//! Integration coverage for serialization, preload scanning, fast path, templates, and DSD.

use ae_html::{
    HtmlFastPathParser, Namespace, NodeKind, PreloadKind, parse_document, parse_fragment,
    scan_preloads, serialize_document,
};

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
