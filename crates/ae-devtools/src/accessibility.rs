use super::{
    AccessibleNode, BTreeSet, INVALID_PARAMS, Json, SERVER_ERROR, Session, Toggle,
    accessibility_tree, missing_node_id, node_id, rpc_error, rpc_ok,
};

impl Session {
    pub(super) fn cdp_accessibility_full(&self) -> Json {
        let tree = accessibility_tree(&self.snapshot);
        Json::object([("nodes", Json::Array(all_ax_nodes(&tree)))])
    }

    pub(super) fn cdp_accessibility_partial(&self, request: &Json, id: Json) -> Json {
        let handle = node_id(request).or_else(|| {
            request
                .params_field("objectId")
                .and_then(Json::as_str)
                .and_then(|object| object.strip_prefix("node-"))
                .and_then(|digits| digits.parse::<u64>().ok())
        });
        let Some(handle) = handle else {
            return rpc_error(
                id,
                INVALID_PARAMS,
                "Accessibility.getPartialAXTree requires nodeId, backendNodeId, or objectId",
            );
        };
        let tree = accessibility_tree(&self.snapshot);
        let fetch_relatives = request
            .params_field("fetchRelatives")
            .and_then(Json::as_bool)
            .unwrap_or(true);
        let mut selected = BTreeSet::new();
        if let Some(entry) = flatten_ax(&tree)
            .into_iter()
            .find(|(_, _, node)| u64::from(node.id) == handle)
        {
            let node_id = entry.2.id;
            selected.insert(node_id);
            if fetch_relatives {
                for (id, parent, _) in flatten_ax(&tree) {
                    if id == node_id {
                        let mut cursor = parent;
                        while let Some(current) = cursor {
                            selected.insert(current);
                            cursor = flatten_ax(&tree)
                                .into_iter()
                                .find(|(id, _, _)| *id == current)
                                .and_then(|(_, parent, _)| parent);
                        }
                    }
                }
                for (id, _, _) in flatten_ax(&tree) {
                    if ax_descendant(&tree, node_id, id) {
                        selected.insert(id);
                    }
                }
            }
        }
        let nodes = all_ax_nodes_filtered(&tree, &selected);
        rpc_ok(id, Json::object([("nodes", Json::Array(nodes))]))
    }

    pub(super) fn cdp_accessibility_root(&self, id: Json) -> Json {
        let tree = accessibility_tree(&self.snapshot);
        let Some(root) = tree.first() else {
            return rpc_error(id, SERVER_ERROR, "Accessibility.getRootAXNode: empty tree");
        };
        rpc_ok(id, Json::object([("node", ax_node_json(root, None))]))
    }

    pub(super) fn cdp_accessibility_ancestors(&self, request: &Json, id: Json) -> Json {
        let Some(handle) = node_id(request) else {
            return missing_node_id(id, "Accessibility.getAXNodeAndAncestors");
        };
        let tree = accessibility_tree(&self.snapshot);
        let flat = flatten_ax(&tree);
        let Some((_, mut parent, _)) = flat
            .iter()
            .find(|(_, _, node)| u64::from(node.id) == handle)
            .copied()
        else {
            return rpc_ok(id, Json::object([("nodes", Json::Array(Vec::new()))]));
        };
        let mut path = vec![u32::try_from(handle).unwrap_or(u32::MAX)];
        while let Some(current) = parent {
            path.push(current);
            parent = flat
                .iter()
                .find(|(id, _, _)| *id == current)
                .and_then(|(_, parent, _)| *parent);
        }
        path.reverse();
        let nodes = all_ax_nodes_filtered(&tree, &path.into_iter().collect());
        rpc_ok(id, Json::object([("nodes", Json::Array(nodes))]))
    }

