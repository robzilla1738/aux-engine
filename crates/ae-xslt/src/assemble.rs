//! Stylesheet inclusion and import.
//!
//! Spec: XSLT 1.0 §2.6.1, §2.6.2, and §2.6.7. Inclusion is textual and is resolved
//! before the import tree exists. `xsl:import` children of an included stylesheet are
//! hoisted to just after the including stylesheet's own imports. Import precedence is
//! a post-order walk of that tree: a stylesheet is visited after the stylesheets it
//! imports, so later imports outrank earlier ones and the importer outranks both.
//! This module does not resolve or fetch URIs. The caller-supplied loader sees the
//! literal `href` and the href of the stylesheet that referenced it.

use std::collections::BTreeMap;

use ae_xml::{XmlDocument, XmlNodeKind, XmlParser};

use crate::{StylesheetLoader, XSLT_NAMESPACE, XsltError, escape_attr, escape_text, qname};

pub(crate) struct PreparedStylesheet {
    pub document: XmlDocument,
    /// Import precedence of each top-level element node in `document`.
    pub precedence: BTreeMap<usize, u32>,
    /// Href of the module that contributed each top-level element. The main sheet is `""`.
    pub module_bases: BTreeMap<usize, String>,
    /// Lowest precedence imported into the stylesheet that owns each top-level element.
    ///
    /// Spec: XSLT 1.0 §5.6. `xsl:apply-imports` considers only that range. A floor equal
    /// to the element's own precedence means the stylesheet imported nothing.
    pub import_floors: BTreeMap<usize, u32>,
}

enum FlatItem {
    /// `href` is the literal attribute. `base` is the href of the stylesheet that contains it.
    Import { href: String, base: String },
    /// `base` is the href of the stylesheet whose top-level element this was.
    Element { xml: String, base: String },
}

pub(crate) fn prepare(
    stylesheet_xml: &str,
    loader: &mut dyn StylesheetLoader,
) -> Result<PreparedStylesheet, XsltError> {
    let document = XmlParser::parse_document(stylesheet_xml)
        .map_err(|error| XsltError::new(error.to_string()))?;
    let root = document
        .root_element()
        .ok_or_else(|| XsltError::new("stylesheet lacks document element"))?;
    if !top_level_combines(&document, root) {
        let mut precedence = BTreeMap::new();
        for &child in document.children(root) {
            if document.element(child).is_some() {
                precedence.insert(child, 0);
            }
        }
        let import_floors = precedence.clone();
        return Ok(PreparedStylesheet {
            document,
            precedence,
            module_bases: BTreeMap::new(),
            import_floors,
        });
    }
    let mut stack = Vec::new();
    let flat = flatten_xml(stylesheet_xml, "", loader, &mut stack)?;
    let mut counter = 0_u32;
    let mut parts = Vec::new();
    expand_imports(&flat, loader, &mut stack, &mut counter, &mut parts)?;
    reparse(&parts)
}

fn top_level_combines(doc: &XmlDocument, root: usize) -> bool {
    doc.children(root).iter().any(|child| {
        xsl_local(doc, *child).is_some_and(|local| matches!(local, "import" | "include"))
    })
}

fn flatten_xml(
    xml: &str,
    base: &str,
    loader: &mut dyn StylesheetLoader,
    stack: &mut Vec<String>,
) -> Result<Vec<FlatItem>, XsltError> {
    let doc = XmlParser::parse_document(xml).map_err(|error| XsltError::new(error.to_string()))?;
    let root = doc
        .root_element()
        .ok_or_else(|| XsltError::new("stylesheet lacks document element"))?;
    if is_stylesheet_root(&doc, root) {
        return flatten_children(&doc, root, base, loader, stack);
    }
    if doc
        .attribute(root, Some(XSLT_NAMESPACE), "version")
        .is_some()
    {
        // Spec: XSLT 1.0 §2.6.1. An included literal-result stylesheet is the
        // equivalent of one template whose match pattern is `/`.
        // Simplified stylesheet: the document element is the template body. Its XSLT
        // attributes (version, exclude-result-prefixes, extension-element-prefixes) are
        // not literal result attributes. Spec: XSLT 1.0 §2.3 and §2.6.1.
        let body = serialize_top_level(&doc, root, true);
        return Ok(vec![FlatItem::Element {
            xml: format!("<xsl:template match=\"/\">{body}</xsl:template>"),
            base: base.to_owned(),
        }]);
    }
    Err(XsltError::new(
        "included or imported document is not an XSLT stylesheet",
    ))
}

