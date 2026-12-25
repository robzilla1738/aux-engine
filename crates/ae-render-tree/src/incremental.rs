//! Incremental style update consuming [`ae_dom::DomDelta`] through [`InvalidationMap`].
//!
//! Spec: W3C Selectors Level 4 §4.5 (`:has()`), §6 (attributes), §13 (structural), §14 (siblings);
//! CSS Cascade Level 5 §6; CSS Display Level 3 §2.7 (blockification); CSS Values 4 §6.1.1 (`rem`).

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::sync::Arc;

use ae_base::NodeSlot;
use ae_css::media::MediaEnvironment;
use ae_css::stylesheet::Stylesheet;
use ae_dom::{Document, DomDelta, DomError};
use ae_style::computed::{BoxPseudo, PropertyValue};
use ae_style::invalidation::{
    DescendantSet, HasInvalidationEdge, InvalidationMap, InvalidationSet, PrevSiblingScope,
    StateKey, UpScope, attr_pseudo_states,
};
use ae_style::{ComputedStyle, Element};

use super::element::{DomElement, FactCache};
use super::walk::is_element;
use super::{CascadeCache, RenderTree, ScopedBuildOptions, StyleMap};

/// Work counters returned by [`RenderTree::update_scoped_from_deltas`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IncrementalStyleStats {
    /// Elements whose style was freshly resolved during this update.
    pub restyled: usize,
    /// Existing elements whose cached [`ComputedStyle`] was kept untouched.
    pub reused: usize,
    /// Elements removed from the [`StyleMap`] because they left the tree.
    pub removed: usize,
    /// Whether preconditions forced a full [`RenderTree::build_scoped_reusing`] rebuild.
    pub full_rebuild: bool,
}

/// Heap key wrapping [`NodeSlot`] via `(index, generation)` so `NodeSlot` stays unordered.
#[derive(Clone, Copy, PartialEq, Eq)]
struct QueueItem {
    depth: usize,
    seq: usize,
    slot: NodeSlot,
}

impl QueueItem {
    fn key(self) -> (usize, usize, usize, u32) {
        (
            self.depth,
            self.seq,
            self.slot.index(),
            self.slot.generation(),
        )
    }
}

impl PartialOrd for QueueItem {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for QueueItem {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.key().cmp(&other.key())
    }
}

/// Dirty work collected from a batch of [`DomDelta`] records.
#[derive(Default)]
struct DirtySet {
    self_nodes: HashSet<NodeSlot>,
    subtree_nodes: HashSet<NodeSlot>,
    filtered_descendants: HashMap<NodeSlot, DescendantSet>,
    removed_nodes: HashSet<NodeSlot>,
}

impl DirtySet {
    fn mark_self(&mut self, slot: NodeSlot) {
        self.self_nodes.insert(slot);
    }

    fn mark_subtree(&mut self, slot: NodeSlot) {
        self.subtree_nodes.insert(slot);
        self.self_nodes.insert(slot);
    }

    fn mark_descendants(&mut self, root: NodeSlot, descendants: &DescendantSet) {
        match descendants {
            DescendantSet::None => {}
            DescendantSet::WholeSubtree => {
                self.filtered_descendants
                    .insert(root, DescendantSet::WholeSubtree);
            }
            DescendantSet::Filtered(_) => {
                self.filtered_descendants
                    .entry(root)
                    .or_default()
                    .merge(descendants);
            }
        }
    }

    fn apply_set(
        &mut self,
        document: &Document,
        cache: &FactCache,
        target: NodeSlot,
        set: &InvalidationSet,
    ) {
        if set.invalidate_self {
            self.mark_self(target);
        }
        if !set.descendants.is_none() {
            self.mark_descendants(target, &set.descendants);
        }
        if let Some(next_set) = &set.sibling_next
            && let Some(next) = next_element_sibling(document, target)
        {
            self.apply_set(document, cache, next, next_set);
        }
        if let Some(sub_set) = &set.sibling_subsequent {
            let mut cursor = next_element_sibling(document, target);
            while let Some(sib) = cursor {
                self.apply_set(document, cache, sib, sub_set);
                cursor = next_element_sibling(document, sib);
            }
        }
        for edge in &set.has_edges {
            self.apply_has_edge(document, cache, target, edge);
        }
    }

    fn apply_has_edge(
        &mut self,
        document: &Document,
        cache: &FactCache,
        mutated: NodeSlot,
        edge: &HasInvalidationEdge,
    ) {
        match edge.up {
            UpScope::SelfOnly => {
                self.apply_prev_siblings(document, cache, mutated, edge);
            }
            UpScope::Parent => {
                if let Some(parent) = parent_element(document, mutated) {
                    self.apply_prev_siblings(document, cache, parent, edge);
                }
            }
            UpScope::Ancestors => {
                let mut cursor = if edge.prev_sibling == PrevSiblingScope::None {
                    parent_element(document, mutated)
                } else {
                    Some(mutated)
                };
                while let Some(node) = cursor {
                    self.apply_prev_siblings(document, cache, node, edge);
                    cursor = parent_element(document, node);
                }
            }
        }
    }