    pub(super) fn cdp_accessibility_query(&self, request: &Json, id: Json) -> Json {
        let accessible_name = request
            .params_field("accessibleName")
            .and_then(Json::as_str)
            .map(str::to_ascii_lowercase);
        let role = request
            .params_field("role")
            .and_then(Json::as_str)
            .map(str::to_ascii_lowercase);
        if accessible_name.is_none() && role.is_none() {
            return rpc_error(
                id,
                INVALID_PARAMS,
                "Accessibility.queryAXTree requires accessibleName or role",
            );
        }
        let tree = accessibility_tree(&self.snapshot);
        let mut selected = BTreeSet::new();
        for (node_id, _, node) in flatten_ax(&tree) {
            if accessible_name
                .as_deref()
                .is_some_and(|needle| !node.name.to_ascii_lowercase().contains(needle))
            {
                continue;
            }
            if role
                .as_deref()
                .is_some_and(|expected| node.role.name() != expected)
            {
                continue;
            }
            selected.insert(node_id);
        }
        let nodes = all_ax_nodes_filtered(&tree, &selected);
        rpc_ok(id, Json::object([("nodes", Json::Array(nodes))]))
    }

    pub(super) fn cdp_accessibility_children(&self, request: &Json, id: Json) -> Json {
        let Some(node_id_str) = request.params_field("nodeId").and_then(Json::as_str) else {
            return rpc_error(
                id,
                INVALID_PARAMS,
                "Accessibility.getChildAXNodes requires params.nodeId",
            );
        };
        let Some(raw_id) = node_id_str
            .strip_prefix("ax-")
            .and_then(|digits| digits.parse::<u32>().ok())
        else {
            return rpc_error(
                id,
                INVALID_PARAMS,
                "Accessibility.getChildAXNodes: invalid nodeId",
            );
        };
        let tree = accessibility_tree(&self.snapshot);
        let flat = flatten_ax(&tree);
        let Some((_, _, node)) = flat.iter().find(|(nid, _, _)| *nid == raw_id) else {
            return rpc_error(
                id,
                SERVER_ERROR,
                &format!("Accessibility.getChildAXNodes: node {node_id_str} not found"),
            );
        };
        let children: Vec<Json> = node
            .children
            .iter()
            .map(|child| ax_node_json(child, Some(raw_id)))
            .collect();
        rpc_ok(id, Json::object([("nodes", Json::Array(children))]))
    }
}

fn flatten_ax(tree: &[AccessibleNode]) -> Vec<(u32, Option<u32>, &AccessibleNode)> {
    let mut flat = Vec::new();
    let mut stack: Vec<(&AccessibleNode, Option<u32>)> =
        tree.iter().rev().map(|node| (node, None)).collect();
    while let Some((node, parent)) = stack.pop() {
        flat.push((node.id, parent, node));
        for child in node.children.iter().rev() {
            stack.push((child, Some(node.id)));
        }
    }
    flat
}

fn ax_descendant(tree: &[AccessibleNode], ancestor: u32, target: u32) -> bool {
    let flat = flatten_ax(tree);
    let mut cursor = flat
        .iter()
        .find(|(id, _, _)| *id == target)
        .and_then(|(_, parent, _)| *parent);
    while let Some(current) = cursor {
        if current == ancestor {
            return true;
        }
        cursor = flat
            .iter()
            .find(|(id, _, _)| *id == current)
            .and_then(|(_, parent, _)| *parent);
    }
    false
}

fn ax_property(name: &str, kind: &str, value: Json) -> Json {
    Json::object([
        ("name", Json::string(name)),
        (
            "value",
            Json::object([("type", Json::string(kind)), ("value", value)]),
        ),
    ])
}

fn ax_toggle_value(toggle: Toggle) -> &'static str {
    match toggle {
        Toggle::True => "true",
        Toggle::False => "false",
        Toggle::Mixed => "mixed",
    }
}

