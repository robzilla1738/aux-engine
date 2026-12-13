//! CSS Shadow Parts exposure maps for one immutable view of a DOM tree.
//!
//! Spec: CSS Shadow Module Level 1 §5.2–§5.4 (`part`, `exportparts`, and
//! `::part()`). The map is rebuilt after mutation, matching the slot snapshot
//! model: selectors never observe a half-updated forwarding chain.

use std::collections::{BTreeMap, HashMap};

use ae_base::NodeSlot;

use crate::{Document, DomError};

/// One outward exposure of an element through a shadow host.
///
/// `depth` is the number of shadow boundaries between the element's own tree
/// and the tree containing `host`, plus that host's boundary. It is positive:
/// a direct part in a document-hosted shadow tree has depth 1, and a part
/// forwarded through one nested host into the document has depth 2.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartExposure {
    /// Originating shadow host for `::part()`.
    pub host: NodeSlot,
    /// Names by which this host exposes the element, deduplicated in first-seen order.
    pub names: Vec<String>,
    /// Outward encapsulation distance used by the cascade's context criterion.
    pub depth: usize,
    /// Host of the tree containing `host` (`None` for the document tree).
    ///
    /// Style resolution needs this scope to select the correct stylesheet
    /// resolver and selector boundary; it is not itself a part name.
    pub tree_host: Option<NodeSlot>,
}

/// Forwarded and direct part names, indexed for selector matching.
///
/// Pseudo-element forwarding (`exportparts="::before: label"`) is parsed as
/// unsupported rather than silently treated as an element part. The ordinary
/// element forwarding microsyntax is fully represented.
#[derive(Debug, Default)]
pub struct PartAssignments {
    exposures: HashMap<NodeSlot, Vec<PartExposure>>,
    unsupported_pseudo_forwarding: bool,
}

#[derive(Debug, Default)]
struct TreeRecord {
    depth: usize,
    nodes: Vec<NodeSlot>,
}

#[derive(Debug, Default)]
struct PartTreeSnapshot {
    trees: HashMap<Option<NodeSlot>, TreeRecord>,
    tree_order: Vec<Option<NodeSlot>>,
    element_tree: HashMap<NodeSlot, Option<NodeSlot>>,
}

impl PartTreeSnapshot {
    fn collect(document: &Document, scope: NodeSlot) -> Result<Self, DomError> {
        let root = document.shadow_including_root(scope)?;
        let mut snapshot = Self::default();
        document.visit_shadow_tree(root, |node, tree_host| {
            if !snapshot.trees.contains_key(&tree_host) {
                let depth = match tree_host {
                    None => 0,
                    Some(host) => {
                        let containing = snapshot
                            .element_tree
                            .get(&host)
                            .copied()
                            .ok_or(DomError::InvalidNode)?;
                        snapshot
                            .trees
                            .get(&containing)
                            .ok_or(DomError::InvalidNode)?
                            .depth
                            + 1
                    }
                };
                snapshot.trees.insert(
                    tree_host,
                    TreeRecord {
                        depth,
                        nodes: Vec::new(),
                    },
                );
                snapshot.tree_order.push(tree_host);
            }
            snapshot
                .trees
                .get_mut(&tree_host)
                .ok_or(DomError::InvalidNode)?
                .nodes
                .push(node);
            snapshot.element_tree.insert(node, tree_host);
            Ok(())
        })?;
        Ok(snapshot)
    }
}

type PartMaps = HashMap<NodeSlot, BTreeMap<String, Vec<NodeSlot>>>;

fn build_part_maps(
    document: &Document,
    snapshot: &PartTreeSnapshot,
) -> Result<(PartMaps, bool), DomError> {
    // Deeper trees finish before their containing tree, so an exportparts
    // mapping always reads a complete inner part map.
    let mut part_maps = PartMaps::new();
    let mut unsupported_pseudo_forwarding = false;
    for tree_host in snapshot.tree_order.iter().rev().copied() {
        let Some(host) = tree_host else {
            continue;
        };
        let mut map: BTreeMap<String, Vec<NodeSlot>> = BTreeMap::new();
        let nodes = &snapshot
            .trees
            .get(&tree_host)
            .ok_or(DomError::InvalidNode)?
            .nodes;
        for &node in nodes {
            if let Some(parts) = document.attribute(node, "part")? {
                for name in parts.split_ascii_whitespace() {
                    let elements = map.entry(name.to_owned()).or_default();
                    if !elements.contains(&node) {
                        elements.push(node);
                    }
                }
            }
            if document.shadow_root_for_rendering(node)?.is_some()
                && let Some(exportparts) = document.attribute(node, "exportparts")?
            {
                let inner_map = part_maps.get(&node);
                for mapping in parse_exportparts(exportparts) {
                    let (inner, outer) = match mapping {
                        PartMapping::Element { inner, outer } => (inner, outer),
                        PartMapping::PseudoElement => {
                            unsupported_pseudo_forwarding = true;
                            continue;
                        }
                    };
                    let Some(inner_elements) = inner_map.and_then(|map| map.get(&inner)) else {
                        continue;
                    };
                    let exposed = map.entry(outer).or_default();
                    for &element in inner_elements {
                        if !exposed.contains(&element) {
                            exposed.push(element);
                        }
                    }
                }
            }
        }
        part_maps.insert(host, map);
    }
    Ok((part_maps, unsupported_pseudo_forwarding))
}

