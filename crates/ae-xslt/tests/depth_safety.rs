//! Depth-safety regression tests for XSLT templates on an explicit 8 MiB stack thread.

use std::collections::BTreeMap;

use ae_base::stack;
use ae_xslt::XsltStylesheet;

const STACK_BYTES: usize = 8 * 1024 * 1024;

type TestResult = Result<(), String>;

fn run_on_8mib(work: impl FnOnce() -> TestResult + Send + 'static) -> TestResult {
    std::thread::Builder::new()
        .stack_size(STACK_BYTES)
        .spawn(move || {
            stack::declare_thread(STACK_BYTES);
            work()
        })
        .map_err(|e| e.to_string())?
        .join()
        .map_err(|_| "8 MiB test thread panicked or aborted".to_owned())?
}

#[test]
fn xslt_recursive_templates_1k_and_10k_do_not_overflow_8mib_stack() -> TestResult {
    let stylesheet = r#"
<xsl:stylesheet version="1.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
  <xsl:template match="/">
    <xsl:call-template name="dive">
      <xsl:with-param name="n" select="DEPTH"/>
    </xsl:call-template>
  </xsl:template>
  <xsl:template name="dive">
    <xsl:param name="n"/>
    <xsl:choose>
      <xsl:when test="$n &gt; 0">
        <xsl:call-template name="dive">
          <xsl:with-param name="n" select="$n - 1"/>
        </xsl:call-template>
      </xsl:when>
      <xsl:otherwise>done</xsl:otherwise>
    </xsl:choose>
  </xsl:template>
</xsl:stylesheet>
"#;
    for depth in [1_000, 10_000] {
        let xsl = stylesheet.replace("DEPTH", &depth.to_string());
        run_on_8mib(move || {
            let mut compiled = XsltStylesheet::compile(&xsl).map_err(|e| e.to_string())?;
            let params = BTreeMap::new();
            // Must return either a valid output or a structured XsltError — never abort.
            let _ = compiled.transform("<root/>", &params);
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
fn xslt_deep_xml_1k_and_10k_do_not_overflow_8mib_stack() -> TestResult {
    let identity = r#"
<xsl:stylesheet version="1.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
  <xsl:template match="@*|node()">
    <xsl:copy><xsl:apply-templates select="@*|node()"/></xsl:copy>
  </xsl:template>
</xsl:stylesheet>
"#;
    for depth in [1_000, 10_000] {
        let xml = format!("{}x{}", "<e>".repeat(depth), "</e>".repeat(depth));
        run_on_8mib(move || {
            let mut compiled = XsltStylesheet::compile(identity).map_err(|e| e.to_string())?;
            let params = BTreeMap::new();
            let _ = compiled.transform(&xml, &params);
            Ok(())
        })?;
    }
    Ok(())
}
