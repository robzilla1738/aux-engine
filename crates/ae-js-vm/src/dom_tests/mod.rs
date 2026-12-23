use super::{
    AttributeName, AttributeValue, DomHost, DomHostError, HostMouseEvent, Realm, VmError,
    test_config,
};

mod collections;
mod core;
mod events;
mod traversal;

pub(super) fn realm() -> Result<Realm, VmError> {
    Realm::with_config(test_config())
}
pub(super) fn eval(realm: &mut Realm, source: &str) -> Result<String, VmError> {
    Ok(realm.eval(source)?.value)
}
/// Minimal host used to test the VM's DOM boundary without `ae-dom`.
#[derive(Debug)]
pub(super) struct TestNode {
    kind: u16,
    name: String,
    /// Element namespace URI; `None` is the null namespace.
    namespace: Option<String>,
    /// Element namespace prefix.
    prefix: Option<String>,
    text: String,
    public_id: String,
    system_id: String,
    attrs: Vec<TestAttr>,
    parent: Option<u64>,
    children: Vec<u64>,
}
/// One attribute of the test host, keyed by `(namespace, local_name)`.
#[derive(Debug, Clone)]
pub(super) struct TestAttr {
    name: String,
    local_name: String,
    namespace: Option<String>,
    prefix: Option<String>,
    value: String,
}
impl TestNode {
    /// Qualified name for an element, or the stored name for other kinds.
    fn qualified_name(&self) -> String {
        match &self.prefix {
            Some(prefix) => format!("{prefix}:{}", self.name),
            None => self.name.clone(),
        }
    }
}
#[derive(Debug)]
pub(super) struct TestDom {
    nodes: Vec<TestNode>,
    ranges: Vec<TestRangeSlot>,
    layout_rev: Option<std::sync::Arc<std::sync::atomic::AtomicU64>>,
    metrics_calls: Option<std::sync::Arc<std::sync::atomic::AtomicUsize>>,
    /// Reported by `dom_tree_version`; tests bump it where the real host would.
    tree_version: Option<std::sync::Arc<std::sync::atomic::AtomicU64>>,
    /// Counts the per-member host reads a collection costs.
    collection_work: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}
/// One live range in the test host: two boundary points, `(node, offset)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TestRange {
    start: (u64, u32),
    end: (u64, u32),
}
/// A generational slot for a live range, mirroring `ae-dom`'s registry so a
/// released handle can never alias a later range.
#[derive(Debug, Clone, Copy)]
pub(super) struct TestRangeSlot {
    generation: u32,
    range: Option<TestRange>,
}
impl TestDom {
    pub(super) fn new() -> Self {
        Self {
            nodes: vec![TestNode {
                kind: 9,
                name: "#document".to_owned(),
                namespace: None,
                prefix: None,
                text: String::new(),
                public_id: String::new(),
                system_id: String::new(),
                attrs: Vec::new(),
                parent: None,
                children: Vec::new(),
            }],
            ranges: Vec::new(),
            layout_rev: None,
            metrics_calls: None,
            tree_version: None,
            collection_work: std::sync::Arc::default(),
        }
    }

    fn allocate(&mut self, node: TestNode) -> u64 {
        let handle = u64::try_from(self.nodes.len()).unwrap_or(u64::MAX);
        self.nodes.push(node);
        handle
    }

    fn element(&mut self, name: &str) -> u64 {
        let name = name.to_ascii_lowercase();
        self.allocate(TestNode {
            kind: 1,
            name,
            namespace: Some(Self::TEST_HTML_NAMESPACE.to_owned()),
            prefix: None,
            text: String::new(),
            public_id: String::new(),
            system_id: String::new(),
            attrs: Vec::new(),
            parent: None,
            children: Vec::new(),
        })
    }

    /// Detaches `node` from its parent, if any.
    fn detach(&mut self, node: u64) {
        if let Some(index) = self.node_index(node)
            && let Some(parent) = self.nodes[index].parent
            && let Some(parent_index) = self.node_index(parent)
        {
            self.nodes[parent_index]
                .children
                .retain(|child| *child != node);
            self.nodes[index].parent = None;
        }
    }

    fn clone_into(&mut self, node: u64, deep: bool) -> Result<u64, DomHostError> {
        let index = self.any(node)?;
        let source = &self.nodes[index];
        if source.kind == 9 {
            return Err(DomHostError::NotSupported(
                "a document cannot be cloned".to_owned(),
            ));
        }
        let clone = self.allocate(TestNode {
            kind: source.kind,
            name: source.name.clone(),
            namespace: source.namespace.clone(),
            prefix: source.prefix.clone(),
            text: source.text.clone(),
            public_id: source.public_id.clone(),
            system_id: source.system_id.clone(),
            attrs: source.attrs.clone(),
            parent: None,
            children: Vec::new(),
        });
        if deep {
            let children = self.nodes[index].children.clone();
            for child in children {
                let child_clone = self.clone_into(child, true)?;
                self.link(clone, child_clone);
            }
        }
        Ok(clone)
    }

    pub(super) fn add_skeleton(&mut self) -> u64 {
        let html = self.element("html");
        let body = self.element("body");
        self.link(0, html);
        self.link(html, body);
        body
    }

    fn link(&mut self, parent: u64, child: u64) {
        if let (Some(parent_index), Some(child_index)) =
            (self.node_index(parent), self.node_index(child))
        {
            self.nodes[parent_index].children.push(child);
            self.nodes[child_index].parent = Some(parent);
        }
    }

    fn node_index(&self, handle: u64) -> Option<usize> {
        usize::try_from(handle)
            .ok()
            .filter(|index| *index < self.nodes.len())
    }

    fn any(&self, handle: u64) -> Result<usize, DomHostError> {
        self.node_index(handle)
            .ok_or_else(|| DomHostError::NotFound("stale handle".to_owned()))
    }

    fn text_of(&self, handle: u64) -> String {
        let Some(index) = self.node_index(handle) else {
            return String::new();
        };
        let node = &self.nodes[index];
        if node.kind == 3 || node.kind == 8 {
            return node.text.clone();
        }
        let mut text = String::new();
        for child in &node.children {
            text.push_str(&self.text_of(*child));
        }
        text
    }

    /// The HTML namespace URI, which is the only namespace this test host
    /// models. Real SVG/MathML trees live in `ae-dom`.
    const TEST_HTML_NAMESPACE: &'static str = "http://www.w3.org/1999/xhtml";

    fn require_element(&self, handle: u64) -> Result<usize, DomHostError> {
        let index = self.any(handle)?;
        if self.nodes[index].kind != 1 {
            return Err(DomHostError::TypeMismatch(
                "node is not an element".to_owned(),
            ));
        }
        Ok(index)
    }

    /// The DOM "valid attribute local name" test, approximated: no empty
    /// name, no ASCII whitespace, and none of `"'><=/`.
    fn check_attribute_name(name: &str) -> Result<(), DomHostError> {
        let invalid = name.is_empty()
            || name
                .chars()
                .any(|ch| ch.is_ascii_whitespace() || ch.is_control() || "\"'><=/".contains(ch));
        if invalid {
            return Err(DomHostError::InvalidCharacter(
                "the name is not a valid attribute name".to_owned(),
            ));
        }
        Ok(())
    }

    /// The DOM "validate and extract" step, test-only: splitting at the
    /// first colon, the local-name production, and the namespace
    /// constraints of WHATWG DOM §1.4.
    fn namespace_parts(
        namespace: Option<&str>,
        qualified_name: &str,
        attribute: bool,
    ) -> Result<(Option<String>, Option<String>, String), DomHostError> {
        const XML: &str = "http://www.w3.org/XML/1998/namespace";
        const XMLNS: &str = "http://www.w3.org/2000/xmlns/";
        let namespace = namespace
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        let (prefix, local_name) = match qualified_name.find(':') {
            Some(position) => {
                let prefix = &qualified_name[..position];
                let invalid = prefix.is_empty()
                    || prefix
                        .chars()
                        .any(|ch| ch.is_ascii_whitespace() || matches!(ch, '\0' | '/' | '>'));
                if invalid {
                    return Err(DomHostError::InvalidCharacter(
                        "the namespace prefix is not valid".to_owned(),
                    ));
                }
                (Some(prefix.to_owned()), &qualified_name[position + 1..])
            }
            None => (None, qualified_name),
        };
        let valid = if attribute {
            !local_name.is_empty()
                && !local_name
                    .chars()
                    .any(|ch| ch.is_ascii_whitespace() || matches!(ch, '\0' | '/' | '=' | '>'))
        } else {
            let mut chars = local_name.chars();
            match chars.next() {
                None => false,
                Some(first) if first.is_ascii_alphabetic() => !local_name
                    .chars()
                    .any(|ch| ch.is_ascii_whitespace() || matches!(ch, '\0' | '/' | '>')),
                Some(first) if matches!(first, ':' | '_') || (first as u32) >= 0x80 => {
                    chars.all(|ch| {
                        ch.is_ascii_alphanumeric()
                            || matches!(ch, '-' | '.' | ':' | '_')
                            || (ch as u32) >= 0x80
                    })
                }
                Some(_) => false,
            }
        };
        if !valid {
            return Err(DomHostError::InvalidCharacter(
                "the local name is not valid".to_owned(),
            ));
        }
        if prefix.is_some() && namespace.is_none() {
            return Err(DomHostError::Namespace(
                "a prefix requires a namespace".to_owned(),
            ));
        }
        if prefix.as_deref() == Some("xml") && namespace.as_deref() != Some(XML) {
            return Err(DomHostError::Namespace(
                "the xml prefix requires the XML namespace".to_owned(),
            ));
        }
        if (qualified_name == "xmlns" || prefix.as_deref() == Some("xmlns"))
            && namespace.as_deref() != Some(XMLNS)
        {
            return Err(DomHostError::Namespace(
                "xmlns requires the XMLNS namespace".to_owned(),
            ));
        }
        if namespace.as_deref() == Some(XMLNS)
            && qualified_name != "xmlns"
            && prefix.as_deref() != Some("xmlns")
        {
            return Err(DomHostError::Namespace(
                "the XMLNS namespace only accepts xmlns names".to_owned(),
            ));
        }
        Ok((namespace, prefix, local_name.to_owned()))
    }

