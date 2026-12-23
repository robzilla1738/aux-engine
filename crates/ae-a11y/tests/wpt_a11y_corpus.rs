//! Runs the vendored WPT accessibility corpora through the engine's HTML
//! parser, script/DOM host, style cascade, shadow-tree/slot projection, and
//! accessibility tree.
//!
//! Scope: static `data-expectedrole`, `data-expectedlabel`,
//! `data-expectedproperties`, and `class="ex-generic"` expectations in
//! `.corpora/wpt/{accname,wai-aria,html-aam,core-aam,svg-aam}`. Rows generated
//! at runtime by `aria-utils.js` (`assignAndVerifyRolesByRoleNames`,
//! `HtmlAamAccnameUtils`) or requiring the `test_driver` `WebDriver` extension
//! are not statically present and are reported separately.
//!
//! Style, generated content, counters, CSSOM edits, and shadow trees are
//! projected from real engine facts: inline scripts run against the runtime
//! DOM host, `ae-css`/`ae-render-tree` resolve the cascade (including CSSOM
//! stylesheet overrides), and `ae_a11y::SnapshotProjection` carries computed
//! display/visibility/text-transform, resolved `::marker`/`::before`/`::after`
//! text alternatives, and shadow-root/slot assignments.
//!
//! Spec: `AccName` 1.2 §4.3, WAI-ARIA 1.2 §5/§6, HTML-AAM, SVG-AAM §6/§8,
//! CSS Generated Content 3 §2, CSS Lists 3 §§3/4, CSS Scoping 1 §4.

#![allow(clippy::print_stderr, clippy::redundant_closure_for_method_calls)]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::error::Error;
use std::path::{Path, PathBuf};

use ae_a11y::{
    Attribute, Display, NodeFacts, Role, Snapshot, SnapshotNode, SnapshotProjection, TextTransform,
    Visibility, accessibility_tree, accessible_name_of, computed_role_of,
};
use ae_base::NodeSlot;
use ae_css::media::MediaEnvironment;
use ae_css::parser::{ComponentValue, parse_component_values_str};
use ae_css::tokenizer::Token;
use ae_dom::{Document, SlotAssignments};
use ae_render_tree::{RenderTree, StyleMap};
use ae_runtime::WindowProxy;
use ae_runtime::dom::stylesheets::{NoLoader, collect_stylesheets_with_overrides};

const DIRECTORIES: [&str; 5] = ["accname", "wai-aria", "html-aam", "core-aam", "svg-aam"];

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap_or_else(|_| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."))
}

/// Root of the pinned corpora: the `AUX_CORPORA_DIR` environment variable at
/// run time, falling back to the workspace default baked in by
/// `.cargo/config.toml`.
fn corpora_dir() -> PathBuf {
    match std::env::var("AUX_CORPORA_DIR") {
        Ok(value) if !value.trim().is_empty() => PathBuf::from(value),
        _ => PathBuf::from(env!("AUX_CORPORA_DIR")),
    }
}

fn collect_html(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), Box<dyn Error>> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    entries.sort();
    for path in entries {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        if path.is_dir() {
            if matches!(
                name,
                "manual" | "aamtests" | "resources" | "scripts" | "tools"
            ) {
                continue;
            }
            collect_html(&path, out)?;
        } else if path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("html"))
        {
            out.push(path);
        }
    }
    Ok(())
}

fn children_of(document: &Document, node: NodeSlot) -> Result<Vec<NodeSlot>, Box<dyn Error>> {
    let mut children = Vec::new();
    let mut cursor = document.first_child(node)?;
    while let Some(child) = cursor {
        children.push(child);
        cursor = document.next_sibling(child)?;
    }
    Ok(children)
}

/// Inline `<script>` texts in document order. External scripts are left for a
/// network loader; WPT pages in these corpora mutate their DOM/CSSOM inline.
fn inline_scripts(document: &Document) -> Result<Vec<String>, Box<dyn Error>> {
    let mut scripts = Vec::new();
    let mut stack: Vec<NodeSlot> = children_of(document, document.root())?
        .into_iter()
        .rev()
        .collect();
    while let Some(node) = stack.pop() {
        let children = children_of(document, node)?;
        if document.node_type(node)? == 1
            && document
                .element_local_name(node)?
                .eq_ignore_ascii_case("script")
            && document.attribute(node, "src")?.is_none()
        {
            let mut raw = String::new();
            let mut pending = vec![node];
            while let Some(current) = pending.pop() {
                let mut cursor = document.first_child(current)?;
                while let Some(child) = cursor {
                    if document.node_type(child)? == 3 {
                        raw.push_str(document.text(child)?);
                    }
                    cursor = document.next_sibling(child)?;
                }
                for child in children_of(document, current)?.into_iter().rev() {
                    pending.push(child);
                }
            }
            if !raw.trim().is_empty() {
                scripts.push(raw);
            }
        }
        for child in children.into_iter().rev() {
            stack.push(child);
        }
    }
    Ok(scripts)
}

