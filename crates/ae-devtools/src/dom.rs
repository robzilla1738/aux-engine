use super::{
    BTreeMap, DocumentBridge, DomHostError, INVALID_PARAMS, Json, RuntimeNode, SERVER_ERROR,
    Session, Snapshot, SnapshotNode, missing_param, rpc_error, rpc_ok, string_param,
};

impl Session {
    pub(super) fn document_root(&mut self) -> Result<Json, DomHostError> {
        match &mut self.document {
            Some(bridge) => {
                let root = bridge.document();
                bridge_node(bridge.as_mut(), root)
            }
            None => Ok(snapshot_document(&self.snapshot)),
        }
    }

    pub(super) fn cdp_query_selector(&mut self, request: &Json, id: Json) -> Json {
        const METHOD: &str = "DOM.querySelector";
        let Some(scope) = node_id(request) else {
            return missing_node_id(id, METHOD);
        };
        let Some(selector) = string_param(request, "selector") else {
            return missing_param(id, METHOD, "selector");
        };
        let Some(bridge) = self.document.as_deref_mut() else {
            return no_document(id);
        };
        match bridge.query_selector(scope, selector) {
            Ok(found) => rpc_ok(
                id,
                Json::object([("nodeId", Json::number(&found.unwrap_or(0)))]),
            ),
            Err(error) => dom_error(id, METHOD, &error),
        }
    }

    pub(super) fn cdp_query_selector_all(&mut self, request: &Json, id: Json) -> Json {
        const METHOD: &str = "DOM.querySelectorAll";
        let Some(scope) = node_id(request) else {
            return missing_node_id(id, METHOD);
        };
        let Some(selector) = string_param(request, "selector") else {
            return missing_param(id, METHOD, "selector");
        };
        let Some(bridge) = self.document.as_deref_mut() else {
            return no_document(id);
        };
        match bridge.query_selector_all(scope, selector) {
            Ok(found) => rpc_ok(
                id,
                Json::object([(
                    "nodeIds",
                    Json::Array(found.iter().map(Json::number).collect()),
                )]),
            ),
            Err(error) => dom_error(id, METHOD, &error),
        }
    }

    pub(super) fn cdp_outer_html(&mut self, request: &Json, id: Json) -> Json {
        const METHOD: &str = "DOM.getOuterHTML";
        let Some(handle) = node_id(request) else {
            return missing_node_id(id, METHOD);
        };
        let Some(bridge) = self.document.as_deref_mut() else {
            return no_document(id);
        };
        match bridge.outer_html(handle) {
            Ok(html) => rpc_ok(id, Json::object([("outerHTML", Json::string(&html))])),
            Err(error) => dom_error(id, METHOD, &error),
        }
    }

    pub(super) fn cdp_set_attribute_value(&mut self, request: &Json, id: Json) -> Json {
        const METHOD: &str = "DOM.setAttributeValue";
        let Some(handle) = node_id(request) else {
            return missing_node_id(id, METHOD);
        };
        let Some(name) = string_param(request, "name") else {
            return missing_param(id, METHOD, "name");
        };
        let Some(value) = string_param(request, "value") else {
            return missing_param(id, METHOD, "value");
        };
        let Some(bridge) = self.document.as_deref_mut() else {
            return no_document(id);
        };
        match bridge.set_attribute(handle, name, value) {
            Ok(()) => rpc_ok(id, Json::Object(Vec::new())),
            Err(error) => dom_error(id, METHOD, &error),
        }
    }

    pub(super) fn cdp_remove_node(&mut self, request: &Json, id: Json) -> Json {
        const METHOD: &str = "DOM.removeNode";
        let Some(handle) = node_id(request) else {
            return missing_node_id(id, METHOD);
        };
        let Some(bridge) = self.document.as_deref_mut() else {
            return no_document(id);
        };
        let parent = match bridge.parent(handle) {
            Ok(Some(parent)) => parent,
            // Spec: CDP cannot remove the document, and a detached node has no
            // parent to remove it from.
            Ok(None) => {
                return rpc_error(
                    id,
                    SERVER_ERROR,
                    &format!("{METHOD}: node {handle} has no parent"),
                );
            }
            Err(error) => return dom_error(id, METHOD, &error),
        };
        match bridge.remove_child(parent, handle) {
            Ok(()) => rpc_ok(id, Json::Object(Vec::new())),
            Err(error) => dom_error(id, METHOD, &error),
        }
    }

