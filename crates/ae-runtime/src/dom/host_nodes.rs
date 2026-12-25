use super::{
    AttributeName, AttributeValue, ClientRect, CollapseTo, CompareHow, Document, DocumentMeta,
    DomError, DomHost, DomHostError, HTML_NAMESPACE_URI, MutationObserverInit, MutationRecord,
    PROCESSING_INSTRUCTION_NODE, Range, RuntimeDomHost, SVG_NAMESPACE_URI, SelectionPoint,
    ShadowOptions, ShadowRootInfo, ShadowRootMode, SlotAssignmentMode, XmlParser, body_of,
    collect_preorder, cross_document, dom_host_error, element_child, first_html_base_href,
    import_xml_tree_children, is_focusable, is_html_element, is_listed_form_associated,
    node_insertion_invalidates_style, ordering_code, pack, pack_in, script_candidates,
    selector_host_error, selectors, shadow_mode_name, slot_assignment_name, slot_of,
    strip_xml_declaration, stylesheet_link_candidates, stylesheets,
    text_replacement_invalidates_style, unpack,
};

impl DomHost for RuntimeDomHost {
    fn create_element(&mut self, name: &str) -> Result<u64, DomHostError> {
        self.with_no_layout(|document| document.create_element(name))
            .map(pack)
    }
    fn create_element_in(&mut self, document: u64, name: &str) -> Result<u64, DomHostError> {
        let (index, _) = unpack(document);
        self.with_at_no_layout(index, |target| target.create_element(name))
            .map(|slot| pack_in(index, slot))
    }
    fn create_element_xml_in(&mut self, document: u64, name: &str) -> Result<u64, DomHostError> {
        let (index, _) = unpack(document);
        let xhtml = self
            .meta_at(index)
            .is_ok_and(|meta| meta.content_type == "application/xhtml+xml");
        self.with_at_no_layout(index, |target| {
            if xhtml {
                // WHATWG DOM §4.5. An `application/xhtml+xml` document is XML
                // for casing, but `createElement` still uses the HTML namespace.
                target.create_element_ns_uri(Some(HTML_NAMESPACE_URI), name)
            } else {
                target.create_element_xml(name)
            }
        })
        .map(|slot| pack_in(index, slot))
    }
    fn create_element_ns(
        &mut self,
        namespace: Option<&str>,
        qualified_name: &str,
    ) -> Result<u64, DomHostError> {
        self.with_no_layout(|document| document.create_element_ns_uri(namespace, qualified_name))
            .map(pack)
    }
    fn create_element_ns_in(
        &mut self,
        document_handle: u64,
        namespace: Option<&str>,
        qualified_name: &str,
    ) -> Result<u64, DomHostError> {
        let (index, _) = unpack(document_handle);
        self.with_at_no_layout(index, |document| {
            document.create_element_ns_uri(namespace, qualified_name)
        })
        .map(|slot| pack_in(index, slot))
    }
    fn create_text(&mut self, data: &str) -> Result<u64, DomHostError> {
        self.with_no_layout(|document| document.create_text(data))
            .map(pack)
    }
    fn create_text_in(&mut self, document: u64, data: &str) -> Result<u64, DomHostError> {
        let (index, _) = unpack(document);
        self.with_at_no_layout(index, |target| target.create_text(data))
            .map(|slot| pack_in(index, slot))
    }
    fn create_document_fragment(&mut self) -> Result<u64, DomHostError> {
        self.with_no_layout(Document::create_document_fragment)
            .map(pack)
    }
    fn create_document_fragment_in(&mut self, document: u64) -> Result<u64, DomHostError> {
        let (index, _) = unpack(document);
        self.with_at_no_layout(index, Document::create_document_fragment)
            .map(|slot| pack_in(index, slot))
    }
    fn create_comment(&mut self, data: &str) -> Result<u64, DomHostError> {
        self.with_no_layout(|document| document.create_comment(data))
            .map(pack)
    }
    /// `Document.createCDATASection(data)` on `document`, WHATWG DOM §4.11.
    ///
    /// Returns `NotSupported` for an HTML document, which the bridge maps onto
    /// `NotSupportedError` (WHATWG DOM §4.5).
    fn create_cdata_section_in(&mut self, document: u64, data: &str) -> Result<u64, DomHostError> {
        let (index, _) = unpack(document);
        self.with_at_no_layout(index, |target| target.create_cdata_section(data))
            .map(|slot| pack_in(index, slot))
    }
    fn create_comment_in(&mut self, document: u64, data: &str) -> Result<u64, DomHostError> {
        let (index, _) = unpack(document);
        self.with_at_no_layout(index, |target| target.create_comment(data))
            .map(|slot| pack_in(index, slot))
    }
    fn create_processing_instruction_in(
        &mut self,
        document: u64,
        target: &str,
        data: &str,
    ) -> Result<u64, DomHostError> {
        let (index, _) = unpack(document);
        self.with_at_no_layout(index, |doc| doc.create_processing_instruction(target, data))
            .map(|slot| pack_in(index, slot))
    }
    fn processing_instruction_target(&mut self, handle: u64) -> Result<String, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |doc| {
            doc.processing_instruction_target(slot).map(str::to_owned)
        })
    }
    fn set_html_unsafe(&mut self, handle: u64, html: &str) -> Result<(), DomHostError> {
        let (index, slot) = unpack(handle);
        self.with_at(index, |doc| doc.set_html_unsafe(slot, html))?;
        self.style.mark_dirty();
        self.clear_sheet_override(index, slot);
        Ok(())
    }
    fn drain_details_toggles(&mut self) -> Result<Vec<(u64, String, String)>, DomHostError> {
        let count = self
            .shared
            .try_borrow()
            .map_err(|_| DomHostError::Host("document table is busy".to_owned()))?
            .documents
            .len();
        let mut out = Vec::new();
        for index in 0..count {
            let toggles =
                self.with_at_no_layout(index, |doc| Ok(doc.drain_details_toggles_for_host()))?;
            for toggle in toggles {
                out.push((
                    pack_in(index, toggle.element),
                    toggle.old_state.to_owned(),
                    toggle.new_state.to_owned(),
                ));
            }
        }
        Ok(out)
    }
    fn create_document_type(
        &mut self,
        name: &str,
        public_id: &str,
        system_id: &str,
    ) -> Result<u64, DomHostError> {
        self.with_no_layout(|document| document.create_document_type(name, public_id, system_id))
            .map(pack)
    }
    fn create_document_type_in(
        &mut self,
        document: u64,
        name: &str,
        public_id: &str,
        system_id: &str,
    ) -> Result<u64, DomHostError> {
        let (index, _) = unpack(document);
        self.with_at_no_layout(index, |target| {
            target.create_document_type(name, public_id, system_id)
        })
        .map(|slot| pack_in(index, slot))
    }
    fn parse_html_document(&mut self, text: &str) -> Result<u64, DomHostError> {
        let document = Self::html_document(text)?;
        self.push(document, DocumentMeta::html())
    }
    fn parse_xml_document(&mut self, text: &str, content_type: &str) -> Result<u64, DomHostError> {
        let document = Self::xml_document(text)?;
        // Spec: WHATWG DOM Parsing §3 — the document's content type is the
        // SupportedType it was parsed as.
        self.push(document, DocumentMeta::xml(content_type))
    }
    fn create_html_document(&mut self, title: Option<&str>) -> Result<u64, DomHostError> {
        let mut document = Document::new().map_err(dom_host_error)?;
        let root = document.root();
        let doctype = document
            .create_document_type("html", "", "")
            .map_err(dom_host_error)?;
        document
            .append_child(root, doctype)
            .map_err(dom_host_error)?;
        let html = document.create_element("html").map_err(dom_host_error)?;
        document.append_child(root, html).map_err(dom_host_error)?;
        let head = document.create_element("head").map_err(dom_host_error)?;
        document.append_child(html, head).map_err(dom_host_error)?;
        let body = document.create_element("body").map_err(dom_host_error)?;
        document.append_child(html, body).map_err(dom_host_error)?;
        if let Some(title) = title {
            let element = document.create_element("title").map_err(dom_host_error)?;
            let text = document.create_text(title).map_err(dom_host_error)?;
            document
                .append_child(element, text)
                .map_err(dom_host_error)?;
            document
                .append_child(head, element)
                .map_err(dom_host_error)?;
        }
        self.push(document, DocumentMeta::html())
    }
    fn append_child(&mut self, parent: u64, child: u64) -> Result<(), DomHostError> {
        let (index, parent_slot) = unpack(parent);
        let (child_document, child_slot) = unpack(child);
        if child_document != index {
            return Err(self.document_insert_error(
                index,
                parent_slot,
                None,
                child_document,
                child_slot,
            )?);
        }
        // Collected before the insertion: a fragment detaches its children as
        // it moves them, so the subtree is only readable now.
        let (scripts, links) = self.read_at(index, |document| {
            Ok((
                script_candidates(document, child_slot)?,
                stylesheet_link_candidates(document, child_slot)?,
            ))
        })?;
        let (affects_connected, style_changed) = self
            .read_at(index, |document| {
                let connected = index == 0
                    && (document.is_connected(parent_slot)?
                        || document.is_connected(child_slot)?);
                let style = connected
                    && node_insertion_invalidates_style(document, parent_slot, child_slot)?;
                Ok((connected, style))
            })
            .unwrap_or((index == 0, index == 0));
        self.with_at_no_layout(index, |document| {
            document.append_child(parent_slot, child_slot).map(|_| ())
        })?;
        if affects_connected {
            self.sync_primary_deltas();
            if style_changed {
                self.style.mark_dirty();
            }
        }
        self.clear_sheet_override(index, parent_slot);
        self.note_inserted_scripts(index, &scripts)?;
        self.note_inserted_stylesheet_links(index, &links)?;
        if index == 0 {
            self.ensure_frame_document(child_slot)?;
        }
        Ok(())
    }
    fn insert_before(
        &mut self,
        parent: u64,
        node: u64,
        child: Option<u64>,
    ) -> Result<u64, DomHostError> {
        let (index, parent_slot) = unpack(parent);
        let (node_document, node_slot) = unpack(node);
        let child_slot = match child {
            Some(child) => {
                let (child_document, slot) = unpack(child);
                if child_document != index || node_document != index {
                    // The parent's document decides the rules; the error path
                    // orders the parent-kind and reference-child checks before
                    // the cross-document ones.
                    return Err(self.document_insert_error(
                        index,
                        parent_slot,
                        Some(slot),
                        node_document,
                        node_slot,
                    )?);
                }
                Some(slot)
            }
            None => None,
        };
        if node_document != index {
            // Spec: WHATWG DOM §4.2.3 — a Document node is never adopted, and
            // inserting one is invalid; the reference-child check (step 3) has to
            // win first, so look at `child` before reporting the hierarchy error.
            return Err(self.document_insert_error(
                index,
                parent_slot,
                child_slot,
                node_document,
                node_slot,
            )?);
        }
        let (scripts, links) = self.read_at(index, |document| {
            Ok((
                script_candidates(document, node_slot)?,
                stylesheet_link_candidates(document, node_slot)?,
            ))
        })?;
        let (affects_connected, style_changed) = self
            .read_at(index, |document| {
                let connected = index == 0
                    && (document.is_connected(parent_slot)? || document.is_connected(node_slot)?);
                let style = connected
                    && node_insertion_invalidates_style(document, parent_slot, node_slot)?;
                Ok((connected, style))
            })
            .unwrap_or((index == 0, index == 0));
        let inserted = self.with_at_no_layout(index, |document| match child_slot {
            Some(child) => document.insert_before(parent_slot, node_slot, child),
            None => document.append_child(parent_slot, node_slot),
        })?;
        if affects_connected {
            self.sync_primary_deltas();
            if style_changed {
                self.style.mark_dirty();
            }
        }
        self.clear_sheet_override(index, parent_slot);
        self.note_inserted_scripts(index, &scripts)?;
        self.note_inserted_stylesheet_links(index, &links)?;
        if index == 0 {
            self.ensure_frame_document(inserted)?;
        }
        Ok(pack_in(index, inserted))
    }
    fn replace_child(&mut self, parent: u64, node: u64, child: u64) -> Result<u64, DomHostError> {
        let (index, parent_slot) = unpack(parent);
        let (node_document, node_slot) = unpack(node);
        let (child_document, child_slot) = unpack(child);
        if child_document != index || node_document != index {
            return Err(self.document_insert_error(
                index,
                parent_slot,
                Some(child_slot),
                node_document,
                node_slot,
            )?);
        }
        let (scripts, links) = self.read_at(index, |document| {
            Ok((
                script_candidates(document, node_slot)?,
                stylesheet_link_candidates(document, node_slot)?,
            ))
        })?;
        // A replacement removes the old child and inserts the new one, so either
        // side can change structural matching (`:nth-child`, `:empty`, `:has`).
        let (affects_connected, style_changed) = self
            .read_at(index, |document| {
                let connected = index == 0
                    && (document.is_connected(parent_slot)?
                        || document.is_connected(node_slot)?
                        || document.is_connected(child_slot)?);
                let style = connected
                    && (node_insertion_invalidates_style(document, parent_slot, node_slot)?
                        || node_insertion_invalidates_style(document, parent_slot, child_slot)?);
                Ok((connected, style))
            })
            .unwrap_or((index == 0, index == 0));
        let replaced = self.with_at_no_layout(index, |document| {
            document.replace_child(parent_slot, node_slot, child_slot)
        })?;
        if affects_connected {
            self.sync_primary_deltas();
            if style_changed {
                self.style.mark_dirty();
            }
        }
        self.clear_sheet_override(index, parent_slot);
        self.note_inserted_scripts(index, &scripts)?;
        self.note_inserted_stylesheet_links(index, &links)?;
        if index == 0 {
            self.ensure_frame_document(node_slot)?;
        }
        Ok(pack_in(index, replaced))
    }
    fn clone_node(&mut self, handle: u64, deep: bool) -> Result<u64, DomHostError> {
        let (index, slot) = unpack(handle);
        let node_type = self.read_at(index, |document| document.node_type(slot))?;
        if node_type == 9 {
            let cloned = self.read_at(index, |document| document.clone_document(deep))?;
            let meta = {
                let shared = self
                    .shared
                    .try_borrow()
                    .map_err(|_| DomHostError::Host("document table is busy".to_owned()))?;
                shared
                    .meta
                    .get(index)
                    .cloned()
                    .unwrap_or_else(DocumentMeta::html)
            };
            return self.push(cloned, meta);
        }
        self.with_at_no_layout(index, |document| document.clone_node(slot, deep))
            .map(|slot| pack_in(index, slot))
    }
    fn import_node(&mut self, doc: u64, handle: u64, deep: bool) -> Result<u64, DomHostError> {
        let (doc_index, doc_slot) = unpack(doc);
        let doc_type = self.read_at(doc_index, |document| document.node_type(doc_slot))?;
        if doc_type != 9 {
            return Err(DomHostError::InvalidNodeType(
                "importNode receiver must be a Document".to_owned(),
            ));
        }
        let (src_index, src_slot) = unpack(handle);
        if doc_index == src_index {
            return self
                .with_at(doc_index, |document| document.clone_node(src_slot, deep))
                .map(|slot| pack_in(doc_index, slot));
        }
        let dest_ref = self.document_at(doc_index)?;
        let src_ref = self.document_at(src_index)?;
        let mut dest = dest_ref
            .try_borrow_mut()
            .map_err(|_| DomHostError::Host("document is busy".to_owned()))?;
        let src = src_ref
            .try_borrow()
            .map_err(|_| DomHostError::Host("source document is busy".to_owned()))?;
        let cloned = src
            .clone_node_into(&mut dest, src_slot, deep)
            .map_err(dom_host_error)?;
        Ok(pack_in(doc_index, cloned))
    }
    fn adopt_node(
        &mut self,
        doc: u64,
        handle: u64,
    ) -> Result<(u64, Vec<(u64, u64)>), DomHostError> {
        let (doc_index, doc_slot) = unpack(doc);
        let doc_type = self.read_at(doc_index, |document| document.node_type(doc_slot))?;
        if doc_type != 9 {
            return Err(DomHostError::InvalidNodeType(
                "adoptNode receiver must be a Document".to_owned(),
            ));
        }
        let (src_index, src_slot) = unpack(handle);
        let src_type = self.read_at(src_index, |document| document.node_type(src_slot))?;
        // WHATWG DOM §4.5 `adoptNode` step 1: Document throws NotSupportedError;
        // ShadowRoot throws HierarchyRequestError.
        if src_type == 9 {
            return Err(DomHostError::NotSupported(
                "adoptNode cannot adopt a Document".to_owned(),
            ));
        }
        if self.shadow_root_info(handle)?.is_some() {
            return Err(DomHostError::HierarchyRequest(
                "adoptNode cannot adopt a ShadowRoot".to_owned(),
            ));
        }
        if doc_index == src_index {
            if let Some(parent) = self.read_at(src_index, |document| document.parent(src_slot))? {
                self.with_at(src_index, |document| {
                    document.remove_child(parent, src_slot).map(|_| ())
                })?;
                if src_index == 0 {
                    self.style.mark_dirty();
                }
            }
            return Ok((handle, Vec::new()));
        }
        let dest_ref = self.document_at(doc_index)?;
        let src_ref = self.document_at(src_index)?;
        let (new_root, slot_pairs) = {
            let mut dest = dest_ref
                .try_borrow_mut()
                .map_err(|_| DomHostError::Host("document is busy".to_owned()))?;
            let src = src_ref
                .try_borrow()
                .map_err(|_| DomHostError::Host("source document is busy".to_owned()))?;
            src.clone_subtree_into_with_map(&mut dest, src_slot)
                .map_err(dom_host_error)?
        };
        if let Some(parent) = self.read_at(src_index, |document| document.parent(src_slot))? {
            self.with_at(src_index, |document| {
                document.remove_child(parent, src_slot).map(|_| ())
            })?;
            if src_index == 0 {
                self.style.mark_dirty();
            }
        }
        let new_handle = pack_in(doc_index, new_root);
        self.remap_adopted_ranges(src_index, doc_index, &slot_pairs)?;
        let pairs = slot_pairs
            .into_iter()
            .map(|(old_s, new_s)| (pack_in(src_index, old_s), pack_in(doc_index, new_s)))
            .collect();
        Ok((new_handle, pairs))
    }
    fn template_contents(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| document.template_contents(slot))
            .map(|contents| contents.map(|fragment| pack_in(index, fragment)))
    }
    fn content_document(&mut self, element: u64) -> Result<Option<u64>, DomHostError> {
        let (index, slot) = unpack(element);
        // Spec: WHATWG HTML §4.8.5 — the content document survives removal (it is
        // only replaced or discarded by a later navigation), so a detached frame
        // still reports it.
        let child_index = {
            let shared = self
                .shared
                .try_borrow()
                .map_err(|_| DomHostError::Host("document table is busy".to_owned()))?;
            shared.nested.get(&(index, slot)).map(|(_, child)| *child)
        };
        let Some(child_index) = child_index else {
            return Ok(None);
        };
        let root = self.read_at(child_index, |document| Ok(document.root()))?;
        Ok(Some(pack_in(child_index, root)))
    }
    fn doctype(&mut self) -> Result<Option<u64>, DomHostError> {
        self.read(Document::doctype).map(|found| found.map(pack))
    }
    fn doctype_of(&mut self, document: u64) -> Result<Option<u64>, DomHostError> {
        let (index, _) = unpack(document);
        self.read_at(index, Document::doctype)
            .map(|found| found.map(|slot| pack_in(index, slot)))
    }
    fn contains(&mut self, ancestor: u64, node: u64) -> Result<bool, DomHostError> {
        let (index, ancestor) = unpack(ancestor);
        let (node_document, node) = unpack(node);
        if node_document != index {
            return Ok(false);
        }
        self.read_at(index, |document| document.contains(ancestor, node))
    }
    fn doctype_public_id(&mut self, handle: u64) -> Result<String, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| {
            document.doctype_public_id(slot).map(str::to_owned)
        })
    }
    fn doctype_system_id(&mut self, handle: u64) -> Result<String, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| {
            document.doctype_system_id(slot).map(str::to_owned)
        })
    }
    fn get_element_by_id(&mut self, id: &str) -> Result<Option<u64>, DomHostError> {
        self.read(|document| document.get_element_by_id(id))
            .map(|found| found.map(pack))
    }
    fn get_element_by_id_in(&mut self, scope: u64, id: &str) -> Result<Option<u64>, DomHostError> {
        let (index, scope) = unpack(scope);
        self.read_host_at(index, |document| {
            selectors::get_element_by_id_in(document, scope, id).map_err(selector_host_error)
        })
        .map(|found| found.map(|slot| pack_in(index, slot)))
    }
    fn query_selector(&mut self, scope: u64, selector: &str) -> Result<Option<u64>, DomHostError> {
        let (index, scope) = unpack(scope);
        self.read_host_at(index, |document| {
            selectors::query_selector(document, scope, selector).map_err(selector_host_error)
        })
        .map(|found| found.map(|slot| pack_in(index, slot)))
    }
    fn query_selector_all(&mut self, scope: u64, selector: &str) -> Result<Vec<u64>, DomHostError> {
        let (index, scope) = unpack(scope);
        self.read_host_at(index, |document| {
            selectors::query_selector_all(document, scope, selector).map_err(selector_host_error)
        })
        .map(|found| found.into_iter().map(|slot| pack_in(index, slot)).collect())
    }
    fn is_connected(&mut self, node: u64) -> Result<bool, DomHostError> {
        let (index, slot) = unpack(node);
        self.read_host_at(index, |document| {
            document.is_connected(slot).map_err(dom_host_error)
        })
    }
    fn shadow_including_elements(&mut self, scope: u64) -> Result<Vec<u64>, DomHostError> {
        let (index, scope) = unpack(scope);
        self.read_host_at(index, |document| {
            let mut ordered = Vec::new();
            let mut stack = vec![scope];
            while let Some(node) = stack.pop() {
                if document.node_type(node).map_err(dom_host_error)? == 1 {
                    ordered.push(pack_in(index, node));
                }
                let mut children = Vec::new();
                let mut child = document.first_child(node).map_err(dom_host_error)?;
                while let Some(current) = child {
                    children.push(current);
                    child = document.next_sibling(current).map_err(dom_host_error)?;
                }
                for child in children.into_iter().rev() {
                    stack.push(child);
                }
                if document.node_type(node).map_err(dom_host_error)? == 1
                    && let Some(shadow) = document
                        .shadow_root_for_rendering(node)
                        .map_err(dom_host_error)?
                {
                    stack.push(shadow);
                }
            }
            Ok(ordered)
        })
    }
    fn matches_selector(&mut self, element: u64, selector: &str) -> Result<bool, DomHostError> {
        let (index, element) = unpack(element);
        self.read_host_at(index, |document| {
            selectors::matches_selector(document, element, selector).map_err(selector_host_error)
        })
    }
    fn closest(&mut self, element: u64, selector: &str) -> Result<Option<u64>, DomHostError> {
        let (index, element) = unpack(element);
        self.read_host_at(index, |document| {
            selectors::closest(document, element, selector).map_err(selector_host_error)
        })
        .map(|found| found.map(|slot| pack_in(index, slot)))
    }
    fn get_elements_by_tag_name(
        &mut self,
        scope: u64,
        name: &str,
    ) -> Result<Vec<u64>, DomHostError> {
        let (index, scope) = unpack(scope);
        let is_html = self.meta_at(index).map_or(true, |meta| meta.is_html);
        self.read_host_at(index, |document| {
            selectors::get_elements_by_tag_name(document, scope, name, is_html)
                .map_err(selector_host_error)
        })
        .map(|found| found.into_iter().map(|slot| pack_in(index, slot)).collect())
    }
    fn get_elements_by_class_name(
        &mut self,
        scope: u64,
        names: &str,
    ) -> Result<Vec<u64>, DomHostError> {
        let (index, scope) = unpack(scope);
        self.read_host_at(index, |document| {
            selectors::get_elements_by_class_name(document, scope, names)
                .map_err(selector_host_error)
        })
        .map(|found| found.into_iter().map(|slot| pack_in(index, slot)).collect())
    }
    fn get_elements_by_name(&mut self, scope: u64, name: &str) -> Result<Vec<u64>, DomHostError> {
        let (index, scope) = unpack(scope);
        self.read_host_at(index, |document| {
            selectors::get_elements_by_name(document, scope, name).map_err(selector_host_error)
        })
        .map(|found| found.into_iter().map(|slot| pack_in(index, slot)).collect())
    }
    fn set_attribute(&mut self, handle: u64, name: &str, value: &str) -> Result<(), DomHostError> {
        let (index, slot) = unpack(handle);
        let (value_changed, layout_changed) = self.with_at_no_layout(index, |document| {
            if document.node_type(slot) == Ok(PROCESSING_INSTRUCTION_NODE) {
                let same =
                    document.pi_attribute(slot, name).ok().flatten() == Some(value.to_owned());
                document.pi_set_attribute(slot, name, value)?;
                let connected = document.is_connected(slot)?;
                return Ok((!same && connected, index == 0 && !same && connected));
            }
            let same = document.attribute(slot, name).ok().flatten() == Some(value);
            document.set_attribute(slot, name, value)?;
            let connected = document.is_connected(slot)?;
            Ok((!same && connected, index == 0 && !same && connected))
        })?;
        if layout_changed {
            self.sync_primary_deltas();
            self.style.mark_dirty();
        }
        self.note_mutated_stylesheet_link_attr(index, slot, name, value_changed)?;
        Ok(())
    }
    fn set_attribute_ns(
        &mut self,
        handle: u64,
        namespace: Option<&str>,
        qualified_name: &str,
        value: &str,
    ) -> Result<(), DomHostError> {
        let (index, slot) = unpack(handle);
        let (value_changed, connected) = self.with_at_no_layout(index, |document| {
            let same = namespace.is_none()
                && document.attribute(slot, qualified_name).ok().flatten() == Some(value);
            document.set_attribute_ns(slot, namespace, qualified_name, value)?;
            let is_conn = document.is_connected(slot)?;
            Ok((!same && is_conn, index == 0 && is_conn))
        })?;
        if connected {
            self.sync_primary_deltas();
            self.style.mark_dirty();
        }
        if namespace.is_none() {
            self.note_mutated_stylesheet_link_attr(index, slot, qualified_name, value_changed)?;
        }
        Ok(())
    }
    fn create_attribute_ns(
        &mut self,
        namespace: Option<&str>,
        qualified_name: &str,
        value: &str,
    ) -> Result<AttributeValue, DomHostError> {
        self.read(|document| {
            document
                .create_attribute_ns(namespace, qualified_name, value)
                .map(|attribute| AttributeValue {
                    name: attribute.name,
                    local_name: attribute.local_name,
                    prefix: attribute.prefix,
                    namespace: attribute.namespace,
                    value: attribute.value,
                })
        })
    }
    fn create_attribute(
        &mut self,
        name: &str,
        value: &str,
    ) -> Result<AttributeValue, DomHostError> {
        self.read(|document| {
            document
                .create_attribute(name, value)
                .map(|attribute| AttributeValue {
                    name: attribute.name,
                    local_name: attribute.local_name,
                    prefix: attribute.prefix,
                    namespace: attribute.namespace,
                    value: attribute.value,
                })
        })
    }
    fn document_is_html(&mut self, document: u64) -> Result<bool, DomHostError> {
        let (index, _) = unpack(document);
        self.meta_at(index).map(|meta| meta.is_html)
    }
    fn document_in_quirks_mode(&mut self, document: u64) -> Result<bool, DomHostError> {
        let (index, _) = unpack(document);
        self.read_at(index, |doc| Ok(doc.in_quirks_mode()))
    }
    fn document_content_type(&mut self, document: u64) -> Result<String, DomHostError> {
        let (index, _) = unpack(document);
        self.meta_at(index).map(|meta| meta.content_type.clone())
    }
    fn document_cookie(&mut self, document: u64) -> Result<String, DomHostError> {
        let (index, _) = unpack(document);
        self.read_at(index, |doc| Ok(doc.cookie_string()))
    }
    fn document_set_cookie(&mut self, document: u64, cookie: &str) -> Result<(), DomHostError> {
        let (index, _) = unpack(document);
        self.with_at_no_layout(index, |doc| {
            doc.set_cookie(cookie);
            Ok(())
        })
    }
    fn create_document(
        &mut self,
        namespace: Option<&str>,
        qualified_name: &str,
        doctype: Option<u64>,
    ) -> Result<u64, DomHostError> {
        // Spec: WHATWG DOM §4.5.1 `createDocument`. Validation runs before any
        // mutation: an invalid qualified name throws before a document exists.
        // The doctype is read out of its current document and recreated in the
        // new one (adoption across `Document` arenas has no move primitive).
        let doctype_data = doctype
            .map(|handle| {
                let (index, slot) = unpack(handle);
                self.read_at(index, |document| {
                    Ok((
                        document.doctype_name(slot)?.to_owned(),
                        document.doctype_public_id(slot)?.to_owned(),
                        document.doctype_system_id(slot)?.to_owned(),
                    ))
                })
            })
            .transpose()?;
        let content_type = match namespace {
            Some(uri) if uri == HTML_NAMESPACE_URI => "application/xhtml+xml",
            Some(uri) if uri == SVG_NAMESPACE_URI => "image/svg+xml",
            _ => "application/xml",
        };
        let mut document = Document::new().map_err(dom_host_error)?;
        if let Some((name, public_id, system_id)) = doctype_data {
            let created = document
                .create_document_type(&name, &public_id, &system_id)
                .map_err(dom_host_error)?;
            let root = document.root();
            document
                .append_child(root, created)
                .map_err(dom_host_error)?;
        }
        if !qualified_name.is_empty() {
            let created = document
                .create_element_ns_uri(namespace, qualified_name)
                .map_err(dom_host_error)?;
            let root = document.root();
            document
                .append_child(root, created)
                .map_err(dom_host_error)?;
        }
        self.push(document, DocumentMeta::xml(content_type))
    }
    fn get_attribute(&mut self, handle: u64, name: &str) -> Result<Option<String>, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| {
            // A processing instruction answers from its pseudo-attributes.
            if document.node_type(slot) == Ok(PROCESSING_INSTRUCTION_NODE) {
                return document.pi_attribute(slot, name);
            }
            document
                .attribute(slot, name)
                .map(|value| value.map(str::to_owned))
        })
    }
    fn cryptographic_nonce(&mut self, handle: u64) -> Result<String, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| document.cryptographic_nonce(slot))
    }
    fn get_attribute_ns(
        &mut self,
        handle: u64,
        namespace: Option<&str>,
        local_name: &str,
    ) -> Result<Option<String>, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| {
            document
                .get_attribute_ns(slot, namespace, local_name)
                .map(|value| value.map(str::to_owned))
        })
    }
    fn remove_attribute_ns(
        &mut self,
        handle: u64,
        namespace: Option<&str>,
        local_name: &str,
    ) -> Result<(), DomHostError> {
        let (index, slot) = unpack(handle);
        let (existed_connected, connected) = self.with_at_no_layout(index, |document| {
            let existed = namespace.is_none()
                && document
                    .attribute(slot, local_name)
                    .ok()
                    .flatten()
                    .is_some();
            document.remove_attribute_ns(slot, namespace, local_name)?;
            let is_conn = document.is_connected(slot)?;
            Ok((existed && is_conn, index == 0 && is_conn))
        })?;
        if connected {
            self.sync_primary_deltas();
            self.style.mark_dirty();
        }
        if namespace.is_none() {
            self.note_mutated_stylesheet_link_attr(index, slot, local_name, existed_connected)?;
        }
        Ok(())
    }
    fn remove_attribute(&mut self, handle: u64, name: &str) -> Result<(), DomHostError> {
        let (index, slot) = unpack(handle);
        let (existed_connected, changed) = self.with_at_no_layout(index, |document| {
            if document.node_type(slot) == Ok(PROCESSING_INSTRUCTION_NODE) {
                let existed = document.pi_has_attribute(slot, name).unwrap_or(false);
                document.pi_remove_attribute(slot, name)?;
                let is_conn = document.is_connected(slot)?;
                return Ok((existed && is_conn, index == 0 && existed && is_conn));
            }
            let existed = document.attribute(slot, name).ok().flatten().is_some();
            document.remove_attribute(slot, name)?;
            let is_conn = document.is_connected(slot)?;
            Ok((existed && is_conn, index == 0 && existed && is_conn))
        })?;
        if changed {
            self.sync_primary_deltas();
            self.style.mark_dirty();
        }
        self.note_mutated_stylesheet_link_attr(index, slot, name, existed_connected)?;
        Ok(())
    }
    fn attribute_names(&mut self, handle: u64) -> Result<Vec<String>, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| {
            if document.node_type(slot) == Ok(PROCESSING_INSTRUCTION_NODE) {
                return document.pi_attribute_names(slot);
            }
            document.attribute_names(slot)
        })
    }
    fn attribute_names_ns(&mut self, handle: u64) -> Result<Vec<AttributeName>, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| {
            document.attribute_pairs_ns(slot).map(|attributes| {
                attributes
                    .into_iter()
                    .map(|attribute| AttributeName {
                        name: attribute.name,
                        local_name: attribute.local_name,
                        prefix: attribute.prefix,
                        namespace: attribute.namespace,
                    })
                    .collect()
            })
        })
    }
    fn local_name(&mut self, handle: u64) -> Result<String, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| {
            document.element_local_name(slot).map(str::to_owned)
        })
    }
    fn namespace_uri(&mut self, handle: u64) -> Result<Option<String>, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| {
            document
                .element_namespace_uri(slot)
                .map(|namespace| namespace.map(str::to_owned))
        })
    }
    fn prefix(&mut self, handle: u64) -> Result<Option<String>, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| {
            document
                .element_prefix(slot)
                .map(|prefix| prefix.map(str::to_owned))
        })
    }
    fn owner_document(&mut self, handle: u64) -> Result<u64, DomHostError> {
        let (index, _) = unpack(handle);
        self.read_at(index, |document| Ok(document.root()))
            .map(|root| pack_in(index, root))
    }
    fn inner_html(&mut self, handle: u64) -> Result<String, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| document.inner_html(slot))
    }
    fn set_inner_html(&mut self, handle: u64, html: &str) -> Result<(), DomHostError> {
        let (index, slot) = unpack(handle);
        let links = self.with_at(index, |document| {
            document.set_inner_html(slot, html)?;
            stylesheet_link_candidates(document, slot)
        })?;
        // The fragment parser can insert elements and non-empty text, so this
        // always participates in structural matching.
        self.style.mark_dirty();
        self.clear_sheet_override(index, slot);
        self.note_inserted_stylesheet_links(index, &links)?;
        Ok(())
    }
    fn outer_html(&mut self, handle: u64) -> Result<String, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| document.outer_html(slot))
    }
    fn serialize_xml(&mut self, handle: u64) -> Result<String, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| document.serialize_xml(slot))
    }
    fn xslt_document_from_xml(&mut self, xml: &str) -> Result<Option<u64>, DomHostError> {
        let Ok(tree) = XmlParser::parse_document(xml) else {
            return Ok(None);
        };
        let mut document = Document::new().map_err(dom_host_error)?;
        let root = document.root();
        if import_xml_tree_children(&mut document, root, &tree, tree.document_node()).is_err() {
            return Ok(None);
        }
        let handle = self.push(document, DocumentMeta::xml("text/xml"))?;
        Ok(Some(handle))
    }
    fn xslt_fragment_from_xml(
        &mut self,
        document: u64,
        xml: &str,
    ) -> Result<Option<u64>, DomHostError> {
        let (index, slot) = unpack(document);
        if self.read_at(index, |tree| tree.node_type(slot))? != 9 {
            return Err(DomHostError::TypeMismatch(
                "parameter 2 is not of type 'Document'".to_owned(),
            ));
        }
        let is_html = self.meta_at(index)?.is_html;
        let body = strip_xml_declaration(xml);
        let wrapped = format!("<ae-xslt-fragment>{body}</ae-xslt-fragment>");
        if let Ok(tree) = XmlParser::parse_document(&wrapped) {
            let fragment = self.with_at_no_layout(index, |target| {
                let fragment = target.create_document_fragment()?;
                let result_root = tree.root_element().ok_or(DomError::InvalidState)?;
                import_xml_tree_children(target, fragment, &tree, result_root)?;
                Ok(fragment)
            })?;
            return Ok(Some(pack_in(index, fragment)));
        }
        if is_html {
            let fragment = self.with_at_no_layout(index, |target| {
                target.create_contextual_fragment(None, true, xml)
            })?;
            return Ok(Some(pack_in(index, fragment)));
        }
        Ok(None)
    }
    fn text_content(&mut self, handle: u64) -> Result<String, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| document.text_content(slot))
    }
    fn set_text_content(&mut self, handle: u64, text: &str) -> Result<(), DomHostError> {
        let (index, slot) = unpack(handle);
        let parent = self.read_at(index, |document| document.parent(slot))?;
        // Classify before the mutation: replacing one non-empty text run with
        // another only dirties layout (Selectors 4 §13.1 `:empty`), so an
        // animation loop that rewrites one label does not restyle the document
        // on every frame.
        let (connected, style_changed) = self
            .read_at(index, |document| {
                let connected = index == 0 && document.is_connected(slot)?;
                let style = connected && text_replacement_invalidates_style(document, slot, text)?;
                Ok((connected, style))
            })
            .unwrap_or((index == 0, index == 0));
        self.with_at_no_layout(index, |document| document.set_text_content(slot, text))?;
        if connected {
            self.sync_primary_deltas();
            if style_changed {
                self.style.mark_dirty();
            }
        }
        self.clear_sheet_override(index, slot);
        if let Some(parent_slot) = parent {
            self.clear_sheet_override(index, parent_slot);
        }
        Ok(())
    }
    fn split_text(&mut self, node: u64, offset: u32) -> Result<u64, DomHostError> {
        let (index, slot) = unpack(node);
        let created = self.with_at(index, |document| document.split_text(slot, offset))?;
        Ok(pack_in(index, created))
    }
    /// `CharacterData` replace-data, WHATWG DOM §4.10.
    fn replace_data_range(
        &mut self,
        node: u64,
        offset: u32,
        count: u32,
        data: &str,
    ) -> Result<(), DomHostError> {
        let (index, slot) = unpack(node);
        self.with_at_no_layout(index, |document| {
            document.replace_data(slot, offset, count, data)
        })
    }
    /// `ParentNode.replaceChildren` core, WHATWG DOM §4.2.3 (`replace all`).
    fn replace_all(&mut self, parent: u64, node: Option<u64>) -> Result<(), DomHostError> {
        let (index, parent_slot) = unpack(parent);
        let node_slot = node.map(|node| unpack(node).1);
        let (scripts, links) = self.read_at(index, |document| {
            Ok(match node_slot {
                Some(node) => (
                    script_candidates(document, node)?,
                    stylesheet_link_candidates(document, node)?,
                ),
                None => (Vec::new(), Vec::new()),
            })
        })?;
        self.with_at_no_layout(index, |document| {
            document.replace_all(parent_slot, node_slot)
        })?;
        self.sync_primary_deltas();
        self.style.mark_dirty();
        self.clear_sheet_override(index, parent_slot);
        self.note_inserted_scripts(index, &scripts)?;
        self.note_inserted_stylesheet_links(index, &links)?;
        Ok(())
    }
    /// `Text.wholeText`, WHATWG DOM §4.11.
    fn whole_text(&mut self, node: u64) -> Result<String, DomHostError> {
        let (index, slot) = unpack(node);
        self.read_at(index, |document| document.whole_text(slot))
    }
    fn normalize(&mut self, node: u64) -> Result<(), DomHostError> {
        let (index, slot) = unpack(node);
        self.with_at(index, |document| document.normalize(slot))
    }
    fn remove_child(&mut self, parent: u64, child: u64) -> Result<(), DomHostError> {
        let (index, parent_slot) = unpack(parent);
        let (child_document, child_slot) = unpack(child);
        if child_document != index {
            return Err(cross_document());
        }
        let (connected, style_changed) = self
            .read_at(index, |document| {
                let connected = index == 0 && document.is_connected(parent_slot)?;
                let style = connected
                    && node_insertion_invalidates_style(document, parent_slot, child_slot)?;
                Ok((connected, style))
            })
            .unwrap_or((index == 0, index == 0));
        self.with_at_no_layout(index, |document| {
            document.remove_child(parent_slot, child_slot).map(|_| ())
        })?;
        if connected {
            self.sync_primary_deltas();
            if style_changed {
                self.style.mark_dirty();
            }
        }
        self.clear_sheet_override(index, parent_slot);
        self.clear_sheet_override(index, child_slot);
        Ok(())
    }
    fn node_type(&mut self, handle: u64) -> Result<u16, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| document.node_type(slot))
    }
    fn node_name(&mut self, handle: u64) -> Result<String, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| document.node_name(slot))
    }
    fn update_font_layout(&mut self) -> Result<(), DomHostError> {
        let (overrides, adopted) = self.cssom_state_for_doc(0)?;
        self.read_host_at(0, |document| {
            self.cached_layout(document, &overrides, &adopted)
                .map(|_| ())
        })?;
        self.style.clear_dirty();
        Ok(())
    }
    fn handle_of_document(&mut self) -> u64 {
        let root = self.shared.borrow().documents[0].borrow().root();
        pack(root)
    }
    fn document_element(&mut self) -> Result<Option<u64>, DomHostError> {
        self.read(|document| element_child(document, document.root()))
            .map(|found| found.map(pack))
    }
    fn body(&mut self) -> Result<Option<u64>, DomHostError> {
        self.read(body_of).map(|found| found.map(pack))
    }
    fn document_element_of(&mut self, document: u64) -> Result<Option<u64>, DomHostError> {
        let (index, _) = unpack(document);
        self.read_at(index, |document| element_child(document, document.root()))
            .map(|found| found.map(|slot| pack_in(index, slot)))
    }
    fn body_of(&mut self, document: u64) -> Result<Option<u64>, DomHostError> {
        let (index, _) = unpack(document);
        self.read_at(index, body_of)
            .map(|found| found.map(|slot| pack_in(index, slot)))
    }
    fn focused_element(&mut self) -> Result<Option<u64>, DomHostError> {
        // The live document owns focus: trusted native input moves it through
        // the document directly, so the host reads it back rather than keeping
        // a shadow copy that could go stale.
        let Some(slot) = self.read(|document| Ok(document.focused_element()))? else {
            return Ok(None);
        };
        // Focus never survives the focused node leaving the tree (WHATWG HTML
        // §6.6.4, focus fixup), so a slot that no longer names a connected node
        // is a cleared focus rather than a stale `activeElement`.
        let connected = self.read(|document| {
            Ok(document.node_type(slot).is_ok() && document.is_connected(slot)?)
        })?;
        if connected {
            return Ok(Some(pack(slot)));
        }
        self.with(|document| {
            document.set_focused_element(None);
            Ok(())
        })?;
        Ok(None)
    }
    fn is_focusable(&mut self, handle: u64) -> Result<bool, DomHostError> {
        let index = unpack(handle).0;
        self.read_at(index, |document| is_focusable(document, slot_of(handle)))
    }
    fn set_focused_element(&mut self, handle: Option<u64>) -> Result<(), DomHostError> {
        let slot = handle.map(slot_of);
        if self.read(|document| Ok(document.focused_element()))? == slot {
            return Ok(());
        }
        self.with(|document| {
            document.set_focused_element(slot);
            Ok(())
        })?;
        // `:focus`, `:focus-visible`, and `:focus-within` are host state
        // (Selectors 4 §9.3), so a focus move is a style change.
        self.style.mark_dirty();
        Ok(())
    }
    fn parent(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| document.parent(slot))
            .map(|found| found.map(|slot| pack_in(index, slot)))
    }
    fn input_target_at(&mut self, x: f64, y: f64) -> Result<Option<u64>, DomHostError> {
        self.dh_input_target_at(x, y)
    }
    fn accept_submission(&mut self, form: u64) {
        self.accepted_submission = Some(form);
    }
    fn take_accepted_submission(&mut self) -> Option<u64> {
        self.accepted_submission.take()
    }
    fn user_activation(&self) -> (bool, bool) {
        self.read_at(0, |document| {
            Ok((
                document.has_been_activated(),
                document.has_user_activation(),
            ))
        })
        .unwrap_or_default()
    }
    fn dom_tree_version(&self, scope: u64) -> u64 {
        let (index, _) = unpack(scope);
        self.read_at(index, |document| Ok(document.tree_version()))
            .unwrap_or(0)
    }
    fn child_nodes(&mut self, handle: u64) -> Result<Vec<u64>, DomHostError> {
        let (index, parent) = unpack(handle);
        self.read_at(index, |document| {
            let mut children = Vec::new();
            let mut child = document.first_child(parent)?;
            while let Some(node) = child {
                children.push(node);
                child = document.next_sibling(node)?;
            }
            Ok(children)
        })
        .map(|children| {
            children
                .into_iter()
                .map(|slot| pack_in(index, slot))
                .collect()
        })
    }
    fn forms(&mut self) -> Result<Vec<u64>, DomHostError> {
        self.read(|document| {
            let mut nodes = Vec::new();
            collect_preorder(document, document.root(), &mut nodes)?;
            let mut forms = Vec::new();
            for node in nodes {
                if is_html_element(document, node, "form")? {
                    forms.push(node);
                }
            }
            Ok(forms)
        })
        .map(|found| found.into_iter().map(pack).collect())
    }
    fn form_controls(&mut self, form: u64) -> Result<Vec<u64>, DomHostError> {
        let index = unpack(form).0;
        self.with_at_no_layout(index, |document| {
            let form = slot_of(form);
            // A detached form still owns its descendants, so scan the tree root
            // that contains the form rather than the document.
            let mut root = form;
            while let Some(parent) = document.parent(root)? {
                root = parent;
            }
            let mut nodes = Vec::new();
            collect_preorder(document, root, &mut nodes)?;
            let mut controls = Vec::new();
            for node in nodes {
                if !is_listed_form_associated(document, node)? {
                    continue;
                }
                if document.form_owner(node)? == Some(form) {
                    controls.push(node);
                }
            }
            Ok(controls)
        })
        .map(|found| found.into_iter().map(pack).collect())
    }
    fn form_owner(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
        let index = unpack(handle).0;
        self.with_at_no_layout(index, |document| document.form_owner(slot_of(handle)))
            .map(|found| found.map(pack))
    }
    fn control_value(&mut self, handle: u64) -> Result<String, DomHostError> {
        let index = unpack(handle).0;
        self.with_at_no_layout(index, |document| document.control_value(slot_of(handle)))
    }
    fn sanitized_control_value(&mut self, handle: u64) -> Result<String, DomHostError> {
        let index = unpack(handle).0;
        self.with_at_no_layout(index, |document| document.sanitized_value(slot_of(handle)))
    }
    fn set_control_value(&mut self, handle: u64, value: &str) -> Result<(), DomHostError> {
        let index = unpack(handle).0;
        self.with_at(index, |document| {
            document.set_control_value(slot_of(handle), value)
        })?;
        // `:placeholder-shown` and the widget presentation read control state.
        self.style.mark_dirty();
        Ok(())
    }
    fn control_checked(&mut self, handle: u64) -> Result<bool, DomHostError> {
        let index = unpack(handle).0;
        // `checked` exists only on checkable inputs; a text input reports false
        // rather than a host type error (WHATWG HTML §4.10.5.1.1).
        self.with_at_no_layout(index, |document| {
            match document.is_checked(slot_of(handle)) {
                Ok(checked) => Ok(checked),
                Err(DomError::TypeMismatch) => Ok(false),
                Err(error) => Err(error),
            }
        })
    }
    fn set_control_checked(&mut self, handle: u64, checked: bool) -> Result<(), DomHostError> {
        let index = unpack(handle).0;
        self.with_at(index, |document| {
            match document.set_checked(slot_of(handle), checked) {
                Ok(()) | Err(DomError::TypeMismatch) => Ok(()),
                Err(error) => Err(error),
            }
        })?;
        self.style.mark_dirty();
        Ok(())
    }
    fn control_disabled(&mut self, handle: u64) -> Result<bool, DomHostError> {
        let index = unpack(handle).0;
        self.read_at(index, |document| {
            document
                .attribute(slot_of(handle), "disabled")
                .map(|v| v.is_some())
        })
    }
    fn disabled_control(&mut self, handle: u64) -> Result<bool, DomHostError> {
        let index = unpack(handle).0;
        self.read_at(index, |document| {
            document.is_disabled_control(slot_of(handle))
        })
    }
    fn set_control_disabled(&mut self, handle: u64, disabled: bool) -> Result<(), DomHostError> {
        let index = unpack(handle).0;
        self.with_at(index, |document| {
            let node = slot_of(handle);
            if disabled {
                document.set_attribute(node, "disabled", "")?;
            } else {
                document.remove_attribute(node, "disabled")?;
            }
            // Keep the host's stored disabled flag in step with the attribute
            // so the entry list and reset behavior see the same state.
            let local_name = document.element_local_name(node)?.to_owned();
            if matches!(
                local_name.as_str(),
                "input" | "textarea" | "button" | "select"
            ) {
                document.set_disabled(node, disabled)?;
            }
            Ok(())
        })?;
        // The `disabled` attribute (and the stored disabled flag) drive
        // `:disabled`/`:enabled` and the UA widget presentation.
        self.style.mark_dirty();
        Ok(())
    }
    fn submit_form(
        &mut self,
        form: u64,
        submitter: Option<u64>,
    ) -> Result<Vec<(String, String)>, DomHostError> {
        let index = unpack(form).0;
        self.with_at_no_layout(index, |document| {
            document.submit_form(slot_of(form), submitter.map(slot_of))
        })
        .map(|entries| {
            entries
                .into_iter()
                .map(|entry| (entry.name, entry.value))
                .collect()
        })
    }
    fn reset_form(&mut self, form: u64) -> Result<(), DomHostError> {
        let index = unpack(form).0;
        self.with_at(index, |document| document.reset_form(slot_of(form)))?;
        // Reset restores control values and checkedness.
        self.style.mark_dirty();
        Ok(())
    }
    fn check_validity(&mut self, node: u64) -> Result<bool, DomHostError> {
        let index = unpack(node).0;
        self.with_at_no_layout(index, |document| {
            match document.check_validity(slot_of(node)) {
                Ok(valid) => Ok(valid),
                // HTMLObjectElement is barred from constraint validation.
                Err(ae_dom::DomError::TypeMismatch) => Ok(true),
                Err(error) => Err(error),
            }
        })
    }
    fn report_validity(&mut self, node: u64) -> Result<bool, DomHostError> {
        let index = unpack(node).0;
        self.with_at_no_layout(index, |document| {
            match document.report_validity(slot_of(node)) {
                Ok(report) => Ok(report.valid),
                Err(ae_dom::DomError::TypeMismatch) => Ok(true),
                Err(error) => Err(error),
            }
        })
    }
    fn control_will_validate(&mut self, node: u64) -> Result<bool, DomHostError> {
        let index = unpack(node).0;
        self.with_at_no_layout(index, |document| document.will_validate(slot_of(node)))
    }
    fn control_validity(&mut self, node: u64) -> Result<ae_js_vm::ControlValidity, DomHostError> {
        let index = unpack(node).0;
        self.with_at_no_layout(index, |document| {
            let flags = match document.validity(slot_of(node)) {
                Ok(flags) => flags,
                // Barred elements (output, fieldset, object) have no flags.
                Err(ae_dom::DomError::TypeMismatch) => {
                    return Ok(ae_js_vm::ControlValidity::default());
                }
                Err(error) => return Err(error),
            };
            Ok(ae_js_vm::ControlValidity {
                value_missing: flags.value_missing(),
                type_mismatch: flags.type_mismatch(),
                pattern_mismatch: flags.pattern_mismatch(),
                too_long: flags.too_long(),
                too_short: flags.too_short(),
                range_underflow: flags.range_underflow(),
                range_overflow: flags.range_overflow(),
                step_mismatch: flags.step_mismatch(),
                bad_input: flags.bad_input(),
                custom_error: flags.custom_error(),
            })
        })
    }
    fn control_validation_message(&mut self, node: u64) -> Result<String, DomHostError> {
        let index = unpack(node).0;
        self.with_at_no_layout(index, |document| {
            match document.validation_message(slot_of(node)) {
                Ok(message) => Ok(message),
                Err(ae_dom::DomError::TypeMismatch | ae_dom::DomError::InvalidNode) => {
                    Ok(String::new())
                }
                Err(error) => Err(error),
            }
        })
    }
    fn set_control_validity(&mut self, node: u64, error: &str) -> Result<(), DomHostError> {
        let index = unpack(node).0;
        self.with_at_no_layout(index, |document| {
            match document.set_custom_validity(slot_of(node), error) {
                // Barred validation elements keep no custom error entry in
                // this tier; setting one is a successful no-op like the DOM
                // host's other unsupported-element guards.
                Ok(()) | Err(ae_dom::DomError::TypeMismatch | ae_dom::DomError::InvalidNode) => {
                    Ok(())
                }
                Err(error) => Err(error),
            }
        })
    }
    fn selected_options(&mut self, select: u64) -> Result<Vec<u64>, DomHostError> {
        let (index, slot) = unpack(select);
        self.with_at_no_layout(index, |document| document.selected_options(slot))
            .map(|found| found.into_iter().map(|slot| pack_in(index, slot)).collect())
    }
    fn table_caption(&mut self, table: u64) -> Result<Option<u64>, DomHostError> {
        let (index, slot) = unpack(table);
        self.read_at(index, |document| document.table_caption(slot))
            .map(|found| found.map(|slot| pack_in(index, slot)))
    }
    fn set_table_caption(&mut self, table: u64, caption: Option<u64>) -> Result<(), DomHostError> {
        let (index, slot) = unpack(table);
        let caption_slot = match caption {
            Some(handle) => {
                let (caption_doc, caption_slot) = unpack(handle);
                if caption_doc != index {
                    return Err(DomHostError::WrongDocument(
                        "the caption belongs to another document".to_owned(),
                    ));
                }
                Some(caption_slot)
            }
            None => None,
        };
        self.with_at(index, |document| {
            document.set_table_caption(slot, caption_slot)
        })
    }
    fn create_table_caption(&mut self, table: u64) -> Result<u64, DomHostError> {
        let (index, slot) = unpack(table);
        self.with_at(index, |document| document.create_table_caption(slot))
            .map(|slot| pack_in(index, slot))
    }
    fn delete_table_caption(&mut self, table: u64) -> Result<(), DomHostError> {
        let (index, slot) = unpack(table);
        self.with_at(index, |document| document.delete_table_caption(slot))
    }
    fn table_head(&mut self, table: u64) -> Result<Option<u64>, DomHostError> {
        let (index, slot) = unpack(table);
        self.read_at(index, |document| document.table_head(slot))
            .map(|found| found.map(|slot| pack_in(index, slot)))
    }
    fn set_table_head(&mut self, table: u64, head: Option<u64>) -> Result<(), DomHostError> {
        let (index, slot) = unpack(table);
        let head = match head {
            Some(handle) => {
                let (head_doc, head_slot) = unpack(handle);
                if head_doc != index {
                    return Err(DomHostError::WrongDocument(
                        "the thead belongs to another document".to_owned(),
                    ));
                }
                Some(head_slot)
            }
            None => None,
        };
        self.with_at(index, |document| document.set_table_head(slot, head))
    }
    fn create_table_head(&mut self, table: u64) -> Result<u64, DomHostError> {
        let (index, slot) = unpack(table);
        self.with_at(index, |document| document.create_table_head(slot))
            .map(|slot| pack_in(index, slot))
    }
    fn delete_table_head(&mut self, table: u64) -> Result<(), DomHostError> {
        let (index, slot) = unpack(table);
        self.with_at(index, |document| document.delete_table_head(slot))
    }
    fn table_foot(&mut self, table: u64) -> Result<Option<u64>, DomHostError> {
        let (index, slot) = unpack(table);
        self.read_at(index, |document| document.table_foot(slot))
            .map(|found| found.map(|slot| pack_in(index, slot)))
    }
    fn set_table_foot(&mut self, table: u64, foot: Option<u64>) -> Result<(), DomHostError> {
        let (index, slot) = unpack(table);
        let foot = match foot {
            Some(handle) => {
                let (foot_doc, foot_slot) = unpack(handle);
                if foot_doc != index {
                    return Err(DomHostError::WrongDocument(
                        "the tfoot belongs to another document".to_owned(),
                    ));
                }
                Some(foot_slot)
            }
            None => None,
        };
        self.with_at(index, |document| document.set_table_foot(slot, foot))
    }
    fn create_table_foot(&mut self, table: u64) -> Result<u64, DomHostError> {
        let (index, slot) = unpack(table);
        self.with_at(index, |document| document.create_table_foot(slot))
            .map(|slot| pack_in(index, slot))
    }
    fn delete_table_foot(&mut self, table: u64) -> Result<(), DomHostError> {
        let (index, slot) = unpack(table);
        self.with_at(index, |document| document.delete_table_foot(slot))
    }
    fn create_table_body(&mut self, table: u64) -> Result<u64, DomHostError> {
        let (index, slot) = unpack(table);
        self.with_at(index, |document| document.create_table_body(slot))
            .map(|slot| pack_in(index, slot))
    }
    fn table_bodies(&mut self, table: u64) -> Result<Vec<u64>, DomHostError> {
        let (index, slot) = unpack(table);
        self.read_at(index, |document| document.table_bodies(slot))
            .map(|found| found.into_iter().map(|slot| pack_in(index, slot)).collect())
    }
    fn table_rows(&mut self, table: u64) -> Result<Vec<u64>, DomHostError> {
        let (index, slot) = unpack(table);
        self.read_at(index, |document| document.table_rows(slot))
            .map(|found| found.into_iter().map(|slot| pack_in(index, slot)).collect())
    }
    fn table_section_rows(&mut self, section: u64) -> Result<Vec<u64>, DomHostError> {
        let (index, slot) = unpack(section);
        self.read_at(index, |document| document.table_section_rows(slot))
            .map(|found| found.into_iter().map(|slot| pack_in(index, slot)).collect())
    }
    fn table_row_cells(&mut self, row: u64) -> Result<Vec<u64>, DomHostError> {
        let (index, slot) = unpack(row);
        self.read_at(index, |document| document.table_row_cells(slot))
            .map(|found| found.into_iter().map(|slot| pack_in(index, slot)).collect())
    }
    fn table_insert_row(&mut self, table: u64, row_index: i32) -> Result<u64, DomHostError> {
        let (index, slot) = unpack(table);
        self.with_at(index, |document| document.table_insert_row(slot, row_index))
            .map(|slot| pack_in(index, slot))
    }
    fn table_delete_row(&mut self, table: u64, row_index: i32) -> Result<(), DomHostError> {
        let (index, slot) = unpack(table);
        self.with_at(index, |document| document.table_delete_row(slot, row_index))
    }
    fn table_section_insert_row(
        &mut self,
        section: u64,
        row_index: i32,
    ) -> Result<u64, DomHostError> {
        let (index, slot) = unpack(section);
        self.with_at(index, |document| {
            document.table_section_insert_row(slot, row_index)
        })
        .map(|slot| pack_in(index, slot))
    }
    fn table_section_delete_row(
        &mut self,
        section: u64,
        row_index: i32,
    ) -> Result<(), DomHostError> {
        let (index, slot) = unpack(section);
        self.with_at(index, |document| {
            document.table_section_delete_row(slot, row_index)
        })
    }
    fn table_row_insert_cell(&mut self, row: u64, cell_index: i32) -> Result<u64, DomHostError> {
        let (index, slot) = unpack(row);
        self.with_at(index, |document| {
            document.table_row_insert_cell(slot, cell_index)
        })
        .map(|slot| pack_in(index, slot))
    }
    fn table_row_delete_cell(&mut self, row: u64, cell_index: i32) -> Result<(), DomHostError> {
        let (index, slot) = unpack(row);
        self.with_at(index, |document| {
            document.table_row_delete_cell(slot, cell_index)
        })
    }
    fn table_row_index(&mut self, row: u64) -> Result<i32, DomHostError> {
        let (index, slot) = unpack(row);
        self.read_at(index, |document| document.table_row_index(slot))
    }
    fn table_row_section_index(&mut self, row: u64) -> Result<i32, DomHostError> {
        let (index, slot) = unpack(row);
        self.read_at(index, |document| document.table_row_section_index(slot))
    }
    fn table_cell_index(&mut self, cell: u64) -> Result<i32, DomHostError> {
        let (index, slot) = unpack(cell);
        self.read_at(index, |document| document.table_cell_index(slot))
    }
    fn dialog_show(&mut self, dialog: u64) -> Result<(), DomHostError> {
        let (index, slot) = unpack(dialog);
        self.with_at(index, |document| document.show_dialog(slot))
    }
    fn dialog_show_modal(&mut self, dialog: u64) -> Result<(), DomHostError> {
        let (index, slot) = unpack(dialog);
        self.with_at(index, |document| document.show_modal_dialog(slot))
    }
    fn dialog_close(
        &mut self,
        dialog: u64,
        return_value: Option<&str>,
    ) -> Result<(), DomHostError> {
        let (index, slot) = unpack(dialog);
        self.with_at(index, |document| document.close_dialog(slot, return_value))
    }
    fn dialog_request_close(
        &mut self,
        dialog: u64,
        return_value: Option<&str>,
    ) -> Result<(), DomHostError> {
        let (index, slot) = unpack(dialog);
        self.with_at(index, |document| {
            document.request_close_dialog(slot, return_value)
        })
    }
    fn dialog_return_value(&mut self, dialog: u64) -> Result<String, DomHostError> {
        let (index, slot) = unpack(dialog);
        self.with_at_no_layout(index, |document| document.dialog_return_value(slot))
    }
    fn set_dialog_return_value(&mut self, dialog: u64, value: &str) -> Result<(), DomHostError> {
        let (index, slot) = unpack(dialog);
        self.with_at_no_layout(index, |document| {
            document.set_dialog_return_value(slot, value)
        })
    }
    fn dialog_closed_by(&mut self, dialog: u64) -> Result<String, DomHostError> {
        let (index, slot) = unpack(dialog);
        self.with_at_no_layout(index, |document| {
            document
                .dialog_closed_by(slot)
                .map(|closed_by| match closed_by {
                    ae_dom::ClosedBy::Any => "any",
                    ae_dom::ClosedBy::CloseRequest => "closerequest",
                    ae_dom::ClosedBy::None => "none",
                })
        })
        .map(str::to_owned)
    }
    fn set_dialog_closed_by(&mut self, dialog: u64, value: &str) -> Result<(), DomHostError> {
        let (index, slot) = unpack(dialog);
        self.with_at(index, |document| {
            document.set_attribute(slot, "closedby", value)
        })
    }
    fn first_child(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| document.first_child(slot))
            .map(|found| found.map(|slot| pack_in(index, slot)))
    }
    fn next_sibling(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| document.next_sibling(slot))
            .map(|found| found.map(|slot| pack_in(index, slot)))
    }

    // `Range` (WHATWG DOM §5.6). The live-range registry and every algorithm
    // stay in `ae-dom`; this host only packs the opaque handle and forwards the
    // boundary points. `i8` comparison results collapse `Ordering` to the
    // spec's -1/0/1.

    fn create_range(&mut self, document: u64) -> Result<u64, DomHostError> {
        let index = unpack(document).0;
        let root = slot_of(document);
        let live_id = self.with_at_no_layout(index, |tree| tree.create_range(root, 0, root, 0))?;
        Ok(self.register_range(index, live_id))
    }
    fn range_release(&mut self, range: u64) -> Result<(), DomHostError> {
        let (doc_index, live_id) = self.lookup_range(range)?;
        self.with_at_no_layout(doc_index, |tree| tree.release_range(live_id))?;
        self.ranges.remove(&range);
        Ok(())
    }
    fn range_start_container(&mut self, range: u64) -> Result<u64, DomHostError> {
        let (doc_index, live_id) = self.lookup_range(range)?;
        let (start_doc, _) = self.lookup_range_documents(range)?;
        self.read_at(doc_index, |tree| {
            tree.range(live_id)
                .map(|value| pack_in(start_doc, value.start().node))
        })
    }
    fn range_start_offset(&mut self, range: u64) -> Result<u32, DomHostError> {
        let (doc_index, live_id) = self.lookup_range(range)?;
        self.read_at(doc_index, |tree| {
            tree.range(live_id).map(|value| value.start().offset)
        })
    }
    fn range_end_container(&mut self, range: u64) -> Result<u64, DomHostError> {
        let (doc_index, live_id) = self.lookup_range(range)?;
        let (_, end_doc) = self.lookup_range_documents(range)?;
        self.read_at(doc_index, |tree| {
            tree.range(live_id)
                .map(|value| pack_in(end_doc, value.end().node))
        })
    }
    fn range_end_offset(&mut self, range: u64) -> Result<u32, DomHostError> {
        let (doc_index, live_id) = self.lookup_range(range)?;
        self.read_at(doc_index, |tree| {
            tree.range(live_id).map(|value| value.end().offset)
        })
    }
    fn range_collapsed(&mut self, range: u64) -> Result<bool, DomHostError> {
        let (doc_index, live_id) = self.lookup_range(range)?;
        self.read_at(doc_index, |tree| {
            tree.range(live_id).map(Range::is_collapsed)
        })
    }
    fn range_common_ancestor(&mut self, range: u64) -> Result<u64, DomHostError> {
        let (doc_index, live_id) = self.lookup_range(range)?;
        self.read_at(doc_index, |tree| tree.range_common_ancestor(live_id))
            .map(|slot| pack_in(doc_index, slot))
    }
    fn range_set_start(&mut self, range: u64, node: u64, offset: u32) -> Result<(), DomHostError> {
        self.range_set_endpoint(range, node, offset, true)
    }
    fn range_set_end(&mut self, range: u64, node: u64, offset: u32) -> Result<(), DomHostError> {
        self.range_set_endpoint(range, node, offset, false)
    }
    fn range_set_start_before(&mut self, range: u64, node: u64) -> Result<(), DomHostError> {
        self.with_range_on_node(range, node, |tree, live_id, slot| {
            tree.range_set_start_before(live_id, slot)
        })
    }
    fn range_set_start_after(&mut self, range: u64, node: u64) -> Result<(), DomHostError> {
        self.with_range_on_node(range, node, |tree, live_id, slot| {
            tree.range_set_start_after(live_id, slot)
        })
    }
    fn range_set_end_before(&mut self, range: u64, node: u64) -> Result<(), DomHostError> {
        self.with_range_on_node(range, node, |tree, live_id, slot| {
            tree.range_set_end_before(live_id, slot)
        })
    }
    fn range_set_end_after(&mut self, range: u64, node: u64) -> Result<(), DomHostError> {
        self.with_range_on_node(range, node, |tree, live_id, slot| {
            tree.range_set_end_after(live_id, slot)
        })
    }
    fn range_collapse(&mut self, range: u64, to_start: bool) -> Result<(), DomHostError> {
        let (doc_index, live_id) = self.lookup_range(range)?;
        let to = if to_start {
            CollapseTo::Start
        } else {
            CollapseTo::End
        };
        self.with_at_no_layout(doc_index, |tree| tree.range_collapse(live_id, to))
    }
    fn range_select_node(&mut self, range: u64, node: u64) -> Result<(), DomHostError> {
        self.with_range_on_node(range, node, |tree, live_id, slot| {
            tree.range_select_node(live_id, slot)
        })
    }
    fn range_select_node_contents(&mut self, range: u64, node: u64) -> Result<(), DomHostError> {
        self.with_range_on_node(range, node, |tree, live_id, slot| {
            tree.range_select_node_contents(live_id, slot)
        })
    }
    fn range_compare_point(
        &mut self,
        range: u64,
        node: u64,
        offset: u32,
    ) -> Result<i8, DomHostError> {
        let (doc_index, live_id) = self.lookup_range(range)?;
        let (node_doc, slot) = unpack(node);
        if doc_index != node_doc {
            return Err(dom_host_error(DomError::WrongDocument));
        }
        self.read_at(doc_index, |tree| {
            tree.range_compare_point(live_id, slot, offset)
        })
        .map(ordering_code)
    }
    fn range_compare_boundary_points(
        &mut self,
        range: u64,
        how: u16,
        source: u64,
    ) -> Result<i8, DomHostError> {
        let how = CompareHow::try_from(how).map_err(dom_host_error)?;
        let (doc_index, live_id) = self.lookup_range(range)?;
        let (source_doc, source_id) = self.lookup_range(source)?;
        if doc_index != source_doc {
            return Err(dom_host_error(DomError::WrongDocument));
        }
        self.read_at(doc_index, |tree| {
            let source = tree.range(source_id)?;
            tree.range_compare_boundary_points(live_id, how, &source)
        })
        .map(ordering_code)
    }
    fn range_clone_contents(&mut self, range: u64) -> Result<u64, DomHostError> {
        let (doc_index, live_id) = self.lookup_range(range)?;
        self.with_at_no_layout(doc_index, |tree| tree.range_clone_contents(live_id))
            .map(|slot| pack_in(doc_index, slot))
    }
    fn range_delete_contents(&mut self, range: u64) -> Result<(), DomHostError> {
        let (doc_index, live_id) = self.lookup_range(range)?;
        self.with_at(doc_index, |tree| tree.range_delete_contents(live_id))?;
        if doc_index == 0 {
            self.style.mark_dirty();
        }
        Ok(())
    }
    fn range_extract_contents(&mut self, range: u64) -> Result<u64, DomHostError> {
        let (doc_index, live_id) = self.lookup_range(range)?;
        let extracted = self.with_at(doc_index, |tree| tree.range_extract_contents(live_id))?;
        if doc_index == 0 {
            self.style.mark_dirty();
        }
        Ok(pack_in(doc_index, extracted))
    }
    fn range_create_contextual_fragment(
        &mut self,
        range: u64,
        html: &str,
    ) -> Result<u64, DomHostError> {
        if range == 0 {
            let is_html = self.meta_at(0).map_or(true, |meta| meta.is_html);
            let fragment = self.with_at_no_layout(0, |tree| {
                tree.create_contextual_fragment(None, is_html, html)
            })?;
            return Ok(pack_in(0, fragment));
        }
        let (doc_index, live_id) = self.lookup_range(range)?;
        let is_html = self.meta_at(doc_index).map_or(true, |meta| meta.is_html);
        let fragment = self.with_at_no_layout(doc_index, |tree| {
            tree.range_create_contextual_fragment(live_id, is_html, html)
        })?;
        Ok(pack_in(doc_index, fragment))
    }
    fn range_insert_node(&mut self, range: u64, node: u64) -> Result<(), DomHostError> {
        let (doc_index, live_id) = self.lookup_range(range)?;
        let (node_doc, slot) = unpack(node);
        if doc_index != node_doc {
            // The binding adopts the node into the range's document first
            // (after `range_insert_node_pre_check`), so a foreign handle here
            // is a caller bug rather than a conformance outcome.
            return Err(dom_host_error(DomError::WrongDocument));
        }
        self.with_at(doc_index, |tree| tree.range_insert_node(live_id, slot))?;
        if doc_index == 0 {
            self.style.mark_dirty();
        }
        Ok(())
    }
    fn range_insert_node_pre_check(&mut self, range: u64, node: u64) -> Result<(), DomHostError> {
        let (doc_index, live_id) = self.lookup_range(range)?;
        let (node_doc, node_slot) = unpack(node);
        if doc_index == node_doc {
            // Same document: `range_insert_node` runs the full validation
            // itself, and no adoption precedes it.
            return Ok(());
        }
        let dest_ref = self.document_at(doc_index)?;
        let src_ref = self.document_at(node_doc)?;
        let dest = dest_ref
            .try_borrow()
            .map_err(|_| DomHostError::Host("document is busy".to_owned()))?;
        let src = src_ref
            .try_borrow()
            .map_err(|_| DomHostError::Host("source document is busy".to_owned()))?;
        let (parent, reference) = dest.range_insert_target(live_id).map_err(dom_host_error)?;
        dest.ensure_pre_insert_from(parent, reference, &src, node_slot)
            .map_err(dom_host_error)
    }
    fn range_surround_contents_pre_check(
        &mut self,
        range: u64,
        new_parent: u64,
    ) -> Result<(), DomHostError> {
        let (doc_index, live_id) = self.lookup_range(range)?;
        let (node_doc, node_slot) = unpack(new_parent);
        if doc_index == node_doc {
            return Ok(());
        }
        let dest_ref = self.document_at(doc_index)?;
        let src_ref = self.document_at(node_doc)?;
        let dest = dest_ref
            .try_borrow()
            .map_err(|_| DomHostError::Host("document is busy".to_owned()))?;
        let src = src_ref
            .try_borrow()
            .map_err(|_| DomHostError::Host("source document is busy".to_owned()))?;
        dest.range_surround_pre_check_from(live_id, &src, node_slot)
            .map_err(dom_host_error)
    }
    fn range_surround_contents(&mut self, range: u64, new_parent: u64) -> Result<(), DomHostError> {
        let (doc_index, live_id) = self.lookup_range(range)?;
        let (node_doc, slot) = unpack(new_parent);
        if doc_index != node_doc {
            return Err(dom_host_error(DomError::WrongDocument));
        }
        self.with_at(doc_index, |tree| {
            tree.range_surround_contents(live_id, slot)
        })?;
        if doc_index == 0 {
            self.style.mark_dirty();
        }
        Ok(())
    }
    fn range_to_string(&mut self, range: u64) -> Result<String, DomHostError> {
        let (doc_index, live_id) = self.lookup_range(range)?;
        self.read_at(doc_index, |tree| tree.range_to_string(live_id))
    }
    fn range_is_point_in_range(
        &mut self,
        range: u64,
        node: u64,
        offset: u32,
    ) -> Result<bool, DomHostError> {
        let (doc_index, live_id) = self.lookup_range(range)?;
        let (node_doc, slot) = unpack(node);
        if doc_index != node_doc {
            return Ok(false);
        }
        self.read_at(doc_index, |tree| {
            tree.range_is_point_in_range(live_id, slot, offset)
        })
    }
    fn range_intersects_node(&mut self, range: u64, node: u64) -> Result<bool, DomHostError> {
        let (doc_index, live_id) = self.lookup_range(range)?;
        let (node_doc, slot) = unpack(node);
        if doc_index != node_doc {
            return Ok(false);
        }
        self.read_at(doc_index, |tree| tree.range_intersects_node(live_id, slot))
    }
    fn range_clone(&mut self, range: u64) -> Result<u64, DomHostError> {
        let (doc_index, live_id) = self.lookup_range(range)?;
        let (start_doc, end_doc) = self.lookup_range_documents(range)?;
        let cloned = self.with_at_no_layout(doc_index, |tree| tree.range_clone(live_id))?;
        let handle = self.register_range(doc_index, cloned);
        // The copy inherited the source's endpoints, so it inherits the
        // documents that validate them.
        if let Some(entry) = self.ranges.get_mut(&handle) {
            entry.2 = start_doc;
            entry.3 = end_doc;
        }
        Ok(handle)
    }
    fn range_detach(&mut self, range: u64) -> Result<(), DomHostError> {
        let (doc_index, live_id) = self.lookup_range(range)?;
        self.read_at(doc_index, |tree| tree.range_detach(live_id))
    }
    fn attach_shadow(
        &mut self,
        host: u64,
        mode: &str,
        delegates_focus: bool,
        slot_assignment: &str,
        serializable: bool,
        clonable: bool,
    ) -> Result<u64, DomHostError> {
        let index = unpack(host).0;
        // Spec: WHATWG DOM §4.8. The VM has already rejected an unknown enum
        // value with a `TypeError`, so these conversions only re-check the
        // contract between the two halves.
        let mode = match mode {
            "open" => ShadowRootMode::Open,
            "closed" => ShadowRootMode::Closed,
            other => {
                return Err(DomHostError::TypeMismatch(format!(
                    "unknown shadow root mode '{other}'"
                )));
            }
        };
        let slot_assignment = match slot_assignment {
            "named" => SlotAssignmentMode::Named,
            "manual" => SlotAssignmentMode::Manual,
            other => {
                return Err(DomHostError::TypeMismatch(format!(
                    "unknown slot assignment mode '{other}'"
                )));
            }
        };
        let options = ShadowOptions {
            mode,
            delegates_focus,
            slot_assignment,
            clonable,
            serializable,
        };
        let root = self.with_at(index, |document| {
            document.attach_shadow(slot_of(host), options)
        })?;
        // A new tree scope changes inheritance and `:host`/`::slotted` matching.
        self.style.mark_dirty();
        Ok(pack_in(index, root))
    }
    fn shadow_root(&mut self, host: u64) -> Result<Option<u64>, DomHostError> {
        let index = unpack(host).0;
        self.read_at(index, |document| document.shadow_root(slot_of(host)))
            .map(|found| found.map(|node| pack_in(index, node)))
    }
    fn shadow_root_info(&mut self, root: u64) -> Result<Option<ShadowRootInfo>, DomHostError> {
        let (index, slot) = unpack(root);
        self.read_at(index, |document| {
            let Some(host) = document.shadow_host(slot)? else {
                return Ok(None);
            };
            let options = document.shadow_options(slot)?;
            Ok(Some(ShadowRootInfo {
                host: pack_in(index, host),
                mode: shadow_mode_name(options.mode).to_owned(),
                slot_assignment: slot_assignment_name(options.slot_assignment).to_owned(),
                delegates_focus: options.delegates_focus,
                serializable: options.serializable,
                clonable: options.clonable,
            }))
        })
    }
    fn style_sheet_owners(&mut self, root: u64) -> Result<Vec<u64>, DomHostError> {
        let (index, slot) = unpack(root);
        self.read_at(index, |document| stylesheets::sheet_owners(document, slot))
            .map(|owners| {
                owners
                    .into_iter()
                    .map(|node| pack_in(index, node))
                    .collect()
            })
    }
    fn style_sheet_disabled(&mut self, owner: u64) -> Result<Option<bool>, DomHostError> {
        let (index, node) = unpack(owner);
        self.read_at(index, |document| {
            if !document.is_connected(node)? || !stylesheets::is_sheet_owner(document, node)? {
                return Ok(None);
            }
            document.style_sheet_disabled(node).map(Some)
        })
    }
    fn set_style_sheet_disabled(&mut self, owner: u64, disabled: bool) -> Result<(), DomHostError> {
        let (index, node) = unpack(owner);
        self.with_at(index, |document| {
            document.set_style_sheet_disabled(node, disabled)
        })?;
        self.style.mark_dirty();
        Ok(())
    }
    fn shadow_inner_html(&mut self, root: u64) -> Result<String, DomHostError> {
        let (index, slot) = unpack(root);
        self.read_at(index, |document| {
            document.shadow_options(slot)?;
            document.outer_html(slot)
        })
    }
    fn set_shadow_inner_html(&mut self, root: u64, html: &str) -> Result<(), DomHostError> {
        let index = unpack(root).0;
        let Some(host) = self.shadow_root_info(root)?.map(|info| info.host) else {
            return Err(DomHostError::NotSupported(
                "the node is not a shadow root".to_owned(),
            ));
        };
        let links = self.with_at(index, |document| {
            let root = slot_of(root);
            // Spec: WHATWG HTML §13.2.6, fragment parsing. The shadow root is
            // not an element, so parse into a context element named after the
            // host and move the parsed children into the root.
            let context_name = document.element_local_name(slot_of(host))?.to_owned();
            let context = document.create_element(&context_name)?;
            document.set_inner_html(context, html)?;
            while let Some(child) = document.first_child(root)? {
                document.remove_child(root, child)?;
            }
            while let Some(child) = document.first_child(context)? {
                document.append_child(root, child)?;
            }
            stylesheet_link_candidates(document, root)
        })?;
        self.style.mark_dirty();
        self.note_inserted_stylesheet_links(index, &links)?;
        Ok(())
    }
    fn selection_anchor(&mut self) -> Result<Option<SelectionPoint>, DomHostError> {
        let backwards = self.selection_backwards;
        let Some((index, id, _)) = self.selection_live else {
            return Ok(None);
        };
        self.read_at(index, |document| {
            let range = document.range(id)?;
            let point = if backwards {
                range.end()
            } else {
                range.start()
            };
            Ok(Some(SelectionPoint {
                node: pack_in(index, point.node),
                offset: point.offset,
            }))
        })
    }
    fn selection_focus(&mut self) -> Result<Option<SelectionPoint>, DomHostError> {
        let backwards = self.selection_backwards;
        let Some((index, id, _)) = self.selection_live else {
            return Ok(None);
        };
        self.read_at(index, |document| {
            let range = document.range(id)?;
            let point = if backwards {
                range.start()
            } else {
                range.end()
            };
            Ok(Some(SelectionPoint {
                node: pack_in(index, point.node),
                offset: point.offset,
            }))
        })
    }
    fn selection_range(
        &mut self,
    ) -> Result<Option<(SelectionPoint, SelectionPoint)>, DomHostError> {
        let Some((index, id, _)) = self.selection_live else {
            return Ok(None);
        };
        self.read_at(index, |document| {
            let range = document.range(id)?;
            Ok(Some((
                SelectionPoint {
                    node: pack_in(index, range.start().node),
                    offset: range.start().offset,
                },
                SelectionPoint {
                    node: pack_in(index, range.end().node),
                    offset: range.end().offset,
                },
            )))
        })
    }
    fn selection_is_backwards(&mut self) -> Result<bool, DomHostError> {
        Ok(self.selection_backwards)
    }
    fn set_selection(
        &mut self,
        anchor: SelectionPoint,
        focus: SelectionPoint,
    ) -> Result<(), DomHostError> {
        let (anchor_doc, anchor_node) = unpack(anchor.node);
        let (focus_doc, focus_node) = unpack(focus.node);
        // Each point is validated in the document that owns it: a selection may
        // span trees (`Selection.addRange` of another document's range).
        let anchor_point = self.read_at(anchor_doc, |document| {
            document.validate_boundary_point(anchor_node, anchor.offset)
        })?;
        let focus_point = self.read_at(focus_doc, |document| {
            document.validate_boundary_point(focus_node, focus.offset)
        })?;
        // Selection API §Definition: the anchor is the range's end when the focus
        // precedes it. Points in different documents have no relative position, so
        // document order decides; a collapsed selection reports forward.
        let focus_precedes = if anchor_doc == focus_doc {
            self.read_at(anchor_doc, |document| {
                document.compare_boundary_points(focus_point, anchor_point)
            })? == ae_dom::PointOrder::Before
        } else {
            focus_doc < anchor_doc
        };
        // The selection is stored as a live range in the document holding its
        // points, so mutation bookkeeping updates it and `getRangeAt()` can hand
        // back a live view (`Selection` is a live range in the spec).
        let owner = if anchor_doc == focus_doc {
            anchor_doc
        } else {
            0
        };
        let (start, end) = if focus_precedes {
            (focus_point, anchor_point)
        } else {
            (anchor_point, focus_point)
        };
        self.release_selection()?;
        let id = self.with_at_no_layout(owner, |document| {
            document.create_range(start.node, start.offset, end.node, end.offset)
        })?;
        let handle = self.register_range(owner, id);
        if let Some(entry) = self.ranges.get_mut(&handle) {
            entry.2 = if start.node == anchor_node {
                owner
            } else {
                anchor_doc
            };
            entry.3 = if end.node == anchor_node {
                owner
            } else {
                focus_doc
            };
        }
        self.selection_live = Some((owner, id, handle));
        self.selection_backwards = focus_precedes;
        // Keep the legacy `Document::selection()` value (read by the shell and
        // host tests) synchronized with the live range when both points are in
        // the primary document.
        if anchor_doc == focus_doc && owner == 0 {
            let range = self.read_at(0, |tree| tree.range(id))?;
            self.with_at_no_layout(0, |tree| {
                tree.set_selection_range(range);
                Ok(())
            })?;
        } else {
            self.with_at_no_layout(0, |tree| {
                tree.clear_selection();
                Ok(())
            })?;
        }
        Ok(())
    }
    /// The opaque handle of the selection's live range, for `getRangeAt`.
    fn selection_range_handle(&mut self) -> Result<Option<u64>, DomHostError> {
        Ok(self.selection_live.map(|(_, _, handle)| handle))
    }
    /// Releases the selection's association with its live range, if any.
    ///
    /// The range itself stays registered: Selection API §5 only
    /// disassociates the selection, so a `Range` object returned by
    /// `getRangeAt()` (or passed to `addRange()`) remains valid after
    /// `removeAllRanges()` and a selection change.
    fn release_selection(&mut self) -> Result<(), DomHostError> {
        if let Some((index, _, _)) = self.selection_live.take() {
            self.with_at_no_layout(index, |document| {
                document.clear_selection();
                Ok(())
            })?;
            if index != 0 {
                self.with_at_no_layout(0, |document| {
                    document.clear_selection();
                    Ok(())
                })?;
            }
        }
        Ok(())
    }
    fn clear_selection(&mut self) -> Result<(), DomHostError> {
        self.release_selection()?;
        self.selection_backwards = false;
        Ok(())
    }
    fn collapse_selection(&mut self, to_start: bool) -> Result<(), DomHostError> {
        let to = if to_start {
            CollapseTo::Start
        } else {
            CollapseTo::End
        };
        let Some((index, id, _)) = self.selection_live else {
            return Err(dom_host_error(DomError::NotFound));
        };
        self.with_at_no_layout(index, |document| document.range_collapse(id, to))?;
        self.selection_backwards = false;
        self.mirror_primary_selection_from_live()?;
        Ok(())
    }

    fn select_all_children(&mut self, node: u64) -> Result<(), DomHostError> {
        self.dh_select_all_children(node)
    }
    fn delete_selection_contents(&mut self) -> Result<(), DomHostError> {
        self.dh_delete_selection_contents()
    }
    fn selection_string(&mut self) -> Result<String, DomHostError> {
        self.dh_selection_string()
    }
    fn canvas_fill_rect(
        &mut self,
        element: u64,
        fill: ae_js_vm::CanvasFill,
    ) -> Result<(), DomHostError> {
        self.dh_canvas_fill_rect(element, fill)
    }
    fn canvas_clear(&mut self, element: u64) -> Result<(), DomHostError> {
        self.dh_canvas_clear(element)
    }
    fn canvas_read_pixels(
        &mut self,
        element: u64,
        bitmap_width: u32,
        bitmap_height: u32,
        sx: i64,
        sy: i64,
        sw: u32,
        sh: u32,
    ) -> Result<(Option<bool>, Vec<u8>), DomHostError> {
        let (index, slot) = unpack(element);
        self.read_at(index, |document| {
            let (space, rgba) =
                document.read_canvas_pixels(slot, bitmap_width, bitmap_height, sx, sy, sw, sh)?;
            let is_p3 = space.map(|s| s == ae_dom::CanvasColorSpace::DisplayP3);
            Ok((is_p3, rgba))
        })
    }
    fn canvas_put_pixels(
        &mut self,
        element: u64,
        put: ae_js_vm::CanvasPut<'_>,
    ) -> Result<(), DomHostError> {
        self.dh_canvas_put_pixels(element, put)
    }
    fn canvas_fill_path(
        &mut self,
        element: u64,
        paint: &ae_js_vm::CanvasPathPaint<'_>,
    ) -> Result<(), DomHostError> {
        self.dh_canvas_fill_path(element, paint)
    }
    fn canvas_stroke_path(
        &mut self,
        element: u64,
        paint: &ae_js_vm::CanvasPathPaint<'_>,
        stroke: ae_js_vm::CanvasStroke,
    ) -> Result<(), DomHostError> {
        self.dh_canvas_stroke_path(element, paint, stroke)
    }
    fn canvas_draw_image(
        &mut self,
        dst_element: u64,
        src_element: u64,
        draw: ae_js_vm::CanvasDrawImage,
    ) -> Result<(), DomHostError> {
        self.dh_canvas_draw_image(dst_element, src_element, draw)
    }
    fn range_string(
        &mut self,
        start: SelectionPoint,
        end: SelectionPoint,
    ) -> Result<String, DomHostError> {
        self.dh_range_string(start, end)
    }
    fn last_child(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
        self.dh_last_child(handle)
    }
    fn previous_sibling(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
        self.dh_previous_sibling(handle)
    }
    fn create_observer(&mut self) -> Result<u64, DomHostError> {
        self.dh_create_observer()
    }
    fn observe(
        &mut self,
        observer: u64,
        target: u64,
        options: MutationObserverInit,
    ) -> Result<(), DomHostError> {
        self.dh_observe(observer, target, options)
    }
    fn take_records(&mut self, observer: u64) -> Result<Vec<MutationRecord>, DomHostError> {
        self.dh_take_records(observer)
    }
    fn disconnect_observer(&mut self, observer: u64) -> Result<(), DomHostError> {
        self.dh_disconnect_observer(observer)
    }
    fn element_from_point(
        &mut self,
        document: u64,
        x: f64,
        y: f64,
    ) -> Result<Option<u64>, DomHostError> {
        self.dh_element_from_point(document, x, y)
    }
    fn elements_from_point(
        &mut self,
        document: u64,
        x: f64,
        y: f64,
    ) -> Result<Vec<u64>, DomHostError> {
        self.dh_elements_from_point(document, x, y)
    }
    fn element_viewport_size(&mut self, element: u64) -> Result<(f64, f64), DomHostError> {
        match unpack(element).0 {
            0 => Ok(self.view().viewport()),
            index => Ok(self.nested_viewport(index)?.unwrap_or((0.0, 0.0))),
        }
    }
    fn viewport_size(&mut self) -> (f64, f64) {
        self.dh_viewport_size()
    }
    fn computed_list_image(&mut self, element: u64) -> Result<String, DomHostError> {
        self.dh_computed_list_image(element)
    }
    fn set_animated_list_image(
        &mut self,
        element: u64,
        value: Option<String>,
    ) -> Result<(), DomHostError> {
        self.dh_set_animated_list_image(element, value)
    }
    fn set_animated_display(
        &mut self,
        element: u64,
        value: Option<String>,
    ) -> Result<(), DomHostError> {
        self.dh_set_animated_display(element, value)
    }
    fn computed_display(&mut self, element: u64) -> Result<String, DomHostError> {
        self.dh_computed_display(element)
    }
    fn element_offsets(&mut self, element: u64) -> Result<ae_js_vm::ElementOffsets, DomHostError> {
        self.dh_element_offsets(element)
    }
    fn client_rects(&mut self, element: u64) -> Result<Vec<ClientRect>, DomHostError> {
        self.dh_client_rects(element)
    }
    fn bounding_client_rect(&mut self, element: u64) -> Result<ClientRect, DomHostError> {
        self.dh_bounding_client_rect(element)
    }
    fn layout_box_metrics(
        &mut self,
        element: u64,
    ) -> Result<ae_js_vm::LayoutBoxMetrics, DomHostError> {
        self.dh_layout_box_metrics(element)
    }
    fn set_element_scroll_offset(
        &mut self,
        element: u64,
        x: f64,
        y: f64,
    ) -> Result<(), DomHostError> {
        self.dh_set_element_scroll_offset(element, x, y)
    }
    fn intersection_clip_rect(
        &mut self,
        root: Option<u64>,
        target: u64,
    ) -> Result<Option<ClientRect>, DomHostError> {
        self.dh_intersection_clip_rect(root, target)
    }
    fn computed_property_value(
        &mut self,
        element: u64,
        pseudo: Option<&str>,
        property: &str,
    ) -> Result<String, DomHostError> {
        self.dh_computed_property_value(element, pseudo, property)
    }
    fn computed_property_names(
        &mut self,
        element: u64,
        pseudo: Option<&str>,
    ) -> Result<Vec<String>, DomHostError> {
        self.dh_computed_property_names(element, pseudo)
    }
    fn dom_mutation_epoch(&self) -> u64 {
        self.dh_dom_mutation_epoch()
    }
    fn layout_revision(&self) -> Option<u64> {
        self.dh_layout_revision()
    }
    fn typed_om_property_value(
        &mut self,
        element: u64,
        property: &str,
    ) -> Result<Option<String>, DomHostError> {
        self.dh_typed_om_property_value(element, property)
    }
    fn assigned_slot_node(&mut self, node_handle: u64) -> Result<Option<u64>, DomHostError> {
        self.dh_assigned_slot_node(node_handle)
    }
    fn assign_slot(&mut self, slot_handle: u64, nodes: &[u64]) -> Result<(), DomHostError> {
        self.dh_assign_slot(slot_handle, nodes)
    }
    fn slot_assigned_nodes(
        &mut self,
        slot_handle: u64,
        flatten: bool,
    ) -> Result<Vec<u64>, DomHostError> {
        self.dh_slot_assigned_nodes(slot_handle, flatten)
    }
    fn slot_assigned_elements(
        &mut self,
        slot_handle: u64,
        flatten: bool,
    ) -> Result<Vec<u64>, DomHostError> {
        self.dh_slot_assigned_elements(slot_handle, flatten)
    }
    fn active_css_animations(&mut self, element: u64) -> Result<Vec<String>, DomHostError> {
        self.dh_active_css_animations(element)
    }
    fn svg_text_char_count(&mut self, element: u64) -> Result<u32, DomHostError> {
        self.dh_svg_text_char_count(element)
    }
    fn svg_set_current_time(&mut self, svg: u64, seconds: f64) -> Result<(), DomHostError> {
        self.dh_svg_set_current_time(svg, seconds)
    }
    fn svg_current_time(&mut self, svg: u64) -> Result<f64, DomHostError> {
        self.dh_svg_current_time(svg)
    }
    fn svg_pause_animations(&mut self, svg: u64, paused: bool) -> Result<(), DomHostError> {
        self.dh_svg_pause_animations(svg, paused)
    }
    fn svg_animations_paused(&mut self, svg: u64) -> Result<bool, DomHostError> {
        self.dh_svg_animations_paused(svg)
    }
    fn svg_animation_begin(&mut self, element: u64, offset_ms: f64) -> Result<(), DomHostError> {
        self.dh_svg_animation_begin(element, offset_ms)
    }
    fn svg_animation_end(&mut self, element: u64, offset_ms: f64) -> Result<(), DomHostError> {
        self.dh_svg_animation_end(element, offset_ms)
    }
    fn svg_text_char_start_pos(
        &mut self,
        element: u64,
        char_index: u32,
    ) -> Result<(f64, f64), DomHostError> {
        self.dh_svg_text_char_start_pos(element, char_index)
    }
    fn set_pointer_position(
        &mut self,
        x: f64,
        y: f64,
    ) -> Result<(Option<u64>, Option<u64>), DomHostError> {
        self.dh_set_pointer_position(x, y)
    }
    fn css_supports_condition(&mut self, condition: &str) -> bool {
        Self::dh_css_supports_condition(condition)
    }
    fn css_supports_declaration(&mut self, property: &str, value: &str) -> bool {
        Self::dh_css_supports_declaration(property, value)
    }
    fn css_property_is_supported(&mut self, property: &str) -> bool {
        Self::dh_css_property_is_supported(property)
    }
    fn media_query_matches(&mut self, query: &str) -> (String, bool) {
        self.dh_media_query_matches(query)
    }
    fn style_sheet_css_text(&mut self, owner: u64) -> Result<Option<String>, DomHostError> {
        self.dh_style_sheet_css_text(owner)
    }
    fn set_style_sheet_css_text(&mut self, owner: u64, css_text: &str) -> Result<(), DomHostError> {
        self.dh_set_style_sheet_css_text(owner, css_text)
    }
    fn set_adopted_style_sheets(
        &mut self,
        root: u64,
        sheets: Vec<String>,
    ) -> Result<(), DomHostError> {
        self.dh_set_adopted_style_sheets(root, &sheets)
    }
    fn take_pending_stylesheet_links(&mut self) -> Vec<u64> {
        self.dh_take_pending_stylesheet_links()
    }
    fn load_linked_stylesheet(
        &mut self,
        handle: u64,
    ) -> Result<ae_js_vm::LinkedStylesheetOutcome, DomHostError> {
        self.dh_load_linked_stylesheet(handle)
    }
    fn document_base_href(
        &mut self,
        document: u64,
    ) -> Result<Option<Option<String>>, DomHostError> {
        let (index, slot) = unpack(document);
        if index == 0 {
            self.sync_primary_deltas();
            let epoch = {
                let shared = self
                    .shared
                    .try_borrow()
                    .map_err(|_| DomHostError::Host("document table is busy".to_owned()))?;
                if let Some((cached_epoch, ref raw)) = shared.cached_base_href
                    && cached_epoch == shared.delta_seq
                {
                    return Ok(Some(raw.clone()));
                }
                shared.delta_seq
            };
            let found = self.read_host_at(0, |doc| {
                first_html_base_href(doc, slot).map_err(dom_host_error)
            })?;
            if let Ok(mut shared) = self.shared.try_borrow_mut()
                && shared.delta_seq == epoch
            {
                shared.cached_base_href = Some((epoch, found.clone()));
            }
            return Ok(Some(found));
        }
        let found = self.read_host_at(index, |doc| {
            first_html_base_href(doc, slot).map_err(dom_host_error)
        })?;
        Ok(Some(found))
    }
}
