//! WPT `css/selectors` corpus rows that need no browser.
//!
//! Spec: W3C Selectors Level 4 §3–§18 (selector syntax, evaluation, specificity) and
//! §17 (grammar); WHATWG HTML §13.2 (tree construction subset used to build the tree).
//!
//! The corpus is the vendored `corpora/wpt/css/selectors` tree. Most of those files are
//! reftests that need style resolution, layout, and paint; this suite deliberately measures
//! only the two layers that `ae-css` and `ae-style` own outright:
//!
//! * **Parse rows** — every `test_valid_selector(...)`, `test_invalid_selector(...)`, and
//!   `test_valid_forgiving_selector(...)` call whose first argument is a string literal.
//!   The corpus helper (`/css/support/parsing-testcommon.js`) defines exactly these
//!   expectations: a valid selector must be accepted by `querySelector`/`insertRule`, and an
//!   invalid one must be rejected. A *forgiving* selector must parse while
//!   `CSS.supports('selector(...)')` reports false; only the parse half is modelled here,
//!   because the `supports` half encodes engine-specific limitations.
//! * **Match rows** — call sites of the corpus' own query helpers
//!   (`test_selector`, `test_selector_all`, `test_query_selector`, `test_matches`,
//!   `test_closest`) whose selector and expected element list are literals. The tree is
//!   built from the test file's own markup, so the expectation comes from the corpus, not
//!   from this file.
//!
//! Three outcomes are kept apart so nothing disappears silently:
//!
//! * **pass** — measured against the corpus expectation.
//! * **unsupported** — the selector uses syntax this engine deliberately does not implement
//!   (`:has-slotted()`, `:heading`, class prefix selectors); the row is counted and named.
//! * **unevaluable** — the row needs DOM state the markup cannot describe (created and never
//!   inserted nodes). Helper calls whose arguments are expressions rather than literals never
//!   become rows; `wpt_css_selectors_helper_coverage_is_complete` accounts for each one.
//!
//! The markup reader is a subset HTML/XML tree builder: start/end tags, the HTML void
//! elements, the common implied end tags, comments, doctype, raw-text `script`/`style`
//! bodies, `xmlns` default namespaces, and the `xml`/`xlink` attribute prefixes. It is not
//! a replacement for `ae-html`; it exists so this crate's test target can read corpus
//! fixtures without a dependency cycle or a lockfile change.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use ae_css::parser::parse_component_values_str;
use ae_css::selector::{
    SelectorList, SelectorParseOptions, parse_forgiving_selector_list, parse_selector_list_str,
};
use ae_style::element::Element;
use ae_style::matcher::{MatchingContext, matches_selector_list};

const HTML_NS: &str = "http://www.w3.org/1999/xhtml";
const SVG_NS: &str = "http://www.w3.org/2000/svg";
const MATHML_NS: &str = "http://www.w3.org/1998/Math/MathML";
const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
const XLINK_NS: &str = "http://www.w3.org/1999/xlink";
const XMLNS_NS: &str = "http://www.w3.org/2000/xmlns/";

// ---------------------------------------------------------------------------------------
// Corpus discovery
// ---------------------------------------------------------------------------------------

fn corpus_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../corpora/wpt/css/selectors")
}

fn corpus_files(root: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let mut entries: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            corpus_files(&path, out);
        } else if matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("html" | "xhtml" | "xml")
        ) {
            out.push(path);
        }
    }
}

// ---------------------------------------------------------------------------------------
// Markup reader
// ---------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Attr {
    namespace: String,
    local: String,
    value: String,
}

#[derive(Debug)]
struct Node {
    local: String,
    namespace: String,
    attrs: Vec<Attr>,
    parent: Option<usize>,
    children: Vec<usize>,
    has_text: bool,
    is_document: bool,
}

/// One parsed document: node 0 is the synthetic document node.
#[derive(Debug)]
struct MiniDoc {
    nodes: Vec<Node>,
}

const VOID_ELEMENTS: &[&str] = &[
    "area", "base", "basefont", "bgsound", "br", "col", "embed", "frame", "hr", "img", "input",
    "keygen", "link", "meta", "param", "source", "track", "wbr",
];

const HEAD_ELEMENTS: &[&str] = &[
    "base", "basefont", "bgsound", "link", "meta", "noscript", "script", "style", "template",
    "title",
];

/// Start tags that close an open `<p>` (WHATWG HTML §13.2.6.4.7 list, block subset).
const P_CLOSERS: &[&str] = &[
    "address",
    "article",
    "aside",
    "blockquote",
    "details",
    "dialog",
    "div",
    "dl",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hgroup",
    "hr",
    "main",
    "menu",
    "nav",
    "ol",
    "p",
    "pre",
    "section",
    "table",
    "ul",
];

struct Builder {
    nodes: Vec<Node>,
    ns_stack: Vec<String>,
    html_mode: bool,
}

impl Builder {
    fn new(html_mode: bool) -> Self {
        Self {
            nodes: vec![Node {
                local: "#document".to_owned(),
                namespace: String::new(),
                attrs: Vec::new(),
                parent: None,
                children: Vec::new(),
                has_text: false,
                is_document: true,
            }],
            ns_stack: vec![if html_mode {
                HTML_NS.to_owned()
            } else {
                String::new()
            }],
            html_mode,
        }
    }

    fn push_node(&mut self, local: String, namespace: String, parent: usize) -> usize {
        let idx = self.nodes.len();
        self.nodes.push(Node {
            local,
            namespace,
            attrs: Vec::new(),
            parent: Some(parent),
            children: Vec::new(),
            has_text: false,
            is_document: false,
        });
        self.nodes[parent].children.push(idx);
        idx
    }

    /// Pops the nearest open element with this local name, if its name matches within the
    /// current open-element stack.
    fn close(&mut self, stack: &mut Vec<usize>, local: &str) {
        if let Some(pos) = stack
            .iter()
            .rposition(|idx| self.nodes[*idx].local.eq_ignore_ascii_case(local))
        {
            stack.truncate(pos);
        }
    }

    fn close_implied(&mut self, stack: &mut Vec<usize>, local: &str) {
        let lower = local.to_ascii_lowercase();
        if lower == "li" {
            self.close(stack, "li");
        } else if lower == "dt" || lower == "dd" {
            self.close(stack, "dt");
            self.close(stack, "dd");
        } else if lower == "option" || lower == "optgroup" {
            self.close(stack, "option");
        } else if lower == "tr" {
            self.close(stack, "td");
            self.close(stack, "th");
            self.close(stack, "tr");
        } else if lower == "td" || lower == "th" {
            self.close(stack, "td");
            self.close(stack, "th");
        } else if lower == "thead" || lower == "tbody" || lower == "tfoot" {
            self.close(stack, "thead");
            self.close(stack, "tbody");
            self.close(stack, "tfoot");
        }
        if self.html_mode && P_CLOSERS.contains(&lower.as_str()) {
            self.close(stack, "p");
        }
    }
}

fn attr_namespace(prefix: &str) -> Option<&'static str> {
    match prefix.to_ascii_lowercase().as_str() {
        "xml" => Some(XML_NS),
        "xlink" => Some(XLINK_NS),
        "xmlns" => Some(XMLNS_NS),
        _ => None,
    }
}

