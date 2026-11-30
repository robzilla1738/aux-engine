#![forbid(unsafe_code)]

use ae_xslt::XsltStylesheet;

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
    assert!(out.contains("<yes></yes>"), "{out}");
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