fn invert_part_maps(
    snapshot: &PartTreeSnapshot,
    part_maps: &PartMaps,
) -> Result<HashMap<NodeSlot, Vec<PartExposure>>, DomError> {
    let mut exposures: HashMap<NodeSlot, Vec<PartExposure>> = HashMap::new();
    for tree_host in snapshot.tree_order.iter().copied() {
        let Some(host) = tree_host else {
            continue;
        };
        let Some(map) = part_maps.get(&host) else {
            continue;
        };
        let host_tree = snapshot
            .element_tree
            .get(&host)
            .copied()
            .ok_or(DomError::InvalidNode)?;
        let host_depth = snapshot
            .trees
            .get(&host_tree)
            .ok_or(DomError::InvalidNode)?
            .depth;
        for (name, elements) in map {
            for &element in elements {
                let element_tree_key = snapshot
                    .element_tree
                    .get(&element)
                    .copied()
                    .ok_or(DomError::InvalidNode)?;
                let element_depth = snapshot
                    .trees
                    .get(&element_tree_key)
                    .ok_or(DomError::InvalidNode)?
                    .depth;
                let depth = element_depth
                    .checked_sub(host_depth)
                    .filter(|depth| *depth > 0)
                    .ok_or(DomError::InvalidNode)?;
                let list = exposures.entry(element).or_default();
                let position = list.iter().position(|entry| entry.host == host);
                let index = if let Some(index) = position {
                    index
                } else {
                    list.push(PartExposure {
                        host,
                        names: Vec::new(),
                        depth,
                        tree_host: host_tree,
                    });
                    list.len() - 1
                };
                let entry = &mut list[index];
                if entry.depth != depth {
                    return Err(DomError::InvalidNode);
                }
                if !entry.names.contains(name) {
                    entry.names.push(name.clone());
                }
            }
        }
    }
    for entries in exposures.values_mut() {
        entries.sort_by_key(|entry| entry.host.index());
    }
    Ok(exposures)
}

impl PartAssignments {
    /// Collects every direct and forwarded part exposure in the tree containing `scope`.
    ///
    /// # Errors
    /// Returns a DOM error for stale or inconsistent tree links.
    pub fn collect(document: &Document, scope: NodeSlot) -> Result<Self, DomError> {
        let snapshot = PartTreeSnapshot::collect(document, scope)?;
        let (part_maps, unsupported_pseudo_forwarding) = build_part_maps(document, &snapshot)?;
        let exposures = invert_part_maps(&snapshot, &part_maps)?;
        Ok(Self {
            exposures,
            unsupported_pseudo_forwarding,
        })
    }

    /// Outward exposures of `element`, sorted by host slot for deterministic matching.
    #[must_use]
    pub fn exposures(&self, element: NodeSlot) -> &[PartExposure] {
        self.exposures.get(&element).map_or(&[], Vec::as_slice)
    }

    /// Whether a valid-looking pseudo-element forwarding mapping was encountered.
    ///
    /// The forwarding target is a pseudo box rather than an element, so the
    /// element map deliberately does not represent it as an ordinary part.
    #[must_use]
    pub const fn has_unsupported_pseudo_forwarding(&self) -> bool {
        self.unsupported_pseudo_forwarding
    }
}

#[derive(Debug, PartialEq, Eq)]
enum PartMapping {
    Element { inner: String, outer: String },
    PseudoElement,
}

/// Parses `exportparts` as a comma-separated list of part mappings.
///
/// Spec: CSS Shadow 1 §5.6.1–§5.6.2. Invalid entries are skipped individually.
fn parse_exportparts(value: &str) -> Vec<PartMapping> {
    value
        .split(',')
        .filter_map(|entry| {
            let entry = trim_html_space(entry);
            if entry.is_empty() {
                return None;
            }
            if entry.starts_with("::") {
                return Some(PartMapping::PseudoElement);
            }
            parse_part_mapping(entry).map(|(inner, outer)| PartMapping::Element { inner, outer })
        })
        .collect()
}

