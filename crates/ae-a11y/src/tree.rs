//! Accessibility tree built from a [`Snapshot`](crate::Snapshot).
//!
//! Spec: WAI-ARIA 1.2 §7 "Accessibility Tree" — §7.1 exclusion, §7.2
//! inclusion, §7.3 relationships — plus §9.3 "Presentational Roles Conflict
//! Resolution", §5.2.9 "Children Presentational", the `none`/`presentation`
//! role's "Presentational Role Inheritance" rules, §6.5 global states and
//! properties, and HTML-AAM `focusable` semantics.
//!
//! Three node classes come out of those rules:
//! - **Objects** are exposed with a mapped role.
//! - **Ignored** nodes have no object of their own but keep their exposed
//!   descendants, which attach to the nearest exposed ancestor (§7.3 "with
//!   only elements of role `generic` or `none` intervening").
//! - **Excluded** nodes have no object and no exposed descendants, because
//!   they sit inside a children-presentational role or inside an already
//!   excluded subtree (§7.1). Their text still reaches the ancestor that owns
//!   the subtree.
//!
//! Known residual: [`crate::name`] keys its "name from content" step off the
//! context-free [`mapped_role`], so an element re-exposed by §9.3 after losing
//! a presentational role carries its [`AccessibleNode::text`] but no
//! content-derived name. `aria-label`, `aria-labelledby`, and host-language
//! sources still name it because they run before the content step.

use std::collections::{BTreeMap, BTreeSet};

use crate::name::{accessible_description, accessible_name};
use crate::role::{Role, aside_needs_name, mapped_role, role_in_context};
use crate::snapshot::{
    Forest, Snapshot, SnapshotNode, attribute, flat, is_hidden, is_text, local_eq,
};

/// One node in the accessibility tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessibleNode {
    /// Snapshot node id.
    pub id: u32,
    /// Mapped role.
    pub role: Role,
    /// `AccName` result. Empty when no source produced a name.
    pub name: String,
    /// `AccName` §4.2 accessible description. Empty when no source produced
    /// one.
    pub description: String,
    /// Accessibility text carried by this object.
    ///
    /// Text is not exposed as its own object, so WAI-ARIA 1.2 §7.3 requires
    /// the content of ignored nodes to reach the nearest exposed ancestor:
    /// text under `generic`/`none`/`presentation` elements and text under the
    /// excluded descendants of a children-presentational role accumulates
    /// here in tree order, flattened per `AccName` §4.3.1 (§7.1: "the text
    /// content of any excluded descendants is included"). Element text
    /// alternatives (`alt`, `aria-label`, `aria-labelledby`, `title`) are not
    /// repeated here: the `AccName` computation reads them across the same
    /// subtrees into [`name`](Self::name) and [`description`](Self::description).
    pub text: String,
    /// Accessible children, in accessibility tree order (§7.3).
    pub children: Vec<AccessibleNode>,
}

/// How a snapshot node contributes to the accessibility tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Exposed with this role.
    Object(Role),
    /// No object; exposed descendants attach to the nearest exposed ancestor.
    Ignored,
    /// No object and no exposed descendants (WAI-ARIA §7.1).
    Excluded,
}

/// Build the accessibility tree. Ignored nodes are transparent.
///
/// Elements hidden by the `hidden` attribute or `aria-hidden="true"` are
/// excluded with their whole subtree (`AccName` §4.3.2 step 2.1 note:
/// `aria-hidden="false"` does not unhide descendants). `section`, `form`,
/// and `aside` elements scoped to sectioning content only keep their
/// landmark role when they have an accessible name (HTML-AAM rows
/// `el-section`, `el-form`, `el-aside`).
///
/// `role="none"`/`role="presentation"` loses to an explicit focusable
/// element or to any global WAI-ARIA state or property (WAI-ARIA §9.3), and
/// otherwise inherits to the allowed accessibility children of the element's
/// implicit role (`none` role, "Presentational Role Inheritance"). Children
/// of a children-presentational role are excluded unless they meet the same
/// §9.3 exceptions (§5.2.9, §7.1). `aria-owns` targets become accessible
/// children of their owner after the owner's DOM children, in IDREF order
/// (§7.3).
///
/// Naming walks an explicit heap stack, so a deep acyclic snapshot still
/// produces a name; flattening, ordering, and assembly use explicit work
/// stacks too. Parent cycles never reach this function.
#[must_use]
pub fn accessibility_tree(snapshot: &Snapshot) -> Vec<AccessibleNode> {
    Tree::new(snapshot).roots()
}

