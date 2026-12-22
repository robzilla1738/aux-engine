//! Randomized mutation fuzz and targeted tests proving [`DomDelta`] replay
//! reproduces the exact same tree as a fresh walk over [`Document`].

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;

use ae_base::NodeSlot;
use ae_dom::{
    DeltaNodeKind, Document, DomDelta, DomError, Namespace, ShadowOptions, ShadowRootMode,
    SlotAssignmentMode,
};

#[derive(Debug, Clone, PartialEq, Eq)]
struct MirrorNode {
    kind: String,
    data: String,
    attrs: BTreeMap<(Option<String>, String), String>,
    children: Vec<NodeSlot>,
    shadow: Option<(NodeSlot, ShadowRootMode)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ShadowTree {
    root: NodeSlot,
    nodes: HashMap<NodeSlot, MirrorNode>,
    hovered: Option<NodeSlot>,
    slots: HashMap<NodeSlot, Vec<NodeSlot>>,
}

impl ShadowTree {
    fn from_root(root: NodeSlot) -> Self {
        let mut nodes = HashMap::new();
        nodes.insert(
            root,
            MirrorNode {
                kind: "document".to_owned(),
                data: String::new(),
                attrs: BTreeMap::new(),
                children: Vec::new(),
                shadow: None,
            },
        );
        Self {
            root,
            nodes,
            hovered: None,
            slots: HashMap::new(),
        }
    }

    fn apply(&mut self, delta: &DomDelta) {
        match delta {
            DomDelta::NodeCreated { node, kind } => {
                self.nodes.insert(*node, mirror_node_for_kind(kind));
            }
            DomDelta::ChildInserted {
                parent,
                node,
                before,
            } => {
                if let Some(p) = self.nodes.get_mut(parent) {
                    if let Some(ref_node) = before
                        && let Some(pos) = p.children.iter().position(|c| c == ref_node)
                    {
                        p.children.insert(pos, *node);
                    } else {
                        p.children.push(*node);
                    }
                }
            }
            DomDelta::ChildRemoved { parent, node, .. } => {
                if let Some(p) = self.nodes.get_mut(parent) {
                    p.children.retain(|c| c != node);
                }
            }
            DomDelta::AttributeChanged {
                element,
                namespace,
                local_name,
                new_value,
                ..
            } => {
                if let Some(el) = self.nodes.get_mut(element) {
                    let key = (namespace.clone(), local_name.clone());
                    match new_value {
                        Some(val) => {
                            el.attrs.insert(key, val.clone());
                        }
                        None => {
                            el.attrs.remove(&key);
                        }
                    }
                }
            }
            DomDelta::CharacterDataChanged {
                node, new_value, ..
            } => {
                if let Some(entry) = self.nodes.get_mut(node) {
                    entry.data.clone_from(new_value);
                }
            }
            DomDelta::ShadowAttached { host, root, mode } => {
                if let Some(el) = self.nodes.get_mut(host) {
                    el.shadow = Some((*root, *mode));
                }
            }
            DomDelta::SlotAssigned {
                slot, new_nodes, ..
            } => {
                if new_nodes.is_empty() {
                    self.slots.remove(slot);
                } else {
                    self.slots.insert(*slot, new_nodes.clone());
                }
            }
            DomDelta::HoverChanged { new_element, .. } => {
                self.hovered = *new_element;
            }
            DomDelta::StyleSheetChanged { .. }
            | DomDelta::AdoptedSheetsChanged { .. }
            | DomDelta::NestedDocumentChanged { .. }
            | DomDelta::DocumentReplaced => {}
        }
    }

    fn snapshot_node(&self, node: NodeSlot) -> String {
        let Some(entry) = self.nodes.get(&node) else {
            return format!("<MISSING {node:?}>");
        };
        let mut out = format!("{}({:?}", entry.kind, node);
        if !entry.data.is_empty() {
            let _ = write!(out, ", data={:?}", entry.data);
        }
        if !entry.attrs.is_empty() {
            let _ = write!(out, ", attrs={:?}", entry.attrs);
        }
        if let Some((sr, mode)) = entry.shadow {
            let _ = write!(out, ", shadow={mode:?}[{}]", self.snapshot_node(sr));
        }
        if !entry.children.is_empty() {
            out.push_str(", children=[");
            for (i, &c) in entry.children.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&self.snapshot_node(c));
            }
            out.push(']');
        }
        out.push(')');
        out
    }
}