    /// Serializes nodes as HTML. Test-only: it is not a conforming
    /// serializer, just enough for the VM boundary tests. `ae-dom` owns the
    /// real `WHATWG HTML §13.3` implementation.
    fn serialize_nodes(&self, nodes: &[u64], out: &mut String) {
        for node in nodes {
            let Some(index) = self.node_index(*node) else {
                continue;
            };
            let entry = &self.nodes[index];
            match entry.kind {
                1 => {
                    let tag = entry.qualified_name();
                    out.push('<');
                    out.push_str(&tag);
                    for attribute in &entry.attrs {
                        out.push(' ');
                        out.push_str(&attribute.name);
                        out.push_str("=\"");
                        Self::escape_into(&attribute.value, '"', out);
                        out.push('"');
                    }
                    out.push('>');
                    self.serialize_nodes(&entry.children, out);
                    out.push_str("</");
                    out.push_str(&tag);
                    out.push('>');
                }
                3 => Self::escape_into(&entry.text, '\0', out),
                8 => {
                    out.push_str("<!--");
                    out.push_str(&entry.text);
                    out.push_str("-->");
                }
                _ => self.serialize_nodes(&entry.children, out),
            }
        }
    }

    fn escape_into(text: &str, quote: char, out: &mut String) {
        for ch in text.chars() {
            match ch {
                '&' => out.push_str("&amp;"),
                '<' => out.push_str("&lt;"),
                '>' => out.push_str("&gt;"),
                '"' if quote == '"' => out.push_str("&quot;"),
                '\'' if quote == '\'' => out.push_str("&#39;"),
                _ => out.push(ch),
            }
        }
    }

    /// Parses `<tag attr="value">`, `</tag>`, and text. Test-only fragment
    /// parsing: not conforming, not tolerant, no foreign content.
    fn parse_fragment(&mut self, html: &str) -> Result<Vec<u64>, DomHostError> {
        let mut roots = Vec::new();
        let mut stack: Vec<u64> = Vec::new();
        let mut rest = html;
        while let Some(open) = rest.find('<') {
            if open > 0 {
                let node = self.create_text(&rest[..open])?;
                self.attach(&mut roots, &stack, node);
            }
            rest = &rest[open..];
            let Some(close) = rest.find('>') else {
                break;
            };
            let token = rest[1..close].to_owned();
            rest = &rest[close + 1..];
            if let Some(name) = token.strip_prefix('/') {
                let name = name.trim();
                if let Some(position) = stack
                    .iter()
                    .rposition(|node| self.nodes[*node as usize].name == name)
                {
                    stack.truncate(position);
                }
            } else {
                let mut parts = token.split_whitespace();
                let Some(name) = parts.next() else {
                    continue;
                };
                let element = self.element(name);
                let entry = self.require_element(element)?;
                for attribute in parts {
                    if let Some((key, value)) = attribute.split_once('=') {
                        let value = value.trim_matches('"').trim_matches('\'');
                        self.nodes[entry].attrs.push(TestAttr {
                            name: key.to_owned(),
                            local_name: key.to_owned(),
                            namespace: None,
                            prefix: None,
                            value: value.to_owned(),
                        });
                    }
                }
                self.attach(&mut roots, &stack, element);
                stack.push(element);
            }
        }
        if !rest.is_empty() {
            let node = self.create_text(rest)?;
            self.attach(&mut roots, &stack, node);
        }
        Ok(roots)
    }

    fn attach(&mut self, roots: &mut Vec<u64>, stack: &[u64], node: u64) {
        match stack.last() {
            Some(parent) => self.link(*parent, node),
            None => roots.push(node),
        }
    }
}
/// One compound of the test-only selector subset: tag, `.class`, `#id`,
/// `[attr]`/`[attr=value]`, and `:scope`, with `>`/descendant combinators.
///
/// Real selector parsing and matching belong to `ae-css`/`ae-style` and are exercised in
/// the `ae-runtime` adapter; the VM tests only need a host that distinguishes scopes,
/// orders results, and reports invalid syntax.
#[derive(Debug, Default)]
pub(super) struct Compound {
    tag: Option<String>,
    id: Option<String>,
    classes: Vec<String>,
    attrs: Vec<(String, Option<String>)>,
    scope: bool,
}
#[derive(Debug)]
pub(super) struct Part {
    child: bool,
    compound: Compound,
}
pub(super) fn selector_ident(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
) -> Option<String> {
    let mut ident = String::new();
    while let Some(ch) = chars.peek() {
        if ch.is_ascii_alphanumeric() || *ch == '-' || *ch == '_' {
            ident.push(*ch);
            chars.next();
        } else {
            break;
        }
    }
    (!ident.is_empty()).then_some(ident)
}
pub(super) fn flush_part(
    parts: &mut Vec<Part>,
    compound: &mut Compound,
    fresh: &mut bool,
    pending_child: &mut bool,
) {
    if *fresh {
        parts.push(Part {
            child: *pending_child,
            compound: std::mem::take(compound),
        });
        *fresh = false;
        *pending_child = false;
    }
}
pub(super) fn parse_selector(text: &str) -> Option<Vec<Part>> {
    let mut parts: Vec<Part> = Vec::new();
    let mut compound = Compound::default();
    let mut fresh = false;
    let mut pending_child = false;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '>' => {
                flush_part(&mut parts, &mut compound, &mut fresh, &mut pending_child);
                if parts.is_empty() {
                    return None;
                }
                pending_child = true;
            }
            ch if ch.is_ascii_whitespace() => {
                flush_part(&mut parts, &mut compound, &mut fresh, &mut pending_child);
            }
            '*' => fresh = true,
            '.' => {
                compound.classes.push(selector_ident(&mut chars)?);
                fresh = true;
            }
            '#' => {
                compound.id = Some(selector_ident(&mut chars)?);
                fresh = true;
            }
            ':' => {
                if selector_ident(&mut chars)? != "scope" {
                    return None;
                }
                compound.scope = true;
                fresh = true;
            }
            '[' => {
                let mut body = String::new();
                loop {
                    match chars.next()? {
                        ']' => break,
                        other => body.push(other),
                    }
                }
                let (name, value) = match body.split_once('=') {
                    Some((name, value)) => (
                        name.trim().to_owned(),
                        Some(value.trim().trim_matches(['"', '\'']).to_owned()),
                    ),
                    None => (body.trim().to_owned(), None),
                };
                if name.is_empty() {
                    return None;
                }
                compound.attrs.push((name, value));
                fresh = true;
            }
            ch if ch.is_ascii_alphabetic() => {
                let mut tag = String::from(ch);
                tag.push_str(&selector_ident(&mut chars).unwrap_or_default());
                compound.tag = Some(tag);
                fresh = true;
            }
            _ => return None,
        }
    }
    if fresh {
        parts.push(Part {
            child: pending_child,
            compound,
        });
        pending_child = false;
    }
    if parts.is_empty() || pending_child {
        return None;
    }
    Some(parts)
}
impl TestDom {
    fn attr(&self, node: u64, name: &str) -> Option<String> {
        let index = self.node_index(node)?;
        self.nodes[index]
            .attrs
            .iter()
            .find(|attr| attr.name == name)
            .map(|attr| attr.value.clone())
    }

    fn parent_element_of(&self, node: u64) -> Option<u64> {
        let parent = self
            .nodes
            .get(usize::try_from(node).ok()?)
            .and_then(|n| n.parent)?;
        let index = self.node_index(parent)?;
        (self.nodes[index].kind == 1).then_some(parent)
    }

    /// Descendant elements in document order, excluding `scope` itself.
    fn descendant_elements_of(&self, scope: u64) -> Vec<u64> {
        let Some(index) = self.node_index(scope) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut stack: Vec<u64> = self.nodes[index].children.clone();
        stack.reverse();
        while let Some(node) = stack.pop() {
            let Some(index) = self.node_index(node) else {
                continue;
            };
            if self.nodes[index].kind == 1 {
                out.push(node);
            }
            for child in self.nodes[index].children.iter().rev() {
                stack.push(*child);
            }
        }
        out
    }

    fn compound_matches(&self, compound: &Compound, node: u64, scope: Option<u64>) -> bool {
        let Some(index) = self.node_index(node) else {
            return false;
        };
        if self.nodes[index].kind != 1 {
            return false;
        }
        if let Some(tag) = &compound.tag
            && !self.nodes[index].name.eq_ignore_ascii_case(tag)
        {
            return false;
        }
        if compound.scope && scope != Some(node) {
            return false;
        }
        if let Some(id) = &compound.id
            && self.attr(node, "id").as_deref() != Some(id.as_str())
        {
            return false;
        }
        for class in &compound.classes {
            let has = self.attr(node, "class").is_some_and(|classes| {
                classes.split_ascii_whitespace().any(|token| token == class)
            });
            if !has {
                return false;
            }
        }
        for (name, value) in &compound.attrs {
            let Some(actual) = self.attr(node, name) else {
                return false;
            };
            if value.as_ref().is_some_and(|value| actual != *value) {
                return false;
            }
        }
        true
    }

    fn part_matches(&self, parts: &[Part], index: usize, node: u64, scope: Option<u64>) -> bool {
        if !self.compound_matches(&parts[index].compound, node, scope) {
            return false;
        }
        if index == 0 {
            return true;
        }
        if parts[index].child {
            return self
                .parent_element_of(node)
                .is_some_and(|parent| self.part_matches(parts, index - 1, parent, scope));
        }
        let mut ancestor = self.parent_element_of(node);
        while let Some(current) = ancestor {
            if self.part_matches(parts, index - 1, current, scope) {
                return true;
            }
            ancestor = self.parent_element_of(current);
        }
        false
    }

    fn select(&self, scope: u64, selector: &str) -> Result<Vec<u64>, DomHostError> {
        let parts = parse_selector(selector)
            .ok_or_else(|| DomHostError::Syntax(format!("invalid test selector: {selector}")))?;
        let bound = self
            .node_index(scope)
            .filter(|index| self.nodes[*index].kind == 1)
            .map(|_| scope);
        Ok(self
            .descendant_elements_of(scope)
            .into_iter()
            .filter(|node| self.part_matches(&parts, parts.len() - 1, *node, bound))
            .collect())
    }