/// One accessibility-tree build.
struct Tree<'a> {
    forest: Forest<'a>,
    hidden: BTreeSet<u32>,
    kind: BTreeMap<u32, Kind>,
    /// Implicit role inherited by children from a presentational element.
    inherited: BTreeMap<u32, Role>,
    /// `aria-owns` targets per owner, in IDREF order, after validation.
    owned: BTreeMap<u32, Vec<u32>>,
    /// Reparented target id -> owner id (§7.3).
    reparented: BTreeMap<u32, u32>,
    /// Exposed ids a node contributes to its accessible parent, flattened
    /// through ignored descendants.
    slot: BTreeMap<u32, Vec<u32>>,
    /// Ordered exposed children of every object.
    attached: BTreeMap<u32, Vec<u32>>,
    /// Flattened accessibility text of every object.
    own_text: BTreeMap<u32, String>,
    /// Raw text an ignored or excluded node passes to its exposed ancestor.
    propagate: BTreeMap<u32, String>,
}

/// One frame of the flattening work stack.
struct FlattenFrame {
    id: u32,
    children: Vec<u32>,
    next: usize,
}

/// One frame of the assembly work stack.
struct Pending {
    id: u32,
    role: Role,
    children: Vec<u32>,
    next: usize,
    built: Vec<AccessibleNode>,
}

impl<'a> Tree<'a> {
    fn new(snapshot: &'a Snapshot) -> Self {
        let forest = Forest::index(snapshot);
        let hidden = hidden_subtrees(&forest);
        let mut tree = Self {
            forest,
            hidden,
            kind: BTreeMap::new(),
            inherited: BTreeMap::new(),
            owned: BTreeMap::new(),
            reparented: BTreeMap::new(),
            slot: BTreeMap::new(),
            attached: BTreeMap::new(),
            own_text: BTreeMap::new(),
            propagate: BTreeMap::new(),
        };
        tree.classify();
        tree.resolve_ownership();
        tree.flatten();
        tree
    }

    /// Decide the [`Kind`] of every visible node, parents first so the
    /// presentational inheritance chain and the excluded-subtree rule can be
    /// applied top-down.
    fn classify(&mut self) {
        let order = self.forest.order.clone();
        for id in order {
            if self.hidden.contains(&id) || self.forest.node(id).is_none() {
                continue;
            }
            let (kind, inherit) = self.classify_node(id);
            self.kind.insert(id, kind);
            if let Some(role) = inherit {
                self.inherited.insert(id, role);
            }
        }
    }

    fn classify_node(&self, id: u32) -> (Kind, Option<Role>) {
        let Some(node) = self.forest.node(id) else {
            return (Kind::Excluded, None);
        };
        let parent = node.parent;
        match parent.and_then(|id| self.kind.get(&id).copied()) {
            // §7.1: every descendant of an excluded subtree or of a
            // children-presentational role is excluded unless one of the
            // §9.3 exceptions applies to it.
            Some(Kind::Excluded) => (self.excluded_or_promoted(id), None),
            Some(Kind::Object(role)) if children_presentational(role) => {
                (self.excluded_or_promoted(id), None)
            }
            // Children of an ignored node inherit `none` when their implicit
            // role completes the presentational element's semantics.
            Some(Kind::Ignored) => match parent.and_then(|id| self.inherited.get(&id).copied()) {
                Some(inherited) => self.inherited_kind(id, inherited),
                None => self.regular_kind(id),
            },
            _ => self.regular_kind(id),
        }
    }

    /// WAI-ARIA §7.1 exception path: a descendant of a children-presentational
    /// role is only exposed when §9.3 says it may not be presentational — an
    /// explicit non-presentational role, focusability, or a global WAI-ARIA
    /// state or property.
    fn excluded_or_promoted(&self, id: u32) -> Kind {
        if let Some(role) = self.explicit_role(id) {
            return Kind::Object(role);
        }
        if self.exempt(id)
            && let Some(role) = self.implicit_role(id)
        {
            return Kind::Object(role);
        }
        Kind::Excluded
    }

    /// Child of an element with an explicit or inherited `none` role.
    fn inherited_kind(&self, id: u32, inherited: Role) -> (Kind, Option<Role>) {
        if let Some(role) = self.explicit_role(id) {
            // §9.3 exception: an explicit non-presentational role wins.
            return (Kind::Object(role), None);
        }
        let implicit = self.implicit_role(id);
        if self.exempt(id)
            && let Some(role) = implicit
        {
            return (Kind::Object(role), None);
        }
        if allowed_child_role(inherited, implicit) {
            return (Kind::Ignored, implicit);
        }
        // Any other content stays intact, including nested lists and tables.
        self.regular_kind(id)
    }

    /// Context-free rules for a node whose parent imposes no presentational
    /// role.
    fn regular_kind(&self, id: u32) -> (Kind, Option<Role>) {
        if let Some(role) = self
            .context_role(id)
            .filter(|role| keeps_landmark_role(&self.forest, id, *role))
        {
            return (Kind::Object(role), None);
        }
        if self.exempt(id)
            && let Some(role) = self.implicit_role(id)
        {
            return (Kind::Object(role), None);
        }
        let inherit = if self.explicit_presentational_role(id) {
            self.implicit_role(id)
        } else {
            None
        };
        (Kind::Ignored, inherit)
    }