    pub(super) fn cdp_request_child_nodes(&mut self, request: &Json, id: Json) -> Json {
        const METHOD: &str = "DOM.requestChildNodes";
        let Some(handle) = node_id(request) else {
            return missing_node_id(id, METHOD);
        };
        let Ok(depth) = child_depth(request) else {
            return rpc_error(
                id,
                INVALID_PARAMS,
                "DOM.requestChildNodes params.depth must be -1 or a positive integer",
            );
        };
        let collected = match self.document.as_deref_mut() {
            Some(bridge) => collect_children(bridge, handle, depth),
            None => return no_document(id),
        };
        match collected {
            Ok(nodes) => {
                self.push_event(child_nodes_event(handle, nodes));
                rpc_ok(id, Json::Object(Vec::new()))
            }
            Err(error) => dom_error(id, METHOD, &error),
        }
    }

    pub(super) fn cdp_dom_get_attributes(&mut self, request: &Json, id: Json) -> Json {
        let Some(handle) = node_id(request) else {
            return missing_node_id(id, "DOM.getAttributes");
        };
        if let Some(bridge) = self.document.as_deref_mut() {
            return match bridge.node(handle) {
                Ok(node) => rpc_ok(
                    id,
                    Json::object([("attributes", attribute_pairs(node.attributes))]),
                ),
                Err(error) => dom_error(id, "DOM.getAttributes", &error),
            };
        }
        let Some(node) = self
            .snapshot
            .nodes()
            .iter()
            .find(|node| u64::from(node.id) == handle)
        else {
            return rpc_error(
                id,
                SERVER_ERROR,
                &format!("DOM.getAttributes: node {handle} not found"),
            );
        };
        rpc_ok(id, Json::object([("attributes", attribute_list(node))]))
    }

    pub(super) fn cdp_dom_describe_node(&mut self, request: &Json, id: Json) -> Json {
        let Some(handle) = node_id(request) else {
            return missing_node_id(id, "DOM.describeNode");
        };
        if let Some(bridge) = self.document.as_deref_mut() {
            return match bridge_node(bridge, handle) {
                Ok(node) => rpc_ok(id, Json::object([("node", node)])),
                Err(error) => dom_error(id, "DOM.describeNode", &error),
            };
        }
        let snapshot = self.snapshot.clone();
        match snapshot_subtree_json(&snapshot, handle) {
            Some(node) => rpc_ok(id, Json::object([("node", node)])),
            None => rpc_error(
                id,
                SERVER_ERROR,
                &format!("DOM.describeNode: node {handle} not found"),
            ),
        }
    }

    pub(super) fn cdp_dom_push_nodes(request: &Json, id: Json) -> Json {
        let Some(Json::Array(items)) = request.params_field("backendNodeIds") else {
            return missing_param(id, "DOM.pushNodesByBackendIdsToFrontend", "backendNodeIds");
        };
        let mut node_ids = Vec::new();
        for item in items {
            let Some(handle) = json_u64(item) else {
                return rpc_error(
                    id,
                    INVALID_PARAMS,
                    "DOM.pushNodesByBackendIdsToFrontend backendNodeIds must be numbers",
                );
            };
            node_ids.push(Json::number(&handle));
        }
        rpc_ok(id, Json::object([("nodeIds", Json::Array(node_ids))]))
    }

    pub(super) fn cdp_dom_focus(&mut self, request: &Json, id: Json) -> Json {
        let Some(handle) = node_id(request) else {
            return missing_node_id(id, "DOM.focus");
        };
        let exists = if let Some(bridge) = self.document.as_deref_mut() {
            bridge.node(handle).is_ok()
        } else {
            self.snapshot
                .nodes()
                .iter()
                .any(|node| u64::from(node.id) == handle)
        };
        if exists {
            rpc_ok(id, Json::object([]))
        } else {
            rpc_error(
                id,
                SERVER_ERROR,
                &format!("DOM.focus: node {handle} not found"),
            )
        }
    }