    fn matches_in_scope(&self, element: u64, selector: &str) -> Result<bool, DomHostError> {
        let parts = parse_selector(selector)
            .ok_or_else(|| DomHostError::Syntax(format!("invalid test selector: {selector}")))?;
        Ok(self.part_matches(&parts, parts.len() - 1, element, Some(element)))
    }
}
/// The test host's live-range and boundary-point engine.
///
/// Spec: WHATWG DOM §5.2 (boundary points), §5.6 (live ranges and the
/// `Range` algorithms), and §5.7 (`StaticRange`). `TestDom` keeps the same
/// value semantics as `ae-dom` over its flat node vector; the complete,
/// optimized algorithms stay in `ae-dom`, and `RuntimeDomHost` exercises
/// them end to end. This engine exists so the VM's wrapper surface can be
/// unit-tested against a real tree without depending on `ae-dom`.
impl TestDom {
    fn stale_range() -> DomHostError {
        DomHostError::NotFound("stale range handle".to_owned())
    }

    fn too_large() -> DomHostError {
        DomHostError::Host("test tree is too large".to_owned())
    }

    fn range_slot(&self, handle: u64) -> Result<usize, DomHostError> {
        let index =
            usize::try_from(handle & u64::from(u32::MAX)).map_err(|_| Self::stale_range())?;
        let generation = u32::try_from(handle >> 32).map_err(|_| Self::stale_range())?;
        let slot = self.ranges.get(index).ok_or_else(Self::stale_range)?;
        if slot.generation != generation || slot.range.is_none() {
            return Err(Self::stale_range());
        }
        Ok(index)
    }

    fn range(&self, handle: u64) -> Result<TestRange, DomHostError> {
        let index = self.range_slot(handle)?;
        self.ranges[index].range.ok_or_else(Self::stale_range)
    }

    fn store_range(&mut self, handle: u64, range: TestRange) -> Result<(), DomHostError> {
        let index = self.range_slot(handle)?;
        self.ranges[index].range = Some(range);
        Ok(())
    }

    fn add_range(&mut self, range: TestRange) -> Result<u64, DomHostError> {
        let free = self
            .ranges
            .iter()
            .position(|slot| slot.range.is_none() && slot.generation != 0);
        let index = match free {
            Some(index) => index,
            None => {
                self.ranges.push(TestRangeSlot {
                    generation: 1,
                    range: None,
                });
                self.ranges
                    .len()
                    .checked_sub(1)
                    .ok_or_else(Self::too_large)?
            }
        };
        let slot = self.ranges[index];
        self.ranges[index].range = Some(range);
        Ok((u64::from(slot.generation) << 32)
            | u64::try_from(index).map_err(|_| Self::too_large())?)
    }

    fn release_range(&mut self, handle: u64) -> Result<(), DomHostError> {
        let index = self.range_slot(handle)?;
        self.ranges[index].range = None;
        self.ranges[index].generation = self.ranges[index].generation.checked_add(1).unwrap_or(0);
        Ok(())
    }

    fn node_kind(&self, node: u64) -> Result<u16, DomHostError> {
        let index = self.any(node)?;
        Ok(self.nodes[index].kind)
    }

    fn is_char_data(&self, node: u64) -> Result<bool, DomHostError> {
        Ok(matches!(self.node_kind(node)?, 3 | 8))
    }

    fn utf16_len(text: &str) -> u32 {
        u32::try_from(text.encode_utf16().count()).unwrap_or(u32::MAX)
    }

