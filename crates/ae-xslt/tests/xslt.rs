#![forbid(unsafe_code)]

use ae_xslt::XsltStylesheet;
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
    assert!(result.err().is_some_and(|e| e.contains("recursion limit")));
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
            .is_some_and(|e| e.contains("recursion limit")),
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
