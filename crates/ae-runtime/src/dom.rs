//! Embedder DOM host backed by one [`ae_dom::Document`].
//!
//! Spec: WHATWG DOM §4 and WHATWG HTML §7.3. The runtime owns the document and
//! its HTML skeleton (`html`/`body`); the JavaScript realm receives only opaque
//! `u64` handles. Handles pack a node's index and generation, so a stale slot
//! is rejected by `ae-dom` instead of aliasing a reused row.
//!
//! Selector queries are answered by the [`selectors`] adapter, which projects the tree onto
//! `ae-style`'s `Element` trait and matches with `ae-css` selector lists.

use std::cell::{Ref, RefCell};
use std::rc::Rc;

use ae_base::NodeSlot;
use ae_dom::{Document, DomError};
use ae_js_vm::{AttributeName, AttributeValue, DomHost, DomHostError};

mod selectors;

/// One runtime document shared between the realm host and the embedder.
#[derive(Debug)]
pub(crate) struct RuntimeDomHost {
    document: Rc<RefCell<Document>>,
}

/// The embedder-visible half of an installed document.
pub(crate) type DocumentRef = Rc<RefCell<Document>>;

impl RuntimeDomHost {
    /// Creates a document with an `<html><body>` skeleton and its realm host.
    ///
    /// A fresh document has only a document node. The runtime supplies the
    /// element child and body that `document.documentElement` and
    /// `document.body` require (WHATWG HTML §7.3), which no parser in this
    /// tier would otherwise create.
    ///
    /// # Errors
    /// Returns [`DomError`] when the heap, a node, or a tree operation fails.
    pub(crate) fn new() -> Result<(Self, DocumentRef), DomError> {
        let mut document = Document::new()?;
        let root = document.root();
        let html = document.create_element("html")?;
        document.append_child(root, html)?;
        let body = document.create_element("body")?;
        document.append_child(html, body)?;
        let document = Rc::new(RefCell::new(document));
        Ok((
            Self {
                document: Rc::clone(&document),
            },
            document,
        ))
    }

    fn with<T>(
        &self,
        call: impl FnOnce(&mut Document) -> Result<T, DomError>,
    ) -> Result<T, DomHostError> {
        // Reentrancy is an embedder bug, not a script error: report it instead
        // of panicking the way `borrow_mut` would.
        let mut document = self
            .document
            .try_borrow_mut()
            .map_err(|_| DomHostError::Host("document is busy".to_owned()))?;
        call(&mut document).map_err(dom_host_error)
    }

    fn read<T>(
        &self,
        call: impl FnOnce(&Document) -> Result<T, DomError>,
    ) -> Result<T, DomHostError> {
        let document = self
            .document
            .try_borrow()
            .map_err(|_| DomHostError::Host("document is busy".to_owned()))?;
        call(&document).map_err(dom_host_error)
    }

    /// Read-only borrow for calls that already report [`DomHostError`].
    fn read_host<T>(
        &self,
        call: impl FnOnce(&Document) -> Result<T, DomHostError>,
    ) -> Result<T, DomHostError> {
        let document = self
            .document
            .try_borrow()
            .map_err(|_| DomHostError::Host("document is busy".to_owned()))?;
        call(&document)
    }
}

/// Packs a node slot into the opaque handle the realm stores.
fn pack(slot: NodeSlot) -> u64 {
    (u64::from(slot.generation()) << 32) | u64::from(slot.raw_index())
}

/// Unpacks a handle. A forged handle cannot name another live node because
/// `ae-dom` compares both index and generation.
fn unpack(handle: u64) -> NodeSlot {
    NodeSlot::new(
        u32::try_from(handle & u64::from(u32::MAX)).unwrap_or_default(),
        u32::try_from(handle >> 32).unwrap_or_default(),
    )
}

/// Selector failures carry their own DOM exception name: the selector string is script
/// input, so a parse failure is `SyntaxError` rather than a host bug.
fn selector_host_error(error: selectors::SelectorError) -> DomHostError {
    match error {
        selectors::SelectorError::Syntax => {
            DomHostError::Syntax("the selector is not a valid selector list".to_owned())
        }
        selectors::SelectorError::Dom(error) => dom_host_error(error),
    }
}