    fn utf16_units(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    fn utf16_slice(text: &str, start: u32, end: u32) -> String {
        let units = Self::utf16_units(text);
        let start = usize::try_from(start)
            .unwrap_or(units.len())
            .min(units.len());
        let end = usize::try_from(end).unwrap_or(units.len()).min(units.len());
        String::from_utf16_lossy(&units[start..end.max(start)])
    }

    fn node_len(&self, node: u64) -> Result<u32, DomHostError> {
        let index = self.any(node)?;
        let node = &self.nodes[index];
        match node.kind {
            10 => Ok(0),
            3 | 8 => Ok(Self::utf16_len(&node.text)),
            _ => u32::try_from(node.children.len()).map_err(|_| Self::too_large()),
        }
    }

    fn child_list(&self, node: u64) -> Result<Vec<u64>, DomHostError> {
        Ok(self.nodes[self.any(node)?].children.clone())
    }

    fn parent_of(&self, node: u64) -> Result<Option<u64>, DomHostError> {
        Ok(self.nodes[self.any(node)?].parent)
    }

    fn child_index(&self, parent: u64, child: u64) -> Result<u32, DomHostError> {
        let children = self.child_list(parent)?;
        let position = children
            .iter()
            .position(|candidate| *candidate == child)
            .ok_or_else(|| DomHostError::InvalidNodeType("node has no parent".to_owned()))?;
        u32::try_from(position).map_err(|_| Self::too_large())
    }

    fn tree_root(&self, node: u64) -> Result<u64, DomHostError> {
        let limit = self.nodes.len().saturating_add(1);
        let mut current = node;
        for _ in 0..limit {
            match self.parent_of(current)? {
                Some(parent) => current = parent,
                None => return Ok(current),
            }
        }
        Err(DomHostError::Host("tree contains a cycle".to_owned()))
    }

    /// Whether `ancestor` is an inclusive ancestor of `node`.
    fn includes(&self, ancestor: u64, node: u64) -> Result<bool, DomHostError> {
        let limit = self.nodes.len().saturating_add(1);
        let mut current = node;
        for _ in 0..limit {
            if current == ancestor {
                return Ok(true);
            }
            match self.parent_of(current)? {
                Some(parent) => current = parent,
                None => return Ok(false),
            }
        }
        Err(DomHostError::Host("tree contains a cycle".to_owned()))
    }

    /// The child of `ancestor` on the path to `descendant`, if any.
    fn child_under(&self, ancestor: u64, descendant: u64) -> Result<Option<u64>, DomHostError> {
        let limit = self.nodes.len().saturating_add(1);
        let mut current = descendant;
        for _ in 0..limit {
            match self.parent_of(current)? {
                Some(parent) if parent == ancestor => return Ok(Some(current)),
                Some(parent) => current = parent,
                None => return Ok(None),
            }
        }
        Err(DomHostError::Host("tree contains a cycle".to_owned()))
    }

    fn preorder(&self, root: u64) -> Result<Vec<u64>, DomHostError> {
        let mut ordered = Vec::new();
        let mut stack = vec![root];
        let limit = self.nodes.len().saturating_add(1);
        while let Some(node) = stack.pop() {
            if ordered.len() > limit || ordered.contains(&node) {
                continue;
            }
            ordered.push(node);
            let mut children = self.child_list(node)?;
            children.reverse();
            stack.extend(children);
        }
        Ok(ordered)
    }

    /// Spec: WHATWG DOM §5.2, "position of a boundary point". The caller
    /// has already established that both nodes share one tree.
    fn compare_points(
        &self,
        a: (u64, u32),
        b: (u64, u32),
    ) -> Result<std::cmp::Ordering, DomHostError> {
        use std::cmp::Ordering;
        if a.0 == b.0 {
            return Ok(a.1.cmp(&b.1));
        }
        let order = self.preorder(self.tree_root(a.0)?)?;
        let a_position = order.iter().position(|node| *node == a.0);
        let b_position = order.iter().position(|node| *node == b.0);
        let (Some(a_position), Some(b_position)) = (a_position, b_position) else {
            return Err(DomHostError::NotFound("stale node".to_owned()));
        };
        if a_position > b_position {
            return Ok(self.compare_points(b, a)?.reverse());
        }
        if let Some(child) = self.child_under(a.0, b.0)? {
            let index = self.child_index(a.0, child)?;
            return Ok(if index < a.1 {
                Ordering::Greater
            } else {
                Ordering::Less
            });
        }
        Ok(Ordering::Less)
    }

    fn point_order(
        &self,
        a: (u64, u32),
        b: (u64, u32),
    ) -> Result<std::cmp::Ordering, DomHostError> {
        if self.tree_root(a.0)? != self.tree_root(b.0)? {
            return Err(DomHostError::WrongDocument(
                "boundary points are in different trees".to_owned(),
            ));
        }
        self.compare_points(a, b)
    }

    fn validate_point(&self, point: (u64, u32)) -> Result<(), DomHostError> {
        if self.node_kind(point.0)? == 10 {
            return Err(DomHostError::InvalidNodeType(
                "a DocumentType is not a boundary container".to_owned(),
            ));
        }
        if point.1 > self.node_len(point.0)? {
            return Err(DomHostError::IndexSize(
                "offset is past the node's length".to_owned(),
            ));
        }
        Ok(())
    }

    fn sibling_point(&self, node: u64, delta: u32) -> Result<(u64, u32), DomHostError> {
        let parent = self
            .parent_of(node)?
            .ok_or_else(|| DomHostError::InvalidNodeType("node has no parent".to_owned()))?;
        let index = self
            .child_index(parent, node)?
            .checked_add(delta)
            .ok_or_else(Self::too_large)?;
        Ok((parent, index))
    }

    fn set_range_start(&mut self, handle: u64, point: (u64, u32)) -> Result<(), DomHostError> {
        use std::cmp::Ordering;
        self.validate_point(point)?;
        let range = self.range(handle)?;
        let keeps_end = self.tree_root(range.start.0)? == self.tree_root(point.0)?
            && self.point_order(point, range.end)? != Ordering::Greater;
        let updated = if keeps_end {
            TestRange {
                start: point,
                end: range.end,
            }
        } else {
            TestRange {
                start: point,
                end: point,
            }
        };
        self.store_range(handle, updated)
    }

    fn set_range_end(&mut self, handle: u64, point: (u64, u32)) -> Result<(), DomHostError> {
        use std::cmp::Ordering;
        self.validate_point(point)?;
        let range = self.range(handle)?;
        let keeps_start = self.tree_root(range.end.0)? == self.tree_root(point.0)?
            && self.point_order(point, range.start)? != Ordering::Less;
        let updated = if keeps_start {
            TestRange {
                start: range.start,
                end: point,
            }
        } else {
            TestRange {
                start: point,
                end: point,
            }
        };
        self.store_range(handle, updated)
    }

    fn common_ancestor(&self, start: (u64, u32), end: (u64, u32)) -> Result<u64, DomHostError> {
        let limit = self.nodes.len().saturating_add(1);
        let mut container = start.0;
        for _ in 0..limit {
            if self.includes(container, end.0)? {
                return Ok(container);
            }
            container = self
                .parent_of(container)?
                .ok_or_else(|| DomHostError::NotFound("boundary is stale".to_owned()))?;
        }
        Err(DomHostError::Host("tree contains a cycle".to_owned()))
    }

    fn partial_child(
        &self,
        common: u64,
        from: u64,
        other: u64,
    ) -> Result<Option<u64>, DomHostError> {
        if from == common {
            return Ok(None);
        }
        let Some(child) = self.child_under(common, from)? else {
            return Ok(None);
        };
        if self.includes(child, other)? {
            return Ok(None);
        }
        Ok(Some(child))
    }

    fn contained_children(
        &self,
        common: u64,
        start: (u64, u32),
        end: (u64, u32),
    ) -> Result<Vec<u64>, DomHostError> {
        use std::cmp::Ordering;
        let mut contained = Vec::new();
        for child in self.child_list(common)? {
            let at_start = (child, 0);
            let at_end = (child, self.node_len(child)?);
            if self.point_order(at_start, start)? == Ordering::Greater
                && self.point_order(at_end, end)? == Ordering::Less
            {
                contained.push(child);
            }
        }
        Ok(contained)
    }

    /// Spec: WHATWG DOM §5.6, the point the range collapses to when the
    /// selected content is extracted or deleted.
    fn deletion_caret(
        &self,
        start: (u64, u32),
        end: (u64, u32),
    ) -> Result<(u64, u32), DomHostError> {
        if self.includes(start.0, end.0)? {
            return Ok(start);
        }
        let limit = self.nodes.len().saturating_add(1);
        let mut reference = start.0;
        for _ in 0..limit {
            let Some(parent) = self.parent_of(reference)? else {
                return Err(DomHostError::NotFound("boundary is stale".to_owned()));
            };
            if self.includes(parent, end.0)? {
                let index = self
                    .child_index(parent, reference)?
                    .checked_add(1)
                    .ok_or_else(Self::too_large)?;
                return Ok((parent, index));
            }
            reference = parent;
        }
        Err(DomHostError::Host("tree contains a cycle".to_owned()))
    }

    /// Spec: WHATWG DOM §5.6, the partially contained nodes of a range.
    fn partially_contained(&self, range: TestRange) -> Result<Vec<u64>, DomHostError> {
        if range.start.0 == range.end.0 {
            return Ok(Vec::new());
        }
        let limit = self.nodes.len().saturating_add(1);
        let mut nodes = Vec::new();
        for boundary in [range.start.0, range.end.0] {
            let mut cursor = Some(boundary);
            for _ in 0..limit {
                let Some(node) = cursor else {
                    break;
                };
                let holds_start = self.includes(node, range.start.0)?;
                let holds_end = self.includes(node, range.end.0)?;
                if holds_start != holds_end {
                    nodes.push(node);
                }
                cursor = self.parent_of(node)?;
            }
        }
        Ok(nodes)
    }

    fn new_node(&mut self, kind: u16, name: &str, text: &str) -> u64 {
        self.allocate(TestNode {
            kind,
            name: name.to_owned(),
            namespace: None,
            prefix: None,
            text: text.to_owned(),
            public_id: String::new(),
            system_id: String::new(),
            attrs: Vec::new(),
            parent: None,
            children: Vec::new(),
        })
    }

    fn new_fragment(&mut self) -> u64 {
        self.new_node(11, "#document-fragment", "")
    }

    fn new_data(&mut self, kind: u16, text: &str) -> u64 {
        if kind == 8 {
            self.new_node(8, "#comment", text)
        } else {
            self.new_node(3, "#text", text)
        }
    }

    fn data(&self, node: u64) -> Result<String, DomHostError> {
        Ok(self.nodes[self.any(node)?].text.clone())
    }

    fn set_data(&mut self, node: u64, text: &str) -> Result<(), DomHostError> {
        let index = self.any(node)?;
        text.clone_into(&mut self.nodes[index].text);
        Ok(())
    }

    /// Spec: WHATWG DOM §4.2.3, replace all.
    fn replace_all_run(&mut self, parent: u64, node: Option<u64>) -> Result<(), DomHostError> {
        for child in self.child_list(parent)? {
            self.remove_child(parent, child)?;
        }
        if let Some(node) = node {
            for child in self.child_list(node)? {
                self.append_child(parent, child)?;
            }
        }
        Ok(())
    }

    fn replace_data_run(
        &mut self,
        node: u64,
        offset: u32,
        count: u32,
        data: &str,
    ) -> Result<(), DomHostError> {
        let current = self.data(node)?;
        let length = Self::utf16_len(&current);
        if offset > length {
            return Err(DomHostError::IndexSize(
                "the offset is past the data".to_owned(),
            ));
        }
        let end = offset.saturating_add(count).min(length);
        let head = Self::utf16_slice(&current, 0, offset);
        let tail = Self::utf16_slice(&current, end, length);
        let replaced = format!("{head}{data}{tail}");
        self.set_data(node, &replaced)
    }

    fn clone_subtree(&mut self, node: u64, deep: bool) -> Result<u64, DomHostError> {
        self.clone_into(node, deep)
    }

    /// Spec: WHATWG DOM §5.6, split a `Text` node at `offset`.
    fn split_text_at(&mut self, node: u64, offset: u32) -> Result<u64, DomHostError> {
        let data = self.data(node)?;
        let head = Self::utf16_slice(&data, 0, offset);
        let tail = Self::utf16_slice(&data, offset, Self::utf16_len(&data));
        let created = self.new_data(3, &tail);
        let parent = self
            .parent_of(node)?
            .ok_or_else(|| DomHostError::HierarchyRequest("text has no parent".to_owned()))?;
        let index = self.child_index(parent, node)?;
        self.set_data(node, &head)?;
        let after = index.checked_add(1).ok_or_else(Self::too_large)?;
        let next = self
            .child_list(parent)?
            .get(usize::try_from(after).unwrap_or(usize::MAX))
            .copied();
        self.insert_before(parent, created, next)?;
        Ok(created)
    }

    /// `Text.wholeText` over the test host: this node plus its logically
    /// adjacent `Text` siblings (WHATWG DOM §4.11).
    fn whole_text_run(&mut self, node: u64) -> Result<String, DomHostError> {
        let mut text = String::new();
        let mut before = Vec::new();
        let mut cursor = self.sibling_before(node)?;
        while let Some(current) = cursor {
            if self.nodes[self.any(current)?].kind != 3 {
                break;
            }
            before.push(current);
            cursor = self.sibling_before(current)?;
        }
        for slot in before.into_iter().rev() {
            text.push_str(&self.data(slot)?);
        }
        text.push_str(&self.data(node)?);
        let mut cursor = self.sibling_after(node)?;
        while let Some(current) = cursor {
            if self.nodes[self.any(current)?].kind != 3 {
                break;
            }
            text.push_str(&self.data(current)?);
            cursor = self.sibling_after(current)?;
        }
        Ok(text)
    }

    /// The previous sibling of `node`, read from its parent's child list.
    fn sibling_before(&self, node: u64) -> Result<Option<u64>, DomHostError> {
        let Some(parent) = self.parent_of(node)? else {
            return Ok(None);
        };
        let children = self.child_list(parent)?;
        let index = children.iter().position(|candidate| *candidate == node);
        Ok(index
            .and_then(|position| position.checked_sub(1))
            .map(|before| children[before]))
    }

    /// The next sibling of `node`, read from its parent's child list.
    fn sibling_after(&self, node: u64) -> Result<Option<u64>, DomHostError> {
        let Some(parent) = self.parent_of(node)? else {
            return Ok(None);
        };
        let index = self.child_index(parent, node)?;
        let after = index.checked_add(1).ok_or_else(Self::too_large)?;
        Ok(self
            .child_list(parent)?
            .get(usize::try_from(after).unwrap_or(usize::MAX))
            .copied())
    }

    /// Spec: WHATWG DOM §4.11, split a `Text` node with the live range steps.
    ///
    /// A parentless node still splits: the tail node is returned detached and
    /// only the character data changes. Points past the split inside `node`
    /// move to the tail; when the node is linked, the parent point at the
    /// insertion index advances by one (§4.11 step 7.4–7.5).
    fn split_text_node(&mut self, node: u64, offset: u32) -> Result<u64, DomHostError> {
        if self.node_kind(node)? != 3 {
            return Err(DomHostError::TypeMismatch(
                "node is not a Text node".to_owned(),
            ));
        }
        let length = self.node_len(node)?;
        if offset > length {
            return Err(DomHostError::IndexSize(
                "offset is past the node's length".to_owned(),
            ));
        }
        let data = self.data(node)?;
        let head = Self::utf16_slice(&data, 0, offset);
        let tail = Self::utf16_slice(&data, offset, length);
        let created = self.new_data(3, &tail);
        self.set_data(node, &head)?;
        let Some(parent) = self.parent_of(node)? else {
            return Ok(created);
        };
        let index = self.child_index(parent, node)?;
        let after = index.checked_add(1).ok_or_else(Self::too_large)?;
        let next = self
            .child_list(parent)?
            .get(usize::try_from(after).unwrap_or(usize::MAX))
            .copied();
        self.insert_before(parent, created, next)?;
        for slot in &mut self.ranges {
            let Some(range) = &mut slot.range else {
                continue;
            };
            for point in [&mut range.start, &mut range.end] {
                if point.0 == node && point.1 > offset {
                    point.0 = created;
                    point.1 = point
                        .1
                        .checked_sub(offset)
                        .ok_or_else(|| Self::too_large())?;
                }
                if point.0 == parent && point.1 == after {
                    point.1 = point.1.checked_add(1).ok_or_else(|| Self::too_large())?;
                }
            }
        }
        Ok(created)
    }

    /// Spec: WHATWG DOM §4.4, `normalize()`, with the §4.4 steps 5–6 range
    /// rewrites.
    fn normalize_node(&mut self, node: u64) -> Result<(), DomHostError> {
        self.any(node)?;
        let mut text_nodes = Vec::new();
        for candidate in self.preorder(node)? {
            if candidate != node && self.node_kind(candidate)? == 3 {
                text_nodes.push(candidate);
            }
        }
        for text in text_nodes {
            if self.parent_of(text)?.is_none() {
                continue;
            }
            let length = self.node_len(text)?;
            if length == 0 {
                self.detach(text);
                continue;
            }
            let mut following = Vec::new();
            let mut cursor = self.sibling_after(text)?;
            while let Some(current) = cursor {
                if self.node_kind(current)? != 3 {
                    break;
                }
                following.push(current);
                cursor = self.sibling_after(current)?;
            }
            let mut data = self.data(text)?;
            for current in &following {
                data.push_str(&self.data(*current)?);
            }
            self.set_data(text, &data)?;
            let parent = self.parent_of(text)?.ok_or_else(|| {
                DomHostError::Host("normalized text node has no parent".to_owned())
            })?;
            let mut offset = length;
            for current in &following {
                let index = self.child_index(parent, *current)?;
                for slot in &mut self.ranges {
                    let Some(range) = &mut slot.range else {
                        continue;
                    };
                    for point in [&mut range.start, &mut range.end] {
                        if point.0 == *current {
                            point.0 = text;
                            point.1 = offset
                                .checked_add(point.1)
                                .ok_or_else(|| Self::too_large())?;
                        } else if point.0 == parent && point.1 == index {
                            point.0 = text;
                            point.1 = offset;
                        }
                    }
                }
                offset = offset
                    .checked_add(self.node_len(*current)?)
                    .ok_or_else(|| Self::too_large())?;
            }
            for current in following {
                self.detach(current);
            }
        }
        Ok(())
    }

    /// Spec: WHATWG DOM §5.6, the extract/clone steps.
    fn extract_range(
        &mut self,
        range: TestRange,
        clone: bool,
        target: Option<u64>,
    ) -> Result<u64, DomHostError> {
        use std::cmp::Ordering;
        let fragment = self.new_fragment();
        self.validate_point(range.start)?;
        self.validate_point(range.end)?;
        if self.tree_root(range.start.0)? != self.tree_root(range.end.0)? {
            return Err(DomHostError::WrongDocument(
                "boundary points are in different trees".to_owned(),
            ));
        }
        if self.point_order(range.start, range.end)? == Ordering::Greater {
            return Err(DomHostError::IndexSize(
                "the start is after the end".to_owned(),
            ));
        }
        if range.start == range.end {
            return Ok(fragment);
        }
        if range.start.0 == range.end.0 && self.is_char_data(range.start.0)? {
            let data = self.data(range.start.0)?;
            let picked = Self::utf16_slice(&data, range.start.1, range.end.1);
            let kind = self.node_kind(range.start.0)?;
            let cloned = self.new_data(kind, &picked);
            self.link(fragment, cloned);
            if !clone {
                let kept = format!(
                    "{}{}",
                    Self::utf16_slice(&data, 0, range.start.1),
                    Self::utf16_slice(&data, range.end.1, Self::utf16_len(&data)),
                );
                self.set_data(range.start.0, &kept)?;
            }
            return Ok(fragment);
        }
        let common = self.common_ancestor(range.start, range.end)?;
        let first_partial = self.partial_child(common, range.start.0, range.end.0)?;
        let last_partial = self.partial_child(common, range.end.0, range.start.0)?;
        let contained = self.contained_children(common, range.start, range.end)?;
        for child in &contained {
            if self.node_kind(*child)? == 10 {
                return Err(DomHostError::HierarchyRequest(
                    "a document type cannot be extracted".to_owned(),
                ));
            }
        }
        if !clone && let Some(target) = target {
            let caret = self.deletion_caret(range.start, range.end)?;
            self.store_range(
                target,
                TestRange {
                    start: caret,
                    end: caret,
                },
            )?;
        }
        if let Some(node) = first_partial {
            if self.is_char_data(node)? {
                let data = self.data(node)?;
                let length = Self::utf16_len(&data);
                let picked = Self::utf16_slice(&data, range.start.1, length);
                let kind = self.node_kind(node)?;
                let cloned = self.new_data(kind, &picked);
                self.link(fragment, cloned);
                if !clone {
                    let head = Self::utf16_slice(&data, 0, range.start.1);
                    self.set_data(node, &head)?;
                }
            } else {
                let shallow = self.clone_subtree(node, false)?;
                self.link(fragment, shallow);
                let subrange = TestRange {
                    start: range.start,
                    end: (node, self.node_len(node)?),
                };
                let subfragment = self.extract_range(subrange, clone, None)?;
                self.link(shallow, subfragment);
            }
        }
        for child in contained {
            if clone {
                let cloned = self.clone_subtree(child, true)?;
                self.link(fragment, cloned);
            } else {
                self.detach(child);
                self.link(fragment, child);
            }
        }
        if let Some(node) = last_partial {
            if self.is_char_data(node)? {
                let data = self.data(node)?;
                let picked = Self::utf16_slice(&data, 0, range.end.1);
                let kind = self.node_kind(node)?;
                let cloned = self.new_data(kind, &picked);
                self.link(fragment, cloned);
                if !clone {
                    let tail = Self::utf16_slice(&data, range.end.1, Self::utf16_len(&data));
                    self.set_data(node, &tail)?;
                }
            } else {
                let shallow = self.clone_subtree(node, false)?;
                self.link(fragment, shallow);
                let subrange = TestRange {
                    start: (node, 0),
                    end: range.end,
                };
                let subfragment = self.extract_range(subrange, clone, None)?;
                self.link(shallow, subfragment);
            }
        }
        Ok(fragment)
    }

    /// Spec: WHATWG DOM §5.6, the stringifier.
    fn stringify_range(&self, range: TestRange) -> Result<String, DomHostError> {
        use std::cmp::Ordering;
        self.validate_point(range.start)?;
        self.validate_point(range.end)?;
        if self.point_order(range.start, range.end)? == Ordering::Greater {
            return Err(DomHostError::IndexSize(
                "the start is after the end".to_owned(),
            ));
        }
        if range.start.0 == range.end.0 && self.node_kind(range.start.0)? == 3 {
            let data = self.data(range.start.0)?;
            return Ok(Self::utf16_slice(&data, range.start.1, range.end.1));
        }
        let mut text = String::new();
        if self.node_kind(range.start.0)? == 3 {
            let data = self.data(range.start.0)?;
            text.push_str(&Self::utf16_slice(
                &data,
                range.start.1,
                Self::utf16_len(&data),
            ));
        }
        let root = self.tree_root(range.start.0)?;
        for node in self.preorder(root)? {
            if self.node_kind(node)? != 3 {
                continue;
            }
            let at_start = (node, 0);
            let at_end = (node, self.node_len(node)?);
            if self.point_order(at_start, range.start)? == Ordering::Greater
                && self.point_order(at_end, range.end)? == Ordering::Less
            {
                text.push_str(&self.data(node)?);
            }
        }
        if range.start.0 != range.end.0 && self.node_kind(range.end.0)? == 3 {
            let data = self.data(range.end.0)?;
            text.push_str(&Self::utf16_slice(&data, 0, range.end.1));
        }
        Ok(text)
    }

    fn insert_into_range(&mut self, handle: u64, node: u64) -> Result<(), DomHostError> {
        let range = self.range(handle)?;
        let start = range.start;
        self.validate_point(start)?;
        if self.node_kind(start.0)? == 8 {
            return Err(DomHostError::HierarchyRequest(
                "a comment cannot be a start container for insertNode".to_owned(),
            ));
        }
        let start_is_text = self.node_kind(start.0)? == 3;
        if start_is_text && self.parent_of(start.0)?.is_none() {
            return Err(DomHostError::HierarchyRequest(
                "a detached text node has nowhere to insert".to_owned(),
            ));
        }
        let initial_reference = if start_is_text {
            Some(start.0)
        } else {
            self.child_list(start.0)?
                .get(usize::try_from(start.1).unwrap_or(usize::MAX))
                .copied()
        };
        let parent = match initial_reference {
            Some(reference) => self.parent_of(reference)?.ok_or_else(|| {
                DomHostError::InvalidNodeType("the reference has no parent".to_owned())
            })?,
            None => start.0,
        };
        let reference = if start_is_text {
            let created = self.split_text_at(start.0, start.1)?;
            if created == node {
                self.next_sibling(node)?
            } else {
                Some(created)
            }
        } else if initial_reference == Some(node) {
            self.next_sibling(node)?
        } else {
            initial_reference
        };
        if self.parent_of(node)?.is_some() {
            self.detach(node);
        }
        let added = if self.node_kind(node)? == 11 {
            u32::try_from(self.child_list(node)?.len()).map_err(|_| Self::too_large())?
        } else {
            1
        };
        let offset = match reference {
            Some(reference) => self.child_index(parent, reference)?,
            None => u32::try_from(self.child_list(parent)?.len()).map_err(|_| Self::too_large())?,
        };
        self.insert_before(parent, node, reference)?;
        let current = self.range(handle)?;
        if current.start == current.end {
            let end = (
                parent,
                offset.checked_add(added).ok_or_else(Self::too_large)?,
            );
            self.store_range(
                handle,
                TestRange {
                    start: current.start,
                    end,
                },
            )?;
        }
        Ok(())
    }
}
impl DomHost for TestDom {
    fn replace_data_range(
        &mut self,
        node: u64,
        offset: u32,
        count: u32,
        data: &str,
    ) -> Result<(), DomHostError> {
        self.replace_data_run(node, offset, count, data)
    }