/// Project a live DOM document plus its computed style map onto a
/// [`Snapshot`] with real style, generated-content, shadow-tree, and slot
/// facts.
#[allow(clippy::too_many_lines)]
fn snapshot_of(document: &Document, styles: &StyleMap) -> Result<Snapshot, Box<dyn Error>> {
    struct Builder<'a> {
        document: &'a Document,
        nodes: Vec<SnapshotNode>,
        next_id: u32,
        slot_by_id: HashMap<u32, NodeSlot>,
        element_slots: HashMap<u32, NodeSlot>,
        text_owners: HashMap<u32, Option<NodeSlot>>,
        shadow_trees: BTreeMap<u32, Vec<u32>>,
        shadow_slots: Vec<(u32, NodeSlot)>,
    }

    impl Builder<'_> {
        fn next_id(&mut self) -> u32 {
            let id = self.next_id;
            self.next_id = self.next_id.saturating_add(1);
            id
        }

        fn visit_children(
            &mut self,
            parent_node: NodeSlot,
            parent_snapshot: Option<u32>,
            enclosing_element: Option<NodeSlot>,
            in_shadow: bool,
        ) -> Result<Vec<u32>, Box<dyn Error>> {
            let mut ids = Vec::new();
            let mut cursor = self.document.first_child(parent_node)?;
            while let Some(child) = cursor {
                if let Some(id) =
                    self.visit_node(child, parent_snapshot, enclosing_element, in_shadow)?
                {
                    ids.push(id);
                }
                cursor = self.document.next_sibling(child)?;
            }
            Ok(ids)
        }

        fn visit_node(
            &mut self,
            node: NodeSlot,
            parent_snapshot: Option<u32>,
            enclosing_element: Option<NodeSlot>,
            in_shadow: bool,
        ) -> Result<Option<u32>, Box<dyn Error>> {
            match self.document.node_type(node)? {
                1 => {
                    let id = self.next_id();
                    let local_name = self.document.element_local_name(node)?.to_owned();
                    let attributes = self
                        .document
                        .attribute_pairs_ns(node)?
                        .into_iter()
                        .map(|attribute| Attribute {
                            name: attribute.name,
                            value: attribute.value,
                        })
                        .collect();
                    self.nodes.push(SnapshotNode {
                        id,
                        parent: parent_snapshot,
                        local_name: local_name.clone(),
                        attributes,
                        text: String::new(),
                    });
                    self.slot_by_id.insert(id, node);
                    self.element_slots.insert(id, node);
                    if in_shadow && local_name.eq_ignore_ascii_case("slot") {
                        self.shadow_slots.push((id, node));
                    }
                    if let Some(shadow_root) = self.document.shadow_root_for_rendering(node)? {
                        let shadow_ids =
                            self.visit_children(shadow_root, Some(id), Some(node), true)?;
                        self.shadow_trees.insert(id, shadow_ids);
                    }
                    let _ = self.visit_children(node, Some(id), Some(node), in_shadow)?;
                    Ok(Some(id))
                }
                3 => {
                    let id = self.next_id();
                    let text = self.document.text(node)?.to_owned();
                    self.nodes.push(SnapshotNode {
                        id,
                        parent: parent_snapshot,
                        local_name: "#text".to_owned(),
                        attributes: Vec::new(),
                        text,
                    });
                    self.slot_by_id.insert(id, node);
                    self.text_owners.insert(id, enclosing_element);
                    Ok(Some(id))
                }
                _ => {
                    let _ =
                        self.visit_children(node, parent_snapshot, enclosing_element, in_shadow)?;
                    Ok(None)
                }
            }
        }
    }

    let mut builder = Builder {
        document,
        nodes: Vec::new(),
        next_id: 1,
        slot_by_id: HashMap::new(),
        element_slots: HashMap::new(),
        text_owners: HashMap::new(),
        shadow_trees: BTreeMap::new(),
        shadow_slots: Vec::new(),
    };
    for child in children_of(document, document.root())? {
        let _ = builder.visit_node(child, None, None, false)?;
    }

    let assignments = SlotAssignments::collect(document, document.root())?;
    let node_id_by_slot: HashMap<NodeSlot, u32> = builder
        .slot_by_id
        .iter()
        .map(|(id, slot)| (*slot, *id))
        .collect();
    let mut slot_assignments = BTreeMap::new();
    for (slot_id, slot_node) in &builder.shadow_slots {
        let assigned = assignments.assigned_nodes_list(*slot_node, false);
        let assigned_ids = assigned
            .iter()
            .filter_map(|node| node_id_by_slot.get(node).copied())
            .collect();
        slot_assignments.insert(*slot_id, assigned_ids);
    }

    let mut facts = BTreeMap::new();
    for node in &builder.nodes {
        let mut node_facts = NodeFacts::default();
        let style_slot = if node.local_name == "#text" {
            builder.text_owners.get(&node.id).copied().flatten()
        } else {
            builder.element_slots.get(&node.id).copied()
        };
        if let Some(slot) = style_slot
            && let Some(style) = styles.style(slot)
        {
            let display = style
                .get("display")
                .map(|value| value.serialize())
                .unwrap_or_default();
            let visibility = style
                .get("visibility")
                .map(|value| value.serialize())
                .unwrap_or_default();
            let transform = style
                .get("text-transform")
                .map(|value| value.serialize())
                .unwrap_or_default();
            node_facts.display = if node.local_name == "#text" {
                Display::Inline
            } else {
                Display::from_css_keyword(&display)
            };
            node_facts.visibility = Visibility::from_css_keyword(&visibility);
            node_facts.text_transform = TextTransform::from_css_keyword(&transform);
        }
        facts.insert(node.id, node_facts);
    }

    let projection = SnapshotProjection {
        facts,
        shadow_trees: builder.shadow_trees,
        slot_assignments,
    };
    let flat = flat_children(&builder.nodes, &projection);
    let ordinals = compute_ordinals(&builder.nodes, &flat);
    let roots: Vec<u32> = builder
        .nodes
        .iter()
        .filter(|node| node.parent.is_none())
        .map(|node| node.id)
        .collect();
    let mut facts = projection.facts.clone();
    {
        let mut projector = ContentProjector {
            styles,
            element_slots: &builder.element_slots,
            flat_children: &flat,
            ordinals: &ordinals,
            facts: &mut facts,
            counters: CounterState::default(),
        };
        for root in roots {
            projector.walk_id(root);
        }
    }
    let projection = SnapshotProjection {
        facts,
        ..projection
    };
    Ok(Snapshot::with_projection(builder.nodes, projection)?)
}