    fn context_role(&self, id: u32) -> Option<Role> {
        role_in_context(&self.forest, id)
    }

    /// §9.3: a presentational role loses to focusability or to any global
    /// WAI-ARIA state or property (§6.5).
    fn exempt(&self, id: u32) -> bool {
        self.forest
            .node(id)
            .is_some_and(|node| has_global_aria(node) || is_focusable(node))
    }

    /// The role from the `role` attribute, if it maps to one.
    fn explicit_role(&self, id: u32) -> Option<Role> {
        let node = self.forest.node(id)?;
        attribute(node, "role")?;
        mapped_role(node)
    }

    fn explicit_presentational_role(&self, id: u32) -> bool {
        let Some(node) = self.forest.node(id) else {
            return false;
        };
        attribute(node, "role").is_some() && mapped_role(node).is_none()
    }

    /// The role the element maps to without its `role` attribute, i.e. the
    /// implicit role WAI-ARIA §9.3 re-exposes when presentation loses. Host
    /// presentation rules such as HTML-AAM's empty-`alt` `img` row are not
    /// applied, so an `img` keeps its native image role.
    fn implicit_role(&self, id: u32) -> Option<Role> {
        let node = self.forest.node(id)?;
        let stripped = attribute(node, "role").is_some().then(|| SnapshotNode {
            id: node.id,
            parent: node.parent,
            local_name: node.local_name.clone(),
            attributes: node
                .attributes
                .iter()
                .filter(|attribute| !attribute.name.eq_ignore_ascii_case("role"))
                .cloned()
                .collect(),
            text: String::new(),
        });
        let role = match &stripped {
            Some(probe) => mapped_role(probe),
            None => mapped_role(node),
        };
        if role.is_some() {
            return role;
        }
        local_eq(node, "img").then_some(Role::Image)
    }

    /// Resolve `aria-owns` IDREFs (§7.3) into an owner -> targets map.
    ///
    /// Unknown, hidden, self, ancestor, duplicate, and already owned targets
    /// are dropped, and an edge that would close an ownership loop is
    /// dropped so the tree stays acyclic.
    fn resolve_ownership(&mut self) {
        let order = self.forest.order.clone();
        for id in order {
            if self.hidden.contains(&id) {
                continue;
            }
            let Some(node) = self.forest.node(id) else {
                continue;
            };
            let Some(raw) = attribute(node, "aria-owns") else {
                continue;
            };
            let mut targets: Vec<u32> = Vec::new();
            for token in raw.split_ascii_whitespace() {
                let Some(target) = self.forest.element_id(token) else {
                    continue;
                };
                if target == id
                    || self.hidden.contains(&target)
                    || targets.contains(&target)
                    || self.reparented.contains_key(&target)
                    || self.is_ancestor(target, id)
                    || self.closes_ownership_loop(id, target)
                {
                    continue;
                }
                targets.push(target);
                self.reparented.insert(target, id);
            }
            if !targets.is_empty() {
                self.owned.insert(id, targets);
            }
        }
    }

    fn is_ancestor(&self, candidate: u32, id: u32) -> bool {
        let mut cursor = self.forest.parent_of(id);
        while let Some(parent) = cursor {
            if parent == candidate {
                return true;
            }
            cursor = self.forest.parent_of(parent);
        }
        false
    }

    /// Whether making `owner` own `target` would close a loop in the
    /// reparent graph, which would remove both nodes from the tree.
    fn closes_ownership_loop(&self, owner: u32, target: u32) -> bool {
        let mut cursor = Some(owner);
        while let Some(current) = cursor {
            if current == target {
                return true;
            }
            cursor = self.reparented.get(&current).copied();
        }
        false
    }

    /// Ordered DOM children plus owned targets that this node pulls in.
    fn deps(&self, id: u32) -> Vec<u32> {
        let mut deps = Vec::new();
        for child in self.forest.child_ids(id) {
            if self.hidden.contains(child) || self.reparented.contains_key(child) {
                continue;
            }
            let Some(node) = self.forest.node(*child) else {
                continue;
            };
            if is_text(node) {
                continue;
            }
            deps.push(*child);
        }
        if let Some(targets) = self.owned.get(&id) {
            for target in targets {
                if !self.hidden.contains(target) {
                    deps.push(*target);
                }
            }
        }
        deps
    }

