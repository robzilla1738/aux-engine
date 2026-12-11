use crate::{DomHost, DomHostError};

/// The HTML namespace, WHATWG Infra §6.
const HTML_NAMESPACE: &str = "http://www.w3.org/1999/xhtml";

/// One node of the test tree. The iterator tests need node kind, name, and
/// child/parent edges only, so the rest of the host surface is a no-op.
#[derive(Debug)]
struct TraversalNode {
    kind: u16,
    name: String,
    text: String,
    children: Vec<u64>,
    parent: Option<u64>,
}

/// Minimal `DomHost` over a `Vec` of nodes, mirroring the shape of the
/// `dom_tests` host in `lib.rs` without its attribute and selector surface.
#[derive(Debug)]
pub(crate) struct TraversalDom {
    nodes: Vec<TraversalNode>,
}

impl TraversalDom {
    pub(crate) fn new() -> Self {
        Self {
            nodes: vec![TraversalNode {
                kind: 9,
                name: "#document".to_owned(),
                text: String::new(),
                children: Vec::new(),
                parent: None,
            }],
        }
    }

    fn any(&self, handle: u64) -> Result<usize, DomHostError> {
        usize::try_from(handle)
            .ok()
            .filter(|index| *index < self.nodes.len())
            .ok_or_else(|| DomHostError::NotFound("no such node".to_owned()))
    }

    fn allocate(&mut self, node: TraversalNode) -> u64 {
        let handle = u64::try_from(self.nodes.len()).unwrap_or(u64::MAX);
        self.nodes.push(node);
        handle
    }

    fn element(&mut self, name: &str) -> u64 {
        self.allocate(TraversalNode {
            kind: 1,
            name: name.to_ascii_lowercase(),
            text: String::new(),
            children: Vec::new(),
            parent: None,
        })
    }
}

impl DomHost for TraversalDom {
    fn create_element(&mut self, name: &str) -> Result<u64, DomHostError> {
        Ok(self.element(name))
    }

    fn create_element_ns(
        &mut self,
        _namespace: Option<&str>,
        qualified_name: &str,
    ) -> Result<u64, DomHostError> {
        let local = qualified_name
            .rsplit_once(':')
            .map_or(qualified_name, |(_, local)| local);
        Ok(self.element(local))
    }

    fn create_text(&mut self, data: &str) -> Result<u64, DomHostError> {
        Ok(self.allocate(TraversalNode {
            kind: 3,
            name: "#text".to_owned(),
            text: data.to_owned(),
            children: Vec::new(),
            parent: None,
        }))
    }

    fn create_document_fragment(&mut self) -> Result<u64, DomHostError> {
        Ok(self.allocate(TraversalNode {
            kind: 11,
            name: "#document-fragment".to_owned(),
            text: String::new(),
            children: Vec::new(),
            parent: None,
        }))
    }

    fn create_comment(&mut self, data: &str) -> Result<u64, DomHostError> {
        Ok(self.allocate(TraversalNode {
            kind: 8,
            name: "#comment".to_owned(),
            text: data.to_owned(),
            children: Vec::new(),
            parent: None,
        }))
    }

    fn create_document_type(
        &mut self,
        name: &str,
        _public_id: &str,
        _system_id: &str,
    ) -> Result<u64, DomHostError> {
        Ok(self.allocate(TraversalNode {
            kind: 10,
            name: name.to_owned(),
            text: String::new(),
            children: Vec::new(),
            parent: None,
        }))
    }

    fn append_child(&mut self, parent: u64, child: u64) -> Result<(), DomHostError> {
        let parent_index = self.any(parent)?;
        let child_index = self.any(child)?;
        if let Some(old_parent) = self.nodes[child_index].parent
            && let Ok(old_index) = self.any(old_parent)
        {
            self.nodes[old_index]
                .children
                .retain(|sibling| *sibling != child);
        }
        self.nodes[child_index].parent = Some(parent);
        self.nodes[parent_index].children.push(child);
        Ok(())
    }