    fn apply_prev_siblings(
        &mut self,
        document: &Document,
        cache: &FactCache,
        origin: NodeSlot,
        edge: &HasInvalidationEdge,
    ) {
        match edge.prev_sibling {
            PrevSiblingScope::None => {
                if edge.target_filter.is_none()
                    || edge.matches_anchor(&DomElement::new(document, cache, origin))
                {
                    self.apply_set(document, cache, origin, &edge.then);
                }
            }
            PrevSiblingScope::Prev => {
                if let Some(prev) = prev_element_sibling(document, origin)
                    && (edge.target_filter.is_none()
                        || edge.matches_anchor(&DomElement::new(document, cache, prev)))
                {
                    self.apply_set(document, cache, prev, &edge.then);
                }
            }
            PrevSiblingScope::AllPrev => {
                let mut cursor = prev_element_sibling(document, origin);
                while let Some(prev) = cursor {
                    if edge.target_filter.is_none()
                        || edge.matches_anchor(&DomElement::new(document, cache, prev))
                    {
                        self.apply_set(document, cache, prev, &edge.then);
                    }
                    cursor = prev_element_sibling(document, prev);
                }
            }
        }
    }

    fn expand_descendants(&mut self, document: &Document, cache: &FactCache) {
        let roots: Vec<(NodeSlot, DescendantSet)> = self.filtered_descendants.drain().collect();
        for (root, filter) in roots {
            let mut stack = child_elements(document, root);
            while let Some(node) = stack.pop() {
                if filter.matches_element(&DomElement::new(document, cache, node)) {
                    self.self_nodes.insert(node);
                }
                stack.extend(child_elements(document, node));
            }
        }
        let subtrees: Vec<NodeSlot> = self.subtree_nodes.iter().copied().collect();
        for root in subtrees {
            let mut stack = child_elements(document, root);
            while let Some(node) = stack.pop() {
                self.self_nodes.insert(node);
                stack.extend(child_elements(document, node));
            }
        }
    }
}

impl RenderTree {
    /// Applies `deltas` incrementally onto `map`, restyling only selector-affected elements.
    ///
    /// Falls back cleanly to [`RenderTree::build_scoped_reusing`] (setting
    /// [`IncrementalStyleStats::full_rebuild`]) when stylesheets, media, shadow trees,
    /// container boxes, animation clock, or active transitions require a full cascade.
    ///
    /// # Errors
    /// Returns a DOM error if tree links cannot be read during style resolution.
    #[allow(clippy::too_many_arguments)]
    pub fn update_scoped_from_deltas(
        document: &Document,
        deltas: &[DomDelta],
        map: &mut StyleMap,
        sheets: &[Arc<Stylesheet>],
        shadow_sheets: &HashMap<NodeSlot, Vec<Arc<Stylesheet>>>,
        media: &MediaEnvironment,
        options: ScopedBuildOptions,
        reuse: &mut CascadeCache,
    ) -> Result<IncrementalStyleStats, DomError> {
        if !can_update_incrementally(deltas, map, sheets, shadow_sheets, media, &options, reuse) {
            let rebuilt =
                Self::build_scoped_reusing(document, sheets, shadow_sheets, media, options, reuse)?;
            let restyled = rebuilt.styles.len();
            *map = rebuilt;
            return Ok(IncrementalStyleStats {
                restyled,
                reused: 0,
                removed: 0,
                full_rebuild: true,
            });
        }

        if deltas.is_empty() {
            return Ok(IncrementalStyleStats {
                restyled: 0,
                reused: map.styles.len(),
                removed: 0,
                full_rebuild: false,
            });
        }

        let Some(mut resolver) = reuse.take_matching(None, sheets, media) else {
            let rebuilt =
                Self::build_scoped_reusing(document, sheets, shadow_sheets, media, options, reuse)?;
            let restyled = rebuilt.styles.len();
            *map = rebuilt;
            return Ok(IncrementalStyleStats {
                restyled,
                reused: 0,
                removed: 0,
                full_rebuild: true,
            });
        };

        resolver.set_animation_time_ms(options.animation_time_ms);
        resolver.reset_restyle_count();
        let cache = FactCache::with_options(
            ae_dom::SlotAssignments::default(),
            options.suppress_visited,
            HashMap::new(),
        );
        let mut dirty = DirtySet::default();
        let inv_map = resolver.invalidation_map();
        let mut has_shadow_touch = false;
        for delta in deltas {
            if let DomDelta::ChildInserted { node, .. } = delta
                && is_element(document, *node)
                && document.shadow_root_for_rendering(*node)?.is_some()
            {
                has_shadow_touch = true;
                break;
            }
            collect_delta(document, &cache, inv_map, map, delta, &mut dirty);
        }
        if has_shadow_touch {
            reuse.restore(None, resolver);
            let rebuilt =
                Self::build_scoped_reusing(document, sheets, shadow_sheets, media, options, reuse)?;
            let restyled = rebuilt.styles.len();
            *map = rebuilt;
            return Ok(IncrementalStyleStats {
                restyled,
                reused: 0,
                removed: 0,
                full_rebuild: true,
            });
        }
        dirty.expand_descendants(document, &cache);

        let removed = remove_nodes(map, &dirty.removed_nodes);
        let restyled_nodes = process_dirty_queue(document, &cache, &mut resolver, map, dirty)?;

        if !map.first_letters.is_empty() && !restyled_nodes.is_empty() {
            refresh_first_letters(document, map, &restyled_nodes);
        }

        let restyled = usize::try_from(resolver.restyle_count()).unwrap_or(restyled_nodes.len());
        let reused = map.styles.len().saturating_sub(restyled);
        reuse.restore(None, resolver);
        Ok(IncrementalStyleStats {
            restyled,
            reused,
            removed,
            full_rebuild: false,
        })
    }
}