    pub(super) fn cdp_dom_perform_search(&mut self, request: &Json, id: Json) -> Json {
        let Some(query) = request.params_field("query").and_then(Json::as_str) else {
            return missing_param(id, "DOM.performSearch", "query");
        };
        let needle = query.to_ascii_lowercase();
        let mut results = Vec::new();
        if let Some(bridge) = self.document.as_deref_mut() {
            let root = bridge.document();
            let mut stack = vec![root];
            while let Some(handle) = stack.pop() {
                let Ok(node) = bridge.node(handle) else {
                    continue;
                };
                let matched = node.node_name.to_ascii_lowercase().contains(&needle)
                    || node
                        .node_value
                        .as_deref()
                        .is_some_and(|value| value.to_ascii_lowercase().contains(&needle))
                    || node.attributes.iter().any(|(name, value)| {
                        name.to_ascii_lowercase().contains(&needle)
                            || value.to_ascii_lowercase().contains(&needle)
                    });
                if matched {
                    results.push(u32::try_from(handle).unwrap_or(u32::MAX));
                }
                for child in node.children.iter().rev() {
                    stack.push(*child);
                }
            }
        } else {
            for node in self.snapshot.nodes() {
                let matched = node.local_name.to_ascii_lowercase().contains(&needle)
                    || node.text.to_ascii_lowercase().contains(&needle)
                    || node.attributes.iter().any(|attribute| {
                        attribute.name.to_ascii_lowercase().contains(&needle)
                            || attribute.value.to_ascii_lowercase().contains(&needle)
                    });
                if matched {
                    results.push(node.id);
                }
            }
        }
        self.next_search_id = self.next_search_id.saturating_add(1);
        let search_id = format!("search-{}", self.next_search_id);
        let count = results.len();
        self.search_results.insert(search_id.clone(), results);
        rpc_ok(
            id,
            Json::object([
                ("searchId", Json::string(&search_id)),
                ("resultCount", Json::number(&count)),
            ]),
        )
    }

    pub(super) fn cdp_dom_get_search_results(&mut self, request: &Json, id: Json) -> Json {
        let Some(search_id) = request.params_field("searchId").and_then(Json::as_str) else {
            return missing_param(id, "DOM.getSearchResults", "searchId");
        };
        let Some(results) = self.search_results.get(search_id) else {
            return rpc_error(
                id,
                SERVER_ERROR,
                &format!("DOM.getSearchResults: unknown searchId {search_id}"),
            );
        };
        let from = request
            .params_field("fromIndex")
            .and_then(json_u64)
            .and_then(|value| usize::try_from(value).ok())
            .unwrap_or(0);
        let to = request
            .params_field("toIndex")
            .and_then(json_u64)
            .and_then(|value| usize::try_from(value).ok())
            .unwrap_or(results.len());
        let slice = if from <= to && from <= results.len() {
            &results[from..to.min(results.len())]
        } else {
            &[]
        };
        let node_ids: Vec<Json> = slice.iter().map(Json::number).collect();
        rpc_ok(id, Json::object([("nodeIds", Json::Array(node_ids))]))
    }

    pub(super) fn cdp_dom_discard_search_results(&mut self, request: &Json, id: Json) -> Json {
        let Some(search_id) = request.params_field("searchId").and_then(Json::as_str) else {
            return missing_param(id, "DOM.discardSearchResults", "searchId");
        };
        self.search_results.remove(search_id);
        rpc_ok(id, Json::object([]))
    }

    pub(super) fn cdp_dom_resolve_node(&mut self, request: &Json, id: Json) -> Json {
        let Some(handle) = node_id(request) else {
            return missing_node_id(id, "DOM.resolveNode");
        };
        let exists = if let Some(bridge) = self.document.as_deref_mut() {
            bridge.node(handle).is_ok()
        } else {
            self.snapshot
                .nodes()
                .iter()
                .any(|node| u64::from(node.id) == handle)
        };
        if !exists {
            return rpc_error(
                id,
                SERVER_ERROR,
                &format!("DOM.resolveNode: node {handle} not found"),
            );
        }
        rpc_ok(
            id,
            Json::object([(
                "object",
                Json::object([
                    ("type", Json::string("object")),
                    ("subtype", Json::string("node")),
                    ("className", Json::string("Node")),
                    ("description", Json::string("Node")),
                    ("objectId", Json::string(&format!("node-{handle}"))),
                ]),
            )]),
        )
    }
}

pub(super) fn snapshot_document(snapshot: &Snapshot) -> Json {
    let mut children: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    let mut roots = Vec::new();
    let mut by_id = BTreeMap::new();
    for node in snapshot.nodes() {
        by_id.insert(node.id, node);
        if let Some(parent) = node.parent {
            children.entry(parent).or_default().push(node.id);
        } else {
            roots.push(node.id);
        }
    }
    let order = preorder(&roots, &children);
    let mut built = BTreeMap::<u32, Json>::new();
    for id in order.into_iter().rev() {
        let Some(node) = by_id.get(&id) else {
            continue;
        };
        let mut nested = Vec::new();
        for child in children.get(&id).into_iter().flatten() {
            if let Some(json) = built.remove(child) {
                nested.push(json);
            }
        }
        built.insert(id, dom_node(node, nested));
    }
    let mut root_children = Vec::new();
    for id in roots {
        if let Some(json) = built.remove(&id) {
            root_children.push(json);
        }
    }
    dom_document(root_children)
}