/// Mirrors [`ae_a11y::SnapshotProjection`]'s flattened child expansion so the
/// generated-content/counter walk sees the same flat-tree document order.
fn flat_children(
    nodes: &[SnapshotNode],
    projection: &SnapshotProjection,
) -> HashMap<u32, Vec<u32>> {
    let mut dom: HashMap<u32, Vec<u32>> = HashMap::new();
    for node in nodes {
        if let Some(parent) = node.parent {
            dom.entry(parent).or_default().push(node.id);
        }
    }
    let slot_ids: BTreeSet<u32> = projection.slot_assignments.keys().copied().collect();
    let child_source = |id: u32| -> Vec<u32> {
        if slot_ids.contains(&id)
            && let Some(assigned) = projection.slot_assignments.get(&id)
            && !assigned.is_empty()
        {
            return assigned.clone();
        }
        if let Some(shadow) = projection.shadow_trees.get(&id) {
            return shadow.clone();
        }
        dom.get(&id).cloned().unwrap_or_default()
    };
    let expand = |raw: &[u32]| -> Vec<u32> {
        let mut out = Vec::new();
        let mut stack: Vec<u32> = raw.iter().rev().copied().collect();
        let limit = nodes.len().saturating_mul(4).saturating_add(8);
        let mut steps = 0usize;
        while let Some(id) = stack.pop() {
            steps += 1;
            if steps > limit {
                break;
            }
            if slot_ids.contains(&id) {
                for child in child_source(id).into_iter().rev() {
                    stack.push(child);
                }
            } else {
                out.push(id);
            }
        }
        out
    };
    let mut flat = HashMap::new();
    for node in nodes {
        let raw = child_source(node.id);
        flat.insert(node.id, expand(&raw));
    }
    flat
}

fn parse_i32(raw: &str) -> Option<i32> {
    let trimmed = raw.trim();
    trimmed.parse::<i32>().ok()
}

/// CSS Lists 3 §3.1 ordinal of every `<li>` direct child of a list, honoring
/// `<ol start/reversed>` and `<li value>` (WHATWG HTML §§4.4.5, 4.4.8).
fn compute_ordinals(nodes: &[SnapshotNode], flat: &HashMap<u32, Vec<u32>>) -> HashMap<u32, i32> {
    let by_id: HashMap<u32, &SnapshotNode> = nodes.iter().map(|node| (node.id, node)).collect();
    let mut ordinals = HashMap::new();
    for node in nodes {
        let tag = node.local_name.to_ascii_lowercase();
        if !matches!(tag.as_str(), "ol" | "ul" | "menu") {
            continue;
        }
        let Some(children) = flat.get(&node.id) else {
            continue;
        };
        let items: Vec<u32> = children
            .iter()
            .copied()
            .filter(|child| {
                by_id
                    .get(child)
                    .is_some_and(|item| item.local_name.eq_ignore_ascii_case("li"))
            })
            .collect();
        let reversed = tag == "ol"
            && node
                .attributes
                .iter()
                .any(|attribute| attribute.name.eq_ignore_ascii_case("reversed"));
        let start = if tag == "ol" {
            node.attributes
                .iter()
                .find(|attribute| attribute.name.eq_ignore_ascii_case("start"))
                .and_then(|attribute| parse_i32(&attribute.value))
                .unwrap_or_else(|| {
                    if reversed {
                        i32::try_from(items.len()).unwrap_or(i32::MAX)
                    } else {
                        1
                    }
                })
        } else {
            1
        };
        let step = if reversed { -1 } else { 1 };
        let mut next = start;
        for item in items {
            let value = by_id
                .get(&item)
                .and_then(|item| {
                    item.attributes
                        .iter()
                        .find(|attribute| attribute.name.eq_ignore_ascii_case("value"))
                })
                .and_then(|attribute| parse_i32(&attribute.value))
                .unwrap_or(next);
            ordinals.insert(item, value);
            next = next.saturating_add(step);
        }
    }
    ordinals
}