    fn replace_all(&mut self, parent: u64, node: Option<u64>) -> Result<(), DomHostError> {
        self.replace_all_run(parent, node)
    }

    fn create_element(&mut self, name: &str) -> Result<u64, DomHostError> {
        Ok(self.element(name))
    }

    fn create_element_ns(
        &mut self,
        namespace: Option<&str>,
        qualified_name: &str,
    ) -> Result<u64, DomHostError> {
        let (namespace, prefix, local_name) =
            Self::namespace_parts(namespace, qualified_name, false)?;
        Ok(self.allocate(TestNode {
            kind: 1,
            name: local_name,
            namespace,
            prefix,
            text: String::new(),
            public_id: String::new(),
            system_id: String::new(),
            attrs: Vec::new(),
            parent: None,
            children: Vec::new(),
        }))
    }

    fn create_text(&mut self, data: &str) -> Result<u64, DomHostError> {
        Ok(self.allocate(TestNode {
            kind: 3,
            name: "#text".to_owned(),
            namespace: None,
            prefix: None,
            text: data.to_owned(),
            public_id: String::new(),
            system_id: String::new(),
            attrs: Vec::new(),
            parent: None,
            children: Vec::new(),
        }))
    }

    fn create_document_fragment(&mut self) -> Result<u64, DomHostError> {
        Ok(self.allocate(TestNode {
            kind: 11,
            name: "#document-fragment".to_owned(),
            namespace: None,
            prefix: None,
            text: String::new(),
            public_id: String::new(),
            system_id: String::new(),
            attrs: Vec::new(),
            parent: None,
            children: Vec::new(),
        }))
    }