    /// Bottom-up, stack-safe pass that records for every node the exposed ids
    /// it contributes (`slot`), an object's ordered children (`attached`),
    /// and the text that ignored descendants pass upward.
    fn flatten(&mut self) {
        let order = self.forest.order.clone();
        let mut open: BTreeSet<u32> = BTreeSet::new();
        let mut stack: Vec<FlattenFrame> = Vec::new();
        for start in order {
            if self.hidden.contains(&start) || self.slot.contains_key(&start) {
                continue;
            }
            let children = self.deps(start);
            open.insert(start);
            stack.push(FlattenFrame {
                id: start,
                children,
                next: 0,
            });
            while let Some(top) = stack.len().checked_sub(1) {
                let next = stack
                    .get(top)
                    .and_then(|frame| frame.children.get(frame.next).copied());
                if let Some(child) = next {
                    if let Some(frame) = stack.get_mut(top) {
                        frame.next += 1;
                    }
                    if self.slot.contains_key(&child) || !open.insert(child) {
                        continue;
                    }
                    let children = self.deps(child);
                    stack.push(FlattenFrame {
                        id: child,
                        children,
                        next: 0,
                    });
                    continue;
                }
                if let Some(frame) = stack.pop() {
                    open.remove(&frame.id);
                    self.finish_flatten(frame.id, &frame.children);
                }
            }
        }
    }

    fn finish_flatten(&mut self, id: u32, children: &[u32]) {
        let mut attached = Vec::new();
        for child in children {
            if let Some(list) = self.slot.get(child) {
                attached.extend(list.iter().copied());
            }
        }
        let kind = self.kind.get(&id).copied().unwrap_or(Kind::Excluded);
        let slot = match kind {
            Kind::Object(_) => vec![id],
            Kind::Excluded => Vec::new(),
            Kind::Ignored => attached.clone(),
        };
        self.attached.insert(id, attached);
        self.slot.insert(id, slot);
        let raw = self.raw_text(id);
        if matches!(kind, Kind::Object(_)) {
            self.own_text.insert(id, flat(&raw));
        } else {
            self.propagate.insert(id, raw);
        }
    }

    /// Text that reaches this node: its own character data plus whatever its
    /// ignored and excluded descendants pass up, in tree order.
    fn raw_text(&self, id: u32) -> String {
        let mut raw = String::new();
        for child in self.forest.child_ids(id) {
            if self.hidden.contains(child) || self.reparented.contains_key(child) {
                continue;
            }
            let Some(node) = self.forest.node(*child) else {
                continue;
            };
            if is_text(node) {
                raw.push_str(&node.text);
                continue;
            }
            if let Some(text) = self.propagate.get(child) {
                raw.push_str(text);
            }
        }
        if let Some(targets) = self.owned.get(&id) {
            for target in targets {
                if self.hidden.contains(target) {
                    continue;
                }
                if let Some(text) = self.propagate.get(target) {
                    raw.push_str(text);
                }
            }
        }
        raw
    }

    /// Assemble the object graph bottom-up over the ordered child lists.
    fn roots(&self) -> Vec<AccessibleNode> {
        let mut roots = Vec::new();
        for root in &self.forest.roots {
            if self.reparented.contains_key(root) {
                continue;
            }
            if let Some(list) = self.slot.get(root) {
                roots.extend(list.iter().copied());
            }
        }
        let mut tree = Vec::new();
        let mut open: BTreeSet<u32> = BTreeSet::new();
        let mut stack: Vec<Pending> = Vec::new();
        for root in roots {
            let Some(frame) = self.pending(root) else {
                continue;
            };
            if !open.insert(root) {
                continue;
            }
            stack.push(frame);
            self.drain(&mut stack, &mut open, &mut tree);
        }
        tree
    }

    fn pending(&self, id: u32) -> Option<Pending> {
        let role = match self.kind.get(&id) {
            Some(Kind::Object(role)) => *role,
            _ => return None,
        };
        Some(Pending {
            id,
            role,
            children: self.attached.get(&id).cloned().unwrap_or_default(),
            next: 0,
            built: Vec::new(),
        })
    }

    fn drain(
        &self,
        stack: &mut Vec<Pending>,
        open: &mut BTreeSet<u32>,
        tree: &mut Vec<AccessibleNode>,
    ) {
        while let Some(top) = stack.len().checked_sub(1) {
            let child = stack
                .get(top)
                .and_then(|frame| frame.children.get(frame.next).copied());
            if let Some(child) = child {
                if let Some(frame) = stack.get_mut(top) {
                    frame.next += 1;
                }
                if !open.insert(child) {
                    continue;
                }
                if let Some(frame) = self.pending(child) {
                    stack.push(frame);
                } else {
                    open.remove(&child);
                }
                continue;
            }
            let Some(frame) = stack.pop() else {
                break;
            };
            open.remove(&frame.id);
            let node = self.node_object(frame.id, frame.role, frame.built);
            match stack.last_mut() {
                Some(parent) => parent.built.push(node),
                None => tree.push(node),
            }
        }
    }

    fn node_object(&self, id: u32, role: Role, children: Vec<AccessibleNode>) -> AccessibleNode {
        let name = accessible_name(&self.forest, id);
        let description = accessible_description(&self.forest, id, name.title_consumed);
        AccessibleNode {
            id,
            role,
            name: name.text,
            description,
            text: self.own_text.get(&id).cloned().unwrap_or_default(),
            children,
        }
    }
}