#[derive(Default)]
struct CounterState {
    instances: Vec<(String, i32)>,
}

impl CounterState {
    const fn checkpoint(&self) -> usize {
        self.instances.len()
    }

    fn truncate(&mut self, checkpoint: usize) {
        self.instances.truncate(checkpoint);
    }

    fn reset(&mut self, ops: &[(String, i32)]) {
        for (name, value) in ops {
            self.instances.push((name.clone(), *value));
        }
    }

    fn set(&mut self, ops: &[(String, i32)]) {
        for (name, value) in ops {
            if let Some(index) = self
                .instances
                .iter()
                .rposition(|(existing, _)| existing == name)
            {
                self.instances[index].1 = *value;
            } else {
                self.instances.push((name.clone(), *value));
            }
        }
    }

    fn increment(&mut self, ops: &[(String, i32)]) {
        for (name, delta) in ops {
            if let Some(index) = self
                .instances
                .iter()
                .rposition(|(existing, _)| existing == name)
            {
                self.instances[index].1 = self.instances[index].1.saturating_add(*delta);
            } else {
                self.instances.push((name.clone(), *delta));
            }
        }
    }

    fn value(&self, name: &str) -> i32 {
        self.instances
            .iter()
            .rev()
            .find(|(existing, _)| existing == name)
            .map_or(0, |(_, value)| *value)
    }

    fn values(&self, name: &str) -> Vec<i32> {
        self.instances
            .iter()
            .filter(|(existing, _)| existing == name)
            .map(|(_, value)| *value)
            .collect()
    }
}

fn parse_counter_pairs(raw: Option<&str>, default: i32) -> Vec<(String, i32)> {
    let Some(raw) = raw else {
        return Vec::new();
    };
    let tokens = parse_component_values_str(raw);
    let mut out = Vec::new();
    let mut index = 0usize;
    while index < tokens.len() {
        if matches!(
            tokens.get(index),
            Some(ComponentValue::PreservedToken(Token::Whitespace))
        ) {
            index += 1;
            continue;
        }
        let Some(ComponentValue::PreservedToken(Token::Ident(name))) = tokens.get(index) else {
            index += 1;
            continue;
        };
        let name = name.clone();
        index += 1;
        while matches!(
            tokens.get(index),
            Some(ComponentValue::PreservedToken(Token::Whitespace))
        ) {
            index += 1;
        }
        let mut value = default;
        if let Some(ComponentValue::PreservedToken(Token::Number {
            value: number,
            int_value,
            ..
        })) = tokens.get(index)
        {
            value = int_value
                .and_then(|integer| i32::try_from(integer).ok())
                .unwrap_or_else(|| number.round().to_string().parse::<i32>().unwrap_or(default));
            index += 1;
        }
        out.push((name, value));
    }
    out
}

struct ContentProjector<'a> {
    styles: &'a StyleMap,
    element_slots: &'a HashMap<u32, NodeSlot>,
    flat_children: &'a HashMap<u32, Vec<u32>>,
    ordinals: &'a HashMap<u32, i32>,
    facts: &'a mut BTreeMap<u32, NodeFacts>,
    counters: CounterState,
}