    fn create_cdata_section_in(&mut self, _document: u64, data: &str) -> Result<u64, DomHostError> {
        Ok(self.allocate(TestNode {
            kind: 4,
            name: "#cdata-section".to_owned(),
            namespace: None,
            prefix: None,
            text: data.to_owned(),
            public_id: String::new(),
            system_id: String::new(),
            attrs: Vec::new(),
            parent: None,
            children: Vec::new(),
        }))
    }

    fn create_comment(&mut self, data: &str) -> Result<u64, DomHostError> {
        Ok(self.allocate(TestNode {
            kind: 8,
            name: "#comment".to_owned(),
            namespace: None,
            prefix: None,
            text: data.to_owned(),
            public_id: String::new(),
            system_id: String::new(),
            attrs: Vec::new(),
            parent: None,
            children: Vec::new(),
        }))
    }

    fn create_document_type(
        &mut self,
        name: &str,
        public_id: &str,
        system_id: &str,
    ) -> Result<u64, DomHostError> {
        Ok(self.allocate(TestNode {
            kind: 10,
            name: name.to_owned(),
            namespace: None,
            prefix: None,
            text: String::new(),
            public_id: public_id.to_owned(),
            system_id: system_id.to_owned(),
            attrs: Vec::new(),
            parent: None,
            children: Vec::new(),
        }))
    }

    fn append_child(&mut self, parent: u64, child: u64) -> Result<(), DomHostError> {
        self.insert_before(parent, child, None).map(|_| ())
    }

    fn insert_before(
        &mut self,
        parent: u64,
        node: u64,
        child: Option<u64>,
    ) -> Result<u64, DomHostError> {
        let parent_index = self.any(parent)?;
        let node_index = self.any(node)?;
        if !matches!(self.nodes[parent_index].kind, 1 | 9 | 11) {
            return Err(DomHostError::HierarchyRequest(
                "parent cannot hold children".to_owned(),
            ));
        }
        if let Some(reference) = child
            && self.nodes[self.any(reference)?].parent != Some(parent)
        {
            return Err(DomHostError::NotFound(
                "child is not in the parent".to_owned(),
            ));
        }
        let mut cursor = Some(parent);
        while let Some(current) = cursor {
            if current == node {
                return Err(DomHostError::HierarchyRequest(
                    "node would contain its parent".to_owned(),
                ));
            }
            cursor = self
                .node_index(current)
                .and_then(|index| self.nodes[index].parent);
        }
        let node_kind = self.nodes[node_index].kind;
        let parent_kind = self.nodes[parent_index].kind;
        if node_kind == 9 {
            return Err(DomHostError::HierarchyRequest(
                "a document has no parent".to_owned(),
            ));
        }
        if node_kind == 10 && parent_kind != 9 {
            return Err(DomHostError::HierarchyRequest(
                "a doctype's parent must be a document".to_owned(),
            ));
        }
        if parent_kind == 9 {
            if node_kind == 3 {
                return Err(DomHostError::HierarchyRequest(
                    "text cannot be a document child".to_owned(),
                ));
            }
            if self.nodes[parent_index].children.iter().any(|existing| {
                *existing != node
                    && self.nodes[*existing as usize].kind == node_kind
                    && matches!(node_kind, 1 | 10)
            }) {
                return Err(DomHostError::HierarchyRequest(
                    "the document already has this node kind".to_owned(),
                ));
            }
        }
        if child == Some(node) {
            return Ok(node);
        }
        let moving = if node_kind == 11 {
            std::mem::take(&mut self.nodes[node_index].children)
        } else {
            vec![node]
        };
        for item in &moving {
            self.detach(*item);
        }
        let position = match child {
            Some(reference) => self.nodes[parent_index]
                .children
                .iter()
                .position(|existing| *existing == reference)
                .unwrap_or(self.nodes[parent_index].children.len()),
            None => self.nodes[parent_index].children.len(),
        };
        for (offset, item) in moving.iter().enumerate() {
            self.nodes[parent_index]
                .children
                .insert(position + offset, *item);
            self.nodes[*item as usize].parent = Some(parent);
        }
        Ok(node)
    }

    fn replace_child(&mut self, parent: u64, node: u64, child: u64) -> Result<u64, DomHostError> {
        let child_index = self.any(child)?;
        if self.nodes[child_index].parent != Some(parent) {
            return Err(DomHostError::NotFound(
                "child is not in the parent".to_owned(),
            ));
        }
        if node == child {
            return Ok(child);
        }
        let reference = self.next_sibling(child)?;
        self.remove_child(parent, child)?;
        self.insert_before(parent, node, reference)?;
        Ok(child)
    }

    fn clone_node(&mut self, handle: u64, deep: bool) -> Result<u64, DomHostError> {
        self.clone_into(handle, deep)
    }

    fn import_node(&mut self, doc: u64, handle: u64, deep: bool) -> Result<u64, DomHostError> {
        if doc != 0 {
            return Err(DomHostError::NotFound("unknown document".to_owned()));
        }
        if matches!(self.nodes[self.any(handle)?].kind, 9 | 11) {
            return Err(DomHostError::NotSupported(
                "importNode cannot import Document or ShadowRoot".to_owned(),
            ));
        }
        self.clone_into(handle, deep)
    }

    fn doctype(&mut self) -> Result<Option<u64>, DomHostError> {
        Ok(self.nodes[0]
            .children
            .iter()
            .copied()
            .find(|child| self.nodes[*child as usize].kind == 10))
    }

    fn doctype_public_id(&mut self, handle: u64) -> Result<String, DomHostError> {
        Ok(self.nodes[self.any(handle)?].public_id.clone())
    }

    fn doctype_system_id(&mut self, handle: u64) -> Result<String, DomHostError> {
        Ok(self.nodes[self.any(handle)?].system_id.clone())
    }

    fn get_element_by_id(&mut self, id: &str) -> Result<Option<u64>, DomHostError> {
        for (index, node) in self.nodes.iter().enumerate() {
            if node.kind == 1
                && node
                    .attrs
                    .iter()
                    .any(|attr| attr.name == "id" && attr.value == id)
            {
                return Ok(Some(u64::try_from(index).unwrap_or(u64::MAX)));
            }
        }
        Ok(None)
    }

    fn set_attribute(&mut self, handle: u64, name: &str, value: &str) -> Result<(), DomHostError> {
        let index = self.any(handle)?;
        if self.nodes[index].kind != 1 {
            return Err(DomHostError::TypeMismatch(
                "node is not an element".to_owned(),
            ));
        }
        Self::check_attribute_name(name)?;
        let attrs = &mut self.nodes[index].attrs;
        if let Some(attr) = attrs.iter_mut().find(|attr| attr.name == name) {
            attr.value = value.to_owned();
        } else {
            attrs.push(TestAttr {
                name: name.to_owned(),
                local_name: name.to_owned(),
                namespace: None,
                prefix: None,
                value: value.to_owned(),
            });
        }
        Ok(())
    }

    fn set_attribute_ns(
        &mut self,
        handle: u64,
        namespace: Option<&str>,
        qualified_name: &str,
        value: &str,
    ) -> Result<(), DomHostError> {
        let index = self.require_element(handle)?;
        let (namespace, prefix, local_name) =
            Self::namespace_parts(namespace, qualified_name, true)?;
        let attrs = &mut self.nodes[index].attrs;
        if let Some(attr) = attrs
            .iter_mut()
            .find(|attr| attr.namespace == namespace && attr.local_name == local_name)
        {
            attr.value = value.to_owned();
            return Ok(());
        }
        let name = match &prefix {
            Some(prefix) => format!("{prefix}:{local_name}"),
            None => local_name.clone(),
        };
        attrs.push(TestAttr {
            name,
            local_name,
            namespace,
            prefix,
            value: value.to_owned(),
        });
        Ok(())
    }

    fn get_attribute_ns(
        &mut self,
        handle: u64,
        namespace: Option<&str>,
        local_name: &str,
    ) -> Result<Option<String>, DomHostError> {
        let index = self.require_element(handle)?;
        let namespace = namespace.filter(|value| !value.is_empty());
        Ok(self.nodes[index]
            .attrs
            .iter()
            .find(|attr| attr.namespace.as_deref() == namespace && attr.local_name == local_name)
            .map(|attr| attr.value.clone()))
    }

    fn remove_attribute_ns(
        &mut self,
        handle: u64,
        namespace: Option<&str>,
        local_name: &str,
    ) -> Result<(), DomHostError> {
        let index = self.require_element(handle)?;
        let namespace = namespace
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        self.nodes[index]
            .attrs
            .retain(|attr| !(attr.namespace == namespace && attr.local_name == local_name));
        Ok(())
    }

    fn attribute_names_ns(&mut self, handle: u64) -> Result<Vec<AttributeName>, DomHostError> {
        let index = self.require_element(handle)?;
        Ok(self.nodes[index]
            .attrs
            .iter()
            .map(|attr| AttributeName {
                name: attr.name.clone(),
                local_name: attr.local_name.clone(),
                prefix: attr.prefix.clone(),
                namespace: attr.namespace.clone(),
            })
            .collect())
    }