fn dom_host_error(error: DomError) -> DomHostError {
    match error {
        DomError::TypeMismatch => {
            DomHostError::TypeMismatch("node has the wrong DOM type for this operation".to_owned())
        }
        DomError::NotFound | DomError::InvalidNode => {
            DomHostError::NotFound("node is not in the expected parent".to_owned())
        }
        DomError::HierarchyRequest => {
            DomHostError::HierarchyRequest("the tree would violate a DOM constraint".to_owned())
        }
        DomError::InvalidCharacter => {
            DomHostError::InvalidCharacter("the name is not a valid DOM name".to_owned())
        }
        DomError::Namespace => {
            DomHostError::Namespace("the namespace or qualified name is not valid".to_owned())
        }
        DomError::NotSupported => {
            DomHostError::NotSupported("the operation is not supported for this node".to_owned())
        }
        other => DomHostError::Host(other.to_string()),
    }
}

/// The HTML namespace, WHATWG Infra §6.
const HTML_NAMESPACE_URI: &str = "http://www.w3.org/1999/xhtml";

/// HTML's listed form-associated element local names, WHATWG HTML §4.10.18.1.
const LISTED_FORM_ASSOCIATED: [&str; 7] = [
    "input", "textarea", "button", "select", "fieldset", "object", "output",
];

/// Collects `root`'s descendants in tree order, excluding `root` itself.
fn collect_preorder(
    document: &Document,
    root: NodeSlot,
    found: &mut Vec<NodeSlot>,
) -> Result<(), DomError> {
    let mut child = document.first_child(root)?;
    while let Some(node) = child {
        found.push(node);
        collect_preorder(document, node, found)?;
        child = document.next_sibling(node)?;
    }
    Ok(())
}

/// Whether `node` is an HTML element named `name`, WHATWG HTML §4.4.
fn is_html_element(document: &Document, node: NodeSlot, name: &str) -> Result<bool, DomError> {
    Ok(document.node_type(node)? == 1
        && document.element_local_name(node)? == name
        && document.element_namespace_uri(node)? == Some(HTML_NAMESPACE_URI))
}

/// Whether `node` is a listed form-associated element (HTML §4.10.18.1).
fn is_listed_form_associated(document: &Document, node: NodeSlot) -> Result<bool, DomError> {
    if document.node_type(node)? != 1 {
        return Ok(false);
    }
    Ok(LISTED_FORM_ASSOCIATED.contains(&document.element_local_name(node)?))
}

/// First element child of `parent`, skipping doctypes and comments.
fn element_child(document: &Document, parent: NodeSlot) -> Result<Option<NodeSlot>, DomError> {
    let mut child = document.first_child(parent)?;
    while let Some(node) = child {
        if document.node_type(node)? == 1 {
            return Ok(Some(node));
        }
        child = document.next_sibling(node)?;
    }
    Ok(None)
}

impl DomHost for RuntimeDomHost {
    fn create_element(&mut self, name: &str) -> Result<u64, DomHostError> {
        self.with(|document| document.create_element(name))
            .map(pack)
    }

    fn create_element_ns(
        &mut self,
        namespace: Option<&str>,
        qualified_name: &str,
    ) -> Result<u64, DomHostError> {
        self.with(|document| document.create_element_ns_uri(namespace, qualified_name))
            .map(pack)
    }

    fn create_text(&mut self, data: &str) -> Result<u64, DomHostError> {
        self.with(|document| document.create_text(data)).map(pack)
    }

    fn create_document_fragment(&mut self) -> Result<u64, DomHostError> {
        self.with(Document::create_document_fragment).map(pack)
    }

    fn create_comment(&mut self, data: &str) -> Result<u64, DomHostError> {
        self.with(|document| document.create_comment(data))
            .map(pack)
    }

    fn create_document_type(
        &mut self,
        name: &str,
        public_id: &str,
        system_id: &str,
    ) -> Result<u64, DomHostError> {
        self.with(|document| document.create_document_type(name, public_id, system_id))
            .map(pack)
    }

    fn append_child(&mut self, parent: u64, child: u64) -> Result<(), DomHostError> {
        self.with(|document| {
            document
                .append_child(unpack(parent), unpack(child))
                .map(|_| ())
        })
    }

    fn insert_before(
        &mut self,
        parent: u64,
        node: u64,
        child: Option<u64>,
    ) -> Result<u64, DomHostError> {
        self.with(|document| match child {
            Some(child) => document.insert_before(unpack(parent), unpack(node), unpack(child)),
            None => document.append_child(unpack(parent), unpack(node)),
        })
        .map(pack)
    }