fn process_dirty_queue(
    document: &Document,
    cache: &FactCache,
    resolver: &mut ae_style::StyleResolver,
    map: &mut StyleMap,
    dirty: DirtySet,
) -> Result<Vec<NodeSlot>, DomError> {
    let mut queue: BinaryHeap<Reverse<QueueItem>> = BinaryHeap::new();
    let mut enqueued: HashSet<NodeSlot> = HashSet::new();
    let mut seq = 0_usize;
    for slot in dirty.self_nodes {
        if dirty.removed_nodes.contains(&slot) || !is_element(document, slot) {
            continue;
        }
        if is_connected_element(document, slot) && enqueued.insert(slot) {
            let depth = element_depth(document, slot);
            queue.push(Reverse(QueueItem { depth, seq, slot }));
            seq = seq.saturating_add(1);
        }
    }

    let mut restyled_nodes = Vec::new();
    while let Some(Reverse(QueueItem { depth, slot, .. })) = queue.pop() {
        let old_style = map.styles.get(&slot).cloned();
        let old_is_root = is_root_element(document, slot);
        let parent_slot = parent_element(document, slot);
        let inherited = incremental_inherited(document, map, slot, parent_slot)?;
        let dom_el = DomElement::new(document, cache, slot);
        let element_styles = resolver.resolve_with_ancestors(
            &dom_el,
            inherited,
            None,
            None,
            &[],
            &[],
            &|ancestor| map.style(ancestor.slot).cloned(),
        );
        let new_style = store_resolved_element(document, map, slot, parent_slot, element_styles)?;
        restyled_nodes.push(slot);

        let inherited_changed = match old_style {
            None => true,
            Some(ref prev) => affects_descendant_styles(prev, &new_style, old_is_root),
        };
        if inherited_changed {
            let propagate_all = old_is_root
                && old_style.as_ref().is_some_and(|prev| {
                    prev.root_font_size_px != new_style.root_font_size_px
                        || prev.root_line_height_px != new_style.root_line_height_px
                });
            if propagate_all {
                let mut stack = child_elements(document, slot);
                while let Some(desc) = stack.pop() {
                    if !dirty.removed_nodes.contains(&desc) && enqueued.insert(desc) {
                        let desc_depth = element_depth(document, desc);
                        queue.push(Reverse(QueueItem {
                            depth: desc_depth,
                            seq,
                            slot: desc,
                        }));
                        seq = seq.saturating_add(1);
                    }
                    stack.extend(child_elements(document, desc));
                }
            } else {
                for child in child_elements(document, slot) {
                    if !dirty.removed_nodes.contains(&child) && enqueued.insert(child) {
                        queue.push(Reverse(QueueItem {
                            depth: depth.saturating_add(1),
                            seq,
                            slot: child,
                        }));
                        seq = seq.saturating_add(1);
                    }
                }
            }
        } else if let Some(prev) = old_style.as_ref() {
            for child in child_elements(document, slot) {
                if dirty.removed_nodes.contains(&child) {
                    continue;
                }
                let parent_dependent = map.style(child).is_some_and(|child_style| {
                    child_style
                        .parent_dependent
                        .any_id(|id| prev.properties.get_id(id) != new_style.properties.get_id(id))
                });
                if parent_dependent && enqueued.insert(child) {
                    queue.push(Reverse(QueueItem {
                        depth: depth.saturating_add(1),
                        seq,
                        slot: child,
                    }));
                    seq = seq.saturating_add(1);
                }
            }
        }
    }
    Ok(restyled_nodes)
}

fn can_update_incrementally(
    deltas: &[DomDelta],
    map: &StyleMap,
    sheets: &[Arc<Stylesheet>],
    shadow_sheets: &HashMap<NodeSlot, Vec<Arc<Stylesheet>>>,
    media: &MediaEnvironment,
    options: &ScopedBuildOptions,
    reuse: &CascadeCache,
) -> bool {
    if map.styles.is_empty()
        || map.transitions_active
        || reuse.has_shadow_roots()
        || !shadow_sheets.is_empty()
        || !options.container_boxes.is_empty()
        || reuse.last_suppress_visited() != options.suppress_visited
    {
        return false;
    }
    if !reuse.matches_doc_sheets(
        sheets,
        media,
        options.root_metrics,
        options.font_metrics.as_ref(),
    ) {
        return false;
    }
    if !reuse.matches_doc_scope(
        sheets,
        media,
        options.animation_time_ms,
        options.root_metrics,
        options.font_metrics.as_ref(),
    ) && (map.has_active_animations() || map.transitions_active)
    {
        return false;
    }
    if sheets_declare_transitions(sheets) || map_declares_transitions(map) {
        return false;
    }
    !deltas.iter().any(|delta| {
        matches!(
            delta,
            DomDelta::StyleSheetChanged { .. }
                | DomDelta::AdoptedSheetsChanged { .. }
                | DomDelta::NestedDocumentChanged { .. }
                | DomDelta::DocumentReplaced
                | DomDelta::ShadowAttached { .. }
                | DomDelta::SlotAssigned { .. }
        ) || matches!(
            delta,
            DomDelta::AttributeChanged {
                local_name,
                new_value: Some(value),
                ..
            } if local_name.eq_ignore_ascii_case("style")
                && value.to_ascii_lowercase().contains("transition")
        )
    })
}

/// Whether any author selector declares a CSS transition longhand or
/// shorthand. Incremental updates do not run the document transition diff, so
/// a stylesheet that can sample transitions falls back to a full cascade.
fn sheets_declare_transitions(sheets: &[Arc<Stylesheet>]) -> bool {
    sheets.iter().any(|sheet| {
        sheet.style_rules.iter().any(|rule| {
            rule.declarations.iter().any(|declaration| {
                let name = declaration.name.to_ascii_lowercase();
                matches!(
                    name.as_str(),
                    "transition"
                        | "transition-property"
                        | "transition-duration"
                        | "transition-delay"
                        | "transition-timing-function"
                        | "transition-behavior"
                )
            })
        })
    })
}