#[allow(clippy::too_many_lines)]
fn ax_node_json(node: &AccessibleNode, parent: Option<u32>) -> Json {
    let mut fields = vec![
        (
            "nodeId".to_owned(),
            Json::string(&format!("ax-{}", node.id)),
        ),
        ("ignored".to_owned(), Json::Bool(false)),
        (
            "role".to_owned(),
            Json::object([
                ("type", Json::string("role")),
                ("value", Json::string(node.role.name())),
            ]),
        ),
        ("backendDOMNodeId".to_owned(), Json::number(&node.id)),
        ("frameId".to_owned(), Json::string("aux-frame-1")),
        (
            "childIds".to_owned(),
            Json::Array(
                node.children
                    .iter()
                    .map(|child| Json::string(&format!("ax-{}", child.id)))
                    .collect(),
            ),
        ),
    ];
    if let Some(parent) = parent {
        fields.push(("parentId".to_owned(), Json::string(&format!("ax-{parent}"))));
    }
    if !node.name.is_empty() {
        fields.push((
            "name".to_owned(),
            Json::object([
                ("type", Json::string("computedString")),
                ("value", Json::string(&node.name)),
            ]),
        ));
    }
    if !node.description.is_empty() {
        fields.push((
            "description".to_owned(),
            Json::object([
                ("type", Json::string("computedString")),
                ("value", Json::string(&node.description)),
            ]),
        ));
    }
    let mut properties = Vec::new();
    if node.states.checked.is_some() {
        properties.push(ax_property(
            "checked",
            "tristate",
            Json::string(ax_toggle_value(
                node.states.checked.unwrap_or(Toggle::False),
            )),
        ));
    }
    if let Some(pressed) = node.states.pressed {
        properties.push(ax_property(
            "pressed",
            "tristate",
            Json::string(ax_toggle_value(pressed)),
        ));
    }
    if let Some(expanded) = node.states.expanded {
        properties.push(ax_property("expanded", "boolean", Json::Bool(expanded)));
    }
    if let Some(selected) = node.states.selected {
        properties.push(ax_property("selected", "boolean", Json::Bool(selected)));
    }
    if node.states.disabled {
        properties.push(ax_property("disabled", "boolean", Json::Bool(true)));
    }
    if node.states.required {
        properties.push(ax_property("required", "boolean", Json::Bool(true)));
    }
    if node.states.readonly {
        properties.push(ax_property("readonly", "boolean", Json::Bool(true)));
    }
    if node.states.modal {
        properties.push(ax_property("modal", "boolean", Json::Bool(true)));
    }
    if node.states.busy {
        properties.push(ax_property("busy", "boolean", Json::Bool(true)));
    }
    if node.states.multiple {
        properties.push(ax_property("multiselectable", "boolean", Json::Bool(true)));
    }
    if node.states.focusable {
        properties.push(ax_property("focusable", "boolean", Json::Bool(true)));
    }
    if let Some(current) = &node.states.current {
        properties.push(ax_property("current", "string", Json::string(current)));
    }
    if let Some(live) = &node.states.live {
        properties.push(ax_property("live", "string", Json::string(live)));
    }
    if let Some(invalid) = node.states.invalid {
        properties.push(ax_property(
            "invalid",
            "string",
            Json::string(match invalid {
                ae_a11y::Invalid::True => "true",
                ae_a11y::Invalid::Grammar => "grammar",
                ae_a11y::Invalid::Spelling => "spelling",
            }),
        ));
    }
    fields.push(("properties".to_owned(), Json::Array(properties)));
    Json::Object(fields)
}

fn all_ax_nodes(tree: &[AccessibleNode]) -> Vec<Json> {
    flatten_ax(tree)
        .into_iter()
        .map(|(_, parent, node)| ax_node_json(node, parent))
        .collect()
}

fn all_ax_nodes_filtered(tree: &[AccessibleNode], selected: &BTreeSet<u32>) -> Vec<Json> {
    flatten_ax(tree)
        .into_iter()
        .filter(|(id, _, _)| selected.contains(id))
        .map(|(_, parent, node)| ax_node_json(node, parent))
        .collect()
}