    fn replace_child(&mut self, parent: u64, node: u64, child: u64) -> Result<u64, DomHostError> {
        self.with(|document| {
            document
                .replace_child(unpack(parent), unpack(node), unpack(child))
                .map(pack)
        })
    }

    fn clone_node(&mut self, handle: u64, deep: bool) -> Result<u64, DomHostError> {
        self.with(|document| document.clone_node(unpack(handle), deep))
            .map(pack)
    }

    fn doctype(&mut self) -> Result<Option<u64>, DomHostError> {
        self.read(Document::doctype).map(|found| found.map(pack))
    }

    fn contains(&mut self, ancestor: u64, node: u64) -> Result<bool, DomHostError> {
        self.read(|document| document.contains(unpack(ancestor), unpack(node)))
    }

    fn doctype_public_id(&mut self, handle: u64) -> Result<String, DomHostError> {
        self.read(|document| {
            document
                .doctype_public_id(unpack(handle))
                .map(str::to_owned)
        })
    }

    fn doctype_system_id(&mut self, handle: u64) -> Result<String, DomHostError> {
        self.read(|document| {
            document
                .doctype_system_id(unpack(handle))
                .map(str::to_owned)
        })
    }

    fn get_element_by_id(&mut self, id: &str) -> Result<Option<u64>, DomHostError> {
        self.with(|document| document.get_element_by_id(id))
            .map(|found| found.map(pack))
    }

    fn get_element_by_id_in(&mut self, scope: u64, id: &str) -> Result<Option<u64>, DomHostError> {
        self.read_host(|document| {
            selectors::get_element_by_id_in(document, unpack(scope), id)
                .map_err(selector_host_error)
        })
        .map(|found| found.map(pack))
    }

    fn query_selector(&mut self, scope: u64, selector: &str) -> Result<Option<u64>, DomHostError> {
        self.read_host(|document| {
            selectors::query_selector(document, unpack(scope), selector)
                .map_err(selector_host_error)
        })
        .map(|found| found.map(pack))
    }

    fn query_selector_all(&mut self, scope: u64, selector: &str) -> Result<Vec<u64>, DomHostError> {
        self.read_host(|document| {
            selectors::query_selector_all(document, unpack(scope), selector)
                .map_err(selector_host_error)
        })
        .map(|found| found.into_iter().map(pack).collect())
    }

    fn matches_selector(&mut self, element: u64, selector: &str) -> Result<bool, DomHostError> {
        self.read_host(|document| {
            selectors::matches_selector(document, unpack(element), selector)
                .map_err(selector_host_error)
        })
    }

    fn closest(&mut self, element: u64, selector: &str) -> Result<Option<u64>, DomHostError> {
        self.read_host(|document| {
            selectors::closest(document, unpack(element), selector).map_err(selector_host_error)
        })
        .map(|found| found.map(pack))
    }

    fn get_elements_by_tag_name(
        &mut self,
        scope: u64,
        name: &str,
    ) -> Result<Vec<u64>, DomHostError> {
        self.read_host(|document| {
            selectors::get_elements_by_tag_name(document, unpack(scope), name)
                .map_err(selector_host_error)
        })
        .map(|found| found.into_iter().map(pack).collect())
    }

    fn get_elements_by_class_name(
        &mut self,
        scope: u64,
        names: &str,
    ) -> Result<Vec<u64>, DomHostError> {
        self.read_host(|document| {
            selectors::get_elements_by_class_name(document, unpack(scope), names)
                .map_err(selector_host_error)
        })
        .map(|found| found.into_iter().map(pack).collect())
    }

    fn set_attribute(&mut self, handle: u64, name: &str, value: &str) -> Result<(), DomHostError> {
        self.with(|document| document.set_attribute(unpack(handle), name, value))
    }