/// Whether any computed style currently carries transition state; catches
/// inline style declarations not visible in author sheets.
fn map_declares_transitions(map: &StyleMap) -> bool {
    let Some(duration_id) = ae_style::computed::property_id("transition-duration") else {
        return false;
    };
    let property_id = ae_style::computed::property_id("transition-property");
    map.map().values().any(|style| {
        style.properties.get_id(duration_id).is_some()
            || property_id.is_some_and(|id| style.properties.get_id(id).is_some())
    })
}

fn collect_delta(
    document: &Document,
    cache: &FactCache,
    inv_map: &InvalidationMap,
    map: &StyleMap,
    delta: &DomDelta,
    dirty: &mut DirtySet,
) {
    match delta {
        DomDelta::NodeCreated { .. }
        | DomDelta::StyleSheetChanged { .. }
        | DomDelta::AdoptedSheetsChanged { .. }
        | DomDelta::NestedDocumentChanged { .. }
        | DomDelta::DocumentReplaced
        | DomDelta::ShadowAttached { .. }
        | DomDelta::SlotAssigned { .. } => {}
        DomDelta::HoverChanged {
            old_element,
            new_element,
        } => {
            if old_element == new_element {
                return;
            }
            if let Some(set) = inv_map.for_state(StateKey::Hover) {
                // Spec: Selectors 4 §9.1 — `:hover` also matches every ancestor of the hovered element.
                let mut cursor = *old_element;
                while let Some(el) = cursor {
                    if map.styles.contains_key(&el) {
                        dirty.apply_set(document, cache, el, set);
                    }
                    cursor = parent_element(document, el);
                }
                let mut cursor = *new_element;
                while let Some(el) = cursor {
                    if map.styles.contains_key(&el) {
                        dirty.apply_set(document, cache, el, set);
                    }
                    cursor = parent_element(document, el);
                }
            }
        }
        DomDelta::CharacterDataChanged {
            node,
            old_value,
            new_value,
        } => {
            if old_value.is_empty() == new_value.is_empty() {
                return;
            }
            if let Some(parent) = parent_element(document, *node)
                && map.styles.contains_key(&parent)
            {
                mark_empty_change(document, cache, inv_map, parent, dirty);
            }
        }
        DomDelta::AttributeChanged {
            element,
            local_name,
            old_value,
            new_value,
            ..
        } => {
            if !map.styles.contains_key(element) && !is_connected_element(document, *element) {
                return;
            }
            collect_attribute_delta(
                document,
                cache,
                inv_map,
                *element,
                local_name,
                old_value.as_deref(),
                new_value.as_deref(),
                dirty,
            );
        }
        DomDelta::ChildInserted {
            parent,
            node,
            before,
        } => {
            collect_child_inserted(
                document, cache, inv_map, map, *parent, *node, *before, dirty,
            );
        }
        DomDelta::ChildRemoved {
            parent,
            node,
            next_sibling,
        } => {
            collect_child_removed(
                document,
                cache,
                inv_map,
                map,
                *parent,
                *node,
                *next_sibling,
                dirty,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_attribute_delta(
    document: &Document,
    cache: &FactCache,
    inv_map: &InvalidationMap,
    element: NodeSlot,
    local_name: &str,
    old_value: Option<&str>,
    new_value: Option<&str>,
    dirty: &mut DirtySet,
) {
    if old_value == new_value {
        return;
    }
    let lower = local_name.to_ascii_lowercase();
    if let Some(set) = inv_map.for_attribute(&lower) {
        dirty.apply_set(document, cache, element, set);
    }
    match lower.as_str() {
        "style" => dirty.mark_self(element),
        "class" => {
            let old_tokens: HashSet<String> = old_value
                .unwrap_or_default()
                .split_ascii_whitespace()
                .map(str::to_ascii_lowercase)
                .collect();
            let new_tokens: HashSet<String> = new_value
                .unwrap_or_default()
                .split_ascii_whitespace()
                .map(str::to_ascii_lowercase)
                .collect();
            for token in old_tokens.symmetric_difference(&new_tokens) {
                if let Some(set) = inv_map.for_class(token) {
                    dirty.apply_set(document, cache, element, set);
                }
                inv_map.visit_class_prefixes(token, |set| {
                    dirty.apply_set(document, cache, element, set);
                });
            }
        }
        "id" => {
            if let Some(old) = old_value
                && let Some(set) = inv_map.for_id(old)
            {
                dirty.apply_set(document, cache, element, set);
            }
            if let Some(new) = new_value
                && let Some(set) = inv_map.for_id(new)
            {
                dirty.apply_set(document, cache, element, set);
            }
        }
        "cellpadding" => {
            dirty.mark_descendants(
                element,
                &DescendantSet::Filtered(vec![
                    ae_style::FilterKey::Tag("td".to_owned()),
                    ae_style::FilterKey::Tag("th".to_owned()),
                ]),
            );
        }
        "cellspacing" | "colspan" | "rowspan" | "width" | "height" | "align" | "valign"
        | "bgcolor" | "border" | "color" | "face" | "size" | "hidden" => {
            dirty.mark_self(element);
        }
        _ => {}
    }
    for &state in attr_pseudo_states(&lower) {
        if let Some(set) = inv_map.for_state(state) {
            dirty.apply_set(document, cache, element, set);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_child_inserted(
    document: &Document,
    cache: &FactCache,
    inv_map: &InvalidationMap,
    map: &StyleMap,
    parent: NodeSlot,
    node: NodeSlot,
    before: Option<NodeSlot>,
    dirty: &mut DirtySet,
) {
    let parent_is_root = parent == document.root();
    if !parent_is_root
        && !map.styles.contains_key(&parent)
        && !is_connected_element(document, parent)
    {
        return;
    }
    let node_is_el = is_element(document, node);
    if node_is_el {
        // A node moved in the same delta batch appears as ChildRemoved then ChildInserted.
        let mut unremoved = HashSet::new();
        collect_removed_subtree(document, node, &mut unremoved);
        dirty.removed_nodes.retain(|slot| !unremoved.contains(slot));
        dirty.mark_subtree(node);
        // Inserting an element into a sibling list can flip `:has()`, `+`/`~`, and index pseudos.
        collect_node_features_for_structural(document, cache, inv_map, node, dirty);
    }
    if !parent_is_root {
        mark_empty_change(document, cache, inv_map, parent, dirty);
        if inv_map.structural.uses_has {
            mark_has_structural_ancestors(document, cache, inv_map, parent, dirty);
        }
        if inv_map.structural.uses_within || inv_map.structural.uses_has_slotted {
            mark_ancestors_self(document, parent, dirty);
        }
        if node_is_el {
            mark_structural_neighbors(document, inv_map, parent, node, before, true, dirty);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_child_removed(
    document: &Document,
    cache: &FactCache,
    inv_map: &InvalidationMap,
    map: &StyleMap,
    parent: NodeSlot,
    node: NodeSlot,
    next_sibling: Option<NodeSlot>,
    dirty: &mut DirtySet,
) {
    collect_removed_subtree(document, node, &mut dirty.removed_nodes);
    let parent_is_root = parent == document.root();
    if !parent_is_root
        && !map.styles.contains_key(&parent)
        && !is_connected_element(document, parent)
    {
        return;
    }
    let node_is_el = is_element(document, node);
    if !parent_is_root {
        mark_empty_change(document, cache, inv_map, parent, dirty);
        if inv_map.structural.uses_has {
            mark_has_structural_ancestors(document, cache, inv_map, parent, dirty);
        }
        if inv_map.structural.uses_within || inv_map.structural.uses_has_slotted {
            mark_ancestors_self(document, parent, dirty);
        }
        if node_is_el {
            mark_structural_neighbors(document, inv_map, parent, node, next_sibling, false, dirty);
        }
    }
}

fn collect_node_features_for_structural(
    document: &Document,
    cache: &FactCache,
    inv_map: &InvalidationMap,
    node: NodeSlot,
    dirty: &mut DirtySet,
) {
    if !inv_map.structural.uses_has
        && !inv_map.structural.uses_sibling_combinators
        && !inv_map.structural.uses_forward_child_index
        && !inv_map.structural.uses_end_relative_child_index
    {
        return;
    }
    // Check tag/id/classes/attrs of inserted node (plus descendants when `:has()` climbs).
    let mut stack = vec![node];
    while let Some(el) = stack.pop() {
        let handle = DomElement::new(document, cache, el);
        if let Some(set) = inv_map.for_tag(&handle.tag_name()) {
            apply_structural_only_edges(document, cache, el, set, dirty);
        }
        if let Some(id) = handle.id()
            && let Some(set) = inv_map.for_id(&id)
        {
            apply_structural_only_edges(document, cache, el, set, dirty);
        }
        if let Some(classes) = handle.class_attr() {
            for token in classes.split_ascii_whitespace() {
                if let Some(set) = inv_map.for_class(token) {
                    apply_structural_only_edges(document, cache, el, set, dirty);
                }
                inv_map.visit_class_prefixes(token, |set| {
                    apply_structural_only_edges(document, cache, el, set, dirty);
                });
            }
        }
        if inv_map.structural.uses_has {
            // For inserted subtrees carrying arbitrary attribute selectors inside `:has()`.
            if let Ok(pairs) = document.attribute_pairs_ns(el) {
                for attr in pairs {
                    let lower = attr.local_name.to_ascii_lowercase();
                    if let Some(set) = inv_map.for_attribute(&lower) {
                        apply_structural_only_edges(document, cache, el, set, dirty);
                    }
                    for &state in attr_pseudo_states(&lower) {
                        if let Some(set) = inv_map.for_state(state) {
                            apply_structural_only_edges(document, cache, el, set, dirty);
                        }
                    }
                }
            }
            stack.extend(child_elements(document, el));
        }
    }
}

fn apply_structural_only_edges(
    document: &Document,
    cache: &FactCache,
    el: NodeSlot,
    set: &InvalidationSet,
    dirty: &mut DirtySet,
) {
    for edge in &set.has_edges {
        dirty.apply_has_edge(document, cache, el, edge);
    }
}

fn mark_empty_change(
    document: &Document,
    cache: &FactCache,
    inv_map: &InvalidationMap,
    parent: NodeSlot,
    dirty: &mut DirtySet,
) {
    if !inv_map.structural.uses_empty {
        return;
    }
    if let Some(set) = inv_map.for_state(StateKey::Empty) {
        dirty.apply_set(document, cache, parent, set);
    }
}

fn mark_ancestors_self(document: &Document, start: NodeSlot, dirty: &mut DirtySet) {
    let mut cursor = Some(start);
    while let Some(node) = cursor {
        dirty.mark_self(node);
        cursor = parent_element(document, node);
    }
}

fn mark_has_structural_ancestors(
    document: &Document,
    cache: &FactCache,
    inv_map: &InvalidationMap,
    parent: NodeSlot,
    dirty: &mut DirtySet,
) {
    let mut cursor = Some(parent);
    while let Some(node) = cursor {
        invalidate_has_anchor(document, cache, inv_map, node, dirty);
        if inv_map.structural.uses_unfiltered_has_anchor {
            dirty.mark_descendants(node, &DescendantSet::WholeSubtree);
        }
        if inv_map.structural.uses_sibling_combinators {
            // Inserting/removing a node below `node` can change whether a
            // `:has()` anchor on `node` matches, and a sibling-combinator rule
            // can then restyle any descendant subtree of an ancestor.
            dirty.mark_descendants(node, &DescendantSet::WholeSubtree);
        }
        if inv_map.structural.uses_sibling_has {
            let mut prev = prev_element_sibling(document, node);
            while let Some(p) = prev {
                invalidate_has_anchor(document, cache, inv_map, p, dirty);
                if inv_map.structural.uses_unfiltered_has_anchor {
                    dirty.mark_descendants(p, &DescendantSet::WholeSubtree);
                }
                prev = prev_element_sibling(document, p);
            }
        }
        cursor = parent_element(document, node);
    }
}

/// A structural change below `node` can flip any `:has()` rule anchored on
/// `node`. Re-evaluate its own declarations and propagate to subjects to the
/// right of the anchor through the selector-derived invalidation sets.
fn invalidate_has_anchor(
    document: &Document,
    cache: &FactCache,
    inv_map: &InvalidationMap,
    node: NodeSlot,
    dirty: &mut DirtySet,
) {
    dirty.mark_self(node);
    let handle = DomElement::new(document, cache, node);
    if let Some(set) = inv_map.for_tag(&handle.tag_name()) {
        dirty.apply_set(document, cache, node, set);
    }
    if let Some(id) = handle.id()
        && let Some(set) = inv_map.for_id(&id)
    {
        dirty.apply_set(document, cache, node, set);
    }
    if let Some(classes) = handle.class_attr() {
        for token in classes.split_ascii_whitespace() {
            if let Some(set) = inv_map.for_class(token) {
                dirty.apply_set(document, cache, node, set);
            }
            inv_map.visit_class_prefixes(token, |set| {
                dirty.apply_set(document, cache, node, set);
            });
        }
    }
    if let Ok(pairs) = document.attribute_pairs_ns(node) {
        for attr in pairs {
            let lower = attr.local_name.to_ascii_lowercase();
            if let Some(set) = inv_map.for_attribute(&lower) {
                dirty.apply_set(document, cache, node, set);
            }
        }
    }
}

fn mark_structural_neighbors(
    document: &Document,
    inv_map: &InvalidationMap,
    parent: NodeSlot,
    node: NodeSlot,
    ref_sibling: Option<NodeSlot>,
    inserted: bool,
    dirty: &mut DirtySet,
) {
    let st = inv_map.structural;
    let first_following = if inserted {
        next_element_sibling(document, node)
    } else {
        first_element_at_or_after(document, ref_sibling)
    };
    if st.uses_forward_child_index || st.uses_sibling_combinators {
        let mut cursor = first_following;
        while let Some(sib) = cursor {
            dirty.mark_subtree(sib);
            cursor = next_element_sibling(document, sib);
        }
    }
    if st.uses_end_relative_child_index || st.uses_sibling_has {
        let start_prev = if inserted {
            prev_element_sibling(document, node)
        } else {
            match first_following {
                Some(sib) => prev_element_sibling(document, sib),
                None => last_element_child(document, parent),
            }
        };
        let mut cursor = start_prev;
        while let Some(sib) = cursor {
            dirty.mark_subtree(sib);
            cursor = prev_element_sibling(document, sib);
        }
    }
}

fn collect_removed_subtree(document: &Document, root: NodeSlot, removed: &mut HashSet<NodeSlot>) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if removed.insert(node) {
            let Ok(mut child) = document.first_child(node) else {
                continue;
            };
            while let Some(c) = child {
                stack.push(c);
                child = document.next_sibling(c).ok().flatten();
            }
        }
    }
}

fn remove_nodes(map: &mut StyleMap, removed: &HashSet<NodeSlot>) -> usize {
    let mut count = 0_usize;
    for node in removed {
        if map.styles.remove(node).is_some() {
            count = count.saturating_add(1);
        }
        map.first_lines.remove(node);
        map.first_letters.remove(node);
        map.befores.remove(node);
        map.afters.remove(node);
        map.before_cssom.remove(node);
        map.after_cssom.remove(node);
        map.other_pseudos.remove(node);
        map.content_boxes.remove(node);
        map.content_befores.remove(node);
        map.content_afters.remove(node);
    }
    count
}

fn incremental_inherited<'a>(
    document: &Document,
    map: &'a StyleMap,
    node: NodeSlot,
    parent: Option<NodeSlot>,
) -> Result<Option<&'a Arc<ComputedStyle>>, DomError> {
    let Some(parent) = parent else {
        return Ok(None);
    };
    let is_first_summary = document.element_local_name(parent).ok() == Some("details")
        && document.details_summary(parent)? == Some(node);
    Ok((!is_first_summary)
        .then(|| map.pseudo_style(parent, BoxPseudo::DetailsContent))
        .flatten()
        .or_else(|| map.style(parent)))
}

fn store_resolved_element(
    document: &Document,
    map: &mut StyleMap,
    node: NodeSlot,
    parent_slot: Option<NodeSlot>,
    mut resolved: ae_style::resolver::ElementStyles,
) -> Result<Arc<ComputedStyle>, DomError> {
    let name = document.element_local_name(node)?;
    if name == "table" {
        resolved.element = RenderTree::apply_table_spacing_hint(document, node, resolved.element);
    } else if matches!(name, "td" | "th") {
        let with_spans = RenderTree::apply_table_span_hints(document, node, resolved.element);
        resolved.element = RenderTree::apply_table_cellpadding_hint(document, node, with_spans);
    } else if name == "img" {
        resolved.element = apply_single_image_dimension_hints(document, node, resolved.element);
    }
    resolved.element = blockify_single_element(document, map, parent_slot, resolved.element);

    replace_or_remove(&mut map.content_boxes, node, resolved.content_box);
    replace_or_remove(&mut map.content_befores, node, resolved.content_before);
    replace_or_remove(&mut map.content_afters, node, resolved.content_after);
    replace_or_remove(&mut map.first_lines, node, resolved.first_line);
    replace_or_remove(&mut map.first_letters, node, resolved.first_letter);
    replace_or_remove(&mut map.befores, node, resolved.before);
    replace_or_remove(&mut map.afters, node, resolved.after);
    replace_or_remove(&mut map.before_cssom, node, resolved.before_cssom);
    replace_or_remove(&mut map.after_cssom, node, resolved.after_cssom);
    if resolved.other_pseudos.is_empty() {
        map.other_pseudos.remove(&node);
    } else {
        map.other_pseudos.insert(node, resolved.other_pseudos);
    }
    let out = Arc::clone(&resolved.element);
    map.styles.insert(node, resolved.element);
    Ok(out)
}

fn replace_or_remove<V>(map: &mut HashMap<NodeSlot, V>, key: NodeSlot, value: Option<V>) {
    match value {
        Some(v) => {
            map.insert(key, v);
        }
        None => {
            map.remove(&key);
        }
    }
}

fn apply_single_image_dimension_hints(
    document: &Document,
    node: NodeSlot,
    mut style: Arc<ComputedStyle>,
) -> Arc<ComputedStyle> {
    for (attribute, property) in [("width", "width"), ("height", "height")] {
        if style.specified.contains(property) {
            continue;
        }
        let Ok(Some(raw)) = document.attribute(node, attribute) else {
            continue;
        };
        let Some(size) = super::parse_image_dimension(raw) else {
            continue;
        };
        let auto = match style.properties.get(property) {
            None => true,
            Some(PropertyValue::Keyword(kw)) => kw == "auto",
            Some(_) => false,
        };
        if auto {
            Arc::make_mut(&mut style).properties.insert(property, size);
        }
    }
    style
}

fn blockify_single_element(
    document: &Document,
    map: &StyleMap,
    parent_slot: Option<NodeSlot>,
    mut style: Arc<ComputedStyle>,
) -> Arc<ComputedStyle> {
    let own_display = match style.get("display") {
        Some(PropertyValue::Keyword(d)) => d.as_str(),
        _ => "inline",
    };
    if matches!(own_display, "none" | "contents") {
        return style;
    }
    let out_of_flow = matches!(
        style.get("position"),
        Some(PropertyValue::Keyword(p)) if matches!(p.as_str(), "absolute" | "fixed")
    );
    let floated = matches!(
        style.get("float"),
        Some(PropertyValue::Keyword(f))
            if matches!(f.as_str(), "left" | "right" | "inline-start" | "inline-end")
    );
    let mut in_flex_or_grid = false;
    if !out_of_flow {
        let mut cursor = parent_slot;
        let mut hops = 0_usize;
        while let Some(anc) = cursor {
            if hops >= 256 {
                break;
            }
            hops += 1;
            let anc_display = match map.style(anc).and_then(|s| s.get("display")) {
                Some(PropertyValue::Keyword(d)) => d.as_str(),
                _ => "inline",
            };
            if anc_display == "contents" {
                cursor = parent_element(document, anc);
                continue;
            }
            in_flex_or_grid = matches!(
                anc_display,
                "flex"
                    | "inline-flex"
                    | "grid"
                    | "inline-grid"
                    | "grid-lanes"
                    | "inline-grid-lanes"
            );
            break;
        }
    }
    if !(out_of_flow || floated || in_flex_or_grid) {
        return style;
    }
    let blockified = match own_display {
        "inline-flex" => Some("flex"),
        "inline-grid" => Some("grid"),
        "inline-grid-lanes" | "inline grid-lanes" => Some("grid-lanes"),
        "inline-table" => Some("table"),
        "inline math" => Some("block math"),
        "inline"
        | "inline-block"
        | "table-row"
        | "table-row-group"
        | "table-header-group"
        | "table-footer-group"
        | "table-cell"
        | "table-caption"
        | "table-column"
        | "table-column-group"
        | "ruby"
        | "ruby-base"
        | "ruby-text"
        | "ruby-base-container"
        | "ruby-text-container" => Some("block"),
        _ => None,
    };
    let clear_float = out_of_flow && floated;
    if blockified.is_some() || clear_float {
        let orig_display = own_display.to_owned();
        let owned = Arc::make_mut(&mut style);
        if let Some(new_display) = blockified {
            if owned.pre_blockified_display.is_none() {
                owned.pre_blockified_display = Some(orig_display);
            }
            owned
                .properties
                .insert("display", PropertyValue::Keyword(new_display.to_owned()));
        }
        if clear_float {
            owned
                .properties
                .insert("float", PropertyValue::Keyword("none".to_owned()));
        }
    }
    style
}

fn affects_descendant_styles(old: &ComputedStyle, new: &ComputedStyle, is_root: bool) -> bool {
    if !old.properties.inherited_groups_eq(&new.properties)
        || old.custom_properties != new.custom_properties
        || old.dark_color_scheme != new.dark_color_scheme
        || old.color_from_inherit != new.color_from_inherit
        || old.marker_binding != new.marker_binding
        || old.list_ordinal != new.list_ordinal
        || old.reversed_list != new.reversed_list
    {
        return true;
    }
    if is_root
        && (old.root_font_size_px != new.root_font_size_px
            || old.root_line_height_px != new.root_line_height_px)
    {
        return true;
    }
    old.get("display") != new.get("display")
        || matches!(
            new.get("display"),
            Some(PropertyValue::Keyword(display)) if display == "contents"
        )
        || old.get("container-type") != new.get("container-type")
        || old.get("container-name") != new.get("container-name")
}

fn refresh_first_letters(document: &Document, map: &mut StyleMap, restyled: &[NodeSlot]) {
    let mut affected = HashSet::new();
    for &slot in restyled {
        let mut cursor = Some(slot);
        while let Some(node) = cursor {
            if map.first_letters.contains_key(&node) {
                affected.insert(node);
            }
            cursor = parent_element(document, node);
        }
    }
    for originating in affected {
        let Some(orig_style) = map.styles.get(&originating).cloned() else {
            continue;
        };
        if !super::is_first_letter_block_container(&orig_style) {
            continue;
        }
        let found = super::find_first_letter_parent(map, document, originating, &orig_style);
        let Ok(std::ops::ControlFlow::Break(Some(innermost))) = found else {
            continue;
        };
        let innermost = innermost.clone();
        if Arc::ptr_eq(&innermost, &orig_style) {
            continue;
        }
        let Some(fl_entry) = map.first_letters.get_mut(&originating) else {
            continue;
        };
        let mut updated = (**fl_entry).clone();
        for (name, value) in &innermost.properties {
            if ae_style::computed::is_inherited_property(name) {
                let specified_here = updated.specified.contains(name)
                    && !(name == "color" && updated.color_from_inherit);
                if !specified_here {
                    if name == "list-style-type" {
                        updated.marker_binding.clone_from(&innermost.marker_binding);
                    }
                    updated.properties.insert(name, value.clone());
                }
            }
        }
        *fl_entry = Arc::new(updated);
    }
}

fn parent_element(document: &Document, slot: NodeSlot) -> Option<NodeSlot> {
    let parent = document.parent(slot).ok().flatten()?;
    if parent == document.root() {
        None
    } else {
        is_element(document, parent).then_some(parent)
    }
}

fn prev_element_sibling(document: &Document, slot: NodeSlot) -> Option<NodeSlot> {
    let mut cursor = document.previous_sibling(slot).ok().flatten();
    while let Some(node) = cursor {
        if is_element(document, node) {
            return Some(node);
        }
        cursor = document.previous_sibling(node).ok().flatten();
    }
    None
}

fn next_element_sibling(document: &Document, slot: NodeSlot) -> Option<NodeSlot> {
    let mut cursor = document.next_sibling(slot).ok().flatten();
    while let Some(node) = cursor {
        if is_element(document, node) {
            return Some(node);
        }
        cursor = document.next_sibling(node).ok().flatten();
    }
    None
}

fn first_element_at_or_after(document: &Document, start: Option<NodeSlot>) -> Option<NodeSlot> {
    let mut cursor = start;
    while let Some(node) = cursor {
        if is_element(document, node) {
            return Some(node);
        }
        cursor = document.next_sibling(node).ok().flatten();
    }
    None
}

fn last_element_child(document: &Document, parent: NodeSlot) -> Option<NodeSlot> {
    let mut last = None;
    let mut cursor = document.first_child(parent).ok().flatten();
    while let Some(node) = cursor {
        if is_element(document, node) {
            last = Some(node);
        }
        cursor = document.next_sibling(node).ok().flatten();
    }
    last
}

fn child_elements(document: &Document, parent: NodeSlot) -> Vec<NodeSlot> {
    let mut out = Vec::new();
    let mut cursor = document.first_child(parent).ok().flatten();
    while let Some(node) = cursor {
        if is_element(document, node) {
            out.push(node);
        }
        cursor = document.next_sibling(node).ok().flatten();
    }
    out
}

fn is_root_element(document: &Document, slot: NodeSlot) -> bool {
    document.parent(slot).ok().flatten() == Some(document.root())
}

fn is_connected_element(document: &Document, slot: NodeSlot) -> bool {
    let root = document.root();
    let mut cursor = document.parent(slot).ok().flatten();
    let mut hops = 0_usize;
    while let Some(node) = cursor {
        if node == root {
            return true;
        }
        hops += 1;
        if hops > 4096 {
            return false;
        }
        cursor = document.parent(node).ok().flatten();
    }
    false
}

fn element_depth(document: &Document, slot: NodeSlot) -> usize {
    let root = document.root();
    let mut depth = 0_usize;
    let mut cursor = document.parent(slot).ok().flatten();
    while let Some(node) = cursor {
        if node == root || depth > 4096 {
            break;
        }
        depth += 1;
        cursor = document.parent(node).ok().flatten();
    }
    depth
}