fn preorder(roots: &[u32], children: &BTreeMap<u32, Vec<u32>>) -> Vec<u32> {
    let mut order = Vec::new();
    let mut stack: Vec<u32> = roots.iter().rev().copied().collect();
    while let Some(id) = stack.pop() {
        order.push(id);
        if let Some(kids) = children.get(&id) {
            for kid in kids.iter().rev() {
                stack.push(*kid);
            }
        }
    }
    order
}

pub(super) fn dom_document(children: Vec<Json>) -> Json {
    let count = children.len();
    Json::object([
        ("nodeId", Json::number(&0)),
        ("backendNodeId", Json::number(&0)),
        ("nodeType", Json::number(&9)),
        ("nodeName", Json::string("#document")),
        ("localName", Json::string("")),
        ("nodeValue", Json::string("")),
        ("childNodeCount", Json::number(&count)),
        ("children", Json::Array(children)),
    ])
}

pub(super) fn dom_node(node: &SnapshotNode, children: Vec<Json>) -> Json {
    if node.local_name.eq_ignore_ascii_case("#text") {
        return Json::object([
            ("nodeId", Json::number(&node.id)),
            ("backendNodeId", Json::number(&node.id)),
            ("nodeType", Json::number(&3)),
            ("nodeName", Json::string("#text")),
            ("localName", Json::string("")),
            ("nodeValue", Json::String(node.text.clone())),
            ("childNodeCount", Json::number(&0)),
            ("children", Json::Array(Vec::new())),
        ]);
    }
    let count = children.len();
    Json::object([
        ("nodeId", Json::number(&node.id)),
        ("backendNodeId", Json::number(&node.id)),
        ("nodeType", Json::number(&1)),
        (
            "nodeName",
            Json::string(&node.local_name.to_ascii_uppercase()),
        ),
        (
            "localName",
            Json::string(&node.local_name.to_ascii_lowercase()),
        ),
        ("nodeValue", Json::string("")),
        ("attributes", attribute_list(node)),
        ("childNodeCount", Json::number(&count)),
        ("children", Json::Array(children)),
    ])
}

pub(super) fn attribute_list(node: &SnapshotNode) -> Json {
    attribute_pairs(
        node.attributes
            .iter()
            .map(|attribute| (attribute.name.clone(), attribute.value.clone())),
    )
}

/// `DOM.Node` for one runtime handle. The bridge answers acyclic handles reached
/// from the document, so the walk needs no cycle guard.
fn bridge_node(bridge: &mut dyn DocumentBridge, handle: u64) -> Result<Json, DomHostError> {
    let node = bridge.node(handle)?;
    let mut children = Vec::new();
    for child in node.children.iter().copied() {
        children.push(bridge_node(bridge, child)?);
    }
    Ok(bridge_node_json(handle, &node, Some(children)))
}

/// The children `DOM.requestChildNodes` reports, as a flat list in tree order.
/// `depth` counts levels below `parent`; `-1` is the whole subtree.
///
/// Spec: CDP `DOM.requestChildNodes` returns the subtree down to `depth` in one
/// `DOM.setChildNodes` event, and each node carries its own `childNodeCount`.
fn collect_children(
    bridge: &mut dyn DocumentBridge,
    parent: u64,
    depth: i64,
) -> Result<Vec<Json>, DomHostError> {
    let mut nodes = Vec::new();
    let mut stack: Vec<(u64, i64)> = bridge
        .node(parent)?
        .children
        .iter()
        .rev()
        .map(|child| (*child, 1_i64))
        .collect();
    while let Some((handle, level)) = stack.pop() {
        let node = bridge.node(handle)?;
        if depth < 0 || level < depth {
            for child in node.children.iter().rev() {
                stack.push((*child, level + 1));
            }
        }
        nodes.push(bridge_node_json(handle, &node, None));
    }
    Ok(nodes)
}

fn child_nodes_event(parent: u64, nodes: Vec<Json>) -> Json {
    Json::object([
        ("method", Json::string("DOM.setChildNodes")),
        (
            "params",
            Json::object([
                ("parentId", Json::number(&parent)),
                ("nodes", Json::Array(nodes)),
            ]),
        ),
    ])
}