    fn set_attribute_ns(
        &mut self,
        handle: u64,
        namespace: Option<&str>,
        qualified_name: &str,
        value: &str,
    ) -> Result<(), DomHostError> {
        self.with(|document| {
            document.set_attribute_ns(unpack(handle), namespace, qualified_name, value)
        })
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

    fn get_attribute(&mut self, handle: u64, name: &str) -> Result<Option<String>, DomHostError> {
        self.with(|document| {
            document
                .attribute(unpack(handle), name)
                .map(|value| value.map(str::to_owned))
        })
    }

    fn get_attribute_ns(
        &mut self,
        handle: u64,
        namespace: Option<&str>,
        local_name: &str,
    ) -> Result<Option<String>, DomHostError> {
        self.read(|document| {
            document
                .get_attribute_ns(unpack(handle), namespace, local_name)
                .map(|value| value.map(str::to_owned))
        })
    }

    fn remove_attribute_ns(
        &mut self,
        handle: u64,
        namespace: Option<&str>,
        local_name: &str,
    ) -> Result<(), DomHostError> {
        self.with(|document| document.remove_attribute_ns(unpack(handle), namespace, local_name))
    }

    fn remove_attribute(&mut self, handle: u64, name: &str) -> Result<(), DomHostError> {
        self.with(|document| document.remove_attribute(unpack(handle), name))
    }

    fn attribute_names(&mut self, handle: u64) -> Result<Vec<String>, DomHostError> {
        self.read(|document| document.attribute_names(unpack(handle)))
    }

    fn attribute_names_ns(&mut self, handle: u64) -> Result<Vec<AttributeName>, DomHostError> {
        self.read(|document| {
            document
                .attribute_pairs_ns(unpack(handle))
                .map(|attributes| {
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
        self.read(|document| {
            document
                .element_local_name(unpack(handle))
                .map(str::to_owned)
        })
    }

    fn namespace_uri(&mut self, handle: u64) -> Result<Option<String>, DomHostError> {
        self.read(|document| {
            document
                .element_namespace_uri(unpack(handle))
                .map(|namespace| namespace.map(str::to_owned))
        })
    }

    fn prefix(&mut self, handle: u64) -> Result<Option<String>, DomHostError> {
        self.read(|document| {
            document
                .element_prefix(unpack(handle))
                .map(|prefix| prefix.map(str::to_owned))
        })
    }

    fn inner_html(&mut self, handle: u64) -> Result<String, DomHostError> {
        self.read(|document| document.inner_html(unpack(handle)))
    }

    fn set_inner_html(&mut self, handle: u64, html: &str) -> Result<(), DomHostError> {
        self.with(|document| document.set_inner_html(unpack(handle), html))
    }

    fn outer_html(&mut self, handle: u64) -> Result<String, DomHostError> {
        self.read(|document| document.outer_html(unpack(handle)))
    }

    fn text_content(&mut self, handle: u64) -> Result<String, DomHostError> {
        self.read(|document| document.text_content(unpack(handle)))
    }

    fn set_text_content(&mut self, handle: u64, text: &str) -> Result<(), DomHostError> {
        self.with(|document| document.set_text_content(unpack(handle), text))
    }

    fn remove_child(&mut self, parent: u64, child: u64) -> Result<(), DomHostError> {
        self.with(|document| {
            document
                .remove_child(unpack(parent), unpack(child))
                .map(|_| ())
        })
    }

    fn node_type(&mut self, handle: u64) -> Result<u16, DomHostError> {
        self.read(|document| document.node_type(unpack(handle)))
    }

    fn node_name(&mut self, handle: u64) -> Result<String, DomHostError> {
        self.read(|document| document.node_name(unpack(handle)))
    }

    fn handle_of_document(&mut self) -> u64 {
        pack(self.document.borrow().root())
    }

    fn document_element(&mut self) -> Result<Option<u64>, DomHostError> {
        self.read(|document| element_child(document, document.root()))
            .map(|found| found.map(pack))
    }

    fn body(&mut self) -> Result<Option<u64>, DomHostError> {
        self.read(|document| {
            let Some(html) = element_child(document, document.root())? else {
                return Ok(None);
            };
            let mut child = document.first_child(html)?;
            while let Some(node) = child {
                if document.node_type(node)? == 1 && document.node_name(node)? == "BODY" {
                    return Ok(Some(node));
                }
                child = document.next_sibling(node)?;
            }
            Ok(None)
        })
        .map(|found| found.map(pack))
    }

    fn parent(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
        self.read(|document| document.parent(unpack(handle)))
            .map(|found| found.map(pack))
    }

    fn child_nodes(&mut self, handle: u64) -> Result<Vec<u64>, DomHostError> {
        self.read(|document| {
            let parent = unpack(handle);
            let mut children = Vec::new();
            let mut child = document.first_child(parent)?;
            while let Some(node) = child {
                children.push(pack(node));
                child = document.next_sibling(node)?;
            }
            Ok(children)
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
        self.with(|document| {
            let form = unpack(form);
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
        self.with(|document| document.form_owner(unpack(handle)))
            .map(|found| found.map(pack))
    }

    fn control_value(&mut self, handle: u64) -> Result<String, DomHostError> {
        self.with(|document| document.control_value(unpack(handle)))
    }

    fn set_control_value(&mut self, handle: u64, value: &str) -> Result<(), DomHostError> {
        self.with(|document| document.set_control_value(unpack(handle), value))
    }

    fn control_checked(&mut self, handle: u64) -> Result<bool, DomHostError> {
        // `checked` exists only on checkable inputs; a text input reports false
        // rather than a host type error (WHATWG HTML §4.10.5.1.1).
        self.with(|document| match document.is_checked(unpack(handle)) {
            Ok(checked) => Ok(checked),
            Err(DomError::TypeMismatch) => Ok(false),
            Err(error) => Err(error),
        })
    }

    fn set_control_checked(&mut self, handle: u64, checked: bool) -> Result<(), DomHostError> {
        self.with(
            |document| match document.set_checked(unpack(handle), checked) {
                Ok(()) | Err(DomError::TypeMismatch) => Ok(()),
                Err(error) => Err(error),
            },
        )
    }

    fn control_disabled(&mut self, handle: u64) -> Result<bool, DomHostError> {
        self.read(|document| {
            document
                .attribute(unpack(handle), "disabled")
                .map(|v| v.is_some())
        })
    }

    fn set_control_disabled(&mut self, handle: u64, disabled: bool) -> Result<(), DomHostError> {
        self.with(|document| {
            let node = unpack(handle);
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
        })
    }

    fn submit_form(
        &mut self,
        form: u64,
        submitter: Option<u64>,
    ) -> Result<Vec<(String, String)>, DomHostError> {
        self.with(|document| document.submit_form(unpack(form), submitter.map(unpack)))
            .map(|entries| {
                entries
                    .into_iter()
                    .map(|entry| (entry.name, entry.value))
                    .collect()
            })
    }

    fn reset_form(&mut self, form: u64) -> Result<(), DomHostError> {
        self.with(|document| document.reset_form(unpack(form)))
    }

    fn check_validity(&mut self, node: u64) -> Result<bool, DomHostError> {
        self.with(|document| document.check_validity(unpack(node)))
    }

    fn report_validity(&mut self, node: u64) -> Result<bool, DomHostError> {
        self.with(|document| {
            document
                .report_validity(unpack(node))
                .map(|report| report.valid)
        })
    }

    fn first_child(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
        self.read(|document| document.first_child(unpack(handle)))
            .map(|found| found.map(pack))
    }

    fn next_sibling(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
        self.read(|document| document.next_sibling(unpack(handle)))
            .map(|found| found.map(pack))
    }
}

/// A borrowed runtime document for embedder assertions.
///
/// Held only while the borrower reads the tree; no script runs during that
/// borrow.
pub(crate) fn borrow(document: &DocumentRef) -> Ref<'_, Document> {
    document.borrow()
}

#[cfg(test)]
mod forms_tests {
    use crate::WindowProxy;

    type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

    fn window() -> TestResult<WindowProxy> {
        let mut window = WindowProxy::new()?;
        window.install_dom()?;
        Ok(window)
    }

    fn check(window: &mut WindowProxy, source: &str) -> TestResult<String> {
        let outcome = window.eval(source)?;
        Ok(outcome.value)
    }

    #[test]
    fn html_form_interfaces_are_installed() -> TestResult {
        let mut window = window()?;
        for (tag, interface) in [
            ("form", "HTMLFormElement"),
            ("input", "HTMLInputElement"),
            ("textarea", "HTMLTextAreaElement"),
            ("select", "HTMLSelectElement"),
            ("option", "HTMLOptionElement"),
            ("button", "HTMLButtonElement"),
            ("fieldset", "HTMLFieldSetElement"),
        ] {
            let source = format!(
                "Object.getPrototypeOf(document.createElement('{tag}')) === {interface}.prototype"
            );
            assert_eq!(check(&mut window, &source)?, "true", "{tag}");
            let ctor = format!(
                "Object.getPrototypeOf(document.createElement('{tag}')).constructor === {interface}"
            );
            assert_eq!(check(&mut window, &ctor)?, "true", "{tag}");
        }
        assert_eq!(
            check(
                &mut window,
                "Object.getPrototypeOf(HTMLFormElement.prototype) === HTMLElement.prototype"
            )?,
            "true"
        );
        assert_eq!(
            check(
                &mut window,
                "Object.getPrototypeOf(HTMLFormControlsCollection.prototype) === \
                 HTMLCollection.prototype"
            )?,
            "true"
        );
        assert_eq!(check(&mut window, "typeof FormData")?, "function");
        assert_eq!(
            check(&mut window, "document.forms instanceof HTMLCollection")?,
            "true"
        );
        Ok(())
    }

    #[test]
    fn document_forms_and_named_control_access() -> TestResult {
        let mut window = window()?;
        check(
            &mut window,
            "var form = document.createElement('form');
             form.id = 'f';
             var user = document.createElement('input');
             user.name = 'user';
             var pick = document.createElement('select');
             pick.name = 'pick';
             form.appendChild(user);
             form.appendChild(pick);
             document.body.appendChild(form);
             var beforeRead = form.user;",
        )?;
        // The named getter is live: the control was appended after the form
        // wrapper was created.
        assert_eq!(
            check(&mut window, "beforeRead === user")?,
            "true",
            "form named getter reads the current control set"
        );
        for source in [
            "document.forms.length === 1",
            "document.forms.item(0) === form",
            "document.forms[0] === form",
            "form.elements.length === 2",
            "form.elements[0] === user",
            "form.elements[1] === pick",
            "form[elementsKey = 'pick'] === pick",
            "form.elements['user'] === user",
            "form.elements.namedItem('pick') === pick",
            "form.length === 2",
            "user.form === form",
            "pick.form === form",
        ] {
            assert_eq!(
                check(&mut window, source).unwrap_or_default(),
                "true",
                "{source}"
            );
        }
        check(&mut window, "user.id = 'u2';")?;
        assert_eq!(
            check(&mut window, "form.elements.namedItem('u2') === user")?,
            "true"
        );
        assert_eq!(
            check(
                &mut window,
                "var other = document.createElement('form');
                 other.id = 'other';
                 var extra = document.createElement('input');
                 extra.name = 'extra';
                 other.appendChild(extra);
                 form.elements.namedItem('extra') === null"
            )?,
            "true",
            "an input owned by another form is not in this form's elements"
        );
        // `elements` is a fresh snapshot per read, and `document.forms` reads
        // the live tree, so both observe a later insertion and removal.
        check(
            &mut window,
            "var later = document.createElement('input');
             later.name = 'later';
             form.appendChild(later);",
        )?;
        for source in [
            "form.elements.length === 3",
            "form.elements.namedItem('later') === later",
            "form.later === later",
            "document.forms.length === 1",
        ] {
            assert_eq!(check(&mut window, source)?, "true", "{source}");
        }
        check(&mut window, "form.remove();")?;
        for source in ["document.forms.length === 0", "form.elements.length === 3"] {
            assert_eq!(check(&mut window, source)?, "true", "{source}");
        }
        Ok(())
    }

    #[test]
    fn control_state_is_live_and_distinct_from_attributes() -> TestResult {
        let mut window = window()?;
        check(
            &mut window,
            "var form = document.createElement('form');
             var input = document.createElement('input');
             input.name = 'q';
             input.setAttribute('value', 'default');
             var box = document.createElement('input');
             box.type = 'checkbox';
             box.name = 'agree';
             box.setAttribute('checked', '');
             var notes = document.createElement('textarea');
             notes.name = 'notes';
             notes.textContent = 'hello';
             var select = document.createElement('select');
             select.name = 'size';
             var small = document.createElement('option');
             small.value = 's';
             small.textContent = 'Small';
             var large = document.createElement('option');
             large.value = 'l';
             large.textContent = 'Large';
             select.appendChild(small);
             select.appendChild(large);
             form.appendChild(input);
             form.appendChild(box);
             form.appendChild(notes);
             form.appendChild(select);
             document.body.appendChild(form);",
        )?;
        for source in [
            "input.value === 'default'",
            "box.checked === true",
            "box.type === 'checkbox'",
            "notes.value === 'hello'",
            "notes.type === 'textarea'",
            "select.type === 'select-one'",
            "select.options.length === 2",
            "select.length === 2",
            "small.index === 0 && large.index === 1",
            "small.value === 's' && small.text === 'Small'",
            "small.selected === true && large.selected === false",
            "select.selectedIndex === 0",
            "select.value === 's'",
        ] {
            assert_eq!(check(&mut window, source)?, "true", "{source}");
        }
        check(
            &mut window,
            "input.value = 'typed';
             box.checked = false;
             select.selectedIndex = 1;",
        )?;
        for source in [
            "input.value === 'typed'",
            "input.getAttribute('value') === 'default'",
            "box.checked === false",
            "box.getAttribute('checked') !== null",
            "select.selectedIndex === 1",
            "select.value === 'l'",
            "large.selected === true",
            "small.selected === false",
        ] {
            assert_eq!(check(&mut window, source)?, "true", "{source}");
        }
        check(
            &mut window,
            "small.selected = true;
             select.selectedIndex = -1;",
        )?;
        for source in [
            "select.selectedIndex === -1",
            "select.value === ''",
            "small.selected === false && large.selected === false",
        ] {
            assert_eq!(check(&mut window, source)?, "true", "{source}");
        }
        Ok(())
    }

    #[test]
    fn form_data_reflects_the_entry_list() -> TestResult {
        let mut window = window()?;
        check(
            &mut window,
            "var form = document.createElement('form');
             function control(tag, name, value) {
               var control = document.createElement(tag);
               if (name !== null) { control.name = name; }
               if (value !== null) { control.setAttribute('value', value); }
               form.appendChild(control);
               return control;
             }
             control('input', 'a', '1');
             control('input', 'b', null).setAttribute('type', 'checkbox');
             var agree = control('input', 'b2', null);
             agree.setAttribute('type', 'checkbox');
             agree.setAttribute('checked', '');
             control('input', 'c', null).setAttribute('type', 'checkbox');
             control('input', 'd', 'off').setAttribute('disabled', '');
             var select = control('select', 'e', null);
             var first = document.createElement('option');
             first.value = 'x';
             var second = document.createElement('option');
             second.value = 'y';
             select.appendChild(first);
             select.appendChild(second);
             select.selectedIndex = 1;
             var notes = control('textarea', 't', null);
             notes.textContent = 'hello';
             control('button', 'btn', 'go');
             document.body.appendChild(form);
             var data = new FormData(form);",
        )?;
        for source in [
            "data.get('a') === '1'",
            "data.get('b2') === 'on'",
            "data.has('c') === false",
            "data.has('d') === false",
            "data.get('e') === 'y'",
            "data.get('t') === 'hello'",
            "data.has('btn') === false",
            "JSON.stringify([...data.keys()]) === JSON.stringify(['a', 'b2', 'e', 't'])",
            "JSON.stringify([...data.values()]) === JSON.stringify(['1', 'on', 'y', 'hello'])",
        ] {
            assert_eq!(check(&mut window, source)?, "true", "{source}");
        }
        assert!(check(&mut window, "new FormData(document.createElement('div'))").is_err());
        Ok(())
    }

    #[test]
    fn form_data_methods_follow_from_the_entry_state() -> TestResult {
        let mut window = window()?;
        check(
            &mut window,
            "var data = new FormData();
             data.append('k', '1');
             data.append('k', '2');
             data.append('other', 'x');
             var seen = [];
             data.forEach(function (value, name) { seen.push(name + '=' + value); });",
        )?;
        for source in [
            "data.getAll('k').join(',') === '1,2'",
            "data.get('missing') === null",
            "data.has('other') === true",
            "seen.join('|') === 'k=1|k=2|other=x'",
        ] {
            assert_eq!(check(&mut window, source)?, "true", "{source}");
        }
        check(&mut window, "data.set('k', '3');")?;
        assert_eq!(
            check(
                &mut window,
                "JSON.stringify([...data.entries()]) === JSON.stringify([['k', '3'], ['other', 'x']])"
            )?,
            "true"
        );
        check(&mut window, "data.delete('k');")?;
        assert_eq!(
            check(
                &mut window,
                "data.has('k') === false && data.get('other') === 'x'"
            )?,
            "true"
        );
        assert_eq!(
            check(
                &mut window,
                "typeof data[Symbol.iterator] === 'function' && \
                 [...new FormData()].length === 0"
            )?,
            "true"
        );
        Ok(())
    }

    #[test]
    fn reset_restores_defaults_and_can_be_canceled() -> TestResult {
        let mut window = window()?;
        check(
            &mut window,
            "var form = document.createElement('form');
             var input = document.createElement('input');
             input.name = 'q';
             input.setAttribute('value', 'default');
             var box = document.createElement('input');
             box.type = 'checkbox';
             box.setAttribute('checked', '');
             var select = document.createElement('select');
             var first = document.createElement('option');
             first.value = 'a';
             var second = document.createElement('option');
             second.value = 'b';
             select.appendChild(first);
             select.appendChild(second);
             form.appendChild(input);
             form.appendChild(box);
             form.appendChild(select);
             document.body.appendChild(form);
             input.value = 'changed';
             box.checked = false;
             select.selectedIndex = 1;
             var resets = 0;
             form.addEventListener('reset', function () { resets += 1; });
             form.reset();",
        )?;
        for source in [
            "resets === 1",
            "input.value === 'default'",
            "box.checked === true",
            "select.selectedIndex === 0",
            "select.value === 'a'",
            "form.getAttribute('novalidate') === null",
        ] {
            assert_eq!(check(&mut window, source)?, "true", "{source}");
        }
        check(
            &mut window,
            "input.value = 'kept';
             form.addEventListener('reset', function (event) { event.preventDefault(); });
             form.reset();",
        )?;
        for source in ["resets === 2", "input.value === 'kept'"] {
            assert_eq!(check(&mut window, source)?, "true", "{source}");
        }
        Ok(())
    }

    #[test]
    fn constraint_validation_is_reported_for_the_form() -> TestResult {
        let mut window = window()?;
        check(
            &mut window,
            "var form = document.createElement('form');
             var input = document.createElement('input');
             input.name = 'required-field';
             input.setAttribute('required', '');
             form.appendChild(input);
             document.body.appendChild(form);
             var emptyValid = form.checkValidity();
             var emptyReported = form.reportValidity();
             input.value = 'filled';
             var filledValid = form.checkValidity();",
        )?;
        for source in [
            "emptyValid === false",
            "emptyReported === false",
            "filledValid === true",
            "form.reportValidity() === true",
        ] {
            assert_eq!(check(&mut window, source)?, "true", "{source}");
        }
        Ok(())
    }

    #[test]
    fn form_data_includes_every_selected_multiple_option() -> TestResult {
        let mut window = window()?;
        check(
            &mut window,
            "var form = document.createElement('form');
             var select = document.createElement('select');
             select.name = 'tags';
             select.setAttribute('multiple', '');
             ['a', 'b', 'c'].forEach(function (value, index) {
               var option = document.createElement('option');
               option.value = value;
               if (index !== 1) { option.setAttribute('selected', ''); }
               select.appendChild(option);
             });
             form.appendChild(select);
             document.body.appendChild(form);
             var data = new FormData(form);",
        )?;
        for source in [
            "select.type === 'select-multiple'",
            "data.getAll('tags').join(',') === 'a,c'",
        ] {
            assert_eq!(check(&mut window, source)?, "true", "{source}");
        }
        Ok(())
    }

    #[test]
    fn request_submit_dispatches_a_cancelable_submit_event() -> TestResult {
        let mut window = window()?;
        check(
            &mut window,
            "var form = document.createElement('form');
             var input = document.createElement('input');
             input.name = 'a';
             input.value = '1';
             form.appendChild(input);
             document.body.appendChild(form);
             var fired = 0;
             var wasCancelable = false;
             var prevented = false;
             form.addEventListener('submit', function (event) {
               fired += 1;
               wasCancelable = event.cancelable;
               event.preventDefault();
               prevented = event.defaultPrevented;
             });
             form.requestSubmit();
             var afterRequest = fired;
             form.submit();
             var afterSubmit = fired;
             var badSubmitter = false;
             try { form.requestSubmit(document.createElement('div')); }
             catch (error) { badSubmitter = error instanceof TypeError; }",
        )?;
        for source in [
            "afterRequest === 1",
            "fired === afterRequest",
            "wasCancelable === true",
            "prevented === true",
            "badSubmitter === true",
        ] {
            assert_eq!(check(&mut window, source)?, "true", "{source}");
        }
        Ok(())
    }
}