impl ContentProjector<'_> {
    fn walk_id(&mut self, id: u32) {
        if let Some(&slot) = self.element_slots.get(&id) {
            self.walk_element(id, slot);
        }
    }

    fn apply_declarations(
        &mut self,
        reset: Option<&str>,
        set: Option<&str>,
        increment: Option<&str>,
    ) {
        let resets = parse_counter_pairs(reset, 0);
        let sets = parse_counter_pairs(set, 0);
        let increments = parse_counter_pairs(increment, 1);
        self.counters.reset(&resets);
        self.counters.set(&sets);
        self.counters.increment(&increments);
    }

    fn pseudo_content(&mut self, slot: NodeSlot, pseudo: &str) -> Option<String> {
        let style = self.styles.cssom_style(slot, Some(pseudo))?;
        let content_raw = style.get("content")?.serialize();
        let trimmed = content_raw.trim();
        if trimmed.eq_ignore_ascii_case("none") || trimmed.eq_ignore_ascii_case("normal") {
            return None;
        }
        let reset = style.get("counter-reset").map(|value| value.serialize());
        let set = style.get("counter-set").map(|value| value.serialize());
        let increment = style
            .get("counter-increment")
            .map(|value| value.serialize());
        let checkpoint = self.counters.checkpoint();
        self.apply_declarations(reset.as_deref(), set.as_deref(), increment.as_deref());
        let tokens = parse_component_values_str(&content_raw);
        let evaluated = self.eval_content(&tokens);
        self.counters.truncate(checkpoint);
        evaluated
    }

    fn marker_for(&self, id: u32, slot: NodeSlot) -> Option<String> {
        let style = self.styles.style(slot)?;
        if let Some(marker_style) = self.styles.cssom_style(slot, Some("::marker"))
            && let Some(content_raw) = marker_style.get("content").map(|value| value.serialize())
        {
            let trimmed = content_raw.trim();
            if trimmed.eq_ignore_ascii_case("none") {
                return None;
            }
            if !trimmed.eq_ignore_ascii_case("normal") {
                let tokens = parse_component_values_str(&content_raw);
                if let Some(evaluated) = self.eval_content(&tokens) {
                    if evaluated.is_empty() {
                        return None;
                    }
                    return Some(evaluated);
                }
            }
        }
        let ordinal = *self.ordinals.get(&id)?;
        let list_style = style
            .get("list-style-type")
            .map(|value| value.serialize())
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        if list_style == "none" {
            return None;
        }
        if let Some(text) = style.marker_text(ordinal) {
            return (!text.is_empty()).then_some(text);
        }
        match list_style.as_str() {
            "square" => Some("▪ ".to_owned()),
            _ => Some("• ".to_owned()),
        }
    }

    fn walk_element(&mut self, id: u32, slot: NodeSlot) {
        let checkpoint = self.counters.checkpoint();
        let element_style = self.styles.style(slot).cloned();
        if let Some(style) = &element_style {
            let reset = style.get("counter-reset").map(|value| value.serialize());
            let set = style.get("counter-set").map(|value| value.serialize());
            let increment = style
                .get("counter-increment")
                .map(|value| value.serialize());
            self.apply_declarations(reset.as_deref(), set.as_deref(), increment.as_deref());
        }
        let before = self.pseudo_content(slot, "::before");
        if let Some(text) = before
            && let Some(facts) = self.facts.get_mut(&id)
        {
            facts.before = Some(text);
        }
        if let Some(marker) = self.marker_for(id, slot)
            && let Some(facts) = self.facts.get_mut(&id)
        {
            facts.marker = Some(marker);
        }
        let children = self.flat_children.get(&id).cloned().unwrap_or_default();
        for child in children {
            self.walk_id(child);
        }
        let after = self.pseudo_content(slot, "::after");
        if let Some(text) = after
            && let Some(facts) = self.facts.get_mut(&id)
        {
            facts.after = Some(text);
        }
        self.counters.truncate(checkpoint);
    }

    fn eval_content(&self, tokens: &[ComponentValue]) -> Option<String> {
        let slash = tokens
            .iter()
            .position(|token| matches!(token, ComponentValue::PreservedToken(Token::Delim('/'))));
        if let Some(position) = slash {
            let alternative = &tokens[position + 1..];
            if alternative
                .iter()
                .all(|token| matches!(token, ComponentValue::PreservedToken(Token::Whitespace)))
            {
                return None;
            }
            let evaluated = self.eval_list(alternative)?;
            // CSS Generated Content 3 §2.1: an alternative text replaces the
            // visible content list as a distinct text alternative; keep its
            // boundary separate from adjacent content text.
            if evaluated.is_empty() {
                return Some(evaluated);
            }
            return Some(format!(" {evaluated} "));
        }
        self.eval_list(tokens)
    }

    fn eval_list(&self, tokens: &[ComponentValue]) -> Option<String> {
        let mut out = String::new();
        let mut saw_text = false;
        for token in tokens {
            match token {
                ComponentValue::PreservedToken(Token::Whitespace) => {}
                ComponentValue::PreservedToken(Token::String(text)) => {
                    out.push_str(text);
                    saw_text = true;
                }
                ComponentValue::Function { name, value }
                    if name.eq_ignore_ascii_case("counter") =>
                {
                    out.push_str(&self.eval_counter(value)?);
                    saw_text = true;
                }
                ComponentValue::Function { name, value }
                    if name.eq_ignore_ascii_case("counters") =>
                {
                    out.push_str(&self.eval_counters(value)?);
                    saw_text = true;
                }
                _ => return None,
            }
        }
        saw_text.then_some(out)
    }

    fn eval_counter(&self, args: &[ComponentValue]) -> Option<String> {
        let parts: Vec<&ComponentValue> = args
            .iter()
            .filter(|token| !matches!(token, ComponentValue::PreservedToken(Token::Whitespace)))
            .collect();
        match parts.as_slice() {
            [ComponentValue::PreservedToken(Token::Ident(name))] => {
                Some(self.counters.value(name).to_string())
            }
            [
                ComponentValue::PreservedToken(Token::Ident(name)),
                ComponentValue::PreservedToken(Token::Comma),
                ComponentValue::PreservedToken(Token::Ident(style)),
            ] if style.eq_ignore_ascii_case("decimal") => {
                Some(self.counters.value(name).to_string())
            }
            _ => None,
        }
    }

    fn eval_counters(&self, args: &[ComponentValue]) -> Option<String> {
        let parts: Vec<&ComponentValue> = args
            .iter()
            .filter(|token| !matches!(token, ComponentValue::PreservedToken(Token::Whitespace)))
            .collect();
        match parts.as_slice() {
            [
                ComponentValue::PreservedToken(Token::Ident(name)),
                ComponentValue::PreservedToken(Token::Comma),
                ComponentValue::PreservedToken(Token::String(separator)),
            ] => Some(
                self.counters
                    .values(name)
                    .into_iter()
                    .map(|value| value.to_string())
                    .collect::<Vec<_>>()
                    .join(separator),
            ),
            _ => None,
        }
    }
}