/// WAI-ARIA 1.2 §6.5 global states and properties.
const GLOBAL_ARIA: &[&str] = &[
    "aria-atomic",
    "aria-braillelabel",
    "aria-brailleroledescription",
    "aria-busy",
    "aria-controls",
    "aria-current",
    "aria-describedby",
    "aria-description",
    "aria-details",
    "aria-disabled",
    "aria-dropeffect",
    "aria-errormessage",
    "aria-flowto",
    "aria-grabbed",
    "aria-haspopup",
    "aria-hidden",
    "aria-invalid",
    "aria-keyshortcuts",
    "aria-label",
    "aria-labelledby",
    "aria-live",
    "aria-owns",
    "aria-relevant",
    "aria-roledescription",
];

fn has_global_aria(node: &SnapshotNode) -> bool {
    node.attributes.iter().any(|attribute| {
        GLOBAL_ARIA
            .iter()
            .any(|name| attribute.name.eq_ignore_ascii_case(name))
    })
}

/// WAI-ARIA 1.2 §5.2.9 / §7.1 roles whose descendants are presentational.
fn children_presentational(role: Role) -> bool {
    matches!(
        role,
        Role::Button
            | Role::Checkbox
            | Role::Image
            | Role::Meter
            | Role::Option
            | Role::Progressbar
            | Role::Radio
            | Role::Separator
            | Role::Slider
    )
}

/// WAI-ARIA 1.2 §5.2.6 allowed accessibility child roles, restricted to the
/// roles this crate maps. Used by the `none`/`presentation` inheritance rule:
/// only children that complete the presentational element's semantics inherit
/// `none`.
fn allowed_child_role(parent: Role, child: Option<Role>) -> bool {
    let Some(child) = child else {
        return false;
    };
    match parent {
        Role::List => matches!(child, Role::ListItem),
        Role::Table => matches!(child, Role::Row | Role::RowGroup),
        Role::RowGroup => matches!(child, Role::Row),
        Role::Row => matches!(child, Role::Cell | Role::ColumnHeader | Role::RowHeader),
        Role::Listbox => matches!(child, Role::Option),
        _ => false,
    }
}

/// Whether the element is focusable, which WAI-ARIA §9.3 treats as a
/// presentational-role conflict.
///
/// Approximates the HTML "focusable area" rules: a valid `tabindex`, an
/// editing host, or a natively focusable element that is neither disabled nor
/// inert.
fn is_focusable(node: &SnapshotNode) -> bool {
    if attribute(node, "inert").is_some() || is_disabled(node) {
        return false;
    }
    if attribute(node, "tabindex").is_some_and(|value| value.trim().parse::<i32>().is_ok()) {
        return true;
    }
    if is_editing_host(node) {
        return true;
    }
    has_native_focus(node)
}

/// HTML §4.10.18: `disabled` only applies to form controls and their option
/// groups.
fn is_disabled(node: &SnapshotNode) -> bool {
    const DISABLEABLE: &[&str] = &[
        "button", "fieldset", "input", "optgroup", "option", "select", "textarea",
    ];
    DISABLEABLE.iter().any(|name| local_eq(node, name)) && attribute(node, "disabled").is_some()
}

fn is_editing_host(node: &SnapshotNode) -> bool {
    attribute(node, "contenteditable").is_some_and(|value| {
        !value.eq_ignore_ascii_case("false") && !value.eq_ignore_ascii_case("inherit")
    })
}

fn has_native_focus(node: &SnapshotNode) -> bool {
    if local_eq(node, "a") || local_eq(node, "area") {
        return attribute(node, "href").is_some_and(|href| !href.is_empty());
    }
    if local_eq(node, "input") {
        return attribute(node, "type").is_none_or(|kind| !kind.eq_ignore_ascii_case("hidden"));
    }
    if local_eq(node, "button")
        || local_eq(node, "select")
        || local_eq(node, "textarea")
        || local_eq(node, "iframe")
        || local_eq(node, "summary")
    {
        return true;
    }
    if local_eq(node, "audio") || local_eq(node, "video") {
        return attribute(node, "controls").is_some();
    }
    false
}

/// Whether a landmark-conditional element keeps its role. HTML-AAM makes
/// `section` a region, `form` a form landmark, and a scoped `aside`
/// complementary only when the element has an accessible name.
fn keeps_landmark_role(forest: &Forest<'_>, id: u32, role: Role) -> bool {
    let Some(node) = forest.node(id) else {
        return false;
    };
    let conditional = (local_eq(node, "section") && matches!(role, Role::Region))
        || (local_eq(node, "form") && matches!(role, Role::Form))
        || (local_eq(node, "aside")
            && matches!(role, Role::Complementary)
            && aside_needs_name(forest, id));
    if !conditional {
        return true;
    }
    // The conditional roles never take name from content, so the answer is
    // the same whether the role is kept or flattened.
    !accessible_name(forest, id).text.is_empty()
}