fn mirror_node_for_kind(kind: &DeltaNodeKind) -> MirrorNode {
    let (kind_tag, data) = match kind {
        DeltaNodeKind::Element {
            namespace,
            namespace_uri,
            prefix,
            local_name,
        } => {
            let ns = namespace
                .map(|n| format!("{n:?}"))
                .or_else(|| namespace_uri.clone())
                .unwrap_or_default();
            let pfx = prefix.as_deref().unwrap_or("");
            (format!("el:{ns}:{pfx}:{local_name}"), String::new())
        }
        DeltaNodeKind::Text { data } => ("text".to_owned(), data.clone()),
        DeltaNodeKind::Cdata { data } => ("cdata".to_owned(), data.clone()),
        DeltaNodeKind::Comment { data } => ("comment".to_owned(), data.clone()),
        DeltaNodeKind::ProcessingInstruction { target, data } => {
            (format!("pi:{target}"), data.clone())
        }
        DeltaNodeKind::DocumentFragment => ("fragment".to_owned(), String::new()),
        DeltaNodeKind::DocumentType {
            name,
            public_id,
            system_id,
        } => (
            format!("doctype:{name}"),
            format!("{public_id}\0{system_id}"),
        ),
        DeltaNodeKind::ShadowRoot => ("shadow".to_owned(), String::new()),
    };
    MirrorNode {
        kind: kind_tag,
        data,
        attrs: BTreeMap::new(),
        children: Vec::new(),
        shadow: None,
    }
}

fn doc_children(doc: &Document, parent: NodeSlot) -> Result<Vec<NodeSlot>, DomError> {
    let mut out = Vec::new();
    let mut cursor = doc.first_child(parent)?;
    while let Some(node) = cursor {
        out.push(node);
        cursor = doc.next_sibling(node)?;
    }
    Ok(out)
}

fn fresh_snapshot(doc: &Document, node: NodeSlot) -> Result<String, DomError> {
    let nt = doc.node_type(node)?;
    let kind = match nt {
        9 => "document".to_owned(),
        1 => {
            let ns = doc
                .element_namespace_uri(node)?
                .map(|uri| match uri {
                    "http://www.w3.org/1999/xhtml" => "Html".to_owned(),
                    "http://www.w3.org/2000/svg" => "Svg".to_owned(),
                    "http://www.w3.org/1998/Math/MathML" => "MathMl".to_owned(),
                    other => other.to_owned(),
                })
                .unwrap_or_default();
            let pfx = doc.element_prefix(node)?.unwrap_or("");
            let local = doc.element_local_name(node)?;
            format!("el:{ns}:{pfx}:{local}")
        }
        3 => "text".to_owned(),
        4 => "cdata".to_owned(),
        8 => "comment".to_owned(),
        7 => format!("pi:{}", doc.processing_instruction_target(node)?),
        10 => format!("doctype:{}", doc.node_name(node)?),
        11 => "shadow".to_owned(),
        other => format!("node{other}"),
    };
    let mut out = format!("{kind}({node:?}");
    let data = match nt {
        3 | 4 | 7 | 8 => doc.character_data(node)?.to_owned(),
        10 => format!(
            "{}\0{}",
            doc.doctype_public_id(node)?,
            doc.doctype_system_id(node)?
        ),
        _ => String::new(),
    };
    if !data.is_empty() {
        let _ = write!(out, ", data={data:?}");
    }
    if nt == 1 {
        let mut attrs = BTreeMap::new();
        for attr in doc.attribute_pairs_ns(node)? {
            attrs.insert((attr.namespace, attr.local_name), attr.value);
        }
        if !attrs.is_empty() {
            let _ = write!(out, ", attrs={attrs:?}");
        }
    }
    if nt == 1
        && let Some(sr) = doc.shadow_root(node)?
    {
        let _ = write!(out, ", shadow=Open[{}]", fresh_snapshot(doc, sr)?);
    }
    let children = doc_children(doc, node)?;
    if !children.is_empty() {
        out.push_str(", children=[");
        for (i, c) in children.into_iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(&fresh_snapshot(doc, c)?);
        }
        out.push(']');
    }
    out.push(')');
    Ok(out)
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn pick(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % (n as u64)).unwrap_or(0)
    }
}