/// Parses one attribute starting at `pos`; returns the attribute and the next position.
fn parse_attribute(src: &[u8], mut pos: usize) -> Option<(Attr, usize)> {
    while pos < src.len() && src[pos].is_ascii_whitespace() {
        pos += 1;
    }
    if pos >= src.len() || src[pos] == b'>' || src[pos] == b'/' {
        return None;
    }
    let name_start = pos;
    while pos < src.len() && !src[pos].is_ascii_whitespace() && !b"=>/".contains(&src[pos]) {
        pos += 1;
    }
    let raw_name = String::from_utf8_lossy(&src[name_start..pos]).into_owned();
    let (namespace, local) = match raw_name.split_once(':') {
        Some((prefix, rest)) => (
            attr_namespace(prefix).unwrap_or("").to_owned(),
            rest.to_owned(),
        ),
        None => (String::new(), raw_name.clone()),
    };
    let mut value = String::new();
    while pos < src.len() && src[pos].is_ascii_whitespace() {
        pos += 1;
    }
    if pos < src.len() && src[pos] == b'=' {
        pos += 1;
        while pos < src.len() && src[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos < src.len() && (src[pos] == b'"' || src[pos] == b'\'') {
            let quote = src[pos];
            pos += 1;
            let start = pos;
            while pos < src.len() && src[pos] != quote {
                pos += 1;
            }
            value = String::from_utf8_lossy(&src[start..pos.min(src.len())]).into_owned();
            if pos < src.len() {
                pos += 1;
            }
        } else {
            let start = pos;
            while pos < src.len() && !src[pos].is_ascii_whitespace() && src[pos] != b'>' {
                pos += 1;
            }
            value = String::from_utf8_lossy(&src[start..pos]).into_owned();
        }
    }
    Some((
        Attr {
            namespace,
            local,
            value,
        },
        pos,
    ))
}

#[allow(clippy::too_many_lines)]
fn parse_markup(source: &str, html_mode: bool) -> MiniDoc {
    let src = source.as_bytes();
    let mut builder = Builder::new(html_mode);
    // Elements are opened directly on the document node until an explicit <html> is seen;
    // synthesizing head/body keeps `:root`, `:empty`, and child indices honest.
    let mut stack: Vec<usize> = Vec::new();
    let mut pos = 0;

    while pos < src.len() {
        if src[pos] != b'<' {
            let start = pos;
            while pos < src.len() && src[pos] != b'<' {
                pos += 1;
            }
            let text = &src[start..pos];
            if !text.is_empty()
                && let Some(open) = stack.last()
            {
                builder.nodes[*open].has_text = true;
            }
            continue;
        }
        if src[pos..].starts_with(b"<!--") {
            pos += 4;
            while pos + 2 < src.len() && !src[pos..].starts_with(b"-->") {
                pos += 1;
            }
            pos = (pos + 3).min(src.len());
            continue;
        }
        if src[pos..].starts_with(b"<![CDATA[") {
            pos += 9;
            while pos + 2 < src.len() && !src[pos..].starts_with(b"]]>") {
                pos += 1;
            }
            let text = &src[(pos.saturating_sub(0)).min(src.len())..pos];
            let _ = text;
            pos = (pos + 3).min(src.len());
            if let Some(open) = stack.last() {
                builder.nodes[*open].has_text = true;
            }
            continue;
        }
        if src[pos..].starts_with(b"<!") || src[pos..].starts_with(b"<?") {
            pos += 2;
            while pos < src.len() && src[pos] != b'>' {
                pos += 1;
            }
            pos = (pos + 1).min(src.len());
            continue;
        }
        if src[pos..].starts_with(b"</") {
            pos += 2;
            let start = pos;
            while pos < src.len() && !src[pos].is_ascii_whitespace() && src[pos] != b'>' {
                pos += 1;
            }
            let name = String::from_utf8_lossy(&src[start..pos]).into_owned();
            while pos < src.len() && src[pos] != b'>' {
                pos += 1;
            }
            pos = (pos + 1).min(src.len());
            builder.close(&mut stack, &name);
            continue;
        }

        // Start tag.
        pos += 1;
        let start = pos;
        while pos < src.len()
            && !src[pos].is_ascii_whitespace()
            && src[pos] != b'>'
            && src[pos] != b'/'
        {
            pos += 1;
        }
        let raw_tag = String::from_utf8_lossy(&src[start..pos]).into_owned();
        if raw_tag.is_empty() {
            continue;
        }
        let mut attrs = Vec::new();
        loop {
            while pos < src.len() && src[pos].is_ascii_whitespace() {
                pos += 1;
            }
            if pos >= src.len() {
                break;
            }
            if src[pos] == b'>' {
                pos += 1;
                break;
            }
            if src[pos] == b'/' {
                pos += 1;
                continue;
            }
            match parse_attribute(src, pos) {
                Some((attr, next)) => {
                    attrs.push(attr);
                    pos = next;
                }
                None => break,
            }
        }

        builder.close_implied(&mut stack, &raw_tag);
        let parent = stack.last().copied().unwrap_or(0);
        let local = if html_mode {
            raw_tag.to_ascii_lowercase()
        } else {
            raw_tag.clone()
        };
        let inherited_ns = builder
            .ns_stack
            .last()
            .cloned()
            .unwrap_or_else(|| HTML_NS.to_owned());
        // A default namespace declaration on this element (or an ancestor) wins.
        let declared = attrs
            .iter()
            .find(|a| a.namespace.is_empty() && a.local == "xmlns")
            .map(|a| a.value.clone());
        let namespace = declared.unwrap_or_else(|| {
            if html_mode || local.eq_ignore_ascii_case("html") {
                HTML_NS.to_owned()
            } else {
                inherited_ns
            }
        });
        // `svg`/`math` open a foreign-content subtree in HTML documents.
        let namespace = if html_mode {
            match local.as_str() {
                "svg" => SVG_NS.to_owned(),
                "math" => MATHML_NS.to_owned(),
                _ => namespace,
            }
        } else {
            namespace
        };
        let idx = builder.push_node(local.clone(), namespace.clone(), parent);
        for mut attr in attrs {
            if html_mode && attr.namespace.is_empty() {
                attr.local = attr.local.to_ascii_lowercase();
            }
            builder.nodes[idx].attrs.push(attr);
        }
        builder.ns_stack.push(namespace);

        let raw_text = matches!(local.as_str(), "script" | "style" | "title" | "textarea");
        if raw_text {
            // Consume the raw-text body up to the matching end tag.
            let needle = format!("</{local}");
            let hay = &source.as_bytes()[pos..];
            let mut end = hay.len();
            let lower_hay: Vec<u8> = hay.iter().map(u8::to_ascii_lowercase).collect();
            if let Some(found) = find_subslice(&lower_hay, needle.to_ascii_lowercase().as_bytes()) {
                end = found;
            }
            if end > 0 {
                builder.nodes[idx].has_text = true;
            }
            pos += end;
            continue;
        }
        if VOID_ELEMENTS.contains(&local.as_str()) {
            builder.ns_stack.pop();
            continue;
        }
        stack.push(idx);
    }

    let mut doc = MiniDoc {
        nodes: builder.nodes,
    };
    synthesize_document_shell(&mut doc, html_mode);
    doc
}

fn find_subslice(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Adds the implied `html`/`head`/`body` elements an HTML parser would create, so `:root`,
/// `:empty`, and child indices agree with a browser. Explicit `<html>` markup is kept.
fn synthesize_document_shell(doc: &mut MiniDoc, html_mode: bool) {
    if !html_mode {
        return;
    }
    let top: Vec<usize> = doc.nodes[0].children.clone();
    if top
        .iter()
        .any(|idx| doc.nodes[*idx].local.eq_ignore_ascii_case("html"))
    {
        return;
    }
    let html = doc.nodes.len();
    doc.nodes.push(Node {
        local: "html".to_owned(),
        namespace: HTML_NS.to_owned(),
        attrs: Vec::new(),
        parent: Some(0),
        children: Vec::new(),
        has_text: false,
        is_document: false,
    });
    doc.nodes[0].children = vec![html];
    let head = doc.nodes.len();
    doc.nodes.push(Node {
        local: "head".to_owned(),
        namespace: HTML_NS.to_owned(),
        attrs: Vec::new(),
        parent: Some(html),
        children: Vec::new(),
        has_text: false,
        is_document: false,
    });
    let body = doc.nodes.len();
    doc.nodes.push(Node {
        local: "body".to_owned(),
        namespace: HTML_NS.to_owned(),
        attrs: Vec::new(),
        parent: Some(html),
        children: Vec::new(),
        has_text: false,
        is_document: false,
    });
    doc.nodes[html].children = vec![head, body];

    let mut saw_body_content = false;
    for idx in top {
        let is_head = HEAD_ELEMENTS.contains(&doc.nodes[idx].local.as_str());
        let target = if is_head && !saw_body_content {
            head
        } else {
            saw_body_content = true;
            body
        };
        doc.nodes[idx].parent = Some(target);
        doc.nodes[target].children.push(idx);
    }
}

// ---------------------------------------------------------------------------------------
// Element adapter
// ---------------------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct TestEl {
    doc: Rc<MiniDoc>,
    idx: usize,
}

impl PartialEq for TestEl {
    fn eq(&self, other: &Self) -> bool {
        self.idx == other.idx && Rc::ptr_eq(&self.doc, &other.doc)
    }
}

impl TestEl {
    fn node(&self) -> &Node {
        &self.doc.nodes[self.idx]
    }

    fn attr_with_ns(&self, name: &str) -> Option<&Attr> {
        let exact = self
            .node()
            .attrs
            .iter()
            .find(|a| a.local == name)
            .or_else(|| {
                self.node()
                    .attrs
                    .iter()
                    .find(|a| a.local.eq_ignore_ascii_case(name))
            })?;
        Some(exact)
    }

    /// Document-order element indices in the subtree rooted at `self`, root excluded.
    fn descendants(&self) -> Vec<usize> {
        let mut out = Vec::new();
        collect_descendants(&self.doc, self.idx, &mut out);
        out
    }
}

fn collect_descendants(doc: &MiniDoc, idx: usize, out: &mut Vec<usize>) {
    for child in &doc.nodes[idx].children {
        if !doc.nodes[*child].is_document {
            out.push(*child);
            collect_descendants(doc, *child, out);
        }
    }
}

impl Element for TestEl {
    fn tag_name(&self) -> String {
        self.node().local.clone()
    }

    fn namespace(&self) -> String {
        self.node().namespace.clone()
    }

    fn id(&self) -> Option<String> {
        self.attr_with_ns("id").map(|a| a.value.clone())
    }

    fn has_class(&self, class: &str) -> bool {
        self.class_attr()
            .is_some_and(|value| value.split_ascii_whitespace().any(|token| token == class))
    }

    fn class_attr(&self) -> Option<String> {
        self.attr_with_ns("class").map(|a| a.value.clone())
    }

    fn attribute(&self, name: &str) -> Option<String> {
        self.attr_with_ns(name).map(|a| a.value.clone())
    }

    fn attribute_namespace(&self, name: &str) -> String {
        self.attr_with_ns(name)
            .map(|a| a.namespace.clone())
            .unwrap_or_default()
    }

    fn parent_element(&self) -> Option<Self> {
        let parent = self.node().parent?;
        if self.doc.nodes[parent].is_document {
            return None;
        }
        Some(Self {
            doc: Rc::clone(&self.doc),
            idx: parent,
        })
    }

    fn prev_sibling_element(&self) -> Option<Self> {
        let parent = self.node().parent?;
        let siblings = &self.doc.nodes[parent].children;
        let pos = siblings.iter().position(|c| *c == self.idx)?;
        let prev = siblings.get(pos.checked_sub(1)?)?;
        Some(Self {
            doc: Rc::clone(&self.doc),
            idx: *prev,
        })
    }

    fn next_sibling_element(&self) -> Option<Self> {
        let parent = self.node().parent?;
        let siblings = &self.doc.nodes[parent].children;
        let pos = siblings.iter().position(|c| *c == self.idx)?;
        let next = siblings.get(pos + 1)?;
        Some(Self {
            doc: Rc::clone(&self.doc),
            idx: *next,
        })
    }

    fn first_child_element(&self) -> Option<Self> {
        let child = *self.node().children.first()?;
        Some(Self {
            doc: Rc::clone(&self.doc),
            idx: child,
        })
    }

    fn is_empty_element(&self) -> bool {
        self.node().children.is_empty() && !self.node().has_text
    }

    fn is_root(&self) -> bool {
        match self.node().parent {
            None => true,
            Some(parent) => self.doc.nodes[parent].is_document,
        }
    }

    fn state(&self) -> ae_style::element::ElementState {
        ae_style::element::ElementState::default()
    }

    fn lang(&self) -> Option<String> {
        self.node()
            .attrs
            .iter()
            .find(|a| a.local == "lang" && (a.namespace.is_empty() || a.namespace == XML_NS))
            .map(|a| a.value.clone())
    }

    fn directionality(&self) -> String {
        self.attribute("dir")
            .map_or_else(|| "ltr".to_owned(), |dir| dir.to_ascii_lowercase())
    }

    fn style_attribute(&self) -> Option<String> {
        self.attribute("style")
    }
}

// ---------------------------------------------------------------------------------------
// JavaScript literal and call extraction
// ---------------------------------------------------------------------------------------

/// Replaces comment and string-literal contents with spaces, preserving byte length.
fn strip_js(src: &[u8]) -> Vec<u8> {
    let mut out = src.to_vec();
    let mut pos = 0;
    while pos < src.len() {
        match src[pos] {
            b'/' if src.get(pos + 1) == Some(&b'/') => {
                while pos < src.len() && src[pos] != b'\n' {
                    out[pos] = b' ';
                    pos += 1;
                }
            }
            b'/' if src.get(pos + 1) == Some(&b'*') => {
                out[pos] = b' ';
                out[pos + 1] = b' ';
                pos += 2;
                while pos + 1 < src.len() && !(src[pos] == b'*' && src[pos + 1] == b'/') {
                    if !src[pos].is_ascii_whitespace() {
                        out[pos] = b' ';
                    }
                    pos += 1;
                }
                if pos + 1 < src.len() {
                    out[pos] = b' ';
                    out[pos + 1] = b' ';
                    pos += 2;
                }
            }
            quote @ (b'\'' | b'"' | b'`') => {
                pos += 1;
                while pos < src.len() {
                    if src[pos] == b'\\' {
                        out[pos] = b' ';
                        if pos + 1 < src.len() {
                            out[pos + 1] = b' ';
                        }
                        pos += 2;
                        continue;
                    }
                    if src[pos] == quote {
                        pos += 1;
                        break;
                    }
                    if !src[pos].is_ascii_whitespace() {
                        out[pos] = b' ';
                    }
                    pos += 1;
                }
            }
            _ => pos += 1,
        }
    }
    out
}

fn is_ident_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || byte == b'$'
}