    fn create_attribute_ns(
        &mut self,
        namespace: Option<&str>,
        qualified_name: &str,
        value: &str,
    ) -> Result<AttributeValue, DomHostError> {
        let (namespace, prefix, local_name) =
            Self::namespace_parts(namespace, qualified_name, true)?;
        let name = match &prefix {
            Some(prefix) => format!("{prefix}:{local_name}"),
            None => local_name.clone(),
        };
        Ok(AttributeValue {
            name,
            local_name,
            prefix,
            namespace,
            value: value.to_owned(),
        })
    }

    fn create_attribute(
        &mut self,
        name: &str,
        value: &str,
    ) -> Result<AttributeValue, DomHostError> {
        if name.is_empty()
            || name
                .chars()
                .any(|c| c.is_ascii_whitespace() || matches!(c, '\0' | '/' | '=' | '>'))
        {
            return Err(DomHostError::InvalidCharacter(
                "the name is not a valid DOM name".to_owned(),
            ));
        }
        Ok(AttributeValue {
            name: name.to_owned(),
            local_name: name.to_owned(),
            prefix: None,
            namespace: None,
            value: value.to_owned(),
        })
    }

    fn document_is_html(&mut self, _document: u64) -> Result<bool, DomHostError> {
        Ok(true)
    }

    fn document_content_type(&mut self, _document: u64) -> Result<String, DomHostError> {
        Ok("text/html".to_owned())
    }

    fn create_document(
        &mut self,
        namespace: Option<&str>,
        qualified_name: &str,
        _doctype: Option<u64>,
    ) -> Result<u64, DomHostError> {
        // `new Document()` asks for an empty XML document. A namespaced or
        // named `createDocument` is a second document this host does not
        // support, matching `createHTMLDocument`.
        if namespace.is_some() || !qualified_name.is_empty() {
            return Err(DomHostError::NotSupported(
                "this host cannot create another document".to_owned(),
            ));
        }
        Ok(self.allocate(TestNode {
            kind: 9,
            name: "#document".to_owned(),
            namespace: None,
            prefix: None,
            text: String::new(),
            public_id: String::new(),
            system_id: String::new(),
            attrs: Vec::new(),
            parent: None,
            children: Vec::new(),
        }))
    }

    fn get_attribute(&mut self, handle: u64, name: &str) -> Result<Option<String>, DomHostError> {
        self.collection_work
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let index = self.any(handle)?;
        if self.nodes[index].kind != 1 {
            return Err(DomHostError::TypeMismatch(
                "node is not an element".to_owned(),
            ));
        }
        Self::check_attribute_name(name)?;
        Ok(self.nodes[index]
            .attrs
            .iter()
            .find(|attr| attr.name == name)
            .map(|attr| attr.value.clone()))
    }

    fn query_selector(&mut self, scope: u64, selector: &str) -> Result<Option<u64>, DomHostError> {
        Ok(self.select(scope, selector)?.into_iter().next())
    }

    fn query_selector_all(&mut self, scope: u64, selector: &str) -> Result<Vec<u64>, DomHostError> {
        self.select(scope, selector)
    }

    fn matches_selector(&mut self, element: u64, selector: &str) -> Result<bool, DomHostError> {
        self.matches_in_scope(element, selector)
    }

    fn closest(&mut self, element: u64, selector: &str) -> Result<Option<u64>, DomHostError> {
        let parts = parse_selector(selector)
            .ok_or_else(|| DomHostError::Syntax(format!("invalid test selector: {selector}")))?;
        let mut current = Some(element);
        while let Some(node) = current {
            if self.part_matches(&parts, parts.len() - 1, node, Some(element)) {
                return Ok(Some(node));
            }
            current = self.parent_element_of(node);
        }
        Ok(None)
    }

    fn dom_tree_version(&self, _scope: u64) -> u64 {
        self.tree_version.as_ref().map_or(0, |version| {
            version.load(std::sync::atomic::Ordering::Relaxed)
        })
    }

    fn get_elements_by_tag_name(
        &mut self,
        scope: u64,
        name: &str,
    ) -> Result<Vec<u64>, DomHostError> {
        self.collection_work
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let all = name == "*";
        Ok(self
            .descendant_elements_of(scope)
            .into_iter()
            .filter(|node| {
                all || self
                    .node_index(*node)
                    .is_some_and(|index| self.nodes[index].name.eq_ignore_ascii_case(name))
            })
            .collect())
    }

    fn get_elements_by_class_name(
        &mut self,
        scope: u64,
        names: &str,
    ) -> Result<Vec<u64>, DomHostError> {
        let tokens: Vec<&str> = names.split_ascii_whitespace().collect();
        if tokens.is_empty() {
            return Ok(Vec::new());
        }
        Ok(self
            .descendant_elements_of(scope)
            .into_iter()
            .filter(|node| {
                self.attr(*node, "class").is_some_and(|classes| {
                    let classes: Vec<&str> = classes.split_ascii_whitespace().collect();
                    tokens.iter().all(|token| classes.contains(token))
                })
            })
            .collect())
    }

    fn text_content(&mut self, handle: u64) -> Result<String, DomHostError> {
        self.any(handle)?;
        Ok(self.text_of(handle))
    }

    fn set_text_content(&mut self, handle: u64, text: &str) -> Result<(), DomHostError> {
        let index = self.any(handle)?;
        match self.nodes[index].kind {
            9 | 10 => Ok(()),
            3 | 8 => {
                self.nodes[index].text = text.to_owned();
                Ok(())
            }
            _ => {
                let old = std::mem::take(&mut self.nodes[index].children);
                for child in &old {
                    if let Some(child_index) = self.node_index(*child) {
                        self.nodes[child_index].parent = None;
                    }
                }
                if !text.is_empty() {
                    let child = self.create_text(text)?;
                    self.link(handle, child);
                }
                Ok(())
            }
        }
    }

    fn split_text(&mut self, node: u64, offset: u32) -> Result<u64, DomHostError> {
        self.split_text_node(node, offset)
    }

    fn whole_text(&mut self, node: u64) -> Result<String, DomHostError> {
        self.whole_text_run(node)
    }

    fn normalize(&mut self, node: u64) -> Result<(), DomHostError> {
        self.normalize_node(node)
    }

    fn remove_child(&mut self, parent: u64, child: u64) -> Result<(), DomHostError> {
        let parent_index = self.any(parent)?;
        let child_index = self.any(child)?;
        if self.nodes[child_index].parent != Some(parent) {
            return Err(DomHostError::NotFound(
                "child is not in the parent".to_owned(),
            ));
        }
        self.nodes[parent_index]
            .children
            .retain(|node| *node != child);
        self.nodes[child_index].parent = None;
        Ok(())
    }

    fn node_type(&mut self, handle: u64) -> Result<u16, DomHostError> {
        Ok(self.nodes[self.any(handle)?].kind)
    }

    fn node_name(&mut self, handle: u64) -> Result<String, DomHostError> {
        let index = self.any(handle)?;
        let node = &self.nodes[index];
        if node.kind == 1 {
            let tag = node.qualified_name();
            if node.namespace.as_deref() == Some(Self::TEST_HTML_NAMESPACE) {
                Ok(tag.to_ascii_uppercase())
            } else {
                Ok(tag)
            }
        } else {
            Ok(node.name.clone())
        }
    }

    fn handle_of_document(&mut self) -> u64 {
        0
    }

    fn document_element(&mut self) -> Result<Option<u64>, DomHostError> {
        let Some(root) = self.nodes.first() else {
            return Ok(None);
        };
        Ok(root.children.iter().copied().find(|child| {
            self.node_index(*child)
                .is_some_and(|index| self.nodes[index].kind == 1)
        }))
    }

    fn body(&mut self) -> Result<Option<u64>, DomHostError> {
        let Some(html) = self.document_element()? else {
            return Ok(None);
        };
        let index = self.any(html)?;
        Ok(self.nodes[index].children.first().copied())
    }

    fn parent(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
        Ok(self.nodes[self.any(handle)?].parent)
    }

    fn child_nodes(&mut self, handle: u64) -> Result<Vec<u64>, DomHostError> {
        Ok(self.nodes[self.any(handle)?].children.clone())
    }

    fn first_child(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
        Ok(self.nodes[self.any(handle)?].children.first().copied())
    }

    fn next_sibling(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
        let index = self.any(handle)?;
        let Some(parent) = self.nodes[index].parent else {
            return Ok(None);
        };
        let parent_index = self.any(parent)?;
        let siblings = &self.nodes[parent_index].children;
        let position = siblings.iter().position(|node| *node == handle);
        Ok(position.and_then(|position| siblings.get(position + 1).copied()))
    }

    fn remove_attribute(&mut self, handle: u64, name: &str) -> Result<(), DomHostError> {
        let index = self.require_element(handle)?;
        Self::check_attribute_name(name)?;
        self.nodes[index].attrs.retain(|attr| attr.name != name);
        Ok(())
    }

    fn attribute_names(&mut self, handle: u64) -> Result<Vec<String>, DomHostError> {
        let index = self.require_element(handle)?;
        Ok(self.nodes[index]
            .attrs
            .iter()
            .map(|attr| attr.name.clone())
            .collect())
    }

    fn local_name(&mut self, handle: u64) -> Result<String, DomHostError> {
        let index = self.require_element(handle)?;
        Ok(self.nodes[index].name.clone())
    }

    fn namespace_uri(&mut self, handle: u64) -> Result<Option<String>, DomHostError> {
        self.collection_work
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let index = self.require_element(handle)?;
        Ok(self.nodes[index].namespace.clone())
    }

    fn prefix(&mut self, handle: u64) -> Result<Option<String>, DomHostError> {
        let index = self.require_element(handle)?;
        Ok(self.nodes[index].prefix.clone())
    }

    fn inner_html(&mut self, handle: u64) -> Result<String, DomHostError> {
        let index = self.require_element(handle)?;
        let children = self.nodes[index].children.clone();
        let mut out = String::new();
        self.serialize_nodes(&children, &mut out);
        Ok(out)
    }