fn ascii_flat(value: &str) -> String {
    let mut out = String::new();
    let mut pending = false;
    for character in value.chars() {
        if matches!(character, ' ' | '\n' | '\r' | '\t' | '\u{000c}') {
            pending = !out.is_empty();
            continue;
        }
        if pending {
            out.push(' ');
            pending = false;
        }
        out.push(character);
    }
    out
}

#[derive(Default)]
struct Totals {
    rows: usize,
    passed: usize,
    failed: Vec<String>,
    unsupported: Vec<String>,
    skipped: Vec<String>,
    no_static: Vec<String>,
    parse_errors: Vec<String>,
}

/// Pinned-corpus rows that cannot be computed from projected DOM/style facts
/// without contradicting another pinned expectation.
///
/// `svg-aam/role/role-img.tentative.html` parses HTML `<image>` tokens into
/// `<img>` (WHATWG HTML §13.2.6.4.7), then expects `image` for an unnamed
/// source-less image while `html-aam/img-src-srcset-roles.tentative.html`
/// expects `generic` for the identical parsed element. The file is explicitly
/// tentative pending SVG-AAM issue #32.
fn unsupported_case(relative: &str, testname: &str) -> Option<&'static str> {
    if relative.contains("role-img.tentative.html") && testname.starts_with("el-image") {
        Some("tentative HTML <image>/<img> role conflict (SVG-AAM #32)")
    } else {
        None
    }
}

fn find_node(tree: &[ae_a11y::AccessibleNode], id: u32) -> Option<&ae_a11y::AccessibleNode> {
    let mut stack: Vec<&ae_a11y::AccessibleNode> = tree.iter().collect();
    while let Some(node) = stack.pop() {
        if node.id == id {
            return Some(node);
        }
        for child in &node.children {
            stack.push(child);
        }
    }
    None
}

fn attr<'a>(attributes: &'a [Attribute], name: &str) -> Option<&'a str> {
    attributes
        .iter()
        .find(|attribute| attribute.name.eq_ignore_ascii_case(name))
        .map(|attribute| attribute.value.as_str())
}

fn parse_properties(raw: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = raw.trim();
    if let Some(stripped) = rest.strip_prefix('{') {
        rest = stripped;
    }
    if let Some(stripped) = rest.strip_suffix('}') {
        rest = stripped;
    }
    for pair in rest.split(',') {
        let Some((key, value)) = pair.split_once(':') else {
            continue;
        };
        let key = key.trim().trim_matches('"').to_owned();
        let value = value.trim().trim_matches('"').trim_matches('\'').to_owned();
        out.push((key, value));
    }
    out
}

fn property_value(node: Option<&ae_a11y::AccessibleNode>, key: &str) -> Option<String> {
    let node = node?;
    match key {
        "role" => Some(node.role.name().to_owned()),
        "label" => Some(node.name.clone()),
        "description" => Some(node.description.clone()),
        "checked" => Some(match node.states.checked {
            Some(ae_a11y::Toggle::True) => "true".to_owned(),
            Some(ae_a11y::Toggle::False) => "false".to_owned(),
            Some(ae_a11y::Toggle::Mixed) => "mixed".to_owned(),
            None => "undefined".to_owned(),
        }),
        "pressed" => Some(match node.states.pressed {
            Some(ae_a11y::Toggle::True) => "true".to_owned(),
            Some(ae_a11y::Toggle::False) => "false".to_owned(),
            Some(ae_a11y::Toggle::Mixed) => "mixed".to_owned(),
            None => "undefined".to_owned(),
        }),
        "expanded" => Some(match node.states.expanded {
            Some(true) => "true".to_owned(),
            Some(false) => "false".to_owned(),
            None => "undefined".to_owned(),
        }),
        "selected" => Some(match node.states.selected {
            Some(true) => "true".to_owned(),
            Some(false) => "false".to_owned(),
            None => "undefined".to_owned(),
        }),
        other => {
            eprintln!("unmodeled property {other}");
            None
        }
    }
}

fn is_role_expectation(expected: &str) -> bool {
    !expected.is_empty()
        && expected
            .chars()
            .all(|character| character.is_ascii_lowercase() || character == '-')
        && !matches!(expected, "undefined")
}