#[test]
fn deltas_capture_old_values_and_shadow_replay_matches_fresh_walk() -> Result<(), DomError> {
    let mut doc = Document::new()?;
    doc.set_delta_recording(true);
    let root = doc.root();
    let mut shadow = ShadowTree::from_root(root);

    let html = doc.create_element("html")?;
    doc.append_child(root, html)?;
    let body = doc.create_element("body")?;
    doc.append_child(html, body)?;
    let div = doc.create_element("div")?;
    doc.append_child(body, div)?;
    doc.set_attribute(div, "class", "a")?;
    doc.set_attribute(div, "class", "b")?;
    doc.remove_attribute(div, "class")?;
    let txt = doc.create_text("hello")?;
    doc.append_child(div, txt)?;
    doc.replace_data(txt, 0, 5, "world")?;
    doc.set_hovered_element(Some(div));
    doc.set_hovered_element(None);

    let deltas = doc.take_deltas();
    assert!(
        deltas.iter().any(|d| matches!(
            d,
            DomDelta::AttributeChanged {
                element,
                namespace: None,
                local_name,
                old_value: Some(old),
                new_value: Some(new),
            } if *element == div && local_name == "class" && old == "a" && new == "b"
        )),
        "expected class replace delta with old value: {deltas:?}"
    );
    assert!(
        deltas.iter().any(|d| matches!(
            d,
            DomDelta::CharacterDataChanged {
                node,
                old_value,
                new_value,
            } if *node == txt && old_value == "hello" && new_value == "world"
        )),
        "expected characterData delta with old value: {deltas:?}"
    );
    assert!(
        deltas.iter().any(|d| matches!(
            d,
            DomDelta::HoverChanged {
                old_element: Some(old),
                new_element: None,
            } if *old == div
        )),
        "expected hover delta with old value: {deltas:?}"
    );

    for d in &deltas {
        shadow.apply(d);
    }
    assert_eq!(shadow.snapshot_node(root), fresh_snapshot(&doc, root)?);
    assert_eq!(shadow.hovered, doc.hovered_element());
    Ok(())
}

const FUZZ_TAGS: [&str; 7] = ["div", "span", "p", "section", "slot", "article", "button"];
const FUZZ_ATTRS: [&str; 6] = ["class", "id", "data-k", "title", "href", "style"];
const FUZZ_VALUES: [&str; 6] = ["", "a", "b c", "v1", "v2", "https://example.test/"];

struct FuzzState {
    elements: Vec<NodeSlot>,
    texts: Vec<NodeSlot>,
    all_nodes: Vec<NodeSlot>,
    slots: Vec<NodeSlot>,
}

impl FuzzState {
    fn new(initial: Vec<NodeSlot>) -> Self {
        Self {
            elements: initial.clone(),
            texts: Vec::new(),
            all_nodes: initial,
            slots: Vec::new(),
        }
    }

    fn insert_child(
        doc: &mut Document,
        rng: &mut Rng,
        parent: NodeSlot,
        child: NodeSlot,
    ) -> Result<(), DomError> {
        let kids = doc_children(doc, parent)?;
        if kids.is_empty() || rng.pick(2) == 0 {
            let _ = doc.append_child(parent, child);
        } else {
            let before = kids[rng.pick(kids.len())];
            let _ = doc.insert_before(parent, child, before);
        }
        Ok(())
    }

    fn mutate_structure(
        &mut self,
        doc: &mut Document,
        rng: &mut Rng,
        op: usize,
        step: usize,
    ) -> Result<(), DomError> {
        match op {
            0 => {
                let tag = FUZZ_TAGS[rng.pick(FUZZ_TAGS.len())];
                let el = doc.create_element(tag)?;
                let parent = self.elements[rng.pick(self.elements.len())];
                Self::insert_child(doc, rng, parent, el)?;
                if tag == "slot" {
                    self.slots.push(el);
                }
                self.elements.push(el);
                self.all_nodes.push(el);
            }
            1 => {
                let el = doc.create_element_ns(Namespace::Svg, "rect")?;
                let parent = self.elements[rng.pick(self.elements.len())];
                let _ = doc.append_child(parent, el);
                self.elements.push(el);
                self.all_nodes.push(el);
            }
            2 => {
                let t = doc.create_text(&format!("t{step}"))?;
                let parent = self.elements[rng.pick(self.elements.len())];
                let _ = doc.append_child(parent, t);
                self.texts.push(t);
                self.all_nodes.push(t);
            }
            _ => {
                let c = doc.create_comment(&format!("c{step}"))?;
                let parent = self.elements[rng.pick(self.elements.len())];
                let _ = doc.append_child(parent, c);
                self.texts.push(c);
                self.all_nodes.push(c);
            }
        }
        Ok(())
    }