    fn insert_before(
        &mut self,
        parent: u64,
        node: u64,
        _child: Option<u64>,
    ) -> Result<u64, DomHostError> {
        self.append_child(parent, node)?;
        Ok(node)
    }

    fn replace_child(&mut self, parent: u64, node: u64, child: u64) -> Result<u64, DomHostError> {
        self.remove_child(parent, child)?;
        self.append_child(parent, node)?;
        Ok(child)
    }

    fn clone_node(&mut self, _handle: u64, _deep: bool) -> Result<u64, DomHostError> {
        Err(DomHostError::NotSupported(
            "clone is unused here".to_owned(),
        ))
    }

    fn get_element_by_id(&mut self, _id: &str) -> Result<Option<u64>, DomHostError> {
        Ok(None)
    }

    fn query_selector(
        &mut self,
        _scope: u64,
        _selector: &str,
    ) -> Result<Option<u64>, DomHostError> {
        Ok(None)
    }

    fn query_selector_all(
        &mut self,
        _scope: u64,
        _selector: &str,
    ) -> Result<Vec<u64>, DomHostError> {
        Ok(Vec::new())
    }

    fn matches_selector(&mut self, _element: u64, _selector: &str) -> Result<bool, DomHostError> {
        Ok(false)
    }

    fn closest(&mut self, _element: u64, _selector: &str) -> Result<Option<u64>, DomHostError> {
        Ok(None)
    }

    fn get_elements_by_tag_name(
        &mut self,
        _scope: u64,
        _name: &str,
    ) -> Result<Vec<u64>, DomHostError> {
        Ok(Vec::new())
    }

    fn get_elements_by_class_name(
        &mut self,
        _scope: u64,
        _names: &str,
    ) -> Result<Vec<u64>, DomHostError> {
        Ok(Vec::new())
    }

    fn set_attribute(
        &mut self,
        _handle: u64,
        _name: &str,
        _value: &str,
    ) -> Result<(), DomHostError> {
        Ok(())
    }

    fn set_attribute_ns(
        &mut self,
        _handle: u64,
        _namespace: Option<&str>,
        _qualified_name: &str,
        _value: &str,
    ) -> Result<(), DomHostError> {
        Ok(())
    }

    fn create_attribute_ns(
        &mut self,
        _namespace: Option<&str>,
        _qualified_name: &str,
        _value: &str,
    ) -> Result<crate::AttributeValue, DomHostError> {
        Err(DomHostError::NotSupported(
            "attributes are unused here".to_owned(),
        ))
    }

    fn create_attribute(
        &mut self,
        _name: &str,
        _value: &str,
    ) -> Result<crate::AttributeValue, DomHostError> {
        Err(DomHostError::NotSupported(
            "attributes are unused here".to_owned(),
        ))
    }

    fn document_is_html(&mut self, _document: u64) -> Result<bool, DomHostError> {
        Ok(true)
    }

    fn document_content_type(&mut self, _document: u64) -> Result<String, DomHostError> {
        Ok("text/html".to_owned())
    }

    fn create_document(
        &mut self,
        _namespace: Option<&str>,
        _qualified_name: &str,
        _doctype: Option<u64>,
    ) -> Result<u64, DomHostError> {
        Err(DomHostError::NotSupported(
            "documents are unused here".to_owned(),
        ))
    }

    fn get_attribute(&mut self, _handle: u64, _name: &str) -> Result<Option<String>, DomHostError> {
        Ok(None)
    }

    fn get_attribute_ns(
        &mut self,
        _handle: u64,
        _namespace: Option<&str>,
        _local_name: &str,
    ) -> Result<Option<String>, DomHostError> {
        Ok(None)
    }

    fn remove_attribute_ns(
        &mut self,
        _handle: u64,
        _namespace: Option<&str>,
        _local_name: &str,
    ) -> Result<(), DomHostError> {
        Ok(())
    }

    fn remove_attribute(&mut self, _handle: u64, _name: &str) -> Result<(), DomHostError> {
        Ok(())
    }

    fn attribute_names(&mut self, _handle: u64) -> Result<Vec<String>, DomHostError> {
        Ok(Vec::new())
    }