fn flatten_children(
    doc: &XmlDocument,
    root: usize,
    base: &str,
    loader: &mut dyn StylesheetLoader,
    stack: &mut Vec<String>,
) -> Result<Vec<FlatItem>, XsltError> {
    let mut imports = Vec::new();
    let mut rest = Vec::new();
    let mut past_imports = false;
    for &child in doc.children(root) {
        match doc.node_kind(child) {
            Some(XmlNodeKind::Text) => {
                let text = doc.text(child).unwrap_or("");
                if text.chars().all(is_stylesheet_space) {
                    continue;
                }
                return Err(XsltError::new(
                    "stylesheet has non-whitespace text at the top level",
                ));
            }
            Some(XmlNodeKind::Element) => {}
            Some(
                XmlNodeKind::Comment
                | XmlNodeKind::ProcessingInstruction
                | XmlNodeKind::Document
                | XmlNodeKind::Doctype,
            )
            | None => continue,
        }
        match xsl_local(doc, child) {
            Some("import") => {
                if past_imports {
                    return Err(XsltError::new(
                        "xsl:import must precede every other top-level element",
                    ));
                }
                imports.push(FlatItem::Import {
                    href: href_of(doc, child)?,
                    base: base.to_owned(),
                });
            }
            Some("include") => {
                past_imports = true;
                let href = href_of(doc, child)?;
                if stack.iter().any(|active| active == &href) {
                    return Err(XsltError::new("XSLT stylesheet include or import cycle"));
                }
                stack.push(href.clone());
                let xml = loader.load(&href, base)?;
                let mut included = flatten_xml(&xml, &href, loader, stack)?;
                stack.pop();
                let split = included
                    .iter()
                    .position(|item| !matches!(item, FlatItem::Import { .. }))
                    .unwrap_or(included.len());
                let mut more_rest = included.split_off(split);
                imports.append(&mut included);
                rest.append(&mut more_rest);
            }
            _ => {
                past_imports = true;
                rest.push(FlatItem::Element {
                    xml: serialize_top_level(doc, child, false),
                    base: base.to_owned(),
                });
            }
        }
    }
    imports.append(&mut rest);
    Ok(imports)
}

fn expand_imports(
    flat: &[FlatItem],
    loader: &mut dyn StylesheetLoader,
    stack: &mut Vec<String>,
    counter: &mut u32,
    out: &mut Vec<(String, u32, String, u32)>,
) -> Result<(), XsltError> {
    let mut index = 0_usize;
    let import_floor = *counter;
    while let Some(FlatItem::Import { href, base }) = flat.get(index) {
        if stack.iter().any(|active| active == href) {
            return Err(XsltError::new("XSLT stylesheet include or import cycle"));
        }
        stack.push(href.clone());
        let xml = loader.load(href, base)?;
        let child = flatten_xml(&xml, href, loader, stack)?;
        expand_imports(&child, loader, stack, counter, out)?;
        stack.pop();
        index += 1;
    }
    let precedence = *counter;
    *counter = counter
        .checked_add(1)
        .ok_or_else(|| XsltError::new("XSLT import precedence overflowed"))?;
    for item in flat.iter().skip(index) {
        match item {
            FlatItem::Element { xml, base } => {
                out.push((xml.clone(), precedence, base.clone(), import_floor));
            }
            FlatItem::Import { .. } => {
                return Err(XsltError::new(
                    "xsl:import must precede every other top-level element",
                ));
            }
        }
    }
    Ok(())
}

fn reparse(parts: &[(String, u32, String, u32)]) -> Result<PreparedStylesheet, XsltError> {
    let mut xml =
        String::from("<xsl:stylesheet xmlns:xsl=\"http://www.w3.org/1999/XSL/Transform\">");
    for (element, _, _, _) in parts {
        xml.push_str(element);
    }
    xml.push_str("</xsl:stylesheet>");
    let document =
        XmlParser::parse_document(&xml).map_err(|error| XsltError::new(error.to_string()))?;
    let root = document
        .root_element()
        .ok_or_else(|| XsltError::new("assembled stylesheet lacks a document element"))?;
    let elements: Vec<usize> = document
        .children(root)
        .iter()
        .copied()
        .filter(|node| document.element(*node).is_some())
        .collect();
    if elements.len() != parts.len() {
        return Err(XsltError::new(
            "assembled stylesheet did not preserve top-level elements",
        ));
    }
    let mut precedence = BTreeMap::new();
    let mut module_bases = BTreeMap::new();
    let mut import_floors = BTreeMap::new();
    for (node, (_, rank, base, floor)) in elements.iter().copied().zip(parts.iter()) {
        precedence.insert(node, *rank);
        module_bases.insert(node, base.clone());
        import_floors.insert(node, *floor);
    }
    Ok(PreparedStylesheet {
        document,
        precedence,
        module_bases,
        import_floors,
    })
}