    fn set_inner_html(&mut self, handle: u64, html: &str) -> Result<(), DomHostError> {
        let index = self.require_element(handle)?;
        let parsed = self.parse_fragment(html)?;
        let old = std::mem::take(&mut self.nodes[index].children);
        for child in &old {
            if let Some(child_index) = self.node_index(*child) {
                self.nodes[child_index].parent = None;
            }
        }
        for node in parsed {
            self.link(handle, node);
        }
        Ok(())
    }

    fn outer_html(&mut self, handle: u64) -> Result<String, DomHostError> {
        self.require_element(handle)?;
        let mut out = String::new();
        self.serialize_nodes(&[handle], &mut out);
        Ok(out)
    }

    fn create_range(&mut self, document: u64) -> Result<u64, DomHostError> {
        if self.node_kind(document)? != 9 {
            return Err(DomHostError::TypeMismatch(
                "createRange needs a document".to_owned(),
            ));
        }
        self.add_range(TestRange {
            start: (document, 0),
            end: (document, 0),
        })
    }

    fn range_release(&mut self, range: u64) -> Result<(), DomHostError> {
        self.release_range(range)
    }

    fn range_start_container(&mut self, range: u64) -> Result<u64, DomHostError> {
        Ok(self.range(range)?.start.0)
    }

    fn range_start_offset(&mut self, range: u64) -> Result<u32, DomHostError> {
        Ok(self.range(range)?.start.1)
    }

    fn range_end_container(&mut self, range: u64) -> Result<u64, DomHostError> {
        Ok(self.range(range)?.end.0)
    }

    fn range_end_offset(&mut self, range: u64) -> Result<u32, DomHostError> {
        Ok(self.range(range)?.end.1)
    }

    fn range_collapsed(&mut self, range: u64) -> Result<bool, DomHostError> {
        let value = self.range(range)?;
        Ok(value.start == value.end)
    }

    fn range_common_ancestor(&mut self, range: u64) -> Result<u64, DomHostError> {
        let value = self.range(range)?;
        self.common_ancestor(value.start, value.end)
    }

    fn range_set_start(&mut self, range: u64, node: u64, offset: u32) -> Result<(), DomHostError> {
        self.set_range_start(range, (node, offset))
    }

    fn range_set_end(&mut self, range: u64, node: u64, offset: u32) -> Result<(), DomHostError> {
        self.set_range_end(range, (node, offset))
    }

    fn range_set_start_before(&mut self, range: u64, node: u64) -> Result<(), DomHostError> {
        let point = self.sibling_point(node, 0)?;
        self.set_range_start(range, point)
    }

    fn range_set_start_after(&mut self, range: u64, node: u64) -> Result<(), DomHostError> {
        let point = self.sibling_point(node, 1)?;
        self.set_range_start(range, point)
    }

    fn range_set_end_before(&mut self, range: u64, node: u64) -> Result<(), DomHostError> {
        let point = self.sibling_point(node, 0)?;
        self.set_range_end(range, point)
    }

    fn range_set_end_after(&mut self, range: u64, node: u64) -> Result<(), DomHostError> {
        let point = self.sibling_point(node, 1)?;
        self.set_range_end(range, point)
    }

    fn range_collapse(&mut self, range: u64, to_start: bool) -> Result<(), DomHostError> {
        let value = self.range(range)?;
        let point = if to_start { value.start } else { value.end };
        self.store_range(
            range,
            TestRange {
                start: point,
                end: point,
            },
        )
    }

    fn range_select_node(&mut self, range: u64, node: u64) -> Result<(), DomHostError> {
        let parent = self.parent_of(node)?.ok_or_else(|| {
            DomHostError::InvalidNodeType("selected node has no parent".to_owned())
        })?;
        let index = self.child_index(parent, node)?;
        let end = index.checked_add(1).ok_or_else(Self::too_large)?;
        self.validate_point((parent, index))?;
        self.store_range(
            range,
            TestRange {
                start: (parent, index),
                end: (parent, end),
            },
        )
    }

    fn range_select_node_contents(&mut self, range: u64, node: u64) -> Result<(), DomHostError> {
        let length = self.node_len(node)?;
        self.validate_point((node, 0))?;
        self.store_range(
            range,
            TestRange {
                start: (node, 0),
                end: (node, length),
            },
        )
    }

    fn range_compare_point(
        &mut self,
        range: u64,
        node: u64,
        offset: u32,
    ) -> Result<i8, DomHostError> {
        use std::cmp::Ordering;
        let value = self.range(range)?;
        if self.tree_root(value.start.0)? != self.tree_root(node)? {
            return Err(DomHostError::WrongDocument(
                "boundary points are in different trees".to_owned(),
            ));
        }
        self.validate_point((node, offset))?;
        let point = (node, offset);
        let order = if self.point_order(point, value.start)? == Ordering::Less {
            Ordering::Less
        } else if self.point_order(point, value.end)? == Ordering::Greater {
            Ordering::Greater
        } else {
            Ordering::Equal
        };
        Ok(ordering_code(order))
    }

    fn range_compare_boundary_points(
        &mut self,
        range: u64,
        how: u16,
        source: u64,
    ) -> Result<i8, DomHostError> {
        let value = self.range(range)?;
        let source = self.range(source)?;
        if self.tree_root(value.start.0)? != self.tree_root(source.start.0)? {
            return Err(DomHostError::WrongDocument(
                "boundary points are in different trees".to_owned(),
            ));
        }
        let (left, right) = match how {
            0 => (value.start, source.start),
            1 => (value.end, source.start),
            2 => (value.end, source.end),
            3 => (value.start, source.end),
            _ => {
                return Err(DomHostError::NotSupported(
                    "the comparison method is not supported".to_owned(),
                ));
            }
        };
        Ok(ordering_code(self.point_order(left, right)?))
    }

    fn range_clone_contents(&mut self, range: u64) -> Result<u64, DomHostError> {
        let value = self.range(range)?;
        self.extract_range(value, true, None)
    }

    fn range_delete_contents(&mut self, range: u64) -> Result<(), DomHostError> {
        let value = self.range(range)?;
        self.extract_range(value, false, Some(range)).map(|_| ())
    }

    fn range_extract_contents(&mut self, range: u64) -> Result<u64, DomHostError> {
        let value = self.range(range)?;
        self.extract_range(value, false, Some(range))
    }

    fn range_insert_node(&mut self, range: u64, node: u64) -> Result<(), DomHostError> {
        self.insert_into_range(range, node)
    }

    fn range_surround_contents(&mut self, range: u64, new_parent: u64) -> Result<(), DomHostError> {
        let value = self.range(range)?;
        for node in self.partially_contained(value)? {
            if !self.is_char_data(node)? {
                return Err(DomHostError::InvalidState(
                    "a partially contained element cannot be surrounded".to_owned(),
                ));
            }
        }
        if matches!(self.node_kind(new_parent)?, 9..=11) {
            return Err(DomHostError::InvalidNodeType(
                "the wrapper cannot be a document, doctype, or fragment".to_owned(),
            ));
        }
        let fragment = self.extract_range(value, false, Some(range))?;
        for child in self.child_list(new_parent)? {
            self.detach(child);
        }
        self.insert_into_range(range, new_parent)?;
        self.link(new_parent, fragment);
        self.range_select_node(range, new_parent)
    }

    fn range_to_string(&mut self, range: u64) -> Result<String, DomHostError> {
        let value = self.range(range)?;
        self.stringify_range(value)
    }

    fn range_is_point_in_range(
        &mut self,
        range: u64,
        node: u64,
        offset: u32,
    ) -> Result<bool, DomHostError> {
        use std::cmp::Ordering;
        let value = self.range(range)?;
        if self.tree_root(value.start.0)? != self.tree_root(node)? {
            return Ok(false);
        }
        if self.node_kind(node)? == 10 {
            return Err(DomHostError::InvalidNodeType(
                "a DocumentType is not a boundary container".to_owned(),
            ));
        }
        if offset > self.node_len(node)? {
            return Err(DomHostError::IndexSize(
                "offset is past the node's length".to_owned(),
            ));
        }
        let point = (node, offset);
        if self.point_order(point, value.start)? == Ordering::Less {
            return Ok(false);
        }
        if self.point_order(point, value.end)? == Ordering::Greater {
            return Ok(false);
        }
        Ok(true)
    }

    fn range_intersects_node(&mut self, range: u64, node: u64) -> Result<bool, DomHostError> {
        use std::cmp::Ordering;
        let value = self.range(range)?;
        if self.tree_root(value.start.0)? != self.tree_root(node)? {
            return Ok(false);
        }
        let Some(parent) = self.parent_of(node)? else {
            return Ok(true);
        };
        let index = self.child_index(parent, node)?;
        let after = index.checked_add(1).ok_or_else(Self::too_large)?;
        let before_end = self.point_order((parent, index), value.end)? == Ordering::Less;
        let after_start = self.point_order((parent, after), value.start)? == Ordering::Greater;
        Ok(before_end && after_start)
    }

    fn range_clone(&mut self, range: u64) -> Result<u64, DomHostError> {
        let value = self.range(range)?;
        self.add_range(value)
    }

    fn range_detach(&mut self, range: u64) -> Result<(), DomHostError> {
        // Spec: WHATWG DOM §5.6 — `detach` does nothing, so the handle stays
        // live; the lookup only reports a stale receiver.
        self.range(range).map(|_| ())
    }

    fn layout_box_metrics(
        &mut self,
        _element: u64,
    ) -> Result<crate::LayoutBoxMetrics, DomHostError> {
        if let Some(calls) = &self.metrics_calls {
            calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        Ok(crate::LayoutBoxMetrics::EMPTY)
    }

    fn layout_revision(&self) -> Option<u64> {
        self.layout_rev
            .as_ref()
            .map(|rev| rev.load(std::sync::atomic::Ordering::Relaxed))
    }
}

/// The spec's -1/0/1 comparison result (WHATWG DOM §5.6).
fn ordering_code(ordering: std::cmp::Ordering) -> i8 {
    match ordering {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    }
}

fn assert_eval(realm: &mut Realm, source: &str, expected: &str) -> Result<(), VmError> {
    assert_eq!(eval(realm, source)?, expected, "{source}");
    Ok(())
}