    fn attribute_names_ns(
        &mut self,
        _handle: u64,
    ) -> Result<Vec<crate::AttributeName>, DomHostError> {
        Ok(Vec::new())
    }

    fn local_name(&mut self, handle: u64) -> Result<String, DomHostError> {
        let index = self.any(handle)?;
        Ok(self.nodes[index].name.clone())
    }

    fn namespace_uri(&mut self, handle: u64) -> Result<Option<String>, DomHostError> {
        let index = self.any(handle)?;
        Ok((self.nodes[index].kind == 1).then_some(HTML_NAMESPACE.to_owned()))
    }

    fn inner_html(&mut self, _handle: u64) -> Result<String, DomHostError> {
        Ok(String::new())
    }

    fn set_inner_html(&mut self, _handle: u64, _html: &str) -> Result<(), DomHostError> {
        Ok(())
    }

    fn outer_html(&mut self, _handle: u64) -> Result<String, DomHostError> {
        Ok(String::new())
    }

    fn text_content(&mut self, handle: u64) -> Result<String, DomHostError> {
        let index = self.any(handle)?;
        Ok(self.nodes[index].text.clone())
    }

    fn set_text_content(&mut self, handle: u64, text: &str) -> Result<(), DomHostError> {
        let index = self.any(handle)?;
        let kind = self.nodes[index].kind;
        if matches!(kind, 3 | 8) {
            text.clone_into(&mut self.nodes[index].text);
            return Ok(());
        }
        // A parent's `textContent` setter replaces its children (WHATWG DOM
        // §4.4). The fake host does not mint the replacement `Text` node, which
        // no traversal test observes; it does unlink the old children.
        let children = std::mem::take(&mut self.nodes[index].children);
        for child in children {
            let child_index = self.any(child)?;
            self.nodes[child_index].parent = None;
        }
        text.clone_into(&mut self.nodes[index].text);
        Ok(())
    }

    fn remove_child(&mut self, parent: u64, child: u64) -> Result<(), DomHostError> {
        let parent_index = self.any(parent)?;
        let child_index = self.any(child)?;
        self.nodes[parent_index]
            .children
            .retain(|sibling| *sibling != child);
        self.nodes[child_index].parent = None;
        Ok(())
    }

    fn node_type(&mut self, handle: u64) -> Result<u16, DomHostError> {
        let index = self.any(handle)?;
        Ok(self.nodes[index].kind)
    }

    fn node_name(&mut self, handle: u64) -> Result<String, DomHostError> {
        let index = self.any(handle)?;
        let node = &self.nodes[index];
        if node.kind == 1 {
            Ok(node.name.to_ascii_uppercase())
        } else {
            Ok(node.name.clone())
        }
    }

    fn handle_of_document(&mut self) -> u64 {
        0
    }

    fn parent(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
        let index = self.any(handle)?;
        Ok(self.nodes[index].parent)
    }

    fn child_nodes(&mut self, handle: u64) -> Result<Vec<u64>, DomHostError> {
        let index = self.any(handle)?;
        Ok(self.nodes[index].children.clone())
    }

    fn first_child(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
        let index = self.any(handle)?;
        Ok(self.nodes[index].children.first().copied())
    }

    fn next_sibling(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
        let index = self.any(handle)?;
        let Some(parent) = self.nodes[index].parent else {
            return Ok(None);
        };
        let parent_index = self.any(parent)?;
        let siblings = &self.nodes[parent_index].children;
        let position = siblings.iter().position(|sibling| *sibling == handle);
        Ok(position.and_then(|position| siblings.get(position + 1).copied()))
    }
    // This fake tree keeps no live-range registry, and no `NodeIterator`
    // test touches `Range`, so every `DomHost` range member reports
    // `NotSupported`. Production hosts implement the real algorithms.
    fn create_range(&mut self, _document: u64) -> Result<u64, DomHostError> {
        range_unsupported()
    }

    fn range_release(&mut self, _range: u64) -> Result<(), DomHostError> {
        range_unsupported()
    }