fn href_of(doc: &XmlDocument, node: usize) -> Result<String, XsltError> {
    doc.attribute(node, None, "href")
        .map(str::to_owned)
        .ok_or_else(|| XsltError::new("xsl:import or xsl:include lacks href"))
}

fn is_stylesheet_root(doc: &XmlDocument, node: usize) -> bool {
    xsl_local(doc, node).is_some_and(|local| matches!(local, "stylesheet" | "transform"))
}

fn xsl_local(doc: &XmlDocument, node: usize) -> Option<&str> {
    let element = doc.element(node)?;
    if element.name.namespace.as_deref() == Some(XSLT_NAMESPACE) {
        Some(element.name.local.as_str())
    } else {
        None
    }
}

fn is_stylesheet_space(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\r' | '\n')
}

fn serialize_top_level(doc: &XmlDocument, node: usize, omit_xslt_attributes: bool) -> String {
    let mut ancestors = BTreeMap::new();
    let mut current = doc.parent(node);
    let mut chain = Vec::new();
    while let Some(parent) = current {
        chain.push(parent);
        current = doc.parent(parent);
    }
    for parent in chain.iter().rev() {
        if let Some(element) = doc.element(*parent) {
            for (prefix, uri) in &element.namespace_declarations {
                ancestors.insert(prefix.clone(), uri.clone());
            }
        }
    }
    let mut out = String::new();
    write_element(
        doc,
        node,
        &BTreeMap::new(),
        &ancestors,
        omit_xslt_attributes,
        &mut out,
    );
    out
}

fn write_node(
    doc: &XmlDocument,
    node: usize,
    inherited: &BTreeMap<Option<String>, Option<String>>,
    out: &mut String,
) {
    if let Some(text) = doc.text(node) {
        out.push_str(&escape_text(text));
        return;
    }
    if doc.element(node).is_some() {
        write_element(doc, node, inherited, &BTreeMap::new(), false, out);
    }
}

fn write_element(
    doc: &XmlDocument,
    node: usize,
    inherited: &BTreeMap<Option<String>, Option<String>>,
    extra: &BTreeMap<Option<String>, Option<String>>,
    omit_xslt_attributes: bool,
    out: &mut String,
) {
    let Some(element) = doc.element(node) else {
        return;
    };
    let mut local = inherited.clone();
    for (prefix, uri) in extra {
        local.insert(prefix.clone(), uri.clone());
    }
    for (prefix, uri) in &element.namespace_declarations {
        local.insert(prefix.clone(), uri.clone());
    }
    out.push('<');
    out.push_str(&qname(element.name.prefix.as_deref(), &element.name.local));
    for (prefix, uri) in &local {
        if inherited.get(prefix) != Some(uri) {
            write_xmlns(prefix.as_deref(), uri.as_deref(), out);
        }
    }
    for attribute in &element.attributes {
        if omit_xslt_attributes && attribute.name.namespace.as_deref() == Some(XSLT_NAMESPACE) {
            continue;
        }
        out.push(' ');
        out.push_str(&qname(
            attribute.name.prefix.as_deref(),
            &attribute.name.local,
        ));
        out.push_str("=\"");
        out.push_str(&escape_attr(&attribute.value));
        out.push('"');
    }
    let children: Vec<usize> = doc
        .children(node)
        .iter()
        .copied()
        .filter(|child| doc.text(*child).is_some() || doc.element(*child).is_some())
        .collect();
    if children.is_empty() {
        out.push_str("/>");
        return;
    }
    out.push('>');
    for child in children {
        write_node(doc, child, &local, out);
    }
    out.push_str("</");
    out.push_str(&qname(element.name.prefix.as_deref(), &element.name.local));
    out.push('>');
}

fn write_xmlns(prefix: Option<&str>, uri: Option<&str>, out: &mut String) {
    out.push(' ');
    match prefix {
        Some(prefix) => {
            out.push_str("xmlns:");
            out.push_str(prefix);
        }
        None => out.push_str("xmlns"),
    }
    out.push_str("=\"");
    out.push_str(&escape_attr(uri.unwrap_or("")));
    out.push('"');
}