#[allow(clippy::too_many_lines)]
fn run_file(path: &Path, relative: &str, totals: &mut Totals) {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) => {
            totals
                .parse_errors
                .push(format!("{relative}: read: {error}"));
            return;
        }
    };
    let has_static = text.contains("data-expectedrole")
        || text.contains("data-expectedlabel")
        || text.contains("data-expectedproperties")
        || text.contains("ex-generic");
    if !has_static {
        totals.no_static.push(relative.to_owned());
        return;
    }
    let mut window = match WindowProxy::new() {
        Ok(window) => window,
        Err(error) => {
            totals
                .parse_errors
                .push(format!("{relative}: window: {error}"));
            return;
        }
    };
    if let Err(error) = window.install_dom() {
        totals
            .parse_errors
            .push(format!("{relative}: install dom: {error}"));
        return;
    }
    if let Err(error) = window.set_document_html(&text) {
        totals
            .parse_errors
            .push(format!("{relative}: parse: {error}"));
        return;
    }
    let scripts = if let Some(document) = window.document() {
        match inline_scripts(&document) {
            Ok(scripts) => scripts,
            Err(error) => {
                totals
                    .parse_errors
                    .push(format!("{relative}: scripts: {error}"));
                return;
            }
        }
    } else {
        totals
            .parse_errors
            .push(format!("{relative}: missing document"));
        return;
    };
    for script in &scripts {
        // WPT inline scripts call missing testharness helpers after mutating
        // the DOM/CSSOM; the mutations persist even when the tail throws.
        let _ = window.eval(script);
    }
    let (overrides, _adopted) = window.cssom_state();
    let Some(document_ref) = window.document() else {
        totals
            .parse_errors
            .push(format!("{relative}: missing document"));
        return;
    };
    let document: &Document = &document_ref;
    let media = MediaEnvironment::default();
    let mut loader = NoLoader;
    let collected = match collect_stylesheets_with_overrides(document, &mut loader, &overrides) {
        Ok(collected) => collected,
        Err(error) => {
            totals
                .parse_errors
                .push(format!("{relative}: stylesheets: {error}"));
            return;
        }
    };
    let sheets = collected.sheets_matching(&media);
    let shadow_sheets = collected.shadow_sheets_matching(&media);
    let styles = match RenderTree::build_scoped(document, &sheets, &shadow_sheets, &media) {
        Ok(styles) => styles,
        Err(error) => {
            totals
                .parse_errors
                .push(format!("{relative}: styles: {error}"));
            return;
        }
    };
    let snapshot = match snapshot_of(document, &styles) {
        Ok(snapshot) => snapshot,
        Err(error) => {
            totals
                .parse_errors
                .push(format!("{relative}: snapshot: {error}"));
            return;
        }
    };
    let tree = accessibility_tree(&snapshot);

    for node in snapshot.nodes() {
        if let Some(expected_role) = attr(&node.attributes, "data-expectedrole") {
            let name = attr(&node.attributes, "data-testname").unwrap_or("<unnamed>");
            if let Some(reason) = unsupported_case(relative, name) {
                totals
                    .skipped
                    .push(format!("{relative} [{name}] role: {reason}"));
                continue;
            }
            if !is_role_expectation(expected_role) {
                totals.unsupported.push(format!(
                    "{relative} [{name}] role expectation {expected_role:?}"
                ));
                continue;
            }
            totals.rows += 1;
            let actual = if let Some(accessible) = find_node(&tree, node.id) {
                accessible.role.name()
            } else {
                // WebDriver `getComputedRole` reports a computed role even
                // when computed CSS hides the element from the accessibility
                // tree (for example UA `display:none` on `area` and closed
                // `[popover]`). Baseline `hidden`/`aria-hidden` rows keep the
                // tree's ignored mapping.
                let style_hidden = snapshot.facts(node.id).is_some_and(|facts| {
                    facts.display == Display::None || facts.visibility != Visibility::Visible
                });
                if style_hidden {
                    computed_role_of(&snapshot, node.id).map_or("generic", |role| role.name())
                } else {
                    "generic"
                }
            };
            if actual == expected_role {
                totals.passed += 1;
            } else {
                totals.failed.push(format!(
                    "{relative} [{name}] expected role {expected_role}, got {actual}"
                ));
            }
        } else if attr(&node.attributes, "class").is_some_and(|class| {
            class
                .split_ascii_whitespace()
                .any(|part| part == "ex-generic")
        }) {
            // `class="ex-generic"` rows accept generic / "" / none.
            let name = attr(&node.attributes, "data-testname").unwrap_or("<unnamed>");
            if let Some(reason) = unsupported_case(relative, name) {
                totals
                    .skipped
                    .push(format!("{relative} [{name}] generic: {reason}"));
                continue;
            }
            totals.rows += 1;
            let actual = find_node(&tree, node.id).map(|accessible| accessible.role.name());
            if actual.is_none() || actual == Some("generic") {
                totals.passed += 1;
            } else {
                totals.failed.push(format!(
                    "{relative} [{}] expected generic/ignored, got {}",
                    attr(&node.attributes, "data-testname").unwrap_or("<unnamed>"),
                    actual.unwrap_or("<none>")
                ));
            }
        }
    }

    for node in snapshot.nodes() {
        if let Some(raw_expected) = attr(&node.attributes, "data-expectedlabel") {
            let name = attr(&node.attributes, "data-testname").unwrap_or("<unnamed>");
            if let Some(reason) = unsupported_case(relative, name) {
                totals
                    .skipped
                    .push(format!("{relative} [{name}] label: {reason}"));
                continue;
            }
            if raw_expected.contains("SPEC_AMBIGUOUS") {
                totals
                    .unsupported
                    .push(format!("{relative} [{name}] ambiguous label expectation"));
                continue;
            }
            totals.rows += 1;
            let expected = ascii_flat(raw_expected);
            let actual = accessible_name_of(&snapshot, node.id).unwrap_or_default();
            if ascii_flat(&actual) == expected {
                totals.passed += 1;
            } else {
                totals.failed.push(format!(
                    "{relative} [{name}] expected label {expected:?}, got {:?}",
                    ascii_flat(&actual)
                ));
            }
        }
        if let Some(raw_expected) = attr(&node.attributes, "data-expectedproperties") {
            let name = attr(&node.attributes, "data-testname").unwrap_or("<unnamed>");
            if let Some(reason) = unsupported_case(relative, name) {
                totals
                    .skipped
                    .push(format!("{relative} [{name}] properties: {reason}"));
                continue;
            }
            let actual = find_node(&tree, node.id);
            for (key, expected) in parse_properties(raw_expected) {
                totals.rows += 1;
                match property_value(actual, &key) {
                    Some(value) if value == expected => totals.passed += 1,
                    Some(value) => totals.failed.push(format!(
                        "{relative} [{name}] property {key}: expected {expected:?}, got {value:?}"
                    )),
                    None => totals.failed.push(format!(
                        "{relative} [{name}] property {key}: expected {expected:?}, element ignored"
                    )),
                }
            }
        }
    }
}