    fn range_start_container(&mut self, _range: u64) -> Result<u64, DomHostError> {
        range_unsupported()
    }

    fn range_start_offset(&mut self, _range: u64) -> Result<u32, DomHostError> {
        range_unsupported()
    }

    fn range_end_container(&mut self, _range: u64) -> Result<u64, DomHostError> {
        range_unsupported()
    }

    fn range_end_offset(&mut self, _range: u64) -> Result<u32, DomHostError> {
        range_unsupported()
    }

    fn range_collapsed(&mut self, _range: u64) -> Result<bool, DomHostError> {
        range_unsupported()
    }

    fn range_common_ancestor(&mut self, _range: u64) -> Result<u64, DomHostError> {
        range_unsupported()
    }

    fn range_set_start(
        &mut self,
        _range: u64,
        _node: u64,
        _offset: u32,
    ) -> Result<(), DomHostError> {
        range_unsupported()
    }

    fn range_set_end(&mut self, _range: u64, _node: u64, _offset: u32) -> Result<(), DomHostError> {
        range_unsupported()
    }

    fn range_set_start_before(&mut self, _range: u64, _node: u64) -> Result<(), DomHostError> {
        range_unsupported()
    }

    fn range_set_start_after(&mut self, _range: u64, _node: u64) -> Result<(), DomHostError> {
        range_unsupported()
    }

    fn range_set_end_before(&mut self, _range: u64, _node: u64) -> Result<(), DomHostError> {
        range_unsupported()
    }

    fn range_set_end_after(&mut self, _range: u64, _node: u64) -> Result<(), DomHostError> {
        range_unsupported()
    }

    fn range_collapse(&mut self, _range: u64, _to_start: bool) -> Result<(), DomHostError> {
        range_unsupported()
    }

    fn range_select_node(&mut self, _range: u64, _node: u64) -> Result<(), DomHostError> {
        range_unsupported()
    }

    fn range_select_node_contents(&mut self, _range: u64, _node: u64) -> Result<(), DomHostError> {
        range_unsupported()
    }

    fn range_compare_point(
        &mut self,
        _range: u64,
        _node: u64,
        _offset: u32,
    ) -> Result<i8, DomHostError> {
        range_unsupported()
    }

    fn range_compare_boundary_points(
        &mut self,
        _range: u64,
        _how: u16,
        _source: u64,
    ) -> Result<i8, DomHostError> {
        range_unsupported()
    }

    fn range_clone_contents(&mut self, _range: u64) -> Result<u64, DomHostError> {
        range_unsupported()
    }

    fn range_delete_contents(&mut self, _range: u64) -> Result<(), DomHostError> {
        range_unsupported()
    }

    fn range_extract_contents(&mut self, _range: u64) -> Result<u64, DomHostError> {
        range_unsupported()
    }

    fn range_insert_node(&mut self, _range: u64, _node: u64) -> Result<(), DomHostError> {
        range_unsupported()
    }

    fn range_surround_contents(
        &mut self,
        _range: u64,
        _new_parent: u64,
    ) -> Result<(), DomHostError> {
        range_unsupported()
    }

    fn range_to_string(&mut self, _range: u64) -> Result<String, DomHostError> {
        range_unsupported()
    }

    fn range_is_point_in_range(
        &mut self,
        _range: u64,
        _node: u64,
        _offset: u32,
    ) -> Result<bool, DomHostError> {
        range_unsupported()
    }

    fn range_intersects_node(&mut self, _range: u64, _node: u64) -> Result<bool, DomHostError> {
        range_unsupported()
    }

    fn range_clone(&mut self, _range: u64) -> Result<u64, DomHostError> {
        range_unsupported()
    }

    fn range_detach(&mut self, _range: u64) -> Result<(), DomHostError> {
        range_unsupported()
    }
}

/// The shared `NotSupported` answer of this fake host's range members.
fn range_unsupported<T>() -> Result<T, DomHostError> {
    Err(DomHostError::NotSupported("no live ranges".to_owned()))
}