    fn step(&mut self, doc: &mut Document, rng: &mut Rng, step: usize) -> Result<(), DomError> {
        match rng.pick(12) {
            op @ 0..=3 => self.mutate_structure(doc, rng, op, step)?,
            4 => {
                let el = self.elements[rng.pick(self.elements.len())];
                let name = FUZZ_ATTRS[rng.pick(FUZZ_ATTRS.len())];
                let val = FUZZ_VALUES[rng.pick(FUZZ_VALUES.len())];
                let _ = doc.set_attribute(el, name, val);
            }
            5 => {
                let el = self.elements[rng.pick(self.elements.len())];
                let name = FUZZ_ATTRS[rng.pick(FUZZ_ATTRS.len())];
                let _ = doc.remove_attribute(el, name);
            }
            6 => {
                let el = self.elements[rng.pick(self.elements.len())];
                let _ = doc.set_attribute_ns(
                    el,
                    Some("urn:x"),
                    "p:foo",
                    FUZZ_VALUES[rng.pick(FUZZ_VALUES.len())],
                );
            }
            7 if !self.texts.is_empty() => {
                let t = self.texts[rng.pick(self.texts.len())];
                let len = doc.node_length(t).unwrap_or(0);
                let _ = doc.replace_data(t, 0, len, FUZZ_VALUES[rng.pick(FUZZ_VALUES.len())]);
            }
            8 if self.all_nodes.len() > 2 => {
                let node = self.all_nodes[2 + rng.pick(self.all_nodes.len() - 2)];
                if rng.pick(2) == 0 {
                    if let Ok(Some(parent)) = doc.parent(node) {
                        let _ = doc.remove_child(parent, node);
                    }
                } else {
                    let parent = self.elements[rng.pick(self.elements.len())];
                    Self::insert_child(doc, rng, parent, node)?;
                }
            }
            9 if !self.elements.is_empty() => {
                let host = self.elements[rng.pick(self.elements.len())];
                if let Ok(sr) = doc.attach_shadow(
                    host,
                    ShadowOptions {
                        mode: ShadowRootMode::Open,
                        delegates_focus: false,
                        clonable: false,
                        serializable: false,
                        slot_assignment: SlotAssignmentMode::Manual,
                    },
                ) {
                    let child = doc.create_element("span")?;
                    let _ = doc.append_child(sr, child);
                    self.elements.push(child);
                    self.all_nodes.push(child);
                }
            }
            10 if !self.slots.is_empty() && !self.all_nodes.is_empty() => {
                let slot = self.slots[rng.pick(self.slots.len())];
                let cand = self.all_nodes[rng.pick(self.all_nodes.len())];
                let _ = doc.assign_slot(slot, &[cand]);
            }
            _ => {
                let target = if rng.pick(2) == 0 {
                    Some(self.elements[rng.pick(self.elements.len())])
                } else {
                    None
                };
                doc.set_hovered_element(target);
            }
        }
        Ok(())
    }
}

#[test]
fn randomized_mutations_replay_identically_to_fresh_walk() -> Result<(), DomError> {
    let mut doc = Document::new()?;
    doc.set_delta_recording(true);
    let root = doc.root();
    let mut shadow = ShadowTree::from_root(root);

    let html = doc.create_element("html")?;
    doc.append_child(root, html)?;
    let body = doc.create_element("body")?;
    doc.append_child(html, body)?;
    let mut state = FuzzState::new(vec![html, body]);
    for d in doc.take_deltas() {
        shadow.apply(&d);
    }

    let mut rng = Rng(0xD005_F022_CAFE_BEEF);
    for step in 0..2500 {
        state.step(&mut doc, &mut rng, step)?;
        for d in &doc.take_deltas() {
            shadow.apply(d);
        }
        if step % 100 == 99 {
            assert_eq!(
                shadow.snapshot_node(root),
                fresh_snapshot(&doc, root)?,
                "shadow tree diverged at step {step}"
            );
            assert_eq!(
                shadow.hovered,
                doc.hovered_element(),
                "hover diverged at step {step}"
            );
        }
    }

    assert_eq!(shadow.snapshot_node(root), fresh_snapshot(&doc, root)?);
    assert_eq!(shadow.hovered, doc.hovered_element());
    Ok(())
}
