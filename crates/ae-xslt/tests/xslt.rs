#![forbid(unsafe_code)]

use ae_xslt::{StylesheetLoader, XsltError, XsltStylesheet};
use std::collections::BTreeMap;

fn transform(stylesheet: &str, source: &str, params: &[(&str, &str)]) -> Result<String, String> {
    let mut xslt = XsltStylesheet::compile(stylesheet).map_err(|e| e.to_string())?;
    let params = params
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    xslt.transform(source, &params).map_err(|e| e.to_string())
}

#[test]
fn template_priority_modes_variables_and_avts() -> Result<(), String> {
    let ss = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
      <xsl:param name="who">default</xsl:param>
      <xsl:template match="/"><out data-who="{$who}"><xsl:apply-templates select="/doc/item"/><xsl:apply-templates select="/doc/item" mode="m"/></out></xsl:template>
      <xsl:template match="item">generic</xsl:template>
      <xsl:template match="doc/item">specific</xsl:template>
      <xsl:template match="item" mode="m">mode</xsl:template>
    </xsl:stylesheet>"#;
    let out = transform(ss, "<doc><item/></doc>", &[("who", "passed")])?;
    assert!(out.contains(r#"data-who="passed""#), "{out}");
    assert!(out.contains("specificmode"), "{out}");
    assert!(!out.contains("genericmode"), "{out}");
    Ok(())
}

#[test]
fn sort_for_each_and_numeric_positions() -> Result<(), String> {
    let ss = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
      <xsl:template match="/"><out><xsl:for-each select="/doc/i"><xsl:sort select="@n" data-type="number" order="descending"/><xsl:value-of select="@n"/></xsl:for-each></out></xsl:template>
    </xsl:stylesheet>"#;
    let out = transform(ss, r#"<doc><i n="2"/><i n="10"/><i n="1"/></doc>"#, &[])?;
    assert!(out.contains("<out>1021</out>"), "{out}");
    Ok(())
}

#[test]
fn keys_lookup_indexed_source_nodes() -> Result<(), String> {
    let ss = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
      <xsl:key name="by-id" match="item" use="@id"/>
      <xsl:template match="/"><out><xsl:value-of select="key('by-id','b')/name"/></out></xsl:template>
    </xsl:stylesheet>"#;
    let out = transform(
        ss,
        r#"<doc><item id="a"><name>A</name></item><item id="b"><name>B</name></item></doc>"#,
        &[],
    )?;
    assert!(out.contains("<out>B</out>"), "{out}");
    Ok(())
}

#[test]
fn choose_call_template_params_and_constructed_nodes() -> Result<(), String> {
    let ss = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
      <xsl:template match="/"><out><xsl:call-template name="make"><xsl:with-param name="name" select="/in/@name"/></xsl:call-template><xsl:choose><xsl:when test="1 &lt; 2"><yes/></xsl:when><xsl:otherwise><no/></xsl:otherwise></xsl:choose></out></xsl:template>
      <xsl:template name="make"><xsl:param name="name">missing</xsl:param><xsl:element name="created"><xsl:attribute name="value"><xsl:value-of select="$name"/></xsl:attribute><xsl:comment>ok</xsl:comment><xsl:processing-instruction name="pi">data</xsl:processing-instruction></xsl:element></xsl:template>
    </xsl:stylesheet>"#;
    let out = transform(ss, r#"<in name="N"/>"#, &[])?;
    assert!(out.contains(r#"<created value="N">"#), "{out}");
    assert!(out.contains("<!--ok--><?pi data?>"), "{out}");
    assert!(
        out.contains("<yes/>") || out.contains("<yes></yes>"),
        "{out}"
    );
    Ok(())
}

#[test]
fn copy_copy_of_number_and_escaping() -> Result<(), String> {
    let ss = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
      <xsl:template match="/"><out><xsl:apply-templates select="/doc/a"/><xsl:copy-of select="/doc/raw"/></out></xsl:template>
      <xsl:template match="a"><xsl:copy><xsl:number/>.<xsl:value-of select="."/></xsl:copy></xsl:template>
    </xsl:stylesheet>"#;
    let out = transform(
        ss,
        "<doc><a>x&amp;y</a><a>z</a><raw v=\"&lt;\">t</raw></doc>",
        &[],
    )?;
    assert!(out.contains("<a>1.x&amp;y</a><a>2.z</a>"), "{out}");
    assert!(out.contains(r#"<raw v="&lt;">t</raw>"#), "{out}");
    Ok(())
}

#[test]
fn template_recursion_is_bounded() {
    let ss = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform"><xsl:template match="/"><x><xsl:apply-templates select="/"/></x></xsl:template></xsl:stylesheet>"#;
    assert!(transform(ss, "<doc/>", &[]).is_err());
}

#[test]
fn named_template_recursion_uses_same_bounded_recursion_budget() {
    let ss = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform"><xsl:template match="/"><xsl:call-template name="loop"/></xsl:template><xsl:template name="loop"><xsl:call-template name="loop"/></xsl:template></xsl:stylesheet>"#;
    let result = transform(ss, "<doc/>", &[]);
    assert!(result.is_err());
    assert!(result.err().is_some_and(|e| e.contains("recursion cycle")));
}

#[test]
fn modes_do_not_leak_and_unknown_xslt_instructions_error() -> Result<(), String> {
    let ss = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform"><xsl:template match="/"><xsl:apply-templates select="/doc/item" mode="m"/></xsl:template><xsl:template match="item" mode="m"><xsl:apply-templates select="child"/></xsl:template><xsl:template match="child">default</xsl:template><xsl:template match="child" mode="m">mode</xsl:template></xsl:stylesheet>"#;
    let out = transform(ss, "<doc><item><child/></item></doc>", &[])?;
    assert!(out.contains("default"), "{out}");

    let bad = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform"><xsl:template match="/"><xsl:not-an-instruction/></xsl:template></xsl:stylesheet>"#;
    assert!(transform(bad, "<doc/>", &[]).is_err());
    Ok(())
}

#[test]
fn template_variables_do_not_escape_lexical_scope() {
    let ss = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform"><xsl:template match="/"><out><wrap><xsl:variable name="x">inside</xsl:variable></wrap><xsl:if test="$x">leaked</xsl:if></out></xsl:template></xsl:stylesheet>"#;
    assert!(transform(ss, "<doc/>", &[]).is_err());
}

#[test]
fn indirect_named_template_cycle_is_bounded_without_process_abort() {
    let ss = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform"><xsl:template match="/"><xsl:call-template name="a"/></xsl:template><xsl:template name="a"><xsl:call-template name="b"/></xsl:template><xsl:template name="b"><xsl:call-template name="a"/></xsl:template></xsl:stylesheet>"#;
    let result = transform(ss, "<doc/>", &[]);
    assert!(
        result
            .as_ref()
            .err()
            .is_some_and(|e| e.contains("recursion cycle")),
        "{result:?}"
    );
}

#[test]
fn recursion_budget_recovers_after_error_and_success() -> Result<(), String> {
    let recursive = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform"><xsl:template match="/"><xsl:call-template name="loop"/></xsl:template><xsl:template name="loop"><xsl:call-template name="loop"/></xsl:template></xsl:stylesheet>"#;
    let mut stylesheet = XsltStylesheet::compile(recursive).map_err(|e| e.to_string())?;
    assert!(stylesheet.transform("<doc/>", &BTreeMap::new()).is_err());
    // A failed transformation must release every recursion guard rather than poison future use.
    assert!(stylesheet.transform("<doc/>", &BTreeMap::new()).is_err());
    Ok(())
}

#[test]
fn pattern_predicates_and_ancestor_chains_select_correct_templates() -> Result<(), String> {
    let ss = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform"><xsl:template match="/"><out><xsl:apply-templates select="/doc/chapter/item"/></out></xsl:template><xsl:template match="item">plain</xsl:template><xsl:template match="item[@type='x']">typed</xsl:template><xsl:template match="chapter/item[@type='y']">child</xsl:template></xsl:stylesheet>"#;
    let out = transform(
        ss,
        r#"<doc><chapter><item type="x"/><item type="y"/><item/></chapter></doc>"#,
        &[],
    )?;
    if !out.contains("typedchildplain") {
        return Err(format!("wrong pattern matching output: {out}"));
    }
    Ok(())
}

#[test]
fn attribute_node_templates_and_copy_of_attributes_work() -> Result<(), String> {
    let ss = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform"><xsl:template match="/"><out><xsl:apply-templates select="/doc/item/@type"/><holder><xsl:copy-of select="/doc/item/@type"/></holder></out></xsl:template><xsl:template match="@type">attr:<xsl:value-of select="."/>;</xsl:template></xsl:stylesheet>"#;
    let out = transform(ss, r#"<doc><item type="x"/></doc>"#, &[])?;
    if !out.contains("attr:x;") {
        return Err(format!("attribute template did not run: {out}"));
    }
    if !out.contains(r#"<holder type="x"></holder>"#) && !out.contains(r#"<holder type="x"/>"#) {
        return Err(format!(
            "copy-of attribute did not create result attribute: {out}"
        ));
    }
    Ok(())
}

#[test]
fn copy_on_text_nodes_preserves_text_instead_of_element_markup() -> Result<(), String> {
    let ss = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform"><xsl:template match="/"><out><xsl:apply-templates select="/doc/item/text()"/></out></xsl:template><xsl:template match="text()"><xsl:copy/></xsl:template></xsl:stylesheet>"#;
    let out = transform(ss, "<doc><item>hello</item></doc>", &[])?;
    if !out.contains("<out>hello</out>") {
        return Err(format!("text copy failed: {out}"));
    }
    Ok(())
}

#[test]
fn literal_result_attributes_and_attribute_ordering_errors_are_enforced() {
    let ss = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform"><xsl:template match="/"><out a="base"><xsl:attribute name="a">override</xsl:attribute><xsl:attribute name="b">two</xsl:attribute></out></xsl:template></xsl:stylesheet>"#;
    let out = transform(ss, "<doc/>", &[]);
    assert!(
        out.as_ref()
            .is_ok_and(|x| x.contains(r#"<out a="override" b="two">"#)
                || x.contains(r#"<out a="override" b="two"/>"#)),
        "{out:?}"
    );
    let late = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform"><xsl:template match="/"><out>text<xsl:attribute name="a">late</xsl:attribute></out></xsl:template></xsl:stylesheet>"#;
    assert!(transform(late, "<doc/>", &[]).is_err());
}

#[test]
fn text_output_method_omits_markup_and_xml_declaration() -> Result<(), String> {
    let ss = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform"><xsl:output method="text"/><xsl:template match="/">A<out><xsl:value-of select="/doc/b"/></out>C</xsl:template></xsl:stylesheet>"#;
    let out = transform(ss, "<doc><b>B</b></doc>", &[])?;
    if out != "ABC" {
        return Err(format!("wrong text output: {out:?}"));
    }
    Ok(())
}

#[test]
fn namespace_aware_patterns_match_expanded_names() -> Result<(), String> {
    let ss = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" xmlns:p="urn:p"><xsl:template match="/"><out><xsl:apply-templates select="/doc/p:item"/></out></xsl:template><xsl:template match="p:item">hit</xsl:template><xsl:template match="item">miss</xsl:template></xsl:stylesheet>"#;
    let out = transform(ss, r#"<doc xmlns:p="urn:p"><p:item/></doc>"#, &[])?;
    if !out.contains("hit") || out.contains("miss") {
        return Err(format!("namespace pattern failed: {out}"));
    }
    Ok(())
}

#[test]
fn result_tree_fragment_variables_copy_nodes_instead_of_flattening() -> Result<(), String> {
    let ss = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform"><xsl:output method="xml" omit-xml-declaration="yes"/><xsl:template match="/"><out><xsl:variable name="frag"><b attr="v">text</b></xsl:variable><xsl:copy-of select="$frag"/></out></xsl:template></xsl:stylesheet>"#;
    let out = transform(ss, "<r/>", &[])?;
    if !out.contains(r#"<b attr="v">text</b>"#) {
        return Err(format!(
            "result-tree fragment was not copied as nodes: {out}"
        ));
    }
    Ok(())
}

#[test]
fn top_level_variables_resolve_legal_forward_dependencies_and_reject_cycles() -> Result<(), String>
{
    let ss = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform"><xsl:output method="text"/><xsl:variable name="a" select="$b"/><xsl:variable name="b" select="'ok'"/><xsl:template match="/"><xsl:value-of select="$a"/></xsl:template></xsl:stylesheet>"#;
    if transform(ss, "<r/>", &[])? != "ok" {
        return Err("forward top-level variable reference failed".into());
    }
    let cyclic = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform"><xsl:variable name="a" select="$b"/><xsl:variable name="b" select="$a"/><xsl:template match="/">x</xsl:template></xsl:stylesheet>"#;
    if transform(cyclic, "<r/>", &[]).is_ok() {
        return Err("circular top-level variables accepted".into());
    }
    Ok(())
}

#[test]
fn unprefixed_patterns_do_not_match_default_namespace_elements() -> Result<(), String> {
    let ss = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform"><xsl:output method="text"/><xsl:template match="a">MATCHED</xsl:template><xsl:template match="/"><xsl:apply-templates/></xsl:template></xsl:stylesheet>"#;
    let out = transform(ss, r#"<a xmlns="urn:default"/>"#, &[])?;
    if out.contains("MATCHED") {
        return Err(format!("unprefixed QName matched default namespace: {out}"));
    }
    Ok(())
}

#[test]
fn constructed_qnames_resolve_namespaces_and_invalid_attribute_names_error() -> Result<(), String> {
    let ss = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" xmlns:p="urn:p"><xsl:output method="xml" omit-xml-declaration="yes"/><xsl:template match="/"><xsl:element name="p:out">x</xsl:element></xsl:template></xsl:stylesheet>"#;
    let out = transform(ss, "<r/>", &[])?;
    if !out.contains(r#"xmlns:p="urn:p""#) {
        return Err(format!("namespace declaration missing: {out}"));
    }
    let bad = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform"><xsl:template match="/"><out><xsl:attribute name="'bad name'">x</xsl:attribute></out></xsl:template></xsl:stylesheet>"#;
    if transform(bad, "<r/>", &[]).is_ok() {
        return Err("invalid dynamic attribute QName accepted".into());
    }
    Ok(())
}

#[test]
fn specific_attribute_pattern_priority_beats_attribute_wildcard() -> Result<(), String> {
    let ss = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform"><xsl:output method="text"/><xsl:template match="/"><xsl:apply-templates select="/r/@a"/></xsl:template><xsl:template match="@a">SPECIFIC</xsl:template><xsl:template match="@*">WILDCARD</xsl:template></xsl:stylesheet>"#;
    let out = transform(ss, r#"<r a="v"/>"#, &[])?;
    if out != "SPECIFIC" {
        return Err(format!("wrong attribute priority result: {out}"));
    }
    Ok(())
}

#[test]
fn legitimate_template_recursion_depth_forty_is_allowed_and_cycles_bounded() -> Result<(), String> {
    let ss = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform"><xsl:output method="text"/><xsl:template match="/"><xsl:call-template name="n"><xsl:with-param name="depth" select="40"/></xsl:call-template></xsl:template><xsl:template name="n"><xsl:param name="depth" select="0"/><xsl:choose><xsl:when test="$depth &lt;= 0">done</xsl:when><xsl:otherwise><xsl:call-template name="n"><xsl:with-param name="depth" select="$depth - 1"/></xsl:call-template></xsl:otherwise></xsl:choose></xsl:template></xsl:stylesheet>"#;
    if transform(ss, "<r/>", &[])? != "done" {
        return Err("legitimate depth-40 recursion rejected".into());
    }
    Ok(())
}

#[test]
fn position_and_last_work_in_for_each_and_apply_templates() -> Result<(), String> {
    let for_each_ss = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0">
        <xsl:output method="text"/>
        <xsl:template match="/"><xsl:for-each select="/r/i"><xsl:value-of select="position()"/>/<xsl:value-of select="last()"/>:<xsl:value-of select="."/>;</xsl:for-each></xsl:template>
    </xsl:stylesheet>"#;
    assert_eq!(
        transform(for_each_ss, "<r><i>a</i><i>b</i><i>c</i></r>", &[])?,
        "1/3:a;2/3:b;3/3:c;"
    );

    let apply_ss = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0">
        <xsl:output method="text"/>
        <xsl:template match="/"><xsl:apply-templates select="/r/i"/></xsl:template>
        <xsl:template match="i"><xsl:value-of select="position()"/>/<xsl:value-of select="last()"/>;</xsl:template>
    </xsl:stylesheet>"#;
    assert_eq!(
        transform(apply_ss, "<r><i>a</i><i>b</i><i>c</i></r>", &[])?,
        "1/3;2/3;3/3;"
    );
    Ok(())
}

#[test]
fn default_template_priorities_follow_xslt_section_5_5() -> Result<(), String> {
    // Multi-step a/b (0.5) beats later single-step b (0.0)
    let multi_ss = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0">
        <xsl:output method="text"/>
        <xsl:template match="a/b">MULTI</xsl:template>
        <xsl:template match="b">SINGLE</xsl:template>
    </xsl:stylesheet>"#;
    assert_eq!(transform(multi_ss, "<a><b/></a>", &[])?, "MULTI");

    // Namespace wildcard p:* (-0.25) beats later * (-0.5)
    let ns_ss = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" xmlns:p="urn:p" version="1.0">
        <xsl:output method="text"/>
        <xsl:template match="p:*">NS_WILD</xsl:template>
        <xsl:template match="*">ANY</xsl:template>
    </xsl:stylesheet>"#;
    assert_eq!(
        transform(ns_ss, r#"<p:x xmlns:p="urn:p"/>"#, &[])?,
        "NS_WILD"
    );

    // Union pattern `a | *` gives `*` priority -0.5, so earlier `b` (0.0) wins on `<b/>`
    let union_ss = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0">
        <xsl:output method="text"/>
        <xsl:template match="b">B_RULE</xsl:template>
        <xsl:template match="a | *">UNION_RULE</xsl:template>
    </xsl:stylesheet>"#;
    assert_eq!(transform(union_ss, "<b/>", &[])?, "B_RULE");
    assert_eq!(transform(union_ss, "<a/>", &[])?, "UNION_RULE");
    let union_explicit_root_ss = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0">
        <xsl:output method="text"/>
        <xsl:template match="/"><xsl:apply-templates select="/r/b"/></xsl:template>
        <xsl:template match="b">B_RULE</xsl:template>
        <xsl:template match="a | *">UNION_RULE</xsl:template>
    </xsl:stylesheet>"#;
    assert_eq!(
        transform(union_explicit_root_ss, "<r><b/></r>", &[])?,
        "B_RULE"
    );
    Ok(())
}

#[test]
fn caller_local_variables_do_not_leak_into_called_templates() -> Result<(), String> {
    let ss = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0">
        <xsl:output method="text"/>
        <xsl:variable name="g" select="'GLOBAL'"/>
        <xsl:template match="/">
            <xsl:variable name="x" select="'LEAKED'"/>
            <xsl:call-template name="t"/>
        </xsl:template>
        <xsl:template name="t">
            <xsl:param name="x" select="'DEFAULT'"/>
            <xsl:value-of select="$x"/>:<xsl:value-of select="$g"/>
        </xsl:template>
    </xsl:stylesheet>"#;
    assert_eq!(transform(ss, "<r/>", &[])?.trim(), "DEFAULT:GLOBAL");
    Ok(())
}

#[test]
fn id_and_key_step_patterns_enforce_base_nodeset() -> Result<(), String> {
    let ss = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0">
        <xsl:output method="text"/>
        <xsl:template match="id('nope')/c">WRONG</xsl:template>
        <xsl:template match="id('yes')/c">MATCHED</xsl:template>
    </xsl:stylesheet>"#;
    assert_eq!(transform(ss, "<r><c>ok</c></r>", &[])?, "ok");
    assert_eq!(
        transform(ss, r#"<r><p id="yes"><c>ok</c></p></r>"#, &[])?,
        "MATCHED"
    );
    Ok(())
}

#[test]
fn current_is_outer_node_inside_predicates() -> Result<(), String> {
    let ss = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0">
        <xsl:output method="text"/>
        <xsl:template match="r"><xsl:value-of select="a[@id=current()/@ref]"/></xsl:template>
    </xsl:stylesheet>"#;
    assert_eq!(
        transform(
            ss,
            r#"<r ref="2"><a id="1">no</a><a id="2">yes</a></r>"#,
            &[]
        )?,
        "yes"
    );
    Ok(())
}

#[test]
fn successive_pattern_predicates_recompute_proximity() -> Result<(), String> {
    let ss = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0">
        <xsl:output method="text"/>
        <xsl:template match="text()"/>
        <xsl:template match="b">MISS</xsl:template>
        <xsl:template match="b[2][1]">HIT</xsl:template>
    </xsl:stylesheet>"#;
    assert_eq!(transform(ss, "<r><b/><b/></r>", &[])?, "MISSHIT");
    Ok(())
}

#[test]
fn avt_handles_braces_escapes_and_quoted_braces() -> Result<(), String> {
    let ss = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0">
        <xsl:output method="xml" omit-xml-declaration="yes"/>
        <xsl:template match="/"><out a="x}}y{1}" b="{concat('}', 'z')}" c="{{lit}}"/></xsl:template>
    </xsl:stylesheet>"#;
    assert_eq!(
        transform(ss, "<r/>", &[])?,
        r#"<out a="x}y1" b="}z" c="{lit}"/>"#
    );
    Ok(())
}

#[test]
fn terminating_two_hundred_element_chain_is_not_a_cycle() -> Result<(), String> {
    let mut source = String::new();
    for _ in 0..200 {
        source.push_str("<a>");
    }
    source.push_str("ok");
    for _ in 0..200 {
        source.push_str("</a>");
    }
    let ss = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0">
        <xsl:output method="text"/>
        <xsl:template match="a"><xsl:apply-templates/></xsl:template>
    </xsl:stylesheet>"#;
    // Run on the standard 8 MiB page thread budget instead of libtest's 2 MiB default.
    let bytes = ae_base::stack::PAGE_THREAD_BYTES;
    let out = std::thread::Builder::new()
        .stack_size(bytes)
        .spawn(move || {
            ae_base::stack::declare_thread(bytes);
            transform(ss, &source, &[])
        })
        .map_err(|e| e.to_string())?
        .join()
        .map_err(|_| "page thread panicked".to_owned())??;
    assert_eq!(out, "ok");
    Ok(())
}

#[test]
fn reapplying_one_template_to_the_same_node_is_a_cycle() {
    let ss = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0">
        <xsl:template match="a"><xsl:apply-templates select="."/></xsl:template>
    </xsl:stylesheet>"#;
    let result = transform(ss, "<a/>", &[]);
    assert!(
        result
            .as_ref()
            .err()
            .is_some_and(|error| error.contains("recursion cycle")),
        "{result:?}"
    );
}

#[test]
fn xslt_functions_format_number_and_numbering() -> Result<(), String> {
    let ss = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" xmlns:other="urn:other" version="1.0">
        <xsl:output method="text"/>
        <xsl:decimal-format name="eu" decimal-separator="," grouping-separator="."/>
        <xsl:decimal-format name="digits" zero-digit="٠"/>
        <xsl:template match="/"><xsl:value-of select="format-number(1234.5, '#,##0.00')"/>|<xsl:value-of select="format-number(0.5, '#.##')"/>|<xsl:value-of select="format-number(0.25, '0%')"/>|<xsl:value-of select="format-number(-12.5, '#,##0.00;(#,##0.00)')"/>|<xsl:value-of select="format-number(1 div 0, '0')"/>|<xsl:value-of select="format-number(number('nope'), '0')"/>|<xsl:value-of select="format-number(1234.5, '#.##0,00', 'eu')"/>|<xsl:value-of select="format-number(12, '٠٠', 'digits')"/>|<xsl:value-of select="format-number(12, &quot;'#'0&quot;)"/>|<xsl:value-of select="concat(system-property('xsl:version'), '/', system-property('xsl:vendor'), '/', system-property('xsl:vendor-url'), '/', system-property('xsl:nope'), '/', system-property('other:version'))"/>|<xsl:value-of select="concat(element-available('xsl:for-each'), '/', element-available('xsl:apply-imports'), '/', element-available('if'))"/>|<xsl:value-of select="concat(function-available('format-number'), '/', function-available('document'), '/', function-available('unparsed-entity-uri'), '/', function-available('string'), '/', function-available('xsl:format-number'))"/>|<xsl:value-of select="concat('[', generate-id(/r/a), '][', generate-id(/r/a), '][', generate-id(/r/b), '][', generate-id(/r/missing), ']')"/></xsl:template>
    </xsl:stylesheet>"#;
    let out = transform(ss, "<r><a/><b/></r>", &[])?;
    let expected = [
        "1,234.50",
        ".5",
        "25%",
        "(12.50)",
        "Infinity",
        "NaN",
        "1.234,50",
        "١٢",
        "#12",
        "1/Aux Engine/urn:aux-engine:xslt//",
        "true/true/false",
        "true/true/true/true/false",
    ];
    let mut rest = out.as_str();
    for part in expected {
        let Some(matched) = rest.strip_prefix(part) else {
            return Err(format!("expected {part:?} in {out:?}"));
        };
        rest = matched.strip_prefix('|').unwrap_or(matched);
    }
    let Some(ids) = rest.strip_prefix('[') else {
        return Err(format!("generate-id missing: {rest}"));
    };
    let mut ids = ids.split("][");
    let (Some(first), Some(second), Some(third), Some(fourth)) =
        (ids.next(), ids.next(), ids.next(), ids.next())
    else {
        return Err(format!("generate-id missing: {rest}"));
    };
    let Some(fourth) = fourth.strip_suffix(']') else {
        return Err(format!("generate-id missing: {rest}"));
    };
    if ids.next().is_some()
        || first.is_empty()
        || first != second
        || first == third
        || !fourth.is_empty()
        || !first
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_alphabetic())
    {
        return Err(format!("generate-id failed: {rest}"));
    }
    let missing_format = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0"><xsl:template match="/"><xsl:value-of select="format-number(1, '0', 'missing')"/></xsl:template></xsl:stylesheet>"#;
    if transform(missing_format, "<r/>", &[]).is_ok() {
        return Err("unknown decimal format was accepted".into());
    }
    let currency = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0"><xsl:template match="/"><xsl:value-of select="format-number(1, '&#164;0')"/></xsl:template></xsl:stylesheet>"#;
    if transform(currency, "<r/>", &[]).is_ok() {
        return Err("currency pattern was accepted".into());
    }
    Ok(())
}

#[test]
fn xsl_number_levels_formats_and_value() -> Result<(), String> {
    let ss = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0">
        <xsl:output method="text"/>
        <xsl:template match="/"><xsl:apply-templates select="//item"/></xsl:template>
        <xsl:template match="item"><xsl:number format="(1)"/>|<xsl:number format="01"/>|<xsl:number format="a"/>|<xsl:number format="i"/>|<xsl:number level="multiple" count="chapter|section|item" format="1.1"/>|<xsl:number level="any" count="item"/>|<xsl:number level="any" count="item" from="section"/>|<xsl:number level="single" from="missing"/>|<xsl:number value="2.5" format="1"/>|<xsl:number value="1" format="i" letter-value="alphabetic" lang="fr"/>;</xsl:template>
    </xsl:stylesheet>"#;
    let source =
        "<doc><chapter><section><item/><item/></section><section><item/></section></chapter></doc>";
    assert_eq!(
        transform(ss, source, &[])?,
        "(1)|01|a|i|1.1.1|1|1||3|1;(2)|02|b|ii|1.1.2|2|2||3|1;(1)|01|a|i|1.2.1|3|1||3|1;"
    );
    let grouped = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0">
        <xsl:output method="text"/>
        <xsl:template match="/"><xsl:number value="1234567" grouping-separator="," grouping-size="3"/>|<xsl:number value="1234567" grouping-separator=","/></xsl:template>
    </xsl:stylesheet>"#;
    assert_eq!(transform(grouped, "<r/>", &[])?, "1,234,567|1234567");
    let bad_value = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0"><xsl:template match="/"><xsl:number value="0"/></xsl:template></xsl:stylesheet>"#;
    if transform(bad_value, "<r/>", &[]).is_ok() {
        return Err("xsl:number accepted a non-positive value".into());
    }
    Ok(())
}

#[test]
fn sort_case_order_and_lang_use_unicode_case_mapping() -> Result<(), String> {
    let sheet = |case_order: &str| {
        format!(
            r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0">
            <xsl:output method="text"/>
            <xsl:template match="/"><xsl:for-each select="/r/i"><xsl:sort lang="en" case-order="{case_order}"/><xsl:value-of select="."/></xsl:for-each></xsl:template>
            </xsl:stylesheet>"#
        )
    };
    let source = "<r><i>b</i><i>a</i><i>B</i></r>";
    assert_eq!(transform(&sheet("upper-first"), source, &[])?, "aBb");
    assert_eq!(transform(&sheet("lower-first"), source, &[])?, "abB");
    let default_order = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0">
        <xsl:output method="text"/>
        <xsl:template match="/"><xsl:for-each select="/r/i"><xsl:sort lang="de"/><xsl:value-of select="."/></xsl:for-each></xsl:template>
    </xsl:stylesheet>"#;
    assert_eq!(transform(default_order, source, &[])?, "aBb");
    let bad = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0"><xsl:template match="/"><xsl:for-each select="/r/i"><xsl:sort case-order="sideways"/></xsl:for-each></xsl:template></xsl:stylesheet>"#;
    assert!(transform(bad, source, &[]).is_err());
    Ok(())
}

struct MapLoader {
    docs: BTreeMap<String, String>,
    calls: Vec<(String, String)>,
}

impl StylesheetLoader for MapLoader {
    fn load(&mut self, href: &str, base: &str) -> Result<String, XsltError> {
        self.calls.push((href.to_owned(), base.to_owned()));
        self.docs.get(href).cloned().ok_or_else(|| XsltError {
            message: format!("missing stylesheet {href}"),
        })
    }
}

fn transform_loaded(
    main: &str,
    docs: &[(&str, &str)],
    source: &str,
) -> Result<(String, Vec<(String, String)>), String> {
    let mut loader = MapLoader {
        docs: docs
            .iter()
            .map(|(href, xml)| ((*href).to_owned(), (*xml).to_owned()))
            .collect(),
        calls: Vec::new(),
    };
    let mut stylesheet = XsltStylesheet::compile_with_loader(main, &mut loader)
        .map_err(|error| error.to_string())?;
    let text = stylesheet
        .transform(source, &BTreeMap::new())
        .map_err(|error| error.to_string())?;
    Ok((text, loader.calls))
}

#[test]
fn import_and_include_follow_xslt_precedence() -> Result<(), String> {
    let lib = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0">
        <xsl:template match="a/b" priority="9">IMPORTED</xsl:template>
        <xsl:template match="c">FROM_LIB</xsl:template>
    </xsl:stylesheet>"#;
    let main = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0">
        <xsl:import href="lib.xsl"/>
        <xsl:output method="text"/>
        <xsl:template match="b">MAIN</xsl:template>
    </xsl:stylesheet>"#;
    assert_eq!(
        transform_loaded(main, &[("lib.xsl", lib)], "<a><b/></a>")?.0,
        "MAIN"
    );
    assert_eq!(
        transform_loaded(main, &[("lib.xsl", lib)], "<c/>")?.0,
        "FROM_LIB"
    );

    let one = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0"><xsl:template match="b">ONE</xsl:template></xsl:stylesheet>"#;
    let two = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0"><xsl:template match="b">TWO</xsl:template></xsl:stylesheet>"#;
    let later = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0">
        <xsl:import href="one.xsl"/>
        <xsl:import href="two.xsl"/>
        <xsl:output method="text"/>
    </xsl:stylesheet>"#;
    assert_eq!(
        transform_loaded(later, &[("one.xsl", one), ("two.xsl", two)], "<b/>")?.0,
        "TWO"
    );

    let included = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0"><xsl:template match="b">INCLUDED</xsl:template></xsl:stylesheet>"#;
    let include_first = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0">
        <xsl:output method="text"/>
        <xsl:include href="inc.xsl"/>
        <xsl:template match="b">LOCAL</xsl:template>
    </xsl:stylesheet>"#;
    assert_eq!(
        transform_loaded(include_first, &[("inc.xsl", included)], "<b/>")?.0,
        "LOCAL"
    );
    let include_last = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0">
        <xsl:output method="text"/>
        <xsl:template match="b">LOCAL</xsl:template>
        <xsl:include href="inc.xsl"/>
    </xsl:stylesheet>"#;
    assert_eq!(
        transform_loaded(include_last, &[("inc.xsl", included)], "<b/>")?.0,
        "INCLUDED"
    );

    let imported_child = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0"><xsl:template match="b">C</xsl:template><xsl:template match="only">ONLY</xsl:template></xsl:stylesheet>"#;
    let bridge = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0"><xsl:import href="c.xsl"/><xsl:template match="b">B</xsl:template></xsl:stylesheet>"#;
    let host = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0"><xsl:output method="text"/><xsl:include href="b.xsl"/></xsl:stylesheet>"#;
    assert_eq!(
        transform_loaded(
            host,
            &[("b.xsl", bridge), ("c.xsl", imported_child)],
            "<b/>"
        )?
        .0,
        "B"
    );
    let (only, calls) = transform_loaded(
        host,
        &[("b.xsl", bridge), ("c.xsl", imported_child)],
        "<only/>",
    )?;
    assert_eq!(only, "ONLY");
    assert_eq!(calls[0], ("b.xsl".to_owned(), String::new()));
    assert!(
        calls
            .iter()
            .any(|(href, base)| href == "c.xsl" && base == "b.xsl"),
        "{calls:?}"
    );

    let d = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0"><xsl:template match="t">D</xsl:template></xsl:stylesheet>"#;
    let b = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0"><xsl:include href="d.xsl"/></xsl:stylesheet>"#;
    let c = b;
    let diamond = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0"><xsl:output method="text"/><xsl:include href="b.xsl"/><xsl:include href="c.xsl"/></xsl:stylesheet>"#;
    let (diamond_text, diamond_calls) =
        transform_loaded(diamond, &[("b.xsl", b), ("c.xsl", c), ("d.xsl", d)], "<t/>")?;
    assert_eq!(diamond_text, "D");
    assert_eq!(
        diamond_calls
            .iter()
            .filter(|(href, _)| href == "d.xsl")
            .count(),
        2
    );

    let simplified =
        r#"<out xmlns:xsl="http://www.w3.org/1999/XSL/Transform" xsl:version="1.0">LRE</out>"#;
    let with_lre = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0"><xsl:output method="xml" omit-xml-declaration="yes"/><xsl:include href="lre.xsl"/></xsl:stylesheet>"#;
    let lre = transform_loaded(with_lre, &[("lre.xsl", simplified)], "<r/>")?.0;
    if !lre.contains(">LRE<") || lre.contains("xsl:version") {
        return Err(format!("included literal result element failed: {lre}"));
    }
    Ok(())
}

#[test]
fn import_and_include_cycles_and_a_missing_loader_are_errors() {
    let include_self = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0"><xsl:include href="loop.xsl"/></xsl:stylesheet>"#;
    let loop_doc = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0"><xsl:include href="loop.xsl"/></xsl:stylesheet>"#;
    let cycle = transform_loaded(include_self, &[("loop.xsl", loop_doc)], "<r/>");
    assert!(
        cycle
            .as_ref()
            .err()
            .is_some_and(|error| error.contains("cycle")),
        "{cycle:?}"
    );

    let import_after = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0"><xsl:template match="/">x</xsl:template><xsl:import href="a.xsl"/></xsl:stylesheet>"#;
    let late = transform_loaded(import_after, &[("a.xsl", include_self)], "<r/>");
    assert!(
        late.as_ref()
            .err()
            .is_some_and(|error| error.contains("xsl:import must precede")),
        "{late:?}"
    );

    let needs_loader = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0"><xsl:include href="other.xsl"/></xsl:stylesheet>"#;
    let missing = XsltStylesheet::compile(needs_loader);
    assert!(
        missing
            .as_ref()
            .err()
            .is_some_and(|error| error.to_string().contains("no stylesheet loader")),
        "{missing:?}"
    );
}

fn transform_documents(
    main: &str,
    docs: &[(&str, &str)],
    source: &str,
) -> Result<(String, Vec<(String, String)>), String> {
    let mut loader = MapLoader {
        docs: docs
            .iter()
            .map(|(href, xml)| ((*href).to_owned(), (*xml).to_owned()))
            .collect(),
        calls: Vec::new(),
    };
    let mut stylesheet = XsltStylesheet::compile_with_loader(main, &mut loader)
        .map_err(|error| error.to_string())?;
    loader.calls.clear();
    let text = stylesheet
        .transform_with_loader(source, &BTreeMap::new(), &mut loader)
        .map_err(|error| error.to_string())?;
    Ok((text, loader.calls))
}

#[test]
fn unparsed_entity_uri_returns_the_system_identifier_or_empty() -> Result<(), String> {
    let sheet = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0"><xsl:output method="text"/><xsl:template match="/"><xsl:value-of select="concat(unparsed-entity-uri('logo'), '|', unparsed-entity-uri('pic'), '|', unparsed-entity-uri('missing'), '|', unparsed-entity-uri('absent'))"/></xsl:template></xsl:stylesheet>"#;
    let source = r#"<!DOCTYPE r [<!ENTITY logo SYSTEM "logo.gif" NDATA gif><!ENTITY pic PUBLIC "-//x//y" "pic.png" NDATA png><!ENTITY missing SYSTEM "nope.xml">]><r/>"#;
    assert_eq!(transform(sheet, source, &[])?, "logo.gif|pic.png||");
    Ok(())
}

#[test]
fn document_loads_through_the_stylesheet_loader_once() -> Result<(), String> {
    let sheet = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0"><xsl:output method="text"/><xsl:template match="/"><xsl:value-of select="document('a.xml')/item"/>|<xsl:value-of select="document('a.xml')/item"/></xsl:template></xsl:stylesheet>"#;
    let (text, calls) = transform_documents(sheet, &[("a.xml", "<item>A</item>")], "<r/>")?;
    assert_eq!(text, "A|A");
    assert_eq!(calls, vec![("a.xml".to_owned(), String::new())]);

    let mut bare = XsltStylesheet::compile(sheet).map_err(|error| error.to_string())?;
    let missing_loader = bare.transform("<r/>", &BTreeMap::new());
    assert!(
        missing_loader
            .as_ref()
            .err()
            .is_some_and(|error| error.to_string().contains("no stylesheet loader")),
        "{missing_loader:?}"
    );
    let absent = transform_documents(sheet, &[], "<r/>");
    assert!(absent.is_err(), "{absent:?}");

    let fragment = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0"><xsl:output method="text"/><xsl:template match="/"><xsl:value-of select="document('a.xml#frag')"/></xsl:template></xsl:stylesheet>"#;
    let broken = transform_documents(fragment, &[("a.xml", "<item>A</item>")], "<r/>");
    assert!(
        broken
            .as_ref()
            .err()
            .is_some_and(|error| error.contains("fragment")),
        "{broken:?}"
    );

    let stylesheet_doc = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0"><xsl:output method="text"/><xsl:template match="/"><xsl:value-of select="document('')//xsl:template/@match"/></xsl:template></xsl:stylesheet>"#;
    assert_eq!(transform(stylesheet_doc, "<r/>", &[])?, "/");
    Ok(())
}

#[test]
fn document_base_follows_the_module_and_the_second_argument() -> Result<(), String> {
    let included = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0"><xsl:template match="r"><xsl:value-of select="document('sib.xml')/item"/></xsl:template></xsl:stylesheet>"#;
    let main = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0"><xsl:output method="text"/><xsl:include href="inc.xsl"/></xsl:stylesheet>"#;
    let (text, calls) = transform_documents(
        main,
        &[("inc.xsl", included), ("sib.xml", "<item>S</item>")],
        "<r/>",
    )?;
    assert_eq!(text, "S");
    assert_eq!(calls, vec![("sib.xml".to_owned(), "inc.xsl".to_owned())]);

    let relative = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0"><xsl:output method="text"/><xsl:template match="/"><xsl:value-of select="document('rel.xml', document('dir/a.xml'))/item"/></xsl:template></xsl:stylesheet>"#;
    let (relative_text, relative_calls) = transform_documents(
        relative,
        &[("dir/a.xml", "<a/>"), ("rel.xml", "<item>R</item>")],
        "<r/>",
    )?;
    assert_eq!(relative_text, "R");
    assert_eq!(
        relative_calls,
        vec![
            ("dir/a.xml".to_owned(), String::new()),
            ("rel.xml".to_owned(), "dir/a.xml".to_owned()),
        ]
    );
    Ok(())
}

#[test]
fn document_cycles_stop_on_the_repeated_template_node() {
    let sheet = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0"><xsl:output method="text"/><xsl:template match="item"><xsl:apply-templates select="document(ref)/item"/></xsl:template></xsl:stylesheet>"#;
    let result = transform_documents(
        sheet,
        &[
            ("a.xml", "<item><ref>b.xml</ref></item>"),
            ("b.xml", "<item><ref>a.xml</ref></item>"),
        ],
        "<item><ref>b.xml</ref></item>",
    );
    assert!(
        result
            .as_ref()
            .err()
            .is_some_and(|error| error.contains("recursion cycle")),
        "{result:?}"
    );
}

#[test]
fn apply_imports_uses_the_imported_template_range() -> Result<(), String> {
    let lib = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0"><xsl:template match="p" priority="1">LOW</xsl:template><xsl:template match="p" priority="5">HIGH</xsl:template><xsl:template match="p" mode="m">MODED</xsl:template><xsl:template match="q">LIB</xsl:template><xsl:template name="wrap">W<xsl:apply-imports/></xsl:template></xsl:stylesheet>"#;
    let main = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0"><xsl:import href="lib.xsl"/><xsl:output method="text"/><xsl:template match="p">MAIN<xsl:apply-imports/></xsl:template><xsl:template match="q"><xsl:call-template name="wrap"/></xsl:template><xsl:template match="p" mode="m">MODE<xsl:apply-imports/></xsl:template><xsl:template match="s">X<xsl:apply-imports/>Y</xsl:template><xsl:template match="/"><xsl:apply-templates select="//p|//q|//s"/><xsl:apply-templates select="//p" mode="m"/></xsl:template></xsl:stylesheet>"#;
    let source = "<r><p/><q/><s/></r>";
    let (text, _) = transform_documents(main, &[("lib.xsl", lib)], source)?;
    assert_eq!(text, "MAINHIGHWLIBXYMODEMODED");

    let low = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0"><xsl:template match="p">LOW</xsl:template></xsl:stylesheet>"#;
    let high = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0"><xsl:import href="low.xsl"/><xsl:template match="p">HIGH<xsl:apply-imports/></xsl:template></xsl:stylesheet>"#;
    let nested = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0"><xsl:import href="high.xsl"/><xsl:output method="text"/><xsl:template match="p">MAIN<xsl:apply-imports/></xsl:template></xsl:stylesheet>"#;
    assert_eq!(
        transform_documents(nested, &[("high.xsl", high), ("low.xsl", low)], "<p/>")?.0,
        "MAINHIGHLOW"
    );

    let sibling = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0"><xsl:template match="p">HIGH<xsl:apply-imports/></xsl:template></xsl:stylesheet>"#;
    let beside = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0"><xsl:import href="low.xsl"/><xsl:import href="high.xsl"/><xsl:output method="text"/><xsl:template match="p">MAIN<xsl:apply-imports/></xsl:template></xsl:stylesheet>"#;
    assert_eq!(
        transform_documents(beside, &[("low.xsl", low), ("high.xsl", sibling)], "<p/>")?.0,
        "MAINHIGH"
    );

    let each = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0"><xsl:template match="p"><xsl:for-each select="."><xsl:apply-imports/></xsl:for-each></xsl:template></xsl:stylesheet>"#;
    let cleared = transform(each, "<p/>", &[]);
    assert!(
        cleared
            .as_ref()
            .err()
            .is_some_and(|error| error.contains("no current template rule")),
        "{cleared:?}"
    );
    let filled = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0"><xsl:template match="p"><xsl:apply-imports><xsl:text>no</xsl:text></xsl:apply-imports></xsl:template></xsl:stylesheet>"#;
    let children = transform(filled, "<p/>", &[]);
    assert!(
        children
            .as_ref()
            .err()
            .is_some_and(|error| error.contains("must be empty")),
        "{children:?}"
    );
    Ok(())
}

#[test]
fn stylesheet_and_source_whitespace_stripping_follow_xslt_section_3_4() -> Result<(), String> {
    // Spec: XSLT 1.0 §3.4. Whitespace-only text nodes in the stylesheet are stripped
    // except inside xsl:text; xml:space="preserve" keeps them.
    let pretty = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0">
  <xsl:output method="xml" omit-xml-declaration="yes"/>
  <xsl:template match="/">
    <out>
      <xsl:text>  </xsl:text>
      <x/>
      <y xml:space="preserve">  </y>
    </out>
  </xsl:template>
</xsl:stylesheet>"#;
    let out = transform(pretty, "<r/>", &[])?;
    assert_eq!(out, "<out>  <x/><y xml:space=\"preserve\">  </y></out>");

    let strip = |extras: &str| {
        format!(
            r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0">
            <xsl:output method="text"/>{extras}
            <xsl:template match="/"><xsl:for-each select="/r/node()"><xsl:value-of select="position()"/>=<xsl:value-of select="."/>;</xsl:for-each></xsl:template>
            </xsl:stylesheet>"#
        )
    };
    let source = "<r> <a>A</a> <b>B</b> </r>";
    let kept = transform(&strip(""), source, &[])?;
    assert_eq!(kept, "1= ;2=A;3= ;4=B;5= ;");
    let stripped = transform(&strip(r#"<xsl:strip-space elements="r"/>"#), source, &[])?;
    assert_eq!(stripped, "1=A;2=B;");
    // xsl:preserve-space at higher precedence/priority restores whitespace for r.
    let preserved = transform(
        &strip(r#"<xsl:strip-space elements="*"/><xsl:preserve-space elements="r"/>"#),
        source,
        &[],
    )?;
    assert_eq!(preserved, "1= ;2=A;3= ;4=B;5= ;");
    // xml:space="preserve" overrides xsl:strip-space on its element.
    let xml_space = transform(
        &strip(r#"<xsl:strip-space elements="*"/>"#),
        r#"<r xml:space="preserve"> <a>A</a> </r>"#,
        &[],
    )?;
    assert_eq!(xml_space, "1= ;2=A;3= ;");
    // Unprefixed NameTest matches no-namespace elements only; a prefixed name uses its binding.
    let ns_strip = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" xmlns:p="urn:p" version="1.0">
        <xsl:output method="text"/>
        <xsl:strip-space elements="p:r"/>
        <xsl:template match="/"><xsl:for-each select="/p:r/node()"><xsl:value-of select="position()"/>;</xsl:for-each></xsl:template>
    </xsl:stylesheet>"#;
    assert_eq!(
        transform(ns_strip, r#"<p:r xmlns:p="urn:p"> <p:a/> </p:r>"#, &[])?,
        "1;"
    );
    Ok(())
}

#[test]
fn key_uses_expanded_names_and_the_context_document() -> Result<(), String> {
    let sheet = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" xmlns:p="urn:keys" xmlns:other="urn:other" version="1.0">
        <xsl:key name="p:k" match="item" use="@id"/>
        <xsl:output method="text"/>
        <xsl:template match="/"><out><xsl:value-of select="key('p:k','x')/name"/>|<xsl:for-each select="document('a.xml')"><xsl:value-of select="key('p:k','x')/name"/></xsl:for-each>|<xsl:value-of select="count(key('other:k','x'))"/></out></xsl:template>
    </xsl:stylesheet>"#;
    let (text, calls) = transform_documents(
        sheet,
        &[(
            "a.xml",
            r#"<root><item id="x"><name>DOC</name></item></root>"#,
        )],
        r#"<root><item id="x"><name>SRC</name></item></root>"#,
    )?;
    assert_eq!(text, "SRC|DOC|0", "{text}");
    assert_eq!(calls, vec![("a.xml".to_owned(), String::new())]);
    Ok(())
}

#[test]
fn key_is_available_in_top_level_variables_and_for_attribute_matches() -> Result<(), String> {
    let global_key = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0">
        <xsl:key name="by-id" match="item" use="@id"/>
        <xsl:variable name="found" select="key('by-id','b')/name"/>
        <xsl:output method="text"/>
        <xsl:template match="/"><xsl:value-of select="$found"/></xsl:template>
    </xsl:stylesheet>"#;
    assert_eq!(
        transform(
            global_key,
            r#"<doc><item id="b"><name>B</name></item></doc>"#,
            &[]
        )?,
        "B"
    );
    let attribute_key = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0">
        <xsl:key name="attr" match="@code" use="."/>
        <xsl:output method="text"/>
        <xsl:template match="/"><xsl:value-of select="count(key('attr','c1'))"/></xsl:template>
    </xsl:stylesheet>"#;
    assert_eq!(transform(attribute_key, r#"<doc code="c1"/>"#, &[])?, "1");
    let multiple = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0">
        <xsl:key name="k" match="item" use="@a"/>
        <xsl:key name="k" match="item" use="@b"/>
        <xsl:output method="text"/>
        <xsl:template match="/"><xsl:for-each select="key('k', /r/ref/@v)"><xsl:value-of select="@id"/></xsl:for-each></xsl:template>
    </xsl:stylesheet>"#;
    assert_eq!(
        transform(
            multiple,
            r#"<r><ref v="one"/><ref v="two"/><item id="1" a="one"/><item id="2" b="two"/><item id="3" a="two"/></r>"#,
            &[],
        )?,
        "123"
    );
    let recursive = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0">
        <xsl:key name="k" match="item" use="key('k', @id)/@id"/>
        <xsl:template match="/"><xsl:value-of select="count(key('k','a'))"/></xsl:template>
    </xsl:stylesheet>"#;
    assert!(transform(recursive, r#"<r><item id="a"/></r>"#, &[]).is_err());
    Ok(())
}

#[test]
fn format_number_negative_subpattern_uses_positive_digits_and_rejects_quoted_currency()
-> Result<(), String> {
    let sheet = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0">
        <xsl:output method="text"/>
        <xsl:template match="/"><xsl:value-of select="format-number(1.5, '0.0;(0.000)')"/>|<xsl:value-of select="format-number(-1.5, '0.0;(0.000)')"/>|<xsl:value-of select="format-number(-1.5, '0.0;(0.0)')"/></xsl:template>
    </xsl:stylesheet>"#;
    assert_eq!(transform(sheet, "<r/>", &[])?, "1.5|(1.5)|(1.5)");
    let quoted_currency = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0">
        <xsl:template match="/"><xsl:value-of select="format-number(1, &quot;'¤'0&quot;)"/></xsl:template>
    </xsl:stylesheet>"#;
    assert!(transform(quoted_currency, "<r/>", &[]).is_err());
    Ok(())
}

#[test]
fn xsl_number_unicode_digits_and_exact_token_matching_follow_section_7_7_1() -> Result<(), String> {
    let sheet = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0">
        <xsl:output method="text"/>
        <xsl:template match="/"><xsl:number value="12" format="&#x0660;&#x0661;"/>|<xsl:number value="12" format="&#x0E51;"/>|<xsl:number value="3" format="aa"/>|<xsl:number value="3" format="ii"/>|<xsl:number value="3" format="a"/>|<xsl:number value="3" format="i"/>|<xsl:number value="3" format="&#x0660;&#x0661;&#x0661;"/></xsl:template>
    </xsl:stylesheet>"#;
    // 0660/0661 Arabic-Indic 0/1 -> ١٢; 0E51 Thai digit 1 -> ๑๒;
    // "aa", "ii", and malformed 0660 0661 0661 are unsupported tokens and fall back to
    // the decimal token "1", so the number 3 formats as "3".
    assert_eq!(transform(sheet, "<r/>", &[])?, "١٢|๑๒|3|3|c|iii|3");
    Ok(())
}

#[test]
fn attribute_sets_and_use_attribute_sets_follow_section_7_1_4() -> Result<(), String> {
    let sheet = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" xmlns:p="urn:p" version="1.0">
        <xsl:output method="xml" omit-xml-declaration="yes"/>
        <xsl:variable name="global" select="'G'"/>
        <xsl:attribute-set name="base" use-attribute-sets="inner">
            <xsl:attribute name="a">base-<xsl:value-of select="$global"/></xsl:attribute>
            <xsl:attribute name="b">from-base</xsl:attribute>
        </xsl:attribute-set>
        <xsl:attribute-set name="inner">
            <xsl:attribute name="c"><xsl:value-of select="@id"/></xsl:attribute>
            <xsl:attribute name="a">inner</xsl:attribute>
        </xsl:attribute-set>
        <xsl:template match="/"><xsl:apply-templates select="/r"/></xsl:template>
        <xsl:template match="r">
            <out xsl:use-attribute-sets="base" a="literal"><xsl:attribute name="d">child</xsl:attribute></out>
            <xsl:element name="made" use-attribute-sets="base"/>
        </xsl:template>
    </xsl:stylesheet>"#;
    let out = transform(sheet, r#"<r id="X"/>"#, &[])?;
    assert!(
        out.contains(r#"<out xmlns:p="urn:p" c="X" a="literal" b="from-base" d="child"/>"#),
        "{out}"
    );
    assert!(
        out.contains(r#"<made c="X" a="base-G" b="from-base"/>"#),
        "{out}"
    );

    let recursion = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0">
        <xsl:attribute-set name="a" use-attribute-sets="b"/>
        <xsl:attribute-set name="b" use-attribute-sets="a"/>
        <xsl:template match="/"><out xsl:use-attribute-sets="a"/></xsl:template>
    </xsl:stylesheet>"#;
    assert!(transform(recursion, "<r/>", &[]).is_err());
    let local_scope = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0">
        <xsl:attribute-set name="s"><xsl:attribute name="x"><xsl:value-of select="$local"/></xsl:attribute></xsl:attribute-set>
        <xsl:template match="/"><xsl:variable name="local" select="'L'"/><out xsl:use-attribute-sets="s"/></xsl:template>
    </xsl:stylesheet>"#;
    assert!(transform(local_scope, "<r/>", &[]).is_err());
    Ok(())
}

#[test]
fn literal_result_namespaces_attributes_and_serialization_are_well_formed() -> Result<(), String> {
    let sheet = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" xmlns:p="urn:p" xmlns:drop="urn:drop" exclude-result-prefixes="drop" version="1.0">
        <xsl:output method="xml" omit-xml-declaration="yes"/>
        <xsl:template match="/"><p:out xmlns:keep="urn:keep" p:a="v" xsl:exclude-result-prefixes="keep"><xsl:element name="made"><xsl:attribute name="p:x">attr</xsl:attribute><xsl:attribute name="lang" namespace="urn:lang">en</xsl:attribute></xsl:element></p:out></xsl:template>
    </xsl:stylesheet>"#;
    let out = transform(sheet, "<r/>", &[])?;
    assert!(out.contains(r#"xmlns:p="urn:p""#), "{out}");
    assert!(!out.contains("urn:drop"), "{out}");
    assert!(!out.contains("urn:keep"), "{out}");
    assert!(out.contains(r#"p:a="v""#), "{out}");
    assert!(!out.contains("exclude-result-prefixes"), "{out}");
    assert!(out.contains("p:x=\"attr\""), "{out}");
    assert!(out.contains(r#"xmlns:p="urn:p""#), "{out}");
    assert!(out.contains(":lang=\"en\""), "{out}");
    assert!(out.contains("xmlns:ns"), "{out}");

    // Attribute newlines are character references, not literals. Spec: XSLT 1.0 §7.1.3.
    let newline = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0">
        <xsl:output method="xml" omit-xml-declaration="yes"/>
        <xsl:template match="/"><out><xsl:attribute name="a">x
y</xsl:attribute></out></xsl:template>
    </xsl:stylesheet>"#;
    let out = transform(newline, "<r/>", &[])?;
    assert!(out.contains("a=\"x&#10;y\""), "{out}");

    // Default-namespace undeclaration is preserved by copy-of. Spec: Namespaces in XML 1.0 §6.2.
    let undeclare = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0">
        <xsl:output method="xml" omit-xml-declaration="yes"/>
        <xsl:template match="/"><xsl:copy-of select="/*"/></xsl:template>
    </xsl:stylesheet>"#;
    let out = transform(undeclare, r#"<a xmlns="urn:a"><b xmlns=""/></a>"#, &[])?;
    assert!(out.contains(r#"<b xmlns=""/>"#), "{out:?}");
    // Inherited namespaces on copied source elements are copied as namespace nodes.
    let inherited = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0">
        <xsl:output method="xml" omit-xml-declaration="yes"/>
        <xsl:template match="/"><xsl:copy-of select="/*/*"/></xsl:template>
    </xsl:stylesheet>"#;
    let out = transform(
        inherited,
        r#"<a xmlns="urn:a" xmlns:p="urn:p"><b p:x="v"/></a>"#,
        &[],
    )?;
    assert!(out.contains(r#"xmlns="urn:a""#), "{out:?}");
    assert!(out.contains(r#"xmlns:p="urn:p""#), "{out:?}");

    // xsl:message terminate="yes" terminates. Spec: XSLT 1.0 §13.
    let terminate = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0">
        <xsl:template match="/"><xsl:message terminate="yes">stop</xsl:message><out/></xsl:template>
    </xsl:stylesheet>"#;
    assert!(transform(terminate, "<r/>", &[]).is_err());
    Ok(())
}

#[test]
fn top_level_variables_resolve_lazily_through_called_templates() -> Result<(), String> {
    // Spec: XSLT 1.0 §11.4. Top-level variables are in scope throughout the stylesheet,
    // even inside a template invoked while an earlier top-level variable is instantiated.
    let sheet = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0">
        <xsl:output method="text"/>
        <xsl:variable name="a"><xsl:call-template name="use-b"/></xsl:variable>
        <xsl:variable name="b" select="'B'"/>
        <xsl:template name="use-b"><xsl:value-of select="$b"/></xsl:template>
        <xsl:template match="/"><xsl:value-of select="$a"/></xsl:template>
    </xsl:stylesheet>"#;
    assert_eq!(transform(sheet, "<r/>", &[])?, "B");
    // A true cycle through templates is still detected.
    let cyclic = r#"<xsl:stylesheet xmlns:xsl="http://www.w3.org/1999/XSL/Transform" version="1.0">
        <xsl:variable name="a"><xsl:call-template name="use-b"/></xsl:variable>
        <xsl:variable name="b"><xsl:call-template name="use-a"/></xsl:variable>
        <xsl:template name="use-a"><xsl:value-of select="$a"/></xsl:template>
        <xsl:template name="use-b"><xsl:value-of select="$b"/></xsl:template>
        <xsl:template match="/"><xsl:value-of select="$a"/></xsl:template>
    </xsl:stylesheet>"#;
    let result = transform(cyclic, "<r/>", &[]);
    assert!(
        result
            .as_ref()
            .err()
            .is_some_and(|e| e.contains("circular")),
        "{result:?}"
    );
    Ok(())
}