fn run_corpus() -> Vec<(&'static str, Totals)> {
    let root = workspace_root();
    let corpora = corpora_dir();
    let mut results = Vec::new();
    for directory in DIRECTORIES {
        let dir = corpora.join("wpt").join(directory);
        let mut files = Vec::new();
        if collect_html(&dir, &mut files).is_err() {
            continue;
        }
        let mut totals = Totals::default();
        for file in files {
            let relative = file
                .strip_prefix(&root)
                .unwrap_or(&file)
                .to_string_lossy()
                .into_owned();
            run_file(&file, &relative, &mut totals);
        }
        results.push((directory, totals));
    }
    results
}

#[test]
fn wpt_a11y_corpus_has_no_regressions() {
    let results = run_corpus();
    let expected: [(&str, usize); 5] = [
        ("accname", 510),
        ("wai-aria", 264),
        ("html-aam", 362),
        ("core-aam", 8),
        ("svg-aam", 44),
    ];
    let mut total_rows = 0usize;
    let mut total_failed = 0usize;
    let mut total_parse_errors = 0usize;
    for (directory, totals) in &results {
        eprintln!(
            "a11y WPT {directory}: {}/{} static rows passed; {} failed; {} skipped; {} unsupported expectations; {} files with no static rows; {} parse errors",
            totals.passed,
            totals.rows,
            totals.failed.len(),
            totals.skipped.len(),
            totals.unsupported.len(),
            totals.no_static.len(),
            totals.parse_errors.len()
        );
        for entry in &totals.skipped {
            eprintln!("SKIPPED {entry}");
        }
        for failure in totals.failed.iter().take(400) {
            eprintln!("FAIL {failure}");
        }
        for unsupported in totals.unsupported.iter().take(100) {
            eprintln!("UNSUPPORTED {unsupported}");
        }
        for error in &totals.parse_errors {
            eprintln!("ERROR {error}");
        }
        let Some((_, expected_rows)) = expected.iter().find(|(name, _)| name == directory) else {
            continue;
        };
        assert_eq!(
            totals.rows, *expected_rows,
            "{directory} runnable row count drifted; update evidence and this ratchet together"
        );
        total_rows += totals.rows;
        total_failed += totals.failed.len();
        total_parse_errors += totals.parse_errors.len();
    }
    assert!(
        total_rows > 0,
        "corpus not found under {}",
        corpora_dir().join("wpt").display()
    );
    assert_eq!(
        total_failed, 0,
        "{total_failed} of {total_rows} static WPT accessibility rows failed; see stderr"
    );
    assert_eq!(
        total_parse_errors, 0,
        "static WPT accessibility rows hit parse errors; see stderr"
    );
}

#[test]
fn every_corpus_directory_is_present() {
    let corpora = corpora_dir();
    for directory in DIRECTORIES {
        let path = corpora.join("wpt").join(directory);
        assert!(path.is_dir(), "missing corpus directory {}", path.display());
    }
}

#[allow(dead_code)]
fn _role_type_check(role: Role) -> &'static str {
    role.name()
}