/// One `DOM.Node` object. `children` is `Some` when the caller asked for the
/// nested tree (`DOM.getDocument`) and `None` for a flat event node, which then
/// reports only `childNodeCount`.
fn bridge_node_json(handle: u64, node: &RuntimeNode, children: Option<Vec<Json>>) -> Json {
    let mut fields = vec![
        ("nodeId".to_owned(), Json::number(&handle)),
        ("backendNodeId".to_owned(), Json::number(&handle)),
        ("nodeType".to_owned(), Json::number(&node.node_type)),
        ("nodeName".to_owned(), Json::string(&node.node_name)),
        (
            "localName".to_owned(),
            Json::string(node.local_name.as_deref().unwrap_or_default()),
        ),
        (
            "nodeValue".to_owned(),
            Json::string(node.node_value.as_deref().unwrap_or_default()),
        ),
    ];
    if node.node_type == 1 {
        fields.push((
            "attributes".to_owned(),
            attribute_pairs(node.attributes.clone()),
        ));
    }
    let count = match &children {
        Some(children) => children.len(),
        None => node.children.len(),
    };
    fields.push(("childNodeCount".to_owned(), Json::number(&count)));
    if let Some(children) = children {
        fields.push(("children".to_owned(), Json::Array(children)));
    }
    Json::Object(fields)
}

/// CDP `attributes`: a flat name, value array.
fn attribute_pairs(attributes: impl IntoIterator<Item = (String, String)>) -> Json {
    let mut pairs = Vec::new();
    for (name, value) in attributes {
        pairs.push(Json::String(name));
        pairs.push(Json::String(value));
    }
    Json::Array(pairs)
}

/// CDP addresses a node by `nodeId`; this session maps that id to the bridge's
/// handle, and the two id spaces are the same, so `backendNodeId` also resolves.
pub(super) fn node_id(request: &Json) -> Option<u64> {
    let params = request.field("params")?;
    params
        .field("nodeId")
        .or_else(|| params.field("backendNodeId"))
        .and_then(json_u64)
}

fn json_u64(value: &Json) -> Option<u64> {
    match value {
        Json::Number(token) => token.parse().ok(),
        Json::Null | Json::Bool(_) | Json::String(_) | Json::Array(_) | Json::Object(_) => None,
    }
}

/// `DOM.requestChildNodes` `depth`: `-1` for the whole subtree, otherwise a
/// positive level count. Absent means the CDP default of one level.
fn child_depth(request: &Json) -> Result<i64, ()> {
    let Some(depth) = request
        .field("params")
        .and_then(|params| params.field("depth"))
    else {
        return Ok(1);
    };
    let Json::Number(token) = depth else {
        return Err(());
    };
    match token.parse::<i64>() {
        Ok(depth) if depth == -1 || depth >= 1 => Ok(depth),
        Ok(_) | Err(_) => Err(()),
    }
}

pub(super) fn missing_node_id(id: Json, method: &str) -> Json {
    rpc_error(
        id,
        INVALID_PARAMS,
        &format!("{method} requires params.nodeId"),
    )
}

fn snapshot_subtree_json(snapshot: &Snapshot, handle: u64) -> Option<Json> {
    let target = u32::try_from(handle).ok()?;
    let by_id: BTreeMap<u32, &SnapshotNode> = snapshot
        .nodes()
        .iter()
        .map(|node| (node.id, node))
        .collect();
    if !by_id.contains_key(&target) {
        return None;
    }
    let mut children: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for node in snapshot.nodes() {
        if let Some(parent) = node.parent {
            children.entry(parent).or_default().push(node.id);
        }
    }
    snapshot_subtree_build(target, &by_id, &children)
}

fn snapshot_subtree_build(
    id: u32,
    by_id: &BTreeMap<u32, &SnapshotNode>,
    children: &BTreeMap<u32, Vec<u32>>,
) -> Option<Json> {
    let node = by_id.get(&id)?;
    let nested = children
        .get(&id)
        .into_iter()
        .flatten()
        .filter_map(|child| snapshot_subtree_build(*child, by_id, children))
        .collect();
    Some(dom_node(node, nested))
}

fn no_document(id: Json) -> Json {
    rpc_error(id, SERVER_ERROR, "no runtime document attached")
}

fn dom_error(id: Json, method: &str, error: &DomHostError) -> Json {
    rpc_error(id, SERVER_ERROR, &format!("{method}: {error}"))
}