fn parse_part_mapping(input: &str) -> Option<(String, String)> {
    let bytes = input.as_bytes();
    let mut position = 0;
    collect_spaces(bytes, &mut position);
    let first = collect_mapping_token(bytes, &mut position);
    if first.is_empty() {
        return None;
    }
    collect_spaces(bytes, &mut position);
    if position == bytes.len() {
        return Some((first.to_owned(), first.to_owned()));
    }
    if bytes.get(position) != Some(&b':') {
        return None;
    }
    position += 1;
    collect_spaces(bytes, &mut position);
    let second = collect_mapping_token(bytes, &mut position);
    if second.is_empty() {
        return None;
    }
    collect_spaces(bytes, &mut position);
    if position != bytes.len() {
        return None;
    }
    Some((first.to_owned(), second.to_owned()))
}

fn collect_spaces(bytes: &[u8], position: &mut usize) {
    while bytes
        .get(*position)
        .is_some_and(|byte| matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0c))
    {
        *position += 1;
    }
}

fn collect_mapping_token<'a>(bytes: &'a [u8], position: &mut usize) -> &'a str {
    let start = *position;
    while let Some(byte) = bytes.get(*position) {
        if matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0c | b':') {
            break;
        }
        *position += 1;
    }
    std::str::from_utf8(&bytes[start..*position]).unwrap_or("")
}

fn trim_html_space(value: &str) -> &str {
    value.trim_matches(|character| matches!(character, ' ' | '\t' | '\n' | '\r' | '\u{0c}'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ShadowOptions, ShadowRootMode, SlotAssignmentMode};

    fn open_shadow() -> ShadowOptions {
        ShadowOptions {
            mode: ShadowRootMode::Open,
            delegates_focus: false,
            slot_assignment: SlotAssignmentMode::Named,
            clonable: false,
            serializable: false,
        }
    }

    #[test]
    fn direct_and_forwarded_parts_carry_context_depth() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let outer = document.create_element("x-outer")?;
        document.append_child(document.root(), outer)?;
        let outer_shadow = document.attach_shadow(outer, open_shadow())?;
        let inner = document.create_element("x-inner")?;
        document.set_attribute(inner, "exportparts", "label: forwarded, missing: other")?;
        document.append_child(outer_shadow, inner)?;
        let inner_shadow = document.attach_shadow(inner, open_shadow())?;
        let span = document.create_element("span")?;
        document.set_attribute(span, "part", "label active")?;
        document.append_child(inner_shadow, span)?;

        let parts = PartAssignments::collect(&document, document.root())?;
        let inner_exposures = parts.exposures(span);
        assert_eq!(inner_exposures.len(), 2);
        let through_inner = inner_exposures
            .iter()
            .find(|exposure| exposure.host == inner)
            .ok_or(DomError::NotFound)?;
        assert_eq!(through_inner.names, vec!["active", "label"]);
        assert_eq!(through_inner.depth, 1);
        let through_outer = inner_exposures
            .iter()
            .find(|exposure| exposure.host == outer)
            .ok_or(DomError::NotFound)?;
        assert_eq!(through_outer.names, vec!["forwarded"]);
        assert_eq!(through_outer.depth, 2);

        let direct = document.create_element("b")?;
        document.set_attribute(direct, "part", "outer-part")?;
        document.append_child(outer_shadow, direct)?;
        let parts = PartAssignments::collect(&document, document.root())?;
        let outer_exposures = parts.exposures(direct);
        assert_eq!(outer_exposures.len(), 1);
        assert_eq!(outer_exposures[0].host, outer);
        assert_eq!(outer_exposures[0].names, vec!["outer-part"]);
        assert_eq!(outer_exposures[0].depth, 1);
        Ok(())
    }

    #[test]
    fn part_mapping_microsyntax_skips_invalid_entries() {
        assert_eq!(
            parse_part_mapping(" inner : outer "),
            Some(("inner".to_owned(), "outer".to_owned()))
        );
        assert_eq!(
            parse_part_mapping("same"),
            Some(("same".to_owned(), "same".to_owned()))
        );
        assert_eq!(parse_part_mapping("two tokens"), None);
        assert_eq!(parse_part_mapping(":"), None);
        assert_eq!(
            parse_exportparts("a:b, broken entry, c, ::before: pseudo"),
            vec![
                PartMapping::Element {
                    inner: "a".to_owned(),
                    outer: "b".to_owned()
                },
                PartMapping::Element {
                    inner: "c".to_owned(),
                    outer: "c".to_owned()
                },
                PartMapping::PseudoElement,
            ]
        );
    }
}