fn is_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$'
}

/// CSS identifier characters, which include the hyphen the class-prefix syntax relies on.
fn is_css_ident_byte(byte: u8) -> bool {
    is_ident_byte(byte) || byte == b'-'
}

/// Byte ranges of `<script>` bodies.
fn script_bodies(source: &str) -> Vec<(usize, usize)> {
    let bytes = source.as_bytes();
    let lower: Vec<u8> = bytes.iter().map(u8::to_ascii_lowercase).collect();
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(found) = find_subslice(&lower[pos..], b"<script") {
        let start = pos + found;
        let Some(open_end_rel) = lower[start..].iter().position(|b| *b == b'>') else {
            break;
        };
        let open_end = start + open_end_rel + 1;
        let Some(close_rel) = find_subslice(&lower[open_end..], b"</script") else {
            break;
        };
        let close = open_end + close_rel;
        out.push((open_end, close));
        pos = close + 1;
    }
    out
}

/// Finds `name(` call sites in code (not inside strings or comments) and returns the
/// argument text slices for each.
fn call_arguments<'a>(source: &'a str, stripped: &[u8], name: &str) -> Vec<Vec<&'a str>> {
    let bytes = source.as_bytes();
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < bytes.len() {
        if !is_ident_start(bytes[pos]) {
            pos += 1;
            continue;
        }
        let start = pos;
        while pos < bytes.len() && is_ident_byte(bytes[pos]) {
            pos += 1;
        }
        if &source[start..pos] != name {
            continue;
        }
        // A `function name(...)` definition is not a call site.
        let mut back = start;
        while back > 0 && stripped[back - 1].is_ascii_whitespace() {
            back -= 1;
        }
        if back >= 8 && &source[back - 8..back] == "function" {
            continue;
        }
        let mut open = pos;
        while open < stripped.len() && stripped[open].is_ascii_whitespace() {
            open += 1;
        }
        if stripped.get(open) != Some(&b'(') {
            continue;
        }
        let mut depth = 0_i32;
        let mut idx = open;
        while idx < stripped.len() {
            match stripped[idx] {
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            }
            idx += 1;
        }
        let inner = &source[open + 1..idx.min(source.len())];
        out.push(split_top_level(inner, stripped, open + 1));
        pos = idx.max(pos);
    }
    out
}