/// Ids hidden by the `hidden` attribute or `aria-hidden="true"` on
/// themselves or any ancestor. `forest.order` is preorder, so a parent is
/// always visited before its children.
fn hidden_subtrees(forest: &Forest<'_>) -> BTreeSet<u32> {
    let mut hidden = BTreeSet::new();
    for id in &forest.order {
        let Some(node) = forest.node(*id) else {
            continue;
        };
        let parent_hidden = node.parent.is_some_and(|parent| hidden.contains(&parent));
        if parent_hidden || is_hidden(node) {
            hidden.insert(*id);
        }
    }
    hidden
}

/// JSON snapshot the devtools panel reads.
///
/// `{"tree":[{"id":1,"role":"button","name":"Save","text":"Save",
/// "description":"","level":0,"children":[]}]}`.
/// `level` is `0` unless `role` is `heading`.
#[must_use]
pub fn panel_json(tree: &[AccessibleNode]) -> String {
    let mut out = String::from("{\"tree\":[");
    for (index, node) in tree.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        push_node(&mut out, node);
    }
    out.push_str("]}");
    out
}

fn push_node(out: &mut String, node: &AccessibleNode) {
    out.push_str("{\"id\":");
    out.push_str(&node.id.to_string());
    out.push_str(",\"role\":\"");
    out.push_str(node.role.name());
    out.push_str("\",\"name\":\"");
    push_escaped(out, &node.name);
    out.push_str("\",\"text\":\"");
    push_escaped(out, &node.text);
    out.push_str("\",\"description\":\"");
    push_escaped(out, &node.description);
    out.push_str("\",\"level\":");
    out.push_str(&node.role.level().unwrap_or(0).to_string());
    out.push_str(",\"children\":[");
    for (index, child) in node.children.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        push_node(out, child);
    }
    out.push_str("]}");
}

fn push_hex_escape(out: &mut String, code: u32) {
    out.push_str("\\u");
    for shift in [12, 8, 4, 0] {
        let nibble = (code >> shift) & 0x0f;
        let index = usize::try_from(nibble).unwrap_or(0);
        out.push(char::from(b"0123456789abcdef"[index]));
    }
}