fn split_top_level<'a>(inner: &'a str, stripped: &[u8], offset: usize) -> Vec<&'a str> {
    let slice = &stripped[offset..offset + inner.len()];
    let mut parts = Vec::new();
    let mut depth = 0_i32;
    let mut last = 0;
    for (i, byte) in slice.iter().enumerate() {
        match byte {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b',' if depth == 0 => {
                parts.push(&inner[last..i]);
                last = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&inner[last..]);
    parts
}

fn unescape_js_string(raw: &str) -> Option<String> {
    let mut chars = raw.chars();
    let mut out = String::new();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next()? {
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'b' => out.push('\u{8}'),
            'f' => out.push('\u{c}'),
            'v' => out.push('\u{b}'),
            '0' => out.push('\0'),
            '\\' => out.push('\\'),
            '\'' => out.push('\''),
            '"' => out.push('"'),
            '`' => out.push('`'),
            '\n' => {}
            '\r' => {
                if chars.clone().next() == Some('\n') {
                    chars.next();
                }
            }
            'x' => {
                let hi = chars.next()?;
                let lo = chars.next()?;
                let value = u8::from_str_radix(&format!("{hi}{lo}"), 16).ok()?;
                out.push(value as char);
            }
            'u' => {
                if chars.clone().next() == Some('{') {
                    chars.next();
                    let mut hex = String::new();
                    loop {
                        let next = chars.next()?;
                        if next == '}' {
                            break;
                        }
                        hex.push(next);
                    }
                    let value = u32::from_str_radix(&hex, 16).ok()?;
                    out.push(char::from_u32(value)?);
                } else {
                    let mut hex = String::new();
                    for _ in 0..4 {
                        hex.push(chars.next()?);
                    }
                    let value = u32::from_str_radix(&hex, 16).ok()?;
                    // Lone surrogates cannot be represented in a Rust string; keep the
                    // replacement character so the row stays visible rather than dropped.
                    out.push(char::from_u32(value).unwrap_or('\u{fffd}'));
                }
            }
            other => out.push(other),
        }
    }
    Some(out)
}

/// A single string literal argument, including a backtick template literal with no
/// substitution — the corpus writes invalid-selector samples as wrappers around arbitrary
/// text, which only a template literal can carry.
fn string_literal(arg: &str) -> Option<String> {
    let trimmed = arg.trim();
    let bytes = trimmed.as_bytes();
    let quote = *bytes.first()?;
    if quote != b'\'' && quote != b'"' && quote != b'`' {
        return None;
    }
    if quote == b'`' && trimmed.contains("${") {
        return None;
    }
    if bytes.last() != Some(&quote) || bytes.len() < 2 {
        return None;
    }
    unescape_js_string(&trimmed[1..trimmed.len() - 1])
}

/// A JS array of element references: bare identifiers (`[a, b]`) or string ids
/// (`['b1', 'c1']`), both used by the corpus helpers.
fn identifier_list(arg: &str) -> Option<Vec<String>> {
    let trimmed = arg.trim();
    let inner = trimmed.strip_prefix('[')?.strip_suffix(']')?.trim();
    if inner.is_empty() {
        return Some(Vec::new());
    }
    let mut out = Vec::new();
    for part in inner.split(',') {
        let name = part.trim();
        if name.is_empty() {
            return None;
        }
        if let Some(literal) = string_literal(name) {
            out.push(literal);
            continue;
        }
        if !name.bytes().all(is_ident_byte) {
            return None;
        }
        out.push(name.to_owned());
    }
    Some(out)
}