fn push_escaped(out: &mut String, text: &str) {
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other if other.is_control() => push_hex_escape(out, u32::from(other)),
            other => out.push(other),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{AccessibleNode, accessibility_tree, panel_json};
    use crate::role::Role;
    use crate::snapshot::{Attribute, Snapshot, SnapshotNode};

    fn attribute(name: &str, value: &str) -> Attribute {
        Attribute {
            name: name.to_owned(),
            value: value.to_owned(),
        }
    }

    fn element(
        id: u32,
        parent: Option<u32>,
        local_name: &str,
        attributes: &[(&str, &str)],
    ) -> SnapshotNode {
        SnapshotNode {
            id,
            parent,
            local_name: local_name.to_owned(),
            attributes: attributes
                .iter()
                .map(|(name, value)| attribute(name, value))
                .collect(),
            text: String::new(),
        }
    }

    fn text(id: u32, parent: u32, value: &str) -> SnapshotNode {
        SnapshotNode {
            id,
            parent: Some(parent),
            local_name: "#text".to_owned(),
            attributes: Vec::new(),
            text: value.to_owned(),
        }
    }

    fn tree_of(nodes: Vec<SnapshotNode>) -> Vec<AccessibleNode> {
        let snapshot = Snapshot::new(nodes);
        assert!(snapshot.is_ok(), "test snapshots are valid by construction");
        match snapshot {
            Ok(snapshot) => accessibility_tree(&snapshot),
            Err(_) => Vec::new(),
        }
    }

    /// Preorder ids of a forest of nodes.
    fn ids(nodes: &[AccessibleNode]) -> Vec<u32> {
        let mut ids = Vec::new();
        let mut pending: Vec<&AccessibleNode> = nodes.iter().rev().collect();
        while let Some(node) = pending.pop() {
            ids.push(node.id);
            for child in node.children.iter().rev() {
                pending.push(child);
            }
        }
        ids
    }

    // --- Presentational roles conflict resolution (WAI-ARIA 1.2 §9.3) ---

    #[test]
    fn presentational_role_loses_to_focus_and_global_aria() {
        // A focusable `a` keeps its implicit link role, and a global ARIA
        // property keeps the heading and its description.
        let tree = tree_of(vec![
            element(1, None, "a", &[("href", "/x"), ("role", "none")]),
            text(2, 1, "Home"),
            element(
                3,
                None,
                "h2",
                &[("role", "none"), ("aria-describedby", "hint")],
            ),
            text(4, 3, "Title"),
            element(5, None, "span", &[("id", "hint")]),
            text(6, 5, "More"),
        ]);
        assert_eq!(ids(&tree), vec![1, 3]);
        assert_eq!(tree[0].role, Role::Link);
        // `AccName` still keys its content step off the context-free mapped
        // role, so a promoted presentational element exposes its text but no
        // content-derived name; see the module note on that residual.
        assert_eq!(tree[0].name, "");
        assert_eq!(tree[0].text, "Home");
        assert_eq!(tree[1].role, Role::Heading { level: 2 });
        assert_eq!(tree[1].name, "");
        assert_eq!(tree[1].text, "Title");
        assert_eq!(tree[1].description, "More");
    }

    #[test]
    fn presentational_role_without_conflict_is_ignored() {
        let tree = tree_of(vec![
            element(1, None, "div", &[("role", "group")]),
            element(2, Some(1), "h2", &[("role", "none")]),
            text(3, 2, "Hidden heading"),
        ]);
        assert_eq!(ids(&tree), vec![1]);
        assert_eq!(tree[0].role, Role::Group);
        assert_eq!(tree[0].children.len(), 0);
        assert_eq!(tree[0].text, "Hidden heading");
    }

    // --- Presentational Role Inheritance (`none` role) ---

    #[test]
    fn presentational_inheritance_removes_list_and_table_structure() {
        let tree = tree_of(vec![
            element(1, None, "div", &[("role", "group")]),
            element(2, Some(1), "ul", &[("role", "none")]),
            element(3, Some(2), "li", &[]),
            text(4, 3, "alpha "),
            element(5, Some(2), "li", &[]),
            text(6, 5, "beta "),
            element(7, Some(1), "table", &[("role", "presentation")]),
            element(8, Some(7), "tbody", &[]),
            element(9, Some(8), "tr", &[]),
            element(10, Some(9), "td", &[]),
            text(11, 10, "cell"),
        ]);
        assert_eq!(ids(&tree), vec![1]);
        assert_eq!(tree[0].text, "alpha beta cell");
    }

    #[test]
    fn explicit_child_role_escapes_presentational_inheritance() {
        let tree = tree_of(vec![
            element(1, None, "ul", &[("role", "none")]),
            element(2, Some(1), "li", &[("role", "listitem")]),
            text(3, 2, "kept"),
            element(4, Some(1), "li", &[]),
            text(5, 4, "dropped"),
        ]);
        assert_eq!(ids(&tree), vec![2]);
        assert_eq!(tree[0].role, Role::ListItem);
        assert_eq!(tree[0].text, "kept");
    }

    #[test]
    fn nested_list_inside_presentational_list_stays_intact() {
        let tree = tree_of(vec![
            element(1, None, "ul", &[("role", "none")]),
            element(2, Some(1), "li", &[]),
            element(3, Some(2), "ul", &[]),
            element(4, Some(3), "li", &[]),
            text(5, 4, "nested"),
        ]);
        assert_eq!(ids(&tree), vec![3, 4]);
        assert_eq!(tree[0].role, Role::List);
        assert_eq!(tree[0].children[0].role, Role::ListItem);
    }

    // --- Children presentational (WAI-ARIA 1.2 §5.2.9 / §7.1) ---

    #[test]
    fn children_presentational_hides_descendants_but_keeps_their_text() {
        let tree = tree_of(vec![
            element(1, None, "button", &[]),
            element(2, Some(1), "h2", &[]),
            text(3, 2, "Save file"),
        ]);
        assert_eq!(ids(&tree), vec![1]);
        assert_eq!(tree[0].role, Role::Button);
        assert_eq!(tree[0].name, "Save file");
        assert_eq!(tree[0].text, "Save file");
        assert_eq!(tree[0].children.len(), 0);
    }

    #[test]
    fn children_presentational_exempts_focusable_and_explicit_roles() {
        let tree = tree_of(vec![
            element(1, None, "div", &[("role", "img")]),
            element(2, Some(1), "h2", &[]),
            text(3, 2, "Chart"),
            element(4, Some(1), "button", &[]),
            text(5, 4, "Action"),
            element(6, Some(1), "span", &[("role", "link")]),
            text(7, 6, "Details"),
        ]);
        assert_eq!(ids(&tree), vec![1, 4, 6]);
        assert_eq!(tree[0].role, Role::Image);
        assert_eq!(tree[0].name, "");
        assert_eq!(tree[0].text, "Chart");
        assert_eq!(tree[0].children[0].role, Role::Button);
        assert_eq!(tree[0].children[1].role, Role::Link);
    }

    // --- aria-owns (WAI-ARIA 1.2 §7.3) ---

    #[test]
    fn aria_owns_appends_owned_children_in_idref_order() {
        // WAI-ARIA §7.3 example 52: the list has four accessibility children.
        let tree = tree_of(vec![
            element(
                1,
                None,
                "div",
                &[("role", "list"), ("aria-owns", "child3 child4")],
            ),
            element(2, Some(1), "div", &[("role", "listitem")]),
            text(3, 2, "one"),
            element(4, Some(1), "div", &[]),
            element(5, Some(4), "div", &[("role", "listitem")]),
            text(6, 5, "two"),
            element(7, None, "div", &[("id", "child3"), ("role", "listitem")]),
            text(8, 7, "three"),
            element(9, None, "div", &[("id", "child4")]),
            element(10, Some(9), "div", &[("role", "listitem")]),
            text(11, 10, "four"),
        ]);
        assert_eq!(ids(&tree), vec![1, 2, 5, 7, 10]);
        assert_eq!(tree[0].role, Role::List);
        let texts: Vec<&str> = tree[0]
            .children
            .iter()
            .map(|node| node.text.as_str())
            .collect();
        assert_eq!(texts, ["one", "two", "three", "four"]);
    }

    #[test]
    fn aria_owns_reparents_out_of_the_dom_parent() {
        // WAI-ARIA §7.3 example 53: the hidden listitem is excluded and the
        // second list owns the reparented one.
        let tree = tree_of(vec![
            element(1, None, "div", &[("role", "list")]),
            element(
                2,
                Some(1),
                "div",
                &[("role", "listitem"), ("aria-hidden", "true")],
            ),
            text(3, 2, "excluded"),
            element(
                4,
                Some(1),
                "div",
                &[("id", "reparented"), ("role", "listitem")],
            ),
            text(5, 4, "Reparented"),
            element(
                6,
                None,
                "div",
                &[("role", "list"), ("aria-owns", "reparented")],
            ),
        ]);
        assert_eq!(ids(&tree), vec![1, 6, 4]);
        assert_eq!(tree[0].children.len(), 0);
        assert_eq!(tree[1].children[0].text, "Reparented");
    }

    #[test]
    fn aria_owns_skips_unknown_self_and_cycles() {
        // `missing` and the self reference are dropped. The two groups own
        // each other, so the loop-closing edge is dropped and both keep
        // their DOM position.
        let tree = tree_of(vec![
            element(
                1,
                None,
                "div",
                &[("id", "a"), ("role", "group"), ("aria-owns", "missing 1 b")],
            ),
            element(
                2,
                Some(1),
                "div",
                &[("id", "b"), ("role", "group"), ("aria-owns", "a")],
            ),
        ]);
        assert_eq!(ids(&tree), vec![1, 2]);
    }

    #[test]
    fn ignored_owner_attaches_to_nearest_exposed_ancestor() {
        let tree = tree_of(vec![
            element(1, None, "div", &[("role", "list")]),
            element(2, Some(1), "div", &[("aria-owns", "t")]),
            element(3, None, "div", &[("id", "t"), ("role", "listitem")]),
            text(4, 3, "owned"),
        ]);
        assert_eq!(ids(&tree), vec![1, 3]);
        assert_eq!(tree[0].children[0].text, "owned");
    }

    // --- Text alternative propagation ---

    #[test]
    fn ignored_children_contribute_text_in_tree_order() {
        let tree = tree_of(vec![
            element(1, None, "div", &[("role", "list")]),
            element(2, Some(1), "div", &[("role", "listitem")]),
            text(3, 2, "one"),
            text(4, 1, " and "),
            element(5, Some(1), "span", &[]),
            text(6, 5, "two"),
        ]);
        assert_eq!(tree[0].text, "and two");
        assert_eq!(tree[0].children[0].text, "one");
    }

    #[test]
    fn propagated_text_is_flattened_per_accname() {
        let tree = tree_of(vec![
            element(1, None, "div", &[("role", "listitem")]),
            text(2, 1, "  padded\t\ntext  "),
        ]);
        assert_eq!(tree[0].name, "");
        assert_eq!(tree[0].text, "padded text");
    }

    #[test]
    fn hidden_subtrees_contribute_no_text_and_cannot_be_owned() {
        let tree = tree_of(vec![
            element(1, None, "div", &[("role", "group"), ("aria-owns", "gone")]),
            element(
                2,
                Some(1),
                "div",
                &[("id", "gone"), ("role", "button"), ("aria-hidden", "true")],
            ),
            text(3, 2, "secret"),
            element(4, Some(1), "span", &[("hidden", "")]),
            text(5, 4, "hidden text"),
        ]);
        assert_eq!(ids(&tree), vec![1]);
        assert_eq!(tree[0].text, "");
    }

    #[test]
    fn deep_ignored_chain_flattens_without_recursion() {
        let mut nodes = vec![element(1, None, "div", &[("role", "group")])];
        for id in 2..=4096 {
            nodes.push(element(id, Some(id - 1), "span", &[]));
        }
        nodes.push(text(5000, 4096, "deep"));
        let tree = tree_of(nodes);
        assert_eq!(ids(&tree), vec![1]);
        assert_eq!(tree[0].text, "deep");
    }

    // --- Devtools JSON ---

    #[test]
    fn panel_json_includes_propagated_text() {
        let tree = tree_of(vec![
            element(1, None, "ul", &[]),
            element(2, Some(1), "li", &[]),
            text(3, 2, "one"),
        ]);
        let json = panel_json(&tree);
        assert!(json.contains("\"name\":\"\",\"text\":\"one\""), "{json}");
        assert!(json.contains("\"role\":\"list\""), "{json}");
    }
}