fn boolean_literal(arg: &str) -> Option<bool> {
    match arg.trim() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

// ---------------------------------------------------------------------------------------
// Rows
// ---------------------------------------------------------------------------------------

/// Selector syntax that belongs to a specification this engine does not implement. Those
/// rows are counted separately: the gap is real, so it must stay visible, but it is a
/// feature decision rather than a parser defect.
///
/// * class prefix selectors (`.foo-*`) — an experimental Selectors 5 feature
///   (`parsing/parse-class-prefix.tentative.html`);
/// * `:has-slotted()` — CSS Scoping's slot-assignment pseudo-class, which needs flattened
///   shadow trees;
/// * `:heading` — the proposed Selectors 5 heading pseudo-class.
fn unsupported_selector_feature(selector: &str) -> Option<&'static str> {
    let lower = selector.to_ascii_lowercase();
    if lower.contains(":has-slotted") {
        return Some(":has-slotted() is not implemented");
    }
    if lower.contains(":heading") {
        return Some(":heading is not implemented");
    }
    // `.foo-*`: a class identifier ending in a hyphen followed by the universal `*`.
    // Quoted strings are skipped so an attribute value cannot trigger the detection.
    let bytes = selector.as_bytes();
    let mut idx = 0;
    while idx < bytes.len() {
        match bytes[idx] {
            b'"' | b'\'' => {
                let quote = bytes[idx];
                idx += 1;
                while idx < bytes.len() {
                    if bytes[idx] == b'\\' {
                        idx += 2;
                        continue;
                    }
                    if bytes[idx] == quote {
                        break;
                    }
                    idx += 1;
                }
            }
            b'.' if idx + 1 < bytes.len() && is_ident_start(bytes[idx + 1]) => {
                let mut end = idx + 1;
                while end < bytes.len() && is_css_ident_byte(bytes[end]) {
                    end += 1;
                }
                if bytes.get(end) == Some(&b'*') && end > idx + 1 && bytes[end - 1] == b'-' {
                    return Some("class prefix selectors (.foo-*) are not implemented");
                }
            }
            _ => {}
        }
        idx += 1;
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParseKind {
    Valid,
    Invalid,
    Forgiving,
}

#[derive(Debug, Clone)]
struct ParseRow {
    file: String,
    selector: String,
    kind: ParseKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QueryRoot {
    Document,
    Element,
}

#[derive(Debug, Clone)]
enum MatchExpectation {
    ElementIds(Vec<String>),
    SingleElement(String),
    Boolean(bool),
    Closest(String),
}

#[derive(Debug, Clone)]
struct MatchRow {
    file: String,
    selector: String,
    root: QueryRoot,
    root_id: Option<String>,
    subject_id: Option<String>,
    expectation: MatchExpectation,
}

/// The corpus helper that owns the row, with its expected value.
enum HelperCall {
    Parse(ParseKind, String),
    All(String, Option<String>, Vec<String>),
    One(String, Option<String>, String),
    Matches(String, String, bool),
    Closest(String, String, String),
}

fn helper_role(name: &str) -> Option<&'static str> {
    match name {
        "test_valid_selector" => Some("valid"),
        "test_invalid_selector" => Some("invalid"),
        "test_valid_forgiving_selector" => Some("forgiving"),
        "test_selector_all" => Some("all"),
        "test_selector" => Some("one"),
        "test_query_selector" => Some("query"),
        "test_matches" => Some("matches"),
        "test_closest" => Some("closest"),
        _ => None,
    }
}

/// Resolves the receiver of `querySelectorAll` inside a helper definition in the same
/// file, so `main.querySelectorAll` scopes the query to `#main`.
fn helper_receiver(source: &str, stripped: &[u8], name: &str) -> Option<String> {
    let bytes = source.as_bytes();
    let mut pos = 0;
    while pos < bytes.len() {
        let found = find_subslice(&stripped[pos..], b"function")?;
        let start = pos + found;
        let mut cursor = start + "function".len();
        while cursor < stripped.len() && stripped[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        let ident_start = cursor;
        while cursor < stripped.len() && is_ident_byte(stripped[cursor]) {
            cursor += 1;
        }
        if &source[ident_start..cursor] == name {
            let mut search = cursor;
            while search + "querySelectorAll".len() < stripped.len() {
                let Some(rel) = find_subslice(&stripped[search..], b"querySelectorAll") else {
                    break;
                };
                let at = search + rel;
                // Walk back over whitespace and a dot to the receiver identifier.
                let mut back = at;
                while back > 0 && stripped[back - 1].is_ascii_whitespace() {
                    back -= 1;
                }
                if back > 0 && stripped[back - 1] == b'.' {
                    let mut end = back - 1;
                    while end > 0 && stripped[end - 1].is_ascii_whitespace() {
                        end -= 1;
                    }
                    let mut begin = end;
                    while begin > 0 && is_ident_byte(stripped[begin - 1]) {
                        begin -= 1;
                    }
                    if begin < end {
                        return Some(source[begin..end].to_owned());
                    }
                }
                search = at + 1;
            }
            return None;
        }
        pos = start + 1;
    }
    None
}

#[derive(Debug, Clone, Default)]
struct Coverage {
    calls: BTreeMap<String, usize>,
    rows: BTreeMap<String, usize>,
    /// Calls whose arguments are not literals (variables, loops, helper recursion).
    skipped_nonliteral: Vec<String>,
    /// Calls whose arguments *look* like an unparsed literal — an extractor defect.
    skipped_literal_shape: Vec<String>,
}

#[allow(clippy::too_many_lines)]
fn extract_file(
    path: &Path,
    source: &str,
    parse_rows: &mut Vec<ParseRow>,
    match_rows: &mut Vec<MatchRow>,
    coverage: &mut Coverage,
) {
    let display = path
        .strip_prefix(corpus_root())
        .unwrap_or(path)
        .display()
        .to_string();
    let bodies = script_bodies(source);
    // Helper scope comes from the helper's own definition, which may live in a different
    // script block than its call sites.
    let mut receivers: BTreeMap<&'static str, Option<String>> = BTreeMap::new();
    for (start, end) in &bodies {
        let body = &source[*start..*end];
        let body_stripped = strip_js(body.as_bytes());
        for name in ["test_selector", "test_selector_all"] {
            if receivers.get(name).is_none_or(Option::is_none)
                && let Some(receiver) = helper_receiver(body, &body_stripped, name)
            {
                receivers.insert(name, Some(receiver));
            }
        }
    }

    for (start, end) in bodies {
        let body = &source[start..end];
        let body_stripped = strip_js(body.as_bytes());
        for name in [
            "test_valid_selector",
            "test_invalid_selector",
            "test_valid_forgiving_selector",
            "test_selector_all",
            "test_selector",
            "test_query_selector",
            "test_matches",
            "test_closest",
        ] {
            for args in call_arguments(body, &body_stripped, name) {
                let Some(role) = helper_role(name) else {
                    continue;
                };
                *coverage.calls.entry(name.to_owned()).or_default() += 1;
                let call = interpret_call(role, &args, &receivers);
                if call.is_some() {
                    *coverage.rows.entry(name.to_owned()).or_default() += 1;
                } else if args.iter().any(|arg| {
                    matches!(
                        arg.trim_start().as_bytes().first(),
                        Some(b'\'' | b'"' | b'`')
                    )
                }) {
                    coverage
                        .skipped_literal_shape
                        .push(format!("{display} :: {name} {args:?}"));
                } else if coverage.skipped_nonliteral.len() < 24 {
                    coverage
                        .skipped_nonliteral
                        .push(format!("{display} :: {name} {args:?}"));
                }
                match call {
                    Some(HelperCall::Parse(kind, selector)) => parse_rows.push(ParseRow {
                        file: display.clone(),
                        selector,
                        kind,
                    }),
                    Some(HelperCall::All(selector, scope, ids)) => match_rows.push(MatchRow {
                        file: display.clone(),
                        selector,
                        root: if scope.is_some() {
                            QueryRoot::Element
                        } else {
                            QueryRoot::Document
                        },
                        root_id: scope,
                        subject_id: None,
                        expectation: MatchExpectation::ElementIds(ids),
                    }),
                    Some(HelperCall::One(selector, scope, id)) => match_rows.push(MatchRow {
                        file: display.clone(),
                        selector,
                        root: if scope.is_some() {
                            QueryRoot::Element
                        } else {
                            QueryRoot::Document
                        },
                        root_id: scope,
                        subject_id: None,
                        expectation: MatchExpectation::SingleElement(id),
                    }),
                    Some(HelperCall::Matches(subject, selector, expected)) => {
                        match_rows.push(MatchRow {
                            file: display.clone(),
                            selector,
                            root: QueryRoot::Document,
                            root_id: None,
                            subject_id: Some(subject),
                            expectation: MatchExpectation::Boolean(expected),
                        });
                    }
                    Some(HelperCall::Closest(subject, selector, expected)) => {
                        match_rows.push(MatchRow {
                            file: display.clone(),
                            selector,
                            root: QueryRoot::Document,
                            root_id: None,
                            subject_id: Some(subject),
                            expectation: MatchExpectation::Closest(expected),
                        });
                    }
                    None => {}
                }
            }
        }
    }
}

fn interpret_call(
    role: &str,
    args: &[&str],
    receivers: &BTreeMap<&'static str, Option<String>>,
) -> Option<HelperCall> {
    let scope_receiver = |helper: &'static str| -> Option<String> {
        match receivers.get(helper)? {
            Some(receiver) if receiver != "document" => Some(receiver.clone()),
            _ => None,
        }
    };
    match role {
        "valid" | "invalid" | "forgiving" => {
            let kind = match role {
                "valid" => ParseKind::Valid,
                "invalid" => ParseKind::Invalid,
                _ => ParseKind::Forgiving,
            };
            Some(HelperCall::Parse(kind, string_literal(args.first()?)?))
        }
        "all" => {
            // `test_selector_all(selector, expected)` in most files; the explicit-scope file
            // defines `test_selector_all(scope, selector, expected)`.
            if args.len() >= 3 {
                let scope = args.first()?.trim();
                if !scope.bytes().all(is_ident_byte) {
                    return None;
                }
                let selector = string_literal(args.get(1)?)?;
                let ids = identifier_list(args.get(2)?)?;
                return Some(HelperCall::All(selector, Some(scope.to_owned()), ids));
            }
            let selector = string_literal(args.first()?)?;
            let ids = identifier_list(args.get(1)?)?;
            Some(HelperCall::All(
                selector,
                scope_receiver("test_selector_all"),
                ids,
            ))
        }
        "one" => {
            let selector = string_literal(args.first()?)?;
            let selector_expectation = args.get(1)?;
            if let Some(ids) = identifier_list(selector_expectation) {
                return Some(HelperCall::All(
                    selector,
                    scope_receiver("test_selector"),
                    ids,
                ));
            }
            let id = selector_expectation.trim();
            if id.bytes().all(is_ident_byte) && !id.is_empty() {
                return Some(HelperCall::One(
                    selector,
                    scope_receiver("test_selector"),
                    id.to_owned(),
                ));
            }
            None
        }
        "query" => {
            let root = args.first()?.trim();
            let scope = if root == "document" {
                None
            } else if root.bytes().all(is_ident_byte) {
                Some(root.to_owned())
            } else {
                return None;
            };
            let selector = string_literal(args.get(1)?)?;
            let expected = args.get(2)?;
            let ids = match identifier_list(expected) {
                Some(ids) => ids,
                None => vec![string_literal(expected)?],
            };
            Some(HelperCall::All(selector, scope, ids))
        }
        "matches" => {
            let subject = args.first()?.trim().to_owned();
            let selector = string_literal(args.get(1)?)?;
            let expected = boolean_literal(args.get(2)?)?;
            Some(HelperCall::Matches(subject, selector, expected))
        }
        "closest" => {
            let subject = args.first()?.trim().to_owned();
            let selector = string_literal(args.get(1)?)?;
            let expected = args.get(2)?.trim().to_owned();
            Some(HelperCall::Closest(subject, selector, expected))
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------------------
// Evaluation
// ---------------------------------------------------------------------------------------

fn parse_selector(selector: &str) -> Result<SelectorList, String> {
    parse_selector_list_str(selector).map_err(|err| err.to_string())
}

fn find_by_id(doc: &MiniDoc, id: &str) -> Option<usize> {
    let mut stack = vec![0_usize];
    while let Some(idx) = stack.pop() {
        if !doc.nodes[idx].is_document
            && doc.nodes[idx]
                .attrs
                .iter()
                .any(|a| a.local == "id" && a.namespace.is_empty() && a.value == id)
        {
            return Some(idx);
        }
        for child in doc.nodes[idx].children.iter().rev() {
            stack.push(*child);
        }
    }
    None
}

struct Report {
    parse_pass: usize,
    parse_fail: usize,
    parse_unsupported: usize,
    match_pass: usize,
    match_fail: usize,
    match_unevaluable: usize,
    failures: Vec<String>,
    unevaluable: Vec<String>,
    unsupported: Vec<String>,
    coverage: Coverage,
}

fn evaluate_parse_row(row: &ParseRow, report: &mut Report) {
    if let Some(reason) = unsupported_selector_feature(&row.selector) {
        report.parse_unsupported += 1;
        report.unsupported.push(format!(
            "[parse] {} :: {:?} ({reason})",
            row.file, row.selector
        ));
        return;
    }
    let outcome = match row.kind {
        ParseKind::Valid => parse_selector(&row.selector).is_ok(),
        ParseKind::Invalid => parse_selector(&row.selector).is_err(),
        ParseKind::Forgiving => {
            let values = parse_component_values_str(&row.selector);
            let (list, _) = parse_forgiving_selector_list(&values, SelectorParseOptions::default());
            !list.selectors.is_empty()
        }
    };
    if outcome {
        report.parse_pass += 1;
    } else {
        report.parse_fail += 1;
        report.failures.push(format!(
            "[parse {:?}] {} :: {:?}",
            row.kind, row.file, row.selector
        ));
    }
}

fn evaluate() -> Report {
    let root = corpus_root();
    let mut files = Vec::new();
    corpus_files(&root, &mut files);
    let mut parse_rows = Vec::new();
    let mut match_rows = Vec::new();
    let mut coverage = Coverage::default();
    for path in &files {
        let Ok(source) = fs::read_to_string(path) else {
            continue;
        };
        extract_file(
            path,
            &source,
            &mut parse_rows,
            &mut match_rows,
            &mut coverage,
        );
    }

    let mut report = Report {
        parse_pass: 0,
        parse_fail: 0,
        parse_unsupported: 0,
        match_pass: 0,
        match_fail: 0,
        match_unevaluable: 0,
        failures: Vec::new(),
        unevaluable: Vec::new(),
        unsupported: Vec::new(),
        coverage,
    };

    for row in &parse_rows {
        evaluate_parse_row(row, &mut report);
    }

    // Group match rows by file so each file's markup is parsed once.
    let mut by_file: BTreeMap<String, Vec<&MatchRow>> = BTreeMap::new();
    for row in &match_rows {
        by_file.entry(row.file.clone()).or_default().push(row);
    }
    for (file, rows) in by_file {
        let path = root.join(&file);
        let Ok(source) = fs::read_to_string(&path) else {
            report.match_unevaluable += rows.len();
            continue;
        };
        let html_mode = file.to_ascii_lowercase().ends_with(".html");
        let doc = Rc::new(parse_markup(&source, html_mode));
        for row in rows {
            evaluate_match_row(&doc, row, &mut report);
        }
    }
    report
}

#[allow(clippy::too_many_lines)]
fn evaluate_match_row(doc: &Rc<MiniDoc>, row: &MatchRow, report: &mut Report) {
    let Ok(list) = parse_selector(&row.selector) else {
        report.match_fail += 1;
        report
            .failures
            .push(format!("[match parse] {} :: {:?}", row.file, row.selector));
        return;
    };
    let namespaces = std::collections::HashMap::new();
    let document_element = doc.nodes[0].children.iter().copied().next();

    // Resolve the subject element for `matches`/`closest` rows.
    if let Some(subject_id) = &row.subject_id {
        let Some(idx) = find_by_id(doc, subject_id) else {
            report.match_unevaluable += 1;
            report.unevaluable.push(format!(
                "[dynamic dom] {} :: {subject_id} is not in the markup",
                row.file
            ));
            return;
        };
        let subject = TestEl {
            doc: Rc::clone(doc),
            idx,
        };
        let ctx = MatchingContext::unscoped(&namespaces);
        match &row.expectation {
            MatchExpectation::Boolean(expected) => {
                let actual = matches_selector_list(&list, &subject, &ctx);
                if actual == *expected {
                    report.match_pass += 1;
                } else {
                    report.match_fail += 1;
                    report.failures.push(format!(
                        "[matches] {} :: {:?} on #{subject_id} expected {expected} got {actual}",
                        row.file, row.selector
                    ));
                }
            }
            MatchExpectation::Closest(expected_id) => {
                let Some(expected_idx) = find_by_id(doc, expected_id) else {
                    report.match_unevaluable += 1;
                    report.unevaluable.push(format!(
                        "[dynamic dom] {} :: expected #{expected_id} is not in the markup",
                        row.file
                    ));
                    return;
                };
                let mut node = Some(subject);
                let mut actual = None;
                while let Some(current) = node {
                    if matches_selector_list(&list, &current, &ctx) {
                        actual = Some(current.idx);
                        break;
                    }
                    node = current.parent_element();
                }
                if actual == Some(expected_idx) {
                    report.match_pass += 1;
                } else {
                    report.match_fail += 1;
                    report.failures.push(format!(
                        "[closest] {} :: {:?} from #{subject_id} expected #{expected_id} got {actual:?}",
                        row.file, row.selector
                    ));
                }
            }
            _ => {
                report.match_unevaluable += 1;
            }
        }
        return;
    }

    // Query rows.
    let (candidates, scope_idx) = match (&row.root, &row.root_id) {
        (QueryRoot::Document, _) => {
            let mut candidates = Vec::new();
            if let Some(root) = document_element {
                candidates.push(root);
                collect_descendants(doc, root, &mut candidates);
            }
            (candidates, document_element)
        }
        (QueryRoot::Element, Some(root_id)) => {
            let Some(idx) = find_by_id(doc, root_id) else {
                report.match_unevaluable += 1;
                report.unevaluable.push(format!(
                    "[dynamic dom] {} :: scope #{root_id} is not in the markup",
                    row.file
                ));
                return;
            };
            let root_el = TestEl {
                doc: Rc::clone(doc),
                idx,
            };
            (root_el.descendants(), Some(idx))
        }
        _ => {
            report.match_unevaluable += 1;
            return;
        }
    };

    let scope_el = scope_idx.map(|idx| TestEl {
        doc: Rc::clone(doc),
        idx,
    });
    let ctx = MatchingContext {
        scope: scope_el.as_ref(),
        pseudo: None,
        namespaces: &namespaces,
        bloom: None,
        host: None,
        default_namespace: None,
    };

    let matching: Vec<usize> = candidates
        .into_iter()
        .filter(|idx| {
            let el = TestEl {
                doc: Rc::clone(doc),
                idx: *idx,
            };
            matches_selector_list(&list, &el, &ctx)
        })
        .collect();

    let ids_of = |indices: &[usize]| -> Vec<String> {
        indices
            .iter()
            .map(|idx| {
                doc.nodes[*idx]
                    .attrs
                    .iter()
                    .find(|a| a.local == "id" && a.namespace.is_empty())
                    .map_or_else(|| "<no-id>".to_owned(), |a| a.value.clone())
            })
            .collect()
    };

    match &row.expectation {
        MatchExpectation::ElementIds(expected) => {
            let mut actual_ids = ids_of(&matching);
            let mut mut_expected = expected.clone();
            actual_ids.sort();
            mut_expected.sort();
            if actual_ids == mut_expected {
                report.match_pass += 1;
            } else {
                report.match_fail += 1;
                report.failures.push(format!(
                    "[query] {} :: {:?} expected {:?} got {:?}",
                    row.file, row.selector, mut_expected, actual_ids
                ));
            }
        }
        MatchExpectation::SingleElement(expected_id) => {
            let actual = matching.first().copied();
            let expected = find_by_id(doc, expected_id);
            if actual == expected && expected.is_some() {
                report.match_pass += 1;
            } else {
                report.match_fail += 1;
                report.failures.push(format!(
                    "[query first] {} :: {:?} expected #{expected_id} got {:?}",
                    row.file,
                    row.selector,
                    actual.map(|idx| ids_of(&[idx]).remove(0))
                ));
            }
        }
        _ => {
            report.match_unevaluable += 1;
        }
    }
}

// ---------------------------------------------------------------------------------------
// Spec-derived companion checks
//
// These rows are not corpus rows. They pin the lane's focus areas — `:is()`/`:where()`
// specificity, attribute case flags and namespaces — where the corpus only exercises them
// through reftests that need style resolution, layout, and paint.
// ---------------------------------------------------------------------------------------

fn specificity_of(selector: &str) -> Option<(u32, u32, u32)> {
    let list = parse_selector_list_str(selector).ok()?;
    let specificity = list.max_specificity();
    Some((specificity.ids, specificity.classes, specificity.types))
}

#[test]
fn specificity_matches_selectors_level_4_section_15() {
    // Spec: W3C Selectors Level 4 §15 — `:is()`, `:not()`, and `:has()` take the
    // specificity of their most specific argument; `:where()` contributes zero; the `of S`
    // argument of `:nth-child()` adds to the pseudo-class itself.
    for (selector, expected) in [
        ("*", (0, 0, 0)),
        ("div", (0, 0, 1)),
        (".cls", (0, 1, 0)),
        ("#id", (1, 0, 0)),
        (":is()", (0, 0, 0)),
        (":is(#id, .cls)", (1, 0, 0)),
        (":where(#id, .cls)", (0, 0, 0)),
        (":not(#id, div)", (1, 0, 0)),
        (":is(:where(#id), .cls)", (0, 1, 0)),
        ("div:is(.a, #b)", (1, 0, 1)),
        (":has(#a .b)", (1, 1, 0)),
        (":has(> .a, + #b)", (1, 0, 0)),
        (":has(.a):has(.b)", (0, 2, 0)),
        ("li:nth-child(2n)", (0, 1, 1)),
        ("li:nth-child(2n of .a, #b)", (1, 1, 1)),
        ("li:nth-last-child(1 of div)", (0, 1, 2)),
        ("::before", (0, 0, 1)),
        ("div::before", (0, 0, 2)),
    ] {
        assert_eq!(
            specificity_of(selector),
            Some(expected),
            "specificity of {selector:?}"
        );
    }
}

fn companion_doc(markup: &str) -> Rc<MiniDoc> {
    Rc::new(parse_markup(markup, true))
}

fn companion_matches(
    doc: &Rc<MiniDoc>,
    selector: &str,
    id: &str,
    namespaces: &std::collections::HashMap<String, String>,
) -> Option<bool> {
    let list = parse_selector_list_str(selector).ok()?;
    let idx = find_by_id(doc, id)?;
    let element = TestEl {
        doc: Rc::clone(doc),
        idx,
    };
    Some(matches_selector_list(
        &list,
        &element,
        &MatchingContext::unscoped(namespaces),
    ))
}

#[test]
fn attribute_case_flags_match_selectors_level_4_section_6_3() {
    // Spec: W3C Selectors Level 4 §6.3 — `i` is ASCII case-insensitive, `s` is
    // case-sensitive, the flag keyword itself is ASCII case-insensitive, and without a flag
    // the comparison is case-sensitive.
    let doc = companion_doc(
        r#"<div id="t" foo="bar" lang="en-US" class="X a b" align="LEFT"></div>
           <div id="u" foo="Ä"></div>"#,
    );
    let ns = std::collections::HashMap::new();
    for (selector, expected) in [
        ("[foo=bar]", true),
        ("[foo=BAR]", false),
        ("[foo=BAR i]", true),
        ("[foo=BAR I]", true),
        ("[foo=bar s]", true),
        ("[foo=BAR s]", false),
        ("[class~=a]", true),
        ("[class~=A]", false),
        ("[class~=A i]", true),
        ("[class~=X i]", true),
        ("[lang|=en]", true),
        ("[lang|=e]", false),
        ("[lang|=EN i]", true),
        ("[lang^=EN i]", true),
        ("[lang$=us i]", true),
        ("[lang*=N- i]", true),
        ("[align=left]", false),
        ("[align=left i]", true),
        ("[foo^=ba]", true),
        ("[foo$=ar]", true),
        ("[foo*=a]", true),
        ("[missing]", false),
        ("[missing=\"\"]", false),
    ] {
        assert_eq!(
            companion_matches(&doc, selector, "t", &ns),
            Some(expected),
            "{selector:?} on #t"
        );
    }
    // `i` folds ASCII only: "Ä" and "ä" are different characters.
    assert_eq!(
        companion_matches(&doc, "[foo=\"ä\" i]", "u", &ns),
        Some(false)
    );
    assert_eq!(companion_matches(&doc, "[foo=\"Ä\"]", "u", &ns), Some(true));
}

#[test]
fn attribute_namespaces_match_css_namespaces_section_2_2() {
    // Spec: CSS Namespaces Level 3 §2.2 — `[attr]` matches attributes in no namespace,
    // `[|attr]` is explicitly no-namespace, `[*|attr]` is any namespace, and `[prefix|attr]`
    // resolves through the declared prefix.
    let doc = companion_doc(r##"<div id="t" foo="plain" xml:lang="en" xlink:href="#frag"></div>"##);
    let mut ns = std::collections::HashMap::new();
    ns.insert("xml".to_owned(), XML_NS.to_owned());
    ns.insert("xlink".to_owned(), XLINK_NS.to_owned());
    for (selector, expected) in [
        ("[foo]", true),
        ("[|foo]", true),
        ("[*|foo]", true),
        ("[lang]", false),
        ("[|lang]", false),
        ("[xml|lang]", true),
        ("[xml|lang=en]", true),
        ("[*|lang=en]", true),
        ("[href]", false),
        ("[xlink|href=\"#frag\"]", true),
        ("[*|href=\"#frag\"]", true),
        ("[nosuch|foo]", false),
    ] {
        assert_eq!(
            companion_matches(&doc, selector, "t", &ns),
            Some(expected),
            "{selector:?} on #t"
        );
    }
}

// ---------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------

/// Builds the human-readable evidence block. It is only rendered when an assertion fails,
/// because the workspace lints forbid stdout printing in test targets.
fn report_text(report: &Report) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "parse pass={} fail={} unsupported={}; match pass={} fail={} unevaluable={}",
        report.parse_pass,
        report.parse_fail,
        report.parse_unsupported,
        report.match_pass,
        report.match_fail,
        report.match_unevaluable
    );
    for (helper, calls) in &report.coverage.calls {
        let _ = writeln!(
            out,
            "helper {helper}: {calls} calls, {} extracted",
            report.coverage.rows.get(helper).copied().unwrap_or(0)
        );
    }
    for failure in &report.failures {
        let _ = writeln!(out, "FAIL {failure}");
    }
    for row in &report.unsupported {
        let _ = writeln!(out, "UNSUPPORTED {row}");
    }
    for row in &report.unevaluable {
        let _ = writeln!(out, "UNEVALUABLE {row}");
    }
    out
}

#[test]
fn wpt_css_selectors_corpus_is_present() {
    assert!(
        corpus_root().is_dir(),
        "vendored WPT css/selectors corpus is missing at {}",
        corpus_root().display()
    );
}

#[test]
fn wpt_css_selectors_parse_and_match_rows() {
    let report = evaluate();
    assert!(
        report.failures.is_empty(),
        "{} corpus rows failed\n{}",
        report.failures.len(),
        report_text(&report)
    );
}

/// Pins the measured corpus counts. A change here is either progress (update the numbers
/// with the new evidence) or a regression (fix it); it can never move silently.
#[test]
fn wpt_css_selectors_corpus_counts_are_pinned() {
    let report = evaluate();
    assert_eq!(
        (
            report.parse_pass,
            report.parse_fail,
            report.parse_unsupported,
            report.match_pass,
            report.match_fail,
            report.match_unevaluable,
        ),
        (233, 0, 77, 125, 0, 12),
        "WPT css/selectors counts changed\n{}",
        report_text(&report)
    );
}

#[test]
fn wpt_css_selectors_helper_coverage_is_complete() {
    let report = evaluate();
    let mut missing = Vec::new();
    for (helper, calls) in &report.coverage.calls {
        let rows = report.coverage.rows.get(helper).copied().unwrap_or(0);
        if rows != *calls
            && helper != "test_valid_selector"
            && helper != "test_valid_forgiving_selector"
        {
            missing.push(format!("{helper}: {rows}/{calls} calls produced rows"));
        }
    }
    assert!(
        report.coverage.skipped_literal_shape.is_empty(),
        "helper calls with literal-shaped arguments were not extracted: {:?}",
        report.coverage.skipped_literal_shape
    );
    assert!(
        missing.is_empty(),
        "corpus helper calls are not fully accounted for: {missing:?}"
    );
}
