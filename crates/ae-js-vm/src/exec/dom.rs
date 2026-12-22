//! Host-backed DOM wrappers inside the interpreter.
//!
//! Spec: WHATWG DOM §4 (nodes), §4.4 (`Node`), §4.5 (`Document`), §4.6
//! (`Element`), §4.12 (`DocumentFragment`), §4.13 (`DocumentType`), §4.14
//! (`Comment`), §2.9 (events) and WHATWG HTML §7.3 (`Window.document`). The VM
//! owns object capability, receiver branding, wrapper identity, and error
//! translation; the embedder-owned [`DomHost`] owns the tree.
//!
//! Every wrapper is a [`KIND_DOM_NODE`] cell whose `text` holds the host handle
//! as decimal. That is GC-safe (an owned string, no heap edge) and exact for the
//! whole `u64` range, unlike `number`, whose 53-bit mantissa would round handles
//! above `2^53`. A script cannot write the handle: the field is not a property.
//! Wrappers are cached in a hidden rooted object keyed by handle, so a handle
//! keeps one JavaScript identity for the life of the realm. The cache is a
//! strong reference, so a wrapper outlives its node after removal.
//!
//! `childNodes` and `children` are `[SameObject]` live collections: one object
//! per scope, re-reading the host on every `length`, `item`, indexed read,
//! named lookup, and iteration (WHATWG DOM §4.2.6, §4.8, §4.9).
//! `getElementsByTagName` and `getElementsByClassName` return a fresh live
//! collection per call over the same `(scope, query)` pair, and
//! `querySelectorAll` stays a static `NodeList` snapshot as its specification
//! requires. `element.attributes` is the live `NamedNodeMap` of `Attr`
//! wrappers from [`super::dom_attr`], and `innerHTML`/`outerHTML` are host
//! parse/serialize services. Selector queries
//! (`querySelector`, `querySelectorAll`, `getElementsBy*`, `matches`, `closest`) are host
//! services: the VM checks the receiver and converts the selector, the host parses and
//! matches. Event dispatch lives in [`super::dom_event`]; layout is
//! outside this lane. `DocumentType` is reachable only from `Document.doctype`; its
//! `before`/`after`/`replaceWith` ChildNode members are not installed, and
//! `remove` comes from [`Node.prototype`] like every other wrapper.
//!
//! `CharacterData`'s data members (`data`, `length`, `appendData`, `insertData`,
//! `deleteData`, `replaceData`, `substringData`) slice UTF-16 code units, and
//! `ChildNode`'s `before`/`after`/`replaceWith` convert their arguments per
//! WHATWG DOM §4.4. `Element.classList` is one cached `DOMTokenList` per element
//! that reads the `class` attribute on every call, and `document.implementation`
//! is one `DOMImplementation` per document.
//!
//! `HTMLElement.prototype` carries the three interaction entry points
//! `click()`, `focus()`, and `blur()` (WHATWG HTML §6.5 and §6.6.6), and
//! `Document.activeElement` reads the host's focused element. The events they
//! fire are plain `Event` instances — this tier has no `FocusEvent`, so
//! `relatedTarget` is not modelled — with `composed` always set and `bubbles`
//! set for `focusin`/`focusout` and the synthetic `click`.
//!
//! Namespaces are first-class: `createElementNS`, `setAttributeNS`,
//! `getAttributeNS`, `removeAttributeNS`, and `hasAttributeNS` carry arbitrary
//! namespace URIs, and an element or attribute created from a qualified name
//! reports its `prefix`, `localName`, and `namespaceURI`. `createAttribute` and
//! `createAttributeNS` mint `Attr` wrappers, and `Element.attributes` is the live
//! `NamedNodeMap` of those wrappers; [`super::dom_attr`] owns both, including
//! `getAttributeNode`/`setAttributeNode`/`removeAttributeNode`.
//!
//! Every wrapper prototype is also a Web IDL interface object's `prototype`
//! (WHATWG Web IDL §3.7.1). `Node`, `Element`, `HTMLElement`, the element-specific
//! HTML interfaces, `CharacterData`, `DocumentType`, `XMLDocument`, `DOMTokenList`,
//! `DOMImplementation`, `NodeList`, `HTMLCollection`, `Attr`, and `NamedNodeMap`
//! are globals whose call
//! and construct operations throw `TypeError: Illegal constructor`; only the host
//! creates an instance. `DocumentFragment`, `Text`, and `Comment` have Web IDL
//! constructors and create detached nodes in the realm document.
//!
//! `Document` is constructible: `new Document()` creates an empty XML document
//! with no browsing context (WHATWG DOM §4.5). Further documents come from
//! `DOMParser.parseFromString`, `document.implementation.createHTMLDocument`,
//! and `document.implementation.createDocument`
//! ([`super::dom_parser`], [`Interp::dom_implementation_create_html_document`],
//! and [`Interp::dom_implementation_multi_document`]);
//! their wrappers are the same `KIND_DOM_NODE` cells, and every creation or query
//! member routes through the receiving document's handle. Documents created by
//! `createDocument` (and only those) wrap with the `XMLDocument` prototype.
//!
//! HTML forms (WHATWG HTML §4.10) are host state: `Document.forms`,
//! `HTMLFormElement`, `HTMLFormControlsCollection`, the form control interfaces
//! (`HTMLInputElement`, `HTMLTextAreaElement`, `HTMLSelectElement`,
//! `HTMLOptionElement`, `HTMLButtonElement`, `HTMLFieldSetElement`), and
//! `FormData` are installed by [`super::forms_api`]. `form.elements` and
//! `select.options` are snapshot collections like every other collection in
//! this tier, while `value`, `checked`, `disabled`, `selectedIndex`, and
//! `option.selected` read live host control state on every access.

use ae_gc::Gc;

use super::exec_run::fail_gc;
use super::{CallMode, Fail, Interp, PKey, Val, host};
use crate::cell::{
    JsCell, KIND_DOM_ATTR, KIND_DOM_COLLECTION, KIND_DOM_IMPLEMENTATION, KIND_DOM_NODE,
    KIND_DOM_TOKEN_LIST,
};
use crate::native::{
    DOM_CACHE_ROOT, DOM_CLICK_IN_PROGRESS_ROOT, DOM_COMMENT_PROTO_ROOT, DOM_DOCTYPE_PROTO_ROOT,
    DOM_DOCUMENT_PROTO_ROOT, DOM_ELEMENT_PROTO_ROOT, DOM_FRAGMENT_PROTO_ROOT,
    DOM_HTML_BUTTON_PROTO_ROOT, DOM_HTML_COLLECTION_PROTO_ROOT, DOM_HTML_DIV_PROTO_ROOT,
    DOM_HTML_FIELDSET_PROTO_ROOT, DOM_HTML_FORM_PROTO_ROOT, DOM_HTML_INPUT_PROTO_ROOT,
    DOM_HTML_OPTION_PROTO_ROOT, DOM_HTML_SELECT_PROTO_ROOT, DOM_HTML_SPAN_PROTO_ROOT,
    DOM_HTML_TEXTAREA_PROTO_ROOT, DOM_IMPLEMENTATION_PROTO_ROOT, DOM_NODE_LIST_PROTO_ROOT,
    DOM_NODE_PROTO_ROOT, DOM_PI_PROTO_ROOT, DOM_TEXT_PROTO_ROOT, DOM_TOKEN_LIST_CACHE_ROOT,
    DOM_TOKEN_LIST_PROTO_ROOT, DOM_XML_DOCUMENT_PROTO_ROOT,
};
use crate::{DomHost, DomHostError};

const NODE_TYPE_ELEMENT: u16 = 1;
const NODE_TYPE_TEXT: u16 = 3;
/// `Node.CDATA_SECTION_NODE` (WHATWG DOM §4.4). A `Text` subclass.
const NODE_TYPE_CDATA: u16 = 4;
const NODE_TYPE_PI: u16 = 7;
const NODE_TYPE_COMMENT: u16 = 8;
const NODE_TYPE_DOCUMENT: u16 = 9;
const NODE_TYPE_DOCUMENT_TYPE: u16 = 10;
const NODE_TYPE_FRAGMENT: u16 = 11;

/// Whether the string value `value` holds an unpaired surrogate.
pub(crate) fn value_has_unpaired_surrogate<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
) -> Result<bool, Fail<'gc>> {
    let units = vm.string_units(value)?;
    Ok(has_unpaired_surrogate(&units))
}

/// Whether `units` holds a high surrogate without a following low surrogate, or a
/// low surrogate without a preceding high one (ECMA-262 §6.1.4).
fn has_unpaired_surrogate(units: &[u16]) -> bool {
    let mut index = 0;
    while index < units.len() {
        let unit = units[index];
        if (0xD800..=0xDBFF).contains(&unit) {
            if !units
                .get(index + 1)
                .is_some_and(|next| (0xDC00..=0xDFFF).contains(next))
            {
                return true;
            }
            index += 2;
            continue;
        }
        if (0xDC00..=0xDFFF).contains(&unit) {
            return true;
        }
        index += 1;
    }
    false
}

/// A `NodeList`/`HTMLCollection` over a fixed array captured at creation
/// (`querySelectorAll`, WHATWG DOM §4.2.6).
const COLLECTION_SNAPSHOT: u32 = 0;
/// A live `NodeList` over the scope's `childNodes`.
const COLLECTION_CHILD_NODES: u32 = 1;
/// A live `HTMLCollection` over the scope's element children.
const COLLECTION_CHILDREN: u32 = 2;
/// A live `HTMLCollection` over the scope's `getElementsByTagName` matches.
const COLLECTION_TAG_NAME: u32 = 3;
/// A live `HTMLCollection` over the scope's `getElementsByClassName` matches.
const COLLECTION_CLASS_NAME: u32 = 4;
/// A live `HTMLCollection` over the scope's `getElementsByTagNameNS` matches.
/// The namespace rides `name` (`""` is the null namespace, `"*"` any) and the
/// local name rides `keys[0]`.
const COLLECTION_TAG_NAME_NS: u32 = 5;
/// A live `StyleSheetList` over a document or shadow root.
const COLLECTION_STYLE_SHEETS: u32 = 6;
/// A live `NodeList` over `Document.getElementsByName` matches (WHATWG HTML §3.1.1).
const COLLECTION_NAME: u32 = 7;
/// A live `HTMLCollection` over a table's direct `tbody` element children
/// (WHATWG HTML §4.9.1 `HTMLTableElement.tBodies`).
pub(crate) const COLLECTION_TABLE_BODIES: u32 = 8;
/// A live `HTMLCollection` over a table's rows in spec collection order
/// (WHATWG HTML §4.9.1 `HTMLTableElement.rows`).
pub(crate) const COLLECTION_TABLE_ROWS: u32 = 9;
/// A live `HTMLCollection` over a table section's direct `tr` children
/// (WHATWG HTML §4.9.5–§4.9.7 `HTMLTableSectionElement.rows`).
pub(crate) const COLLECTION_SECTION_ROWS: u32 = 10;
/// A live `HTMLCollection` over a row's direct `td`/`th` children
/// (WHATWG HTML §4.9.8 `HTMLTableRowElement.cells`).
pub(crate) const COLLECTION_ROW_CELLS: u32 = 11;

mod sheets;

/// The HTML namespace, WHATWG Infra §6.
pub(crate) const HTML_NAMESPACE_URI: &str = "http://www.w3.org/1999/xhtml";
/// The SVG namespace, WHATWG Infra §6. `Document.title` has a special case for an
/// SVG `svg` document element (WHATWG HTML, `Document.title`).
const SVG_NAMESPACE_URI: &str = "http://www.w3.org/2000/svg";
/// The MathML namespace, WHATWG Infra §6.
const MATHML_NAMESPACE_URI: &str = "http://www.w3.org/1998/Math/MathML";

/// The constructible DOM interfaces (WHATWG DOM §4.11, §4.12, §4.14).
#[derive(Debug, Clone, Copy)]
pub(crate) enum DomConstructor {
    /// `new DocumentFragment()`.
    Fragment,
    /// `new Text(data = "")`.
    Text,
    /// `new Comment(data = "")`.
    Comment,
}

/// The ordered set parser for `class`/`rel`-style token lists.
///
/// Spec: WHATWG DOM §7.1. ASCII whitespace is exactly Rust's
/// `char::is_ascii_whitespace` (U+0009, U+000A, U+000C, U+000D, U+0020), and the
/// structure is an ordered set, so duplicates keep their first position.
fn ascii_whitespace_tokens(value: &str) -> Vec<String> {
    let mut tokens: Vec<String> = Vec::new();
    for token in value.split_ascii_whitespace() {
        if !tokens.iter().any(|existing| existing == token) {
            tokens.push(token.to_owned());
        }
    }
    tokens
}

/// Whether `token` contains an ASCII whitespace code point (WHATWG Infra §1.3).
fn contains_ascii_whitespace(token: &str) -> bool {
    token.chars().any(|ch| ch.is_ascii_whitespace())
}

impl<'gc> Interp<'gc> {
    /// Wraps `handle`, returning the cached wrapper when one already exists.
    pub(crate) fn dom_wrap(&mut self, handle: u64) -> Result<Val<'gc>, Fail<'gc>> {
        let cache_cell = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        let key = format!("n{handle}");
        let cached = self.get_str(Val::from_cell(cache_cell), &key)?;
        if !self.is_undefined(cached) {
            return Ok(cached);
        }
        let node_type = self.dom_host_call(|host| host.node_type(handle))?;
        let proto_root = match node_type {
            NODE_TYPE_ELEMENT => self.dom_element_proto_root(handle)?,
            NODE_TYPE_TEXT => DOM_TEXT_PROTO_ROOT,
            NODE_TYPE_PI => DOM_PI_PROTO_ROOT,
            NODE_TYPE_COMMENT => DOM_COMMENT_PROTO_ROOT,
            NODE_TYPE_DOCUMENT => DOM_DOCUMENT_PROTO_ROOT,
            NODE_TYPE_DOCUMENT_TYPE => DOM_DOCTYPE_PROTO_ROOT,
            NODE_TYPE_FRAGMENT => DOM_FRAGMENT_PROTO_ROOT,
            _ => DOM_NODE_PROTO_ROOT,
        };
        let mut proto = self
            .scope
            .handle_from_named_root::<JsCell>(proto_root)
            .map_err(fail_gc)?;
        if node_type == 4
            && let Some(cdata_proto) = self
                .get_str(Val::from_cell(cache_cell), "cdataSection.proto")?
                .cell
        {
            proto = cdata_proto;
        }
        if node_type == NODE_TYPE_ELEMENT
            && self
                .dom_host_call(|host| host.namespace_uri(handle))?
                .as_deref()
                == Some(SVG_NAMESPACE_URI)
            && let Some(svg_proto) = self
                .get_str(Val::from_cell(cache_cell), super::cssom::PROTO_SVG_ELEMENT)?
                .cell
        {
            proto = svg_proto;
        }
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_NODE);
            cell.proto = token.field(proto);
            cell.text = handle.to_string();
            cell
        })?;
        let value = Val::from_cell(cell);
        self.def_val(
            cache_cell,
            &PKey::Str(key.into()),
            value,
            true,
            false,
            false,
        )?;
        Ok(value)
    }

    /// The prototype root for an element wrapper.
    ///
    /// Spec: WHATWG DOM §1.4 "create an element" and §4.6 (`Element`), and
    /// WHATWG HTML §4.4 (`HTMLElement` and its element-specific interfaces). An
    /// HTML-namespace element takes the interface for its local name when this
    /// tier installs one, `HTMLUnknownElement.prototype` when the name has no
    /// interface (an upper-case or otherwise unmapped name), and the generic
    /// `HTMLElement.prototype` for a valid custom element name; an element in
    /// any other namespace (SVG, MathML, a null namespace) stays on the generic
    /// `Element.prototype`.
    fn dom_element_proto_root(&mut self, handle: u64) -> Result<&'static str, Fail<'gc>> {
        let namespace = self.dom_host_call(|host| host.namespace_uri(handle))?;
        if namespace.as_deref() != Some(HTML_NAMESPACE_URI) {
            return Ok(DOM_ELEMENT_PROTO_ROOT);
        }
        let local_name = self.dom_host_call(|host| host.local_name(handle))?;
        Ok(match local_name.as_str() {
            "div" => DOM_HTML_DIV_PROTO_ROOT,
            "span" => DOM_HTML_SPAN_PROTO_ROOT,
            "form" => DOM_HTML_FORM_PROTO_ROOT,
            "input" => DOM_HTML_INPUT_PROTO_ROOT,
            "textarea" => DOM_HTML_TEXTAREA_PROTO_ROOT,
            "select" => DOM_HTML_SELECT_PROTO_ROOT,
            "option" => DOM_HTML_OPTION_PROTO_ROOT,
            "button" => DOM_HTML_BUTTON_PROTO_ROOT,
            "fieldset" => DOM_HTML_FIELDSET_PROTO_ROOT,
            _ => match crate::exec::dom_nodes_interfaces::proto_root_for_tag(&local_name) {
                Some(root) => root,
                None => crate::native::DOM_HTML_UNKNOWN_PROTO_ROOT,
            },
        })
    }

    pub(crate) fn dom_cell_handle(&mut self, cell: Gc<'gc, JsCell>) -> Result<u64, Fail<'gc>> {
        let text = self.scope.get(cell).map_err(fail_gc)?.text.clone();
        text.parse::<u64>()
            .map_err(|_| host("DOM wrapper holds a corrupt handle"))
    }

    /// The receiver's handle, with the Web IDL brand check.
    pub(crate) fn dom_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_NODE {
            return Err(self.type_error("Illegal invocation"));
        }
        self.dom_cell_handle(cell)
    }

    /// A `Node` argument, with the Web IDL typed-argument message.
    pub(crate) fn dom_node_argument(&mut self, value: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let Some(cell) = value.cell else {
            return Err(self.type_error("parameter is not of type 'Node'"));
        };
        if self.kind(cell)? != KIND_DOM_NODE {
            return Err(self.type_error("parameter is not of type 'Node'"));
        }
        self.dom_cell_handle(cell)
    }

    /// A `Node?` argument: `null`/`undefined` is `None`, anything else must
    /// still be a branded wrapper.
    fn dom_nullable_node_argument(&mut self, value: Val<'gc>) -> Result<Option<u64>, Fail<'gc>> {
        if self.is_null(value) || self.is_undefined(value) {
            return Ok(None);
        }
        self.dom_node_argument(value).map(Some)
    }

    /// Converts one `(Node or DOMString)` argument: a wrapper is its handle,
    /// anything else is stringified into a new `Text` node in `document`.
    ///
    /// Spec: WHATWG DOM §4.4, converting nodes into a node, and the
    /// `ParentNode`/`ChildNode` union conversions in §4.2.3. The new `Text`
    /// belongs to the receiver's document, which need not be the realm's primary
    /// one once `DOMParser` hands script a second `Document`.
    fn dom_node_or_text(&mut self, value: Val<'gc>, document: u64) -> Result<u64, Fail<'gc>> {
        if let Some(cell) = value.cell
            && self.kind(cell)? == KIND_DOM_NODE
        {
            return self.dom_cell_handle(cell);
        }
        let text = self.to_string(value)?;
        self.dom_host_call(|host| host.create_text_in(document, &text))
    }

    /// The document that owns `handle` (WHATWG DOM §4.4, `Node.ownerDocument`).
    ///
    /// The VM uses it to create helper nodes — the temporary `DocumentFragment`
    /// for the variadic insertion methods, or a new `Text` — in the same document
    /// as the receiver instead of the realm's primary document.
    pub(crate) fn dom_document_of(&mut self, handle: u64) -> Result<u64, Fail<'gc>> {
        self.dom_host_call(|host| host.owner_document(handle))
    }

    /// Builds the throwaway `DocumentFragment` that `append`/`prepend`/
    /// `replaceChildren` convert their arguments into.
    ///
    /// Spec: WHATWG DOM §4.4, converting nodes into a node. Moving the nodes
    /// into the fragment first also fixes the insertion point when one of the
    /// arguments is the current first child.
    fn dom_build_fragment(&mut self, args: &[Val<'gc>], document: u64) -> Result<u64, Fail<'gc>> {
        let fragment = self.dom_host_call(|host| host.create_document_fragment_in(document))?;
        for value in args {
            let mut node = self.dom_node_or_text(*value, document)?;
            if self.dom_host_call(|host| host.parent(node))?.is_some() {
                self.dom_pre_remove_node(node)?;
            }
            node = self.dom_adopt_into_parent(fragment, node)?;
            self.dom_host_call(|host| host.append_child(fragment, node))?;
        }
        Ok(fragment)
    }

    /// Roots of the elements a node insertion adds to the tree: the node
    /// itself, or the children of a DocumentFragment that are moved out of it.
    fn dom_mutation_inserted_roots(&mut self, node: u64) -> Result<Vec<u64>, Fail<'gc>> {
        if self.dom_host_call(|host| host.node_type(node))? == NODE_TYPE_FRAGMENT {
            self.dom_host_call(|host| host.child_nodes(node))
        } else {
            Ok(vec![node])
        }
    }

    /// Converts an absent or explicitly `undefined` Web IDL optional string to
    /// its default; any other value goes through `ToString`.
    fn dom_optional_string(&mut self, value: Val<'gc>) -> Result<String, Fail<'gc>> {
        if self.is_undefined(value) {
            return Ok(String::new());
        }
        self.to_string(value)
    }

    /// Converts a `DOMString?` namespace argument.
    ///
    /// Spec: WHATWG Web IDL (nullable types): `null` and `undefined` convert to
    /// the null value. The empty string is a namespace whose URI is empty, which
    /// WHATWG DOM §1.4 treats as the null namespace.
    pub(crate) fn dom_namespace_argument(
        &mut self,
        value: Val<'gc>,
    ) -> Result<Option<String>, Fail<'gc>> {
        if self.is_null(value) || self.is_undefined(value) {
            return Ok(None);
        }
        let text = self.to_string(value)?;
        Ok(if text.is_empty() { None } else { Some(text) })
    }

    /// The receiver's handle, requiring the document node brand.
    pub(crate) fn dom_document_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        if self.dom_host_call(|host| host.node_type(handle))? != NODE_TYPE_DOCUMENT {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(handle)
    }

    pub(crate) fn dom_create_element(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let name = self.to_string(name)?;
        let is_html = self.dom_host_call(|host| host.document_is_html(document))?;
        let handle = if is_html {
            self.dom_host_call(|host| host.create_element_in(document, &name))?
        } else {
            self.dom_host_call(|host| host.create_element_xml_in(document, &name))?
        };
        self.dom_wrap(handle)
    }

    /// `Document.createElementNS(namespace, qualifiedName)`.
    ///
    /// Spec: WHATWG DOM §4.5 and §1.4. The namespace is `DOMString?` (`null` and
    /// `undefined` are the null namespace); the qualified name is split and
    /// validated by the host. The element keeps the given local name verbatim,
    /// unlike `createElement`.
    pub(crate) fn dom_create_element_ns(
        &mut self,
        this: Val<'gc>,
        namespace: Val<'gc>,
        qualified_name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let namespace = self.dom_namespace_argument(namespace)?;
        let name = self.to_string(qualified_name)?;
        let handle = self.dom_host_call(|host| {
            host.create_element_ns_in(document, namespace.as_deref(), &name)
        })?;
        self.dom_wrap(handle)
    }

    pub(crate) fn dom_create_text(
        &mut self,
        this: Val<'gc>,
        data: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let data = self.to_string(data)?;
        let handle = self.dom_host_call(|host| host.create_text_in(document, &data))?;
        self.dom_wrap(handle)
    }

    pub(crate) fn dom_create_document_fragment(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let handle = self.dom_host_call(|host| host.create_document_fragment_in(document))?;
        self.dom_wrap(handle)
    }

    pub(crate) fn dom_create_comment(
        &mut self,
        this: Val<'gc>,
        data: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let data = self.to_string(data)?;
        let handle = self.dom_host_call(|host| host.create_comment_in(document, &data))?;
        self.dom_wrap(handle)
    }

    /// `Document.createCDATASection(data)` (WHATWG DOM §4.11).
    ///
    /// The host rejects HTML documents, which the bridge surfaces as
    /// `NotSupportedError`; a CDATA section is otherwise an ordinary `Text`
    /// subclass wrapper.
    pub(crate) fn dom_create_cdata_section(
        &mut self,
        this: Val<'gc>,
        data: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let data = self.to_string(data)?;
        let handle = self.dom_host_call(|host| host.create_cdata_section_in(document, &data))?;
        self.dom_wrap(handle)
    }

    /// `Document.createProcessingInstruction(target, data)` (WHATWG DOM §4.5).
    pub(crate) fn dom_create_processing_instruction(
        &mut self,
        this: Val<'gc>,
        target: Val<'gc>,
        data: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        if arg_count < 2 {
            return Err(self.type_error(&format!(
                "2 arguments required, but only {arg_count} present"
            )));
        }
        let target = self.to_string(target)?;
        let data = self.to_string(data)?;
        let handle = self.dom_host_call(|host| {
            host.create_processing_instruction_in(document, &target, &data)
        })?;
        self.dom_wrap(handle)
    }

    /// `new ProcessingInstruction(target, data = "")` (WHATWG DOM §4.15).
    ///
    /// Spec: WHATWG DOM §4.15 constructor: create a `ProcessingInstruction`
    /// node whose target and data are the arguments and whose node document is
    /// the current global object's associated document. A missing or
    /// `undefined` data argument takes the IDL default of the empty string.
    pub(crate) fn dom_pi_constructor(
        &mut self,
        target: Val<'gc>,
        data: Val<'gc>,
        new_target: Val<'gc>,
        construct: bool,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor ProcessingInstruction requires 'new'"));
        }
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let target = self.to_string(target)?;
        let data = if arg_count < 2 || self.is_undefined(data) {
            String::new()
        } else {
            self.to_string(data)?
        };
        let document = self.dom_primary_document_handle()?;
        let handle = self.dom_host_call(|host| {
            host.create_processing_instruction_in(document, &target, &data)
        })?;
        let node = self.dom_wrap(handle)?;
        crate::native::apply_new_target(self, node, new_target)
    }

    /// `ProcessingInstruction.target` (WHATWG DOM §4.15).
    pub(crate) fn dom_pi_target(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        if self.dom_host_call(|host| host.node_type(handle))? != NODE_TYPE_PI {
            return Err(self.type_error("Illegal invocation"));
        }
        let target = self.dom_host_call(|host| host.processing_instruction_target(handle))?;
        self.new_string(&target)
    }

    pub(crate) fn dom_create_document_type(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
        public_id: Val<'gc>,
        system_id: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let name = self.to_string(name)?;
        let public_id = self.dom_optional_string(public_id)?;
        let system_id = self.dom_optional_string(system_id)?;
        let handle = self.dom_host_call(|host| {
            host.create_document_type_in(document, &name, &public_id, &system_id)
        })?;
        self.dom_wrap(handle)
    }

    pub(crate) fn dom_doctype(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        match self.dom_host_call(|host| host.doctype_of(document))? {
            Some(handle) => self.dom_wrap(handle),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_get_element_by_id(
        &mut self,
        this: Val<'gc>,
        id: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let id = self.to_string(id)?;
        match self.dom_host_call(|host| host.get_element_by_id_in(document, &id))? {
            Some(handle) => self.dom_wrap(handle),
            None => Ok(Val::null()),
        }
    }

    /// The receiver's handle, requiring the element node brand.
    pub(crate) fn dom_element_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        if self.dom_host_call(|host| host.node_type(handle))? != NODE_TYPE_ELEMENT {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(handle)
    }

    /// The receiver's handle for the attribute methods.
    ///
    /// Spec: WICG declarative-partial-updates extends the `Element` attribute
    /// family to `ProcessingInstruction`, whose pseudo-attributes live in its
    /// data. Every other node type is an illegal invocation.
    fn dom_attribute_receiver_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let node_type = self.dom_host_call(|host| host.node_type(handle))?;
        if !matches!(node_type, NODE_TYPE_ELEMENT | NODE_TYPE_PI) {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(handle)
    }

    /// The receiver's handle for `ParentNode` query methods.
    ///
    /// Spec: WHATWG DOM §4.2.6 — `querySelector`/`querySelectorAll` are on `ParentNode`,
    /// so a Document, Element, or DocumentFragment receiver is valid and a Text, Comment,
    /// or DocumentType receiver is not.
    fn dom_parent_node_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let node_type = self.dom_host_call(|host| host.node_type(handle))?;
        if !matches!(
            node_type,
            NODE_TYPE_ELEMENT | NODE_TYPE_DOCUMENT | NODE_TYPE_FRAGMENT
        ) {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(handle)
    }

    /// The receiver's handle for `Document`/`Element` members that exclude fragments
    /// (`getElementsByTagName`, `getElementsByClassName`, WHATWG DOM §4.2.6).
    fn dom_document_or_element_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let node_type = self.dom_host_call(|host| host.node_type(handle))?;
        if !matches!(node_type, NODE_TYPE_ELEMENT | NODE_TYPE_DOCUMENT) {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(handle)
    }

    /// A static `NodeList` snapshot over `handles`.
    ///
    /// Spec: WHATWG DOM §4.8 (`NodeList`) and §4.9 (`HTMLCollection`).
    /// `querySelectorAll` is specified as a static collection: the wrappers are
    /// copied into a fixed array, an own non-writable indexed property mirrors
    /// every entry, and the `length` accessor reads the snapshot size. The
    /// runtime's form controls reuse the same snapshot builder.
    pub(crate) fn dom_collection(
        &mut self,
        handles: &[u64],
        proto_root: &str,
        collection_kind: u32,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(proto_root)
            .map_err(fail_gc)?;
        let mut wrappers = Vec::with_capacity(handles.len());
        let items = self.new_array()?;
        for (index, handle) in handles.iter().enumerate() {
            let wrapper = self.dom_wrap(*handle)?;
            self.set_str(items, &index.to_string(), wrapper, false)?;
            wrappers.push(wrapper);
        }
        let Some(items_cell) = items.cell else {
            return Err(host("DOM collection items are not an object"));
        };
        let length = u32::try_from(handles.len()).unwrap_or(u32::MAX);
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_COLLECTION);
            cell.proto = token.field(proto);
            cell.target = token.field(items_cell);
            cell.length = f64::from(length);
            cell.primitive_id = collection_kind;
            cell
        })?;
        for (index, wrapper) in wrappers.into_iter().enumerate() {
            let key = PKey::Index(u32::try_from(index).unwrap_or(u32::MAX));
            self.def_val(cell, &key, wrapper, false, true, true)?;
        }
        Ok(Val::from_cell(cell))
    }

    /// A live `NodeList` or `HTMLCollection` over a host query.
    ///
    /// Spec: WHATWG DOM §4.2.6 (`getElementsBy*`), §4.8 (`NodeList`), §4.9
    /// (`HTMLCollection`). The cell stores the scope handle in `text`, the query
    /// kind in `iter_index`, and the query argument in `name`; every `length`,
    /// `item`, indexed read, named lookup, and iteration re-runs the query
    /// against the host, so tree mutations are visible through every path.
    fn dom_live_collection(
        &mut self,
        scope: u64,
        source: u32,
        argument: &str,
        proto_root: &str,
        collection_kind: u32,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(proto_root)
            .map_err(fail_gc)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_COLLECTION);
            cell.proto = token.field(proto);
            cell.text = scope.to_string();
            argument.clone_into(&mut cell.name);
            cell.iter_index = source;
            cell.primitive_id = collection_kind;
            cell
        })?;
        Ok(Val::from_cell(cell))
    }

    /// One `[SameObject]` live collection per scope handle.
    ///
    /// Spec: WHATWG DOM §4.4 (`Node.childNodes`) and §4.2.6
    /// (`ParentNode.children`) are `[SameObject]` readonly attributes, so
    /// repeated reads return the same object while its contents stay live.
    pub(crate) fn dom_cached_collection(
        &mut self,
        scope: u64,
        key_prefix: char,
        source: u32,
        proto_root: &str,
        collection_kind: u32,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cache_cell = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        let key = format!("{key_prefix}{scope}");
        let cached = self.get_str(Val::from_cell(cache_cell), &key)?;
        if !self.is_undefined(cached) {
            return Ok(cached);
        }
        let collection =
            self.dom_live_collection(scope, source, "", proto_root, collection_kind)?;
        self.def_val(
            cache_cell,
            &PKey::Str(key.into()),
            collection,
            true,
            false,
            false,
        )?;
        Ok(collection)
    }

    /// The hidden items array of a snapshot collection, with the Web IDL brand check.
    ///
    /// Only the static `NodeList`/`HTMLCollection` builder above allocates that
    /// array; live collections re-run their host query instead.
    pub(crate) fn dom_collection_items(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_COLLECTION {
            return Err(self.type_error("Illegal invocation"));
        }
        match self
            .scope
            .read_field(cell, |collection| &collection.target)
            .map_err(fail_gc)?
        {
            Some(items) => Ok(Val::from_cell(items)),
            None => Err(host("DOM collection lost its items")),
        }
    }

    /// The brand-checked cell of a `NodeList`/`HTMLCollection` receiver.
    fn dom_collection_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_COLLECTION {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    /// The collection's members in tree order.
    ///
    /// A live collection re-runs its `(scope, query)` host call on every read;
    /// a snapshot collection reads the wrappers captured at creation.
    pub(crate) fn dom_collection_handles(
        &mut self,
        cell: Gc<'gc, JsCell>,
    ) -> Result<Vec<u64>, Fail<'gc>> {
        let (source, scope_text, argument, local_name) = {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            (
                object.iter_index,
                object.text.clone(),
                object.name.clone(),
                object.keys_slice().first().cloned().unwrap_or_default(),
            )
        };
        if source == COLLECTION_SNAPSHOT {
            let items = match self
                .scope
                .read_field(cell, |collection| &collection.target)
                .map_err(fail_gc)?
            {
                Some(items) => Val::from_cell(items),
                None => return Err(host("DOM collection lost its items")),
            };
            let length = self.length_of(items)?;
            let length = if length.is_finite() && length > 0.0 {
                length as usize
            } else {
                0
            };
            let mut handles = Vec::with_capacity(length);
            for index in 0..length {
                let index = u32::try_from(index).unwrap_or(u32::MAX);
                let wrapper = self.get_index(items, index)?;
                let Some(wrapper) = wrapper.cell else {
                    return Err(host("DOM collection lost a wrapper"));
                };
                handles.push(self.dom_cell_handle(wrapper)?);
            }
            return Ok(handles);
        }
        let scope = scope_text
            .parse::<u64>()
            .map_err(|_| host("DOM collection holds a corrupt scope handle"))?;
        let epoch = self
            .dom_host
            .as_ref()
            .map_or(0, |host| host.dom_mutation_epoch());
        if epoch != 0
            && let Some((c_epoch, c_scope, c_source, c_arg, c_local, c_handles)) =
                &self.dom_collection_cache
            && *c_epoch == epoch
            && *c_scope == scope
            && *c_source == source
            && *c_arg == argument
            && *c_local == local_name
        {
            return Ok(c_handles.clone());
        }
        let handles = match source {
            COLLECTION_CHILD_NODES => self.dom_host_call(|host| host.child_nodes(scope)),
            COLLECTION_STYLE_SHEETS => self.dom_host_call(|host| host.style_sheet_owners(scope)),
            COLLECTION_CHILDREN => self.dom_host_call(|host| host.children(scope)),
            COLLECTION_TAG_NAME => {
                self.dom_host_call(|host| host.get_elements_by_tag_name(scope, &argument))
            }
            COLLECTION_CLASS_NAME => {
                self.dom_host_call(|host| host.get_elements_by_class_name(scope, &argument))
            }
            COLLECTION_NAME => {
                self.dom_host_call(|host| host.get_elements_by_name(scope, &argument))
            }
            COLLECTION_TAG_NAME_NS => {
                let namespace = if argument.is_empty() {
                    None
                } else {
                    Some(argument.as_str())
                };
                self.dom_host_call(|host| {
                    host.get_elements_by_tag_name_ns(scope, namespace, &local_name)
                })
            }
            COLLECTION_TABLE_BODIES => self.dom_host_call(|host| host.table_bodies(scope)),
            COLLECTION_TABLE_ROWS => self.dom_host_call(|host| host.table_rows(scope)),
            COLLECTION_SECTION_ROWS => self.dom_host_call(|host| host.table_section_rows(scope)),
            COLLECTION_ROW_CELLS => self.dom_host_call(|host| host.table_row_cells(scope)),
            _ => Err(host("DOM collection has an unknown source")),
        }?;
        if epoch != 0 {
            self.dom_collection_cache =
                Some((epoch, scope, source, argument, local_name, handles.clone()));
        }
        Ok(handles)
    }

    /// Fast-path lookup into `dom_collection_cache` for live collections
    /// without cloning the cached handle vector on `.length` or `[i]`.
    fn dom_live_collection_cached_slice(
        &mut self,
        cell: Gc<'gc, JsCell>,
    ) -> Result<Option<&[u64]>, Fail<'gc>> {
        let (source, scope_text, argument, local_name) = {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            if object.iter_index == COLLECTION_SNAPSHOT {
                return Ok(None);
            }
            (
                object.iter_index,
                object.text.clone(),
                object.name.clone(),
                object.keys_slice().first().cloned().unwrap_or_default(),
            )
        };
        let epoch = self
            .dom_host
            .as_ref()
            .map_or(0, |host| host.dom_mutation_epoch());
        if epoch == 0 {
            return Ok(None);
        }
        let scope = scope_text
            .parse::<u64>()
            .map_err(|_| host("DOM collection holds a corrupt scope handle"))?;
        let hit = self.dom_collection_cache.as_ref().is_some_and(
            |(c_epoch, c_scope, c_source, c_arg, c_local, _)| {
                *c_epoch == epoch
                    && *c_scope == scope
                    && *c_source == source
                    && *c_arg == argument
                    && *c_local == local_name
            },
        );
        if !hit {
            let handles = match source {
                COLLECTION_CHILD_NODES => self.dom_host_call(|host| host.child_nodes(scope)),
                COLLECTION_STYLE_SHEETS => {
                    self.dom_host_call(|host| host.style_sheet_owners(scope))
                }
                COLLECTION_CHILDREN => self.dom_host_call(|host| host.children(scope)),
                COLLECTION_TAG_NAME => {
                    self.dom_host_call(|host| host.get_elements_by_tag_name(scope, &argument))
                }
                COLLECTION_CLASS_NAME => {
                    self.dom_host_call(|host| host.get_elements_by_class_name(scope, &argument))
                }
                COLLECTION_NAME => {
                    self.dom_host_call(|host| host.get_elements_by_name(scope, &argument))
                }
                COLLECTION_TAG_NAME_NS => {
                    let namespace = if argument.is_empty() {
                        None
                    } else {
                        Some(argument.as_str())
                    };
                    self.dom_host_call(|host| {
                        host.get_elements_by_tag_name_ns(scope, namespace, &local_name)
                    })
                }
                COLLECTION_TABLE_BODIES => self.dom_host_call(|host| host.table_bodies(scope)),
                COLLECTION_TABLE_ROWS => self.dom_host_call(|host| host.table_rows(scope)),
                COLLECTION_SECTION_ROWS => {
                    self.dom_host_call(|host| host.table_section_rows(scope))
                }
                COLLECTION_ROW_CELLS => self.dom_host_call(|host| host.table_row_cells(scope)),
                _ => Err(host("DOM collection has an unknown source")),
            }?;
            self.dom_collection_cache = Some((epoch, scope, source, argument, local_name, handles));
        }
        Ok(self
            .dom_collection_cache
            .as_ref()
            .map(|(_, _, _, _, _, h)| h.as_slice()))
    }

    /// Whether a collection cell is host-backed (live) rather than a fixed
    /// `querySelectorAll` snapshot.
    pub(crate) fn dom_collection_is_live(&self, cell: Gc<'gc, JsCell>) -> Result<bool, Fail<'gc>> {
        Ok(self.scope.get(cell).map_err(fail_gc)?.iter_index != COLLECTION_SNAPSHOT)
    }

    /// The number of members the collection currently has.
    pub(crate) fn dom_collection_member_count(
        &mut self,
        cell: Gc<'gc, JsCell>,
    ) -> Result<u32, Fail<'gc>> {
        if let Some(slice) = self.dom_live_collection_cached_slice(cell)? {
            return Ok(u32::try_from(slice.len()).unwrap_or(u32::MAX));
        }
        let length = self.dom_collection_handles(cell)?.len();
        Ok(u32::try_from(length).unwrap_or(u32::MAX))
    }

    /// Whether `index` is a supported property index of the collection.
    pub(crate) fn dom_collection_has_index(
        &mut self,
        cell: Gc<'gc, JsCell>,
        index: u32,
    ) -> Result<bool, Fail<'gc>> {
        if let Some(slice) = self.dom_live_collection_cached_slice(cell)? {
            return Ok((index as usize) < slice.len());
        }
        let handles = self.dom_collection_handles(cell)?;
        Ok((index as usize) < handles.len())
    }

    /// `NodeList.prototype.length` / `HTMLCollection.prototype.length` getter,
    /// WHATWG DOM §4.8/§4.9. Live collections re-read the host.
    pub(crate) fn dom_collection_length(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_collection_cell(this)?;
        let length = self.dom_collection_member_count(cell)?;
        Ok(Val::number(f64::from(length)))
    }

    /// The collection's value at `index`, for the indexed property getter and
    /// `item` (WHATWG DOM §4.8/§4.9). An out-of-range index is `None` for the
    /// getter — the ordinary lookup answers `undefined` — and `null` for `item`.
    pub(crate) fn dom_collection_index(
        &mut self,
        cell: Gc<'gc, JsCell>,
        index: u32,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        if let Some(slice) = self.dom_live_collection_cached_slice(cell)? {
            let handle = slice.get(index as usize).copied();
            return match handle {
                Some(h) => Ok(Some(self.dom_collection_member(cell, h)?)),
                None => Ok(None),
            };
        }
        let handles = self.dom_collection_handles(cell)?;
        match handles.get(index as usize) {
            Some(handle) => Ok(Some(self.dom_collection_member(cell, *handle)?)),
            None => Ok(None),
        }
    }

    /// `NodeList.prototype.item` / `HTMLCollection.prototype.item`, WHATWG DOM
    /// §4.8/§4.9. `index` is an `unsigned long`; anything outside the collection
    /// answers `null`.
    pub(crate) fn dom_collection_item(
        &mut self,
        this: Val<'gc>,
        index: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_collection_cell(this)?;
        let index = self.dom_unsigned_long(index)?;
        match self.dom_collection_index(cell, index)? {
            Some(value) => Ok(value),
            None => Ok(Val::null()),
        }
    }

    /// `HTMLCollection.prototype.namedItem`, WHATWG DOM §4.9: the first member
    /// whose ID is `name`, or, failing that, whose `name` attribute is `name`.
    /// The empty string never matches. An element's ID contributes regardless
    /// of namespace; its `name` attribute contributes only for an
    /// HTML-namespace element, matching the supported-names rule.
    pub(crate) fn dom_collection_named_item(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_collection_cell(this)?;
        let name = self.to_string(name)?;
        if name.is_empty() {
            return Ok(Val::null());
        }
        let handles = self.dom_collection_handles(cell)?;
        for handle in &handles {
            let id = self.dom_host_call(|host| host.get_attribute(*handle, "id"))?;
            if id.as_deref() == Some(name.as_str()) {
                return self.dom_wrap(*handle);
            }
        }
        for handle in &handles {
            let namespace = self.dom_host_call(|host| host.namespace_uri(*handle))?;
            if namespace.as_deref() != Some(HTML_NAMESPACE_URI) {
                continue;
            }
            let attribute = self.dom_host_call(|host| host.get_attribute(*handle, "name"))?;
            if attribute.as_deref() == Some(name.as_str()) {
                return self.dom_wrap(*handle);
            }
        }
        Ok(Val::null())
    }

    /// The collection's current members as a fresh array of wrapper values.
    ///
    /// `forEach` and the iterators step this stable list, so a callback that
    /// mutates the tree cannot shift the remaining elements mid-iteration.
    fn dom_collection_value_array(&mut self, cell: Gc<'gc, JsCell>) -> Result<Val<'gc>, Fail<'gc>> {
        let handles = self.dom_collection_handles(cell)?;
        let items = self.new_array()?;
        for (index, handle) in handles.iter().enumerate() {
            let wrapper = self.dom_collection_member(cell, *handle)?;
            self.set_str(items, &index.to_string(), wrapper, false)?;
        }
        Ok(items)
    }

    /// `NodeList.prototype.forEach`, WHATWG DOM §4.8 and Web IDL §3.7.4.
    pub(crate) fn dom_node_list_for_each(
        &mut self,
        this: Val<'gc>,
        callback: Val<'gc>,
        this_arg: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_collection_cell(this)?;
        if !self.is_callable(callback)? {
            return Err(self.type_error("NodeList.forEach callback is not callable"));
        }
        let items = self.dom_collection_value_array(cell)?;
        let length = self.length_of(items)?;
        self.with_native_roots(|vm| {
            let this_root = vm.root_native(this);
            let callback_root = vm.root_native(callback);
            let this_arg_root = vm.root_native(this_arg);
            let items_root = vm.root_native(items);
            let mut index = 0u32;
            while f64::from(index) < length {
                let list_val = items_root.get(vm);
                let value = vm.get_index(list_val, index)?;
                vm.call_value(
                    callback_root.get(vm),
                    this_arg_root.get(vm),
                    &[value, Val::number(f64::from(index)), this_root.get(vm)],
                    CallMode::Call,
                )?;
                index = index.saturating_add(1);
            }
            Ok(Val::undef())
        })
    }

    /// `NodeList.prototype.values`/`keys`/`entries` and `[Symbol.iterator]`,
    /// WHATWG DOM §4.8. The iterator runs over the members the collection holds
    /// when the iterator is created.
    pub(crate) fn dom_node_list_iterator(
        &mut self,
        this: Val<'gc>,
        method: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_collection_cell(this)?;
        let items = self.dom_collection_value_array(cell)?;
        let next = self.get_str(items, method)?;
        self.call_value(next, items, &[], CallMode::Call)
    }

    pub(crate) fn dom_query_selector(
        &mut self,
        this: Val<'gc>,
        selector: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let scope = self.dom_parent_node_handle(this)?;
        let selector = self.to_string(selector)?;
        match self.dom_host_call(|host| host.query_selector(scope, &selector))? {
            Some(handle) => self.dom_wrap(handle),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_query_selector_all(
        &mut self,
        this: Val<'gc>,
        selector: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let scope = self.dom_parent_node_handle(this)?;
        let selector = self.to_string(selector)?;
        let found = self.dom_host_call(|host| host.query_selector_all(scope, &selector))?;
        self.dom_collection(&found, DOM_NODE_LIST_PROTO_ROOT, 0)
    }

    pub(crate) fn dom_matches(
        &mut self,
        this: Val<'gc>,
        selector: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let selector = self.to_string(selector)?;
        let matched = self.dom_host_call(|host| host.matches_selector(element, &selector))?;
        Ok(Val::bool(matched))
    }

    pub(crate) fn dom_closest(
        &mut self,
        this: Val<'gc>,
        selector: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let selector = self.to_string(selector)?;
        match self.dom_host_call(|host| host.closest(element, &selector))? {
            Some(handle) => self.dom_wrap(handle),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_get_elements_by_tag_name(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let scope = self.dom_document_or_element_handle(this)?;
        let name = self.to_string(name)?;
        self.dom_live_collection(
            scope,
            COLLECTION_TAG_NAME,
            &name,
            DOM_HTML_COLLECTION_PROTO_ROOT,
            1,
        )
    }

    /// `getElementsByTagNameNS(namespace, localName)`, WHATWG DOM §4.2.6.
    ///
    /// `namespace` is nullable; the empty string is the null namespace (the
    /// spec normalises it) and `"*"` is the wildcard. Both query strings live on
    /// the collection cell: the namespace in `name` (`""` meaning null) and the
    /// local name in `keys[0]`, so every later read still re-runs the host query.
    pub(crate) fn dom_get_elements_by_tag_name_ns(
        &mut self,
        this: Val<'gc>,
        namespace: Val<'gc>,
        local_name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let scope = self.dom_document_or_element_handle(this)?;
        let namespace = self.dom_namespace_argument(namespace)?.unwrap_or_default();
        let local_name = self.to_string(local_name)?;
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_HTML_COLLECTION_PROTO_ROOT)
            .map_err(fail_gc)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_COLLECTION);
            cell.proto = token.field(proto);
            cell.text = scope.to_string();
            namespace.clone_into(&mut cell.name);
            cell.extra_mut().keys = vec![local_name];
            cell.iter_index = COLLECTION_TAG_NAME_NS;
            cell.primitive_id = 1;
            cell
        })?;
        Ok(Val::from_cell(cell))
    }

    pub(crate) fn dom_get_elements_by_class_name(
        &mut self,
        this: Val<'gc>,
        names: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let scope = self.dom_document_or_element_handle(this)?;
        let names = self.to_string(names)?;
        self.dom_live_collection(
            scope,
            COLLECTION_CLASS_NAME,
            &names,
            DOM_HTML_COLLECTION_PROTO_ROOT,
            1,
        )
    }

    /// `Document.getElementsByName(elementName)` (WHATWG HTML §3.1.1).
    pub(crate) fn dom_get_elements_by_name(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let scope = self.dom_document_handle(this)?;
        let name = self.to_string(name)?;
        self.dom_live_collection(scope, COLLECTION_NAME, &name, DOM_NODE_LIST_PROTO_ROOT, 0)
    }

    /// `getElementById` restricted to descendants of `scope`.
    ///
    /// Spec: WHATWG DOM §4.2.5 gives Document and DocumentFragment this member;
    /// `Element` receives it here as an engine extension. A DocumentFragment, a
    /// ShadowRoot, and an Element are all valid scopes, so the receiver only has
    /// to satisfy `ParentNode`.
    pub(crate) fn dom_get_element_by_id_in(
        &mut self,
        this: Val<'gc>,
        id: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let scope = self.dom_parent_node_handle(this)?;
        let id = self.to_string(id)?;
        match self.dom_host_call(|host| host.get_element_by_id_in(scope, &id))? {
            Some(handle) => self.dom_wrap(handle),
            None => Ok(Val::null()),
        }
    }

    /// Rejects an `Attr` where the DOM insertion algorithms take a node.
    ///
    /// Spec: WHATWG DOM §4.2.3 — pre-insert validity throws
    /// `HierarchyRequestError` for a node that is not Document, DocumentType,
    /// DocumentFragment, Element, or CharacterData. The host has no attribute
    /// nodes, so the wrapper is caught here before handle conversion.
    fn dom_reject_attribute_child(&mut self, value: Val<'gc>) -> Result<(), Fail<'gc>> {
        if let Some(cell) = value.cell
            && self.kind(cell)? == KIND_DOM_ATTR
        {
            return Err(self.dom_host_fail(DomHostError::HierarchyRequest(
                "an attribute cannot be inserted into a node tree".to_owned(),
            )));
        }
        Ok(())
    }

    /// Updates live JS DOM wrappers and event listeners when `adopt_node`
    /// migrates handles across documents (WHATWG DOM §4.2.3 & §4.5).
    fn dom_rebind_adopted_handles(&mut self, pairs: &[(u64, u64)]) -> Result<(), Fail<'gc>> {
        if pairs.is_empty() {
            return Ok(());
        }
        for &(old_handle, new_handle) in pairs {
            if old_handle == new_handle {
                continue;
            }
            self.with_native_roots(|vm| {
                let cache_cell = vm
                    .scope
                    .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
                    .map_err(fail_gc)?;
                let cache_root = vm.root_cell(cache_cell);
                let old_key = format!("n{old_handle}");
                let cached = vm.get_str(Val::from_cell(cache_root.get(vm)), &old_key)?;
                if let Some(cell) = cached.cell
                    && vm.kind(cell)? == KIND_DOM_NODE
                {
                    let cell_root = vm.root_cell(cell);
                    let new_text = new_handle.to_string();
                    vm.scope
                        .mutate_cell(cell_root.get(vm), |object, _| object.text = new_text)
                        .map_err(fail_gc)?;
                    let new_key = format!("n{new_handle}");
                    vm.def_val(
                        cache_root.get(vm),
                        &PKey::Str(new_key.into()),
                        Val::from_cell(cell_root.get(vm)),
                        true,
                        false,
                        false,
                    )?;
                    vm.set_str(
                        Val::from_cell(cache_root.get(vm)),
                        &old_key,
                        Val::undef(),
                        true,
                    )?;
                }
                vm.dom_listeners_rebind_target(&old_handle.to_string(), &new_handle.to_string())
            })?;
        }
        Ok(())
    }

    /// Runs `DomHost::adopt_node` and rebinds JS wrapper identity.
    fn dom_adopt_for_doc(&mut self, target_doc: u64, handle: u64) -> Result<u64, Fail<'gc>> {
        let (new_handle, pairs) = self.dom_host_call(|host| host.adopt_node(target_doc, handle))?;
        self.dom_rebind_adopted_handles(&pairs)?;
        Ok(new_handle)
    }

    /// Adopts `node` into `parent`'s node document when they belong to
    /// different documents (WHATWG DOM §4.2.3 pre-insert step 7 / replace step 10).
    fn dom_adopt_into_parent(&mut self, parent: u64, node: u64) -> Result<u64, Fail<'gc>> {
        let target_doc = self.dom_document_of(parent)?;
        if self.dom_host_call(|host| host.node_type(node))? == NODE_TYPE_DOCUMENT {
            return Ok(node);
        }
        let node_doc = self.dom_document_of(node)?;
        if node_doc == target_doc {
            return Ok(node);
        }
        self.dom_adopt_for_doc(target_doc, node)
    }

    pub(crate) fn dom_append_child(
        &mut self,
        this: Val<'gc>,
        child: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let parent = self.dom_handle(this)?;
        self.dom_reject_attribute_child(child)?;
        let mut child = self.dom_node_argument(child)?;
        if self.dom_host_call(|host| host.parent(child))?.is_some() {
            self.dom_pre_remove_node(child)?;
        }
        child = self.dom_adopt_into_parent(parent, child)?;
        let roots = self.dom_mutation_inserted_roots(child)?;
        self.dom_host_call(|host| host.append_child(parent, child))?;
        let result = self.dom_wrap(child)?;
        self.ce_after_tree_mutation(result, &roots)
    }

    pub(crate) fn dom_remove_child(
        &mut self,
        this: Val<'gc>,
        child: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let parent = self.dom_handle(this)?;
        let child = self.dom_node_argument(child)?;
        self.dom_pre_remove_child_of(parent, child)?;
        self.dom_host_call(|host| host.remove_child(parent, child))?;
        let result = self.dom_wrap(child)?;
        self.ce_after_tree_mutation(result, &[child])
    }

    pub(crate) fn dom_insert_before(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
        child: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        // Web IDL: `child` is required (`Node?` without `optional`), so a
        // missing second argument is a `TypeError`, not a null append.
        if arg_count < 2 {
            return Err(self.type_error("2 arguments required, but only 1 present"));
        }
        let parent = self.dom_handle(this)?;
        self.dom_reject_attribute_child(node)?;
        let mut node = self.dom_node_argument(node)?;
        let child = self.dom_nullable_node_argument(child)?;
        if self.dom_host_call(|host| host.parent(node))?.is_some() {
            self.dom_pre_remove_node(node)?;
        }
        node = self.dom_adopt_into_parent(parent, node)?;
        let roots = self.dom_mutation_inserted_roots(node)?;
        let inserted = self.dom_host_call(|host| host.insert_before(parent, node, child))?;
        let result = self.dom_wrap(inserted)?;
        self.ce_after_tree_mutation(result, &roots)
    }

    pub(crate) fn dom_replace_child(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
        child: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        // Web IDL: both arguments are required.
        if arg_count < 2 {
            return Err(self.type_error("2 arguments required, but only 1 present"));
        }
        let parent = self.dom_handle(this)?;
        self.dom_reject_attribute_child(node)?;
        let mut node = self.dom_node_argument(node)?;
        let child = self.dom_node_argument(child)?;
        // Spec: WHATWG DOM §4.2.3, replace steps 11–14. The host runs the whole
        // operation and queues one tree mutation record; only a detached or
        // foreign `node` needs the pre-removal here, because `node === child`
        // must stay linked for the host to find the child.
        if node != child && self.dom_host_call(|host| host.parent(node))?.is_some() {
            self.dom_pre_remove_node(node)?;
        }
        node = self.dom_adopt_into_parent(parent, node)?;
        let mut roots = vec![child];
        roots.extend(self.dom_mutation_inserted_roots(node)?);
        self.dom_host_call(|host| host.replace_child(parent, node, child))?;
        let result = self.dom_wrap(child)?;
        self.ce_after_tree_mutation(result, &roots)
    }

    /// Spec: WHATWG HTML §4.12.3, HTMLTemplateElement.content [SameObject].
    pub(crate) fn dom_template_content(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let Some(fragment) = self.dom_host_call(|host| host.template_contents(handle))? else {
            return Err(self.type_error("Illegal invocation"));
        };
        self.dom_wrap(fragment)
    }

    pub(crate) fn dom_clone_node(
        &mut self,
        this: Val<'gc>,
        deep: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let deep = self.to_boolean(deep)?;
        let clone = self.dom_host_call(|host| host.clone_node(handle, deep))?;
        self.dom_wrap(clone)
    }

    /// `Document.prototype.importNode(node, options)` (WHATWG DOM §4.5).
    pub(crate) fn dom_import_node(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
        options: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let doc = self.dom_document_handle(this)?;
        let handle = self.dom_node_argument(node)?;
        let deep = if options.bits == crate::value::undef() {
            false
        } else if self.is_object(options)? {
            let self_only = self.get_str(options, "selfOnly")?;
            !self.to_boolean(self_only)?
        } else {
            self.to_boolean(options)?
        };
        let imported = self.dom_host_call(|host| host.import_node(doc, handle, deep))?;
        self.dom_wrap(imported)
    }

    /// `Document.prototype.adoptNode(node)` (WHATWG DOM §4.5).
    pub(crate) fn dom_adopt_node(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let doc = self.dom_document_handle(this)?;
        let handle = self.dom_node_argument(node)?;
        if self.dom_host_call(|host| host.parent(handle))?.is_some() {
            self.dom_pre_remove_node(handle)?;
        }
        let adopted = self.dom_adopt_for_doc(doc, handle)?;
        self.dom_wrap(adopted)
    }

    pub(crate) fn dom_contains(
        &mut self,
        this: Val<'gc>,
        other: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let Some(other) = self.dom_nullable_node_argument(other)? else {
            return Ok(Val::bool(false));
        };
        let contains = self.dom_host_call(|host| host.contains(handle, other))?;
        Ok(Val::bool(contains))
    }

    /// `Node.prototype.compareDocumentPosition(other)` (WHATWG DOM §4.4).
    pub(crate) fn dom_compare_document_position(
        &mut self,
        this: Val<'gc>,
        other: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        const DISCONNECTED: u32 = 1;
        const PRECEDING: u32 = 2;
        const FOLLOWING: u32 = 4;
        const CONTAINS: u32 = 8;
        const CONTAINED_BY: u32 = 16;
        const IMPL_SPECIFIC: u32 = 32;

        let a = self.dom_handle(this)?;
        let b = self.dom_node_argument(other)?;
        if a == b {
            return Ok(Val::number(0.0));
        }
        let chain_a = self.dom_host_call(|host| {
            let mut chain = vec![a];
            let mut cur = a;
            while let Some(p) = host.parent(cur)? {
                chain.push(p);
                cur = p;
            }
            Ok(chain)
        })?;
        let chain_b = self.dom_host_call(|host| {
            let mut chain = vec![b];
            let mut cur = b;
            while let Some(p) = host.parent(cur)? {
                chain.push(p);
                cur = p;
            }
            Ok(chain)
        })?;
        if chain_a.last() != chain_b.last() {
            let order = if b < a { PRECEDING } else { FOLLOWING };
            return Ok(Val::number(f64::from(DISCONNECTED | IMPL_SPECIFIC | order)));
        }
        if chain_a.contains(&b) {
            return Ok(Val::number(f64::from(CONTAINS | PRECEDING)));
        }
        if chain_b.contains(&a) {
            return Ok(Val::number(f64::from(CONTAINED_BY | FOLLOWING)));
        }
        let mut ia = chain_a.len();
        let mut ib = chain_b.len();
        let mut lca = *chain_a.last().unwrap_or(&a);
        while ia > 0 && ib > 0 && chain_a[ia - 1] == chain_b[ib - 1] {
            lca = chain_a[ia - 1];
            ia -= 1;
            ib -= 1;
        }
        let child_a = chain_a[ia - 1];
        let child_b = chain_b[ib - 1];
        let b_precedes_a = self.dom_host_call(|host| {
            // Spec: WHATWG DOM §4.4 — sibling order is over child *nodes*, so a
            // doctype between the document element and a later element counts.
            for child in host.child_nodes(lca)? {
                if child == child_b {
                    return Ok(true);
                }
                if child == child_a {
                    return Ok(false);
                }
            }
            Ok(false)
        })?;
        let mask = if b_precedes_a { PRECEDING } else { FOLLOWING };
        Ok(Val::number(f64::from(mask)))
    }

    pub(crate) fn dom_remove(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        if let Some(parent) = self.dom_host_call(|host| host.parent(handle))? {
            self.dom_pre_remove_node(handle)?;
            self.dom_host_call(|host| host.remove_child(parent, handle))?;
            return self.ce_after_tree_mutation(Val::undef(), &[handle]);
        }
        Ok(Val::undef())
    }

    pub(crate) fn dom_has_child_nodes(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let has_children = self
            .dom_host_call(|host| host.first_child(handle))?
            .is_some();
        Ok(Val::bool(has_children))
    }

    /// `ParentNode.moveBefore(node, child)` (WHATWG DOM §4.2.5).
    ///
    /// The receiver must be a `ParentNode` (document, element, or fragment),
    /// both arguments are required, and `child` is nullable. The node is
    /// detached from its current parent, adopted into the receiver's document,
    /// and inserted before `child` (or appended when `child` is null).
    pub(crate) fn dom_move_before(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
        child: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count < 2 {
            return Err(self.type_error("2 arguments required, but only 1 present"));
        }
        let parent = self.dom_parent_node_handle(this)?;
        self.dom_reject_attribute_child(node)?;
        let mut node = self.dom_node_argument(node)?;
        let child = self.dom_nullable_node_argument(child)?;
        if child == Some(node) {
            return Ok(Val::undef());
        }
        if self.dom_host_call(|host| host.parent(node))?.is_some() {
            self.dom_pre_remove_node(node)?;
        }
        node = self.dom_adopt_into_parent(parent, node)?;
        self.dom_host_call(|host| host.insert_before(parent, node, child))?;
        Ok(Val::undef())
    }

    /// `DocumentOrShadowRoot.customElementRegistry` and
    /// `Element.customElementRegistry` (WHATWG DOM §4.6/§4.8).
    ///
    /// A document or shadow root resolves to the realm's single
    /// `CustomElementRegistry`; an element with no scoped registry answers
    /// `null` (scoped registries are not implemented in this tier).
    pub(crate) fn dom_custom_element_registry(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let node_type = self.dom_host_call(|host| host.node_type(handle))?;
        match node_type {
            NODE_TYPE_DOCUMENT => {
                let window = self.window_object()?;
                self.get_str(window, "customElements")
            }
            NODE_TYPE_FRAGMENT => {
                if self
                    .dom_host_call(|host| host.shadow_root_info(handle))?
                    .is_some()
                {
                    let window = self.window_object()?;
                    self.get_str(window, "customElements")
                } else {
                    Err(self.type_error("Illegal invocation"))
                }
            }
            NODE_TYPE_ELEMENT => Ok(Val::null()),
            _ => Err(self.type_error("Illegal invocation")),
        }
    }

    pub(crate) fn dom_append(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let parent = self.dom_handle(this)?;
        let document = self.dom_document_of(parent)?;
        let fragment = self.dom_build_fragment(args, document)?;
        let roots = self.dom_host_call(|host| host.child_nodes(fragment))?;
        self.dom_host_call(|host| host.append_child(parent, fragment))?;
        self.ce_after_tree_mutation(Val::undef(), &roots)
    }

    pub(crate) fn dom_prepend(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let parent = self.dom_handle(this)?;
        let document = self.dom_document_of(parent)?;
        let fragment = self.dom_build_fragment(args, document)?;
        let roots = self.dom_host_call(|host| host.child_nodes(fragment))?;
        let first = self.dom_host_call(|host| host.first_child(parent))?;
        self.dom_host_call(|host| host.insert_before(parent, fragment, first))?;
        self.ce_after_tree_mutation(Val::undef(), &roots)
    }

    pub(crate) fn dom_replace_children(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let parent = self.dom_handle(this)?;
        let document = self.dom_document_of(parent)?;
        let fragment = self.dom_build_fragment(args, document)?;
        let inserted_roots = self.dom_host_call(|host| host.child_nodes(fragment))?;
        // Spec: WHATWG DOM §4.2.3, replace all — the host suppresses both halves
        // and queues one tree mutation record for the whole operation.
        let removed_roots = self.dom_host_call(|host| host.child_nodes(parent))?;
        for &child in &removed_roots {
            self.dom_pre_remove_node(child)?;
        }
        self.dom_host_call(|host| host.replace_all(parent, Some(fragment)))?;
        let mut roots = removed_roots;
        roots.extend(inserted_roots);
        self.ce_after_tree_mutation(Val::undef(), &roots)
    }

    pub(crate) fn dom_set_attribute(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_attribute_receiver_handle(this)?;
        let name = self.to_string(name)?;
        // A processing instruction's pseudo-attribute value must be XML `Char`,
        // and the host stores text as UTF-8, so an unpaired surrogate — which
        // `to_string` would replace — has to be rejected before the round trip.
        if self.dom_host_call(|host| host.node_type(handle))? == NODE_TYPE_PI {
            let units = self.string_units(value)?;
            if has_unpaired_surrogate(&units) {
                return Err(self.dom_exception(
                    "InvalidCharacterError",
                    "the value contains an unpaired surrogate",
                ));
            }
        }
        let value = self.to_string(value)?;
        self.dom_host_call(|host| host.set_attribute(handle, &name, &value))?;
        // WHATWG HTML §7.4.1: body/frameset event-handler content attributes
        // forward to the window slot.
        let lowered = name.to_ascii_lowercase();
        self.dom_event_handler_invalidate(handle, &lowered)?;
        self.dom_forward_body_handler(handle, &lowered, Some(&value))?;
        Ok(Val::undef())
    }

    pub(crate) fn dom_get_attribute(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_attribute_receiver_handle(this)?;
        let name = self.to_string(name)?;
        match self.dom_host_call(|host| host.get_attribute(handle, &name))? {
            Some(value) => self.new_string(&value),
            None => Ok(Val::null()),
        }
    }

    /// `Element.setAttributeNS(namespace, qualifiedName, value)`.
    ///
    /// Spec: WHATWG DOM §4.9. The namespace is `DOMString?`; identity is
    /// `(namespace, local name)`.
    pub(crate) fn dom_set_attribute_ns(
        &mut self,
        this: Val<'gc>,
        namespace: Val<'gc>,
        qualified_name: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let namespace = self.dom_namespace_argument(namespace)?;
        let name = self.to_string(qualified_name)?;
        let value = self.to_string(value)?;
        self.dom_host_call(|host| {
            host.set_attribute_ns(element, namespace.as_deref(), &name, &value)
        })?;
        // WHATWG HTML §7.4.1: only a null-namespace content attribute
        // forwards to the window slot.
        if namespace.is_none() {
            self.dom_event_handler_invalidate(element, &name)?;
            self.dom_forward_body_handler(element, &name, Some(&value))?;
        }
        Ok(Val::undef())
    }

    /// `Element.getAttributeNS(namespace, localName)`.
    ///
    /// Spec: WHATWG DOM §4.9. The local name is used verbatim; it is not split
    /// on a colon.
    pub(crate) fn dom_get_attribute_ns(
        &mut self,
        this: Val<'gc>,
        namespace: Val<'gc>,
        local_name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let namespace = self.dom_namespace_argument(namespace)?;
        let local_name = self.to_string(local_name)?;
        match self.dom_host_call(|host| {
            host.get_attribute_ns(element, namespace.as_deref(), &local_name)
        })? {
            Some(value) => self.new_string(&value),
            None => Ok(Val::null()),
        }
    }

    /// `Element.hasAttributeNS(namespace, localName)`.
    ///
    /// Spec: WHATWG DOM §4.9.
    pub(crate) fn dom_has_attribute_ns(
        &mut self,
        this: Val<'gc>,
        namespace: Val<'gc>,
        local_name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let namespace = self.dom_namespace_argument(namespace)?;
        let local_name = self.to_string(local_name)?;
        let present = self.dom_host_call(|host| {
            host.has_attribute_ns(element, namespace.as_deref(), &local_name)
        })?;
        Ok(Val::bool(present))
    }

    /// `Element.removeAttributeNS(namespace, localName)`.
    ///
    /// Spec: WHATWG DOM §4.9. A missing attribute is a successful no-op.
    pub(crate) fn dom_remove_attribute_ns(
        &mut self,
        this: Val<'gc>,
        namespace: Val<'gc>,
        local_name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let namespace = self.dom_namespace_argument(namespace)?;
        let local_name = self.to_string(local_name)?;
        self.dom_remove_attribute_ns_with_wrappers(element, namespace.as_deref(), &local_name)?;
        if namespace.is_none() {
            self.dom_event_handler_invalidate(element, &local_name)?;
            self.dom_forward_body_handler(element, &local_name, None)?;
        }
        Ok(Val::undef())
    }

    pub(crate) fn dom_id(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        // `Element.id` reflects an absent attribute as the empty string.
        match self.dom_host_call(|host| host.get_attribute(handle, "id"))? {
            Some(value) => self.new_string(&value),
            None => self.new_string(""),
        }
    }

    pub(crate) fn dom_set_id(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let text = self.to_string(value)?;
        self.dom_host_call(|host| host.set_attribute(handle, "id", &text))?;
        Ok(Val::undef())
    }

    pub(crate) fn dom_text_content(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let node_type = self.dom_host_call(|host| host.node_type(handle))?;
        if matches!(node_type, NODE_TYPE_DOCUMENT | NODE_TYPE_DOCUMENT_TYPE) {
            // WHATWG DOM §4.4: the Document and DocumentType getters return null.
            return Ok(Val::null());
        }
        let text = self.dom_host_call(|host| host.text_content(handle))?;
        self.new_string(&text)
    }

    pub(crate) fn dom_set_text_content(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let node_type = self.dom_host_call(|host| host.node_type(handle))?;
        if matches!(node_type, NODE_TYPE_DOCUMENT | NODE_TYPE_DOCUMENT_TYPE) {
            // WHATWG DOM §4.4: the Document and DocumentType setters do nothing.
            return Ok(Val::undef());
        }
        let text = self.to_string(value)?;
        let removed_roots = self.dom_host_call(|host| host.child_nodes(handle))?;
        self.dom_pre_remove_children(handle)?;
        self.dom_host_call(|host| host.set_text_content(handle, &text))?;
        self.ce_after_tree_mutation(Val::undef(), &removed_roots)
    }

    pub(crate) fn dom_node_type(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let node_type = self.dom_host_call(|host| host.node_type(handle))?;
        Ok(Val::number(f64::from(node_type)))
    }

    /// `Element.innerHTML` getter.
    ///
    /// Spec: WHATWG DOM §4.6, `Element.innerHTML`; WHATWG HTML §13.3
    /// (serializing HTML fragments). The host parses and serializes; the VM
    /// enforces the element brand.
    pub(crate) fn dom_inner_html(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let html = self.dom_host_call(|host| host.inner_html(element))?;
        self.new_string(&html)
    }

    /// `Element.innerHTML` setter.
    ///
    /// Spec: WHATWG DOM §4.6, `Element.innerHTML` setter. Reflection-only markup
    /// is not executable here: no handler attributes are compiled, so the setter
    /// only mutates the tree.
    pub(crate) fn dom_set_inner_html(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let html = self.to_string(value)?;
        let mut roots = self.dom_host_call(|host| host.child_nodes(element))?;
        self.dom_pre_remove_children(element)?;
        self.dom_host_call(|host| host.set_inner_html(element, &html))?;
        roots.push(element);
        self.ce_after_tree_mutation(Val::undef(), &roots)
    }

    /// `Element.outerHTML` getter.
    ///
    /// Spec: WHATWG DOM §4.6; WHATWG HTML §13.3. The setter is not installed:
    /// WHATWG DOM §4.6's setter requires replacing the receiver with a parsed
    /// sibling list in the parent's context, which needs a parse-into-parent host
    /// service this lane does not have. The property is therefore read-only, and
    /// an assignment is a silent no-op in sloppy mode like any accessor without a
    /// setter.
    pub(crate) fn dom_outer_html(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let html = self.dom_host_call(|host| host.outer_html(element))?;
        self.new_string(&html)
    }

    /// `Element.tagName`.
    ///
    /// Spec: WHATWG DOM §4.6: the qualified name, ASCII-uppercased for HTML.
    pub(crate) fn dom_tag_name(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let name = self.dom_host_call(|host| host.tag_name(element))?;
        self.new_string(&name)
    }

    /// `Node.localName`, WHATWG DOM §4.4: the local name for an element and
    /// `null` for every other node kind.
    pub(crate) fn dom_local_name(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        if self.dom_host_call(|host| host.node_type(handle))? != NODE_TYPE_ELEMENT {
            return Ok(Val::null());
        }
        let name = self.dom_host_call(|host| host.local_name(handle))?;
        self.new_string(&name)
    }

    /// `Node.namespaceURI`, WHATWG DOM §4.4; `null` for a non-element (and for
    /// an element in the null namespace).
    pub(crate) fn dom_namespace_uri(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        if self.dom_host_call(|host| host.node_type(handle))? != NODE_TYPE_ELEMENT {
            return Ok(Val::null());
        }
        match self.dom_host_call(|host| host.namespace_uri(handle))? {
            Some(uri) => self.new_string(&uri),
            None => Ok(Val::null()),
        }
    }

    /// `Node.prefix`, WHATWG DOM §4.4: `null` for every non-element node and for
    /// an element created without a namespace prefix.
    pub(crate) fn dom_prefix(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        if self.dom_host_call(|host| host.node_type(handle))? != NODE_TYPE_ELEMENT {
            return Ok(Val::null());
        }
        match self.dom_host_call(|host| host.prefix(handle))? {
            Some(prefix) => self.new_string(&prefix),
            None => Ok(Val::null()),
        }
    }

    /// `Node.ownerDocument`, WHATWG DOM §4.4. A document reports `null`; every
    /// other node reports its document, and the wrapper cache keeps identity.
    pub(crate) fn dom_owner_document(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        if self.dom_host_call(|host| host.node_type(handle))? == NODE_TYPE_DOCUMENT {
            return Ok(Val::null());
        }
        let document = self.dom_host_call(|host| host.owner_document(handle))?;
        self.dom_wrap(document)
    }

    /// `Element.className` getter, WHATWG DOM §4.6: reflects the `class`
    /// attribute, absent meaning the empty string.
    pub(crate) fn dom_class_name(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let name = self.dom_host_call(|host| host.class_name(element))?;
        self.new_string(&name)
    }

    /// `Element.className` setter, WHATWG DOM §4.6.
    pub(crate) fn dom_set_class_name(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let name = self.to_string(value)?;
        self.dom_host_call(|host| host.set_class_name(element, &name))?;
        Ok(Val::undef())
    }

    /// `Element.attributes`, WHATWG DOM §4.6 and §4.9.
    ///
    /// Returns the element's one `[SameObject]` `NamedNodeMap`. `length`, `item`,
    /// and the named lookups read the host attribute list on every call, so the
    /// map is live; the own numeric index properties are refreshed here so
    /// `element.attributes[0]` observes the current list. The `Attr` objects in
    /// it are the live wrappers from [`super::dom_attr`].
    pub(crate) fn dom_attributes(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_attributes_map(this)
    }

    /// `Element.hasAttribute(name)`, WHATWG DOM §4.6.
    pub(crate) fn dom_has_attribute(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_attribute_receiver_handle(this)?;
        let name = self.to_string(name)?;
        let present = self
            .dom_host_call(|host| host.get_attribute(element, &name))?
            .is_some();
        Ok(Val::bool(present))
    }

    /// `Element.removeAttribute(name)`, WHATWG DOM §4.6. A missing attribute is
    /// a no-op; an `Attr` wrapper that was handed out becomes detached at its
    /// last value (§4.9).
    pub(crate) fn dom_remove_attribute(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_attribute_receiver_handle(this)?;
        let name = self.to_string(name)?;
        self.dom_remove_attribute_with_wrappers(element, &name)?;
        let lowered = name.to_ascii_lowercase();
        self.dom_event_handler_invalidate(element, &lowered)?;
        self.dom_forward_body_handler(element, &lowered, None)?;
        Ok(Val::undef())
    }

    /// `Element.getAttributeNames()`, WHATWG DOM §4.6: insertion order.
    pub(crate) fn dom_get_attribute_names(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_attribute_receiver_handle(this)?;
        let names = self.dom_host_call(|host| host.attribute_names(element))?;
        let array = self.new_array()?;
        for (index, name) in names.iter().enumerate() {
            let value = self.new_string(name)?;
            self.set_str(array, &index.to_string(), value, false)?;
        }
        Ok(array)
    }

    /// `Element.toggleAttribute(name, force)`, WHATWG DOM §4.6.
    ///
    /// `force` absent is the three-state `boolean?`: `undefined`/missing toggles,
    /// an explicit boolean forces add (`true`) or remove (`false`). Presence is
    /// read before any mutation, and the name is converted and validated through
    /// the host before the result is computed, so an invalid name throws even
    /// when nothing would change.
    pub(crate) fn dom_toggle_attribute(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
        force: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_attribute_receiver_handle(this)?;
        let name = self.to_string(name)?;
        let force = if self.is_undefined(force) {
            None
        } else {
            Some(self.to_boolean(force)?)
        };
        let present = self
            .dom_host_call(|host| host.get_attribute(element, &name))?
            .is_some();
        let result = match force {
            Some(true) if present => true,
            Some(true) => {
                self.dom_host_call(|host| host.set_attribute(element, &name, ""))?;
                true
            }
            Some(false) if present => {
                self.dom_remove_attribute_with_wrappers(element, &name)?;
                false
            }
            Some(false) => false,
            None if present => {
                self.dom_remove_attribute_with_wrappers(element, &name)?;
                false
            }
            None => {
                self.dom_host_call(|host| host.set_attribute(element, &name, ""))?;
                true
            }
        };
        Ok(Val::bool(result))
    }

    /// `Node.nodeValue` getter, WHATWG DOM §4.4: character data, or `null`.
    pub(crate) fn dom_node_value(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        match self.dom_host_call(|host| host.node_value(handle))? {
            Some(data) => self.new_string(&data),
            None => Ok(Val::null()),
        }
    }

    /// `Node.nodeValue` setter, WHATWG DOM §4.4.
    ///
    /// Spec: "On setting, if the given value is null, act as if it was the empty
    /// string instead." A `Text` or `Comment` receiver replaces its data;
    /// element, document, fragment, and doctype receivers ignore the assignment.
    pub(crate) fn dom_set_node_value(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let text = if self.is_null(value) {
            String::new()
        } else {
            self.to_string(value)?
        };
        self.dom_host_call(|host| host.set_node_value(handle, &text))?;
        Ok(Val::undef())
    }

    /// `Document.title` getter, WHATWG HTML (`Document.title`).
    ///
    /// Spec: an SVG `svg` document element reports its descendant text; a
    /// non-HTML document element reports the empty string; otherwise the child
    /// text content of the first `title` element in the document element's
    /// subtree in tree order, or the empty string when there is none. The spec
    /// prefers a title that is a child of `head` and falls back to tree order;
    /// the two differ only when a `title` inside `body` precedes the head's, and
    /// this implementation takes the tree-order answer.
    pub(crate) fn dom_title(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let Some(root) = self.dom_host_call(|host| host.document_element_of(document))? else {
            return self.new_string("");
        };
        let namespace = self.dom_host_call(|host| host.namespace_uri(root))?;
        if namespace.as_deref() == Some(SVG_NAMESPACE_URI)
            && self.dom_host_call(|host| host.local_name(root))? == "svg"
        {
            let text = self.dom_host_call(|host| host.text_content(root))?;
            return self.new_string(&text);
        }
        if namespace.as_deref() != Some(HTML_NAMESPACE_URI) {
            return self.new_string("");
        }
        match self.dom_title_element(root)? {
            Some(title) => {
                let text = self.dom_host_call(|host| host.text_content(title))?;
                self.new_string(&text)
            }
            None => self.new_string(""),
        }
    }

    /// `Document.title` setter, WHATWG HTML (`Document.title`).
    ///
    /// Spec: an SVG `svg` document element has its children replaced by one text
    /// node carrying the value; a `null` or non-HTML document element makes the
    /// assignment a no-op; otherwise the first `title` element in tree order is
    /// replaced, and when none exists a `head` (created only if absent) receives
    /// a new `title`.
    pub(crate) fn dom_set_title(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let text = self.to_string(value)?;
        let Some(root) = self.dom_host_call(|host| host.document_element_of(document))? else {
            return Ok(Val::undef());
        };
        let namespace = self.dom_host_call(|host| host.namespace_uri(root))?;
        if namespace.as_deref() == Some(SVG_NAMESPACE_URI)
            && self.dom_host_call(|host| host.local_name(root))? == "svg"
        {
            self.dom_host_call(|host| host.set_text_content(root, &text))?;
            return Ok(Val::undef());
        }
        if namespace.as_deref() != Some(HTML_NAMESPACE_URI) {
            return Ok(Val::undef());
        }
        if let Some(title) = self.dom_title_element(root)? {
            self.dom_host_call(|host| host.set_text_content(title, &text))?;
            return Ok(Val::undef());
        }
        let head = match self.dom_head_element(root)? {
            Some(head) => head,
            None => {
                let head = self.dom_host_call(|host| host.create_element_in(document, "head"))?;
                self.dom_host_call(|host| host.append_child(root, head))?;
                head
            }
        };
        let title = self.dom_host_call(|host| host.create_element_in(document, "title"))?;
        self.dom_host_call(|host| host.append_child(head, title))?;
        self.dom_host_call(|host| host.set_text_content(title, &text))?;
        Ok(Val::undef())
    }

    /// The first HTML `title` element in `root`'s subtree, in tree order.
    ///
    /// Spec: WHATWG HTML (`Document.title`). The host performs the tag search;
    /// the namespace and local-name filters keep an SVG `title` out, which is a
    /// different element with a different namespace.
    fn dom_title_element(&mut self, root: u64) -> Result<Option<u64>, Fail<'gc>> {
        for candidate in self.dom_host_call(|host| host.get_elements_by_tag_name(root, "title"))? {
            if self
                .dom_host_call(|host| host.namespace_uri(candidate))?
                .as_deref()
                == Some(HTML_NAMESPACE_URI)
                && self.dom_host_call(|host| host.local_name(candidate))? == "title"
            {
                return Ok(Some(candidate));
            }
        }
        Ok(None)
    }

    /// The HTML `head` child of `root`, if any.
    ///
    /// Spec: WHATWG HTML (`Document.title` setter) only needs a head *child* of
    /// the document element; a nested `head` is not a title container.
    fn dom_head_element(&mut self, root: u64) -> Result<Option<u64>, Fail<'gc>> {
        for child in self.dom_host_call(|host| host.children(root))? {
            if self
                .dom_host_call(|host| host.namespace_uri(child))?
                .as_deref()
                == Some(HTML_NAMESPACE_URI)
                && self.dom_host_call(|host| host.local_name(child))? == "head"
            {
                return Ok(Some(child));
            }
        }
        Ok(None)
    }

    /// `Document.head` (WHATWG HTML §4.2.4). The first HTML `head` child of the
    /// document element, or `null` when the document has no head.
    pub(crate) fn dom_document_head(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let Some(root) = self.dom_host_call(|host| host.document_element_of(document))? else {
            return Ok(Val::null());
        };
        match self.dom_head_element(root)? {
            Some(head) => self.dom_wrap(head),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_node_name(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let name = self.dom_host_call(|host| host.node_name(handle))?;
        self.new_string(&name)
    }

    pub(crate) fn dom_parent(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        match self.dom_host_call(|host| host.parent(handle))? {
            Some(parent) => self.dom_wrap(parent),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_child_nodes(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        self.dom_cached_collection(
            handle,
            'k',
            COLLECTION_CHILD_NODES,
            DOM_NODE_LIST_PROTO_ROOT,
            0,
        )
    }

    pub(crate) fn dom_first_child(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        match self.dom_host_call(|host| host.first_child(handle))? {
            Some(child) => self.dom_wrap(child),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_next_sibling(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        match self.dom_host_call(|host| host.next_sibling(handle))? {
            Some(sibling) => self.dom_wrap(sibling),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_previous_sibling(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        match self.dom_host_call(|host| host.previous_sibling(handle))? {
            Some(sibling) => self.dom_wrap(sibling),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_last_child(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        match self.dom_host_call(|host| host.last_child(handle))? {
            Some(child) => self.dom_wrap(child),
            None => Ok(Val::null()),
        }
    }

    /// `Node.prototype.isConnected` getter (WHATWG DOM §4.2.2, §4.4).
    pub(crate) fn dom_is_connected(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let connected = self.dom_host_call(|host| host.is_connected(handle))?;
        Ok(Val::bool(connected))
    }

    /// `Node.prototype.baseURI` getter (WHATWG DOM §4.4).
    ///
    /// Returns this node's node document's document base URL, serialized.
    pub(crate) fn dom_base_uri(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let document = self.dom_document_of(handle)?;
        let base = self.dom_document_base_url(document, false)?;
        self.new_string(&base.href())
    }

    pub(crate) fn dom_parent_element(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        match self.dom_host_call(|host| host.parent(handle))? {
            Some(parent)
                if self.dom_host_call(|host| host.node_type(parent))? == NODE_TYPE_ELEMENT =>
            {
                self.dom_wrap(parent)
            }
            _ => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_children(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        self.dom_cached_collection(
            handle,
            'h',
            COLLECTION_CHILDREN,
            DOM_HTML_COLLECTION_PROTO_ROOT,
            1,
        )
    }

    pub(crate) fn dom_child_element_count(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let count = self.dom_host_call(|host| host.children(handle))?.len();
        Ok(Val::number(f64::from(
            u32::try_from(count).unwrap_or(u32::MAX),
        )))
    }

    pub(crate) fn dom_first_element_child(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        match self.dom_host_call(|host| host.first_element_child(handle))? {
            Some(child) => self.dom_wrap(child),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_last_element_child(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        match self.dom_host_call(|host| host.last_element_child(handle))? {
            Some(child) => self.dom_wrap(child),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_next_element_sibling(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        match self.dom_host_call(|host| host.next_element_sibling(handle))? {
            Some(sibling) => self.dom_wrap(sibling),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_previous_element_sibling(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        match self.dom_host_call(|host| host.previous_element_sibling(handle))? {
            Some(sibling) => self.dom_wrap(sibling),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_data(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_character_data_handle(this)?;
        let data = self.dom_host_call(|host| host.text_content(handle))?;
        self.new_string(&data)
    }

    pub(crate) fn dom_doctype_public_id(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let id = self.dom_host_call(|host| host.doctype_public_id(handle))?;
        self.new_string(&id)
    }

    pub(crate) fn dom_doctype_system_id(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let id = self.dom_host_call(|host| host.doctype_system_id(handle))?;
        self.new_string(&id)
    }

    pub(crate) fn dom_document_element(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        match self.dom_host_call(|host| host.document_element_of(document))? {
            Some(handle) => self.dom_wrap(handle),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_body(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        match self.dom_host_call(|host| host.body_of(document))? {
            Some(handle) => self.dom_wrap(handle),
            None => Ok(Val::null()),
        }
    }

    /// `Document.scrollingElement` (CSSOM View §6.2).
    ///
    /// In quirks mode returns `document.body`; otherwise returns
    /// `document.documentElement`.
    pub(crate) fn dom_scrolling_element(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let quirks = self.dom_host_call(|host| host.document_in_quirks_mode(document))?;
        let target = if quirks {
            self.dom_host_call(|host| host.body_of(document))?
        } else {
            self.dom_host_call(|host| host.document_element_of(document))?
        };
        match target {
            Some(handle) => self.dom_wrap(handle),
            None => Ok(Val::null()),
        }
    }

    /// `Document.prototype.hasFocus()` (WHATWG HTML §6.6.2).
    pub(crate) fn dom_document_has_focus(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.dom_document_handle(this)?;
        Ok(Val::bool(true))
    }

    /// String-reflecting global `HTMLElement` content attribute getter
    /// (`title`, `lang`, `dir`, `accessKey`, `nonce`; WHATWG HTML §3.2.6).
    pub(crate) fn dom_html_reflected_attr_get(
        &mut self,
        this: Val<'gc>,
        attr: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_element_handle(this)?;
        let value = self
            .dom_host_call(|host| host.get_attribute(handle, attr))?
            .unwrap_or_default();
        self.new_string(&value)
    }

    /// `HTMLOrSVGElement.nonce` getter reading `[[CryptographicNonce]]`
    /// (WHATWG HTML §3.2.6.6).
    pub(crate) fn dom_html_nonce_get(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_element_handle(this)?;
        let value = self.dom_host_call(|host| host.cryptographic_nonce(handle))?;
        self.new_string(&value)
    }

    /// String-reflecting global `HTMLElement` content attribute setter
    /// (`title`, `lang`, `dir`, `accessKey`, `nonce`; WHATWG HTML §3.2.6).
    pub(crate) fn dom_html_reflected_attr_set(
        &mut self,
        this: Val<'gc>,
        attr: &str,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_element_handle(this)?;
        let text = self.to_string(value)?;
        self.dom_host_call(|host| host.set_attribute(handle, attr, &text))?;
        Ok(Val::undef())
    }

    /// Nullable string-reflecting CORS attribute getter (`crossOrigin`;
    /// WHATWG HTML §2.6.6 / §4.2.4 / §4.8.3 / §4.12.1).
    pub(crate) fn dom_html_nullable_attr_get(
        &mut self,
        this: Val<'gc>,
        attr: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_element_handle(this)?;
        match self.dom_host_call(|host| host.get_attribute(handle, attr))? {
            Some(value) => self.new_string(&value),
            None => Ok(Val::null()),
        }
    }

    /// Nullable string-reflecting CORS attribute setter (`crossOrigin`;
    /// WHATWG HTML §2.6.6 — setting `null` removes the content attribute).
    pub(crate) fn dom_html_nullable_attr_set(
        &mut self,
        this: Val<'gc>,
        attr: &str,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_element_handle(this)?;
        if self.is_null(value) {
            self.dom_host_call(|host| host.remove_attribute(handle, attr))?;
        } else {
            let text = self.to_string(value)?;
            self.dom_host_call(|host| host.set_attribute(handle, attr, &text))?;
        }
        Ok(Val::undef())
    }

    /// Boolean-reflecting global `HTMLElement` content attribute getter
    /// (`hidden`; WHATWG HTML §6.1).
    pub(crate) fn dom_html_bool_attr_get(
        &mut self,
        this: Val<'gc>,
        attr: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_element_handle(this)?;
        let present = self
            .dom_host_call(|host| host.get_attribute(handle, attr))?
            .is_some();
        Ok(Val::bool(present))
    }

    /// Boolean-reflecting global `HTMLElement` content attribute setter
    /// (`hidden`; WHATWG HTML §6.1).
    pub(crate) fn dom_html_bool_attr_set(
        &mut self,
        this: Val<'gc>,
        attr: &str,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_element_handle(this)?;
        if self.to_boolean(value)? {
            self.dom_host_call(|host| host.set_attribute(handle, attr, ""))?;
        } else {
            self.dom_host_call(|host| host.remove_attribute(handle, attr))?;
        }
        Ok(Val::undef())
    }

    /// `HTMLElement.click()`.
    ///
    /// Spec: WHATWG HTML §6.5 ("the `click()` method"). An element carrying a
    /// `disabled` attribute — this tier's reading of a disabled form control —
    /// returns without firing, and a click listener that calls `click()` on the
    /// same element does not re-enter: each element has a click-in-progress flag,
    /// held here in a hidden handle-keyed object. The fired event is an untrusted
    /// `MouseEvent("click")` with `bubbles`, `cancelable`, and `composed` set.
    /// `click()` does not focus the element: focusing is not part
    /// of its activation behavior.
    pub(crate) fn dom_click(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_element_handle(this)?;
        let disabled = self
            .dom_host_call(|host| host.get_attribute(handle, "disabled"))?
            .is_some();
        if disabled || self.dom_click_in_progress(handle)? {
            return Ok(Val::undef());
        }
        self.dom_set_click_in_progress(handle, true)?;
        let fired = self.dom_fire_synthetic(handle, "click", true, true);
        self.dom_set_click_in_progress(handle, false)?;
        fired?;
        Ok(Val::undef())
    }

    /// `HTMLElement.focus()`.
    ///
    /// Spec: WHATWG HTML §6.6.4 (focusing steps) and §6.6.6. A non-focusable
    /// element, or the element that already holds focus, is a no-op. Otherwise
    /// the element that loses focus runs first — `blur` (no bubble) then
    /// `focusout` (bubbles) — and the winning element runs `focus` then `focusin`
    /// after the host designates it, which is the focus update steps' order: a
    /// `focus` handler on the new element sees itself as
    /// `document.activeElement`, while a `blur` handler still sees the element
    /// that is losing focus.
    pub(crate) fn dom_focus(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_element_handle(this)?;
        if !self.dom_host_call(|host| host.is_focusable(handle))? {
            return Ok(Val::undef());
        }
        let previous = self.dom_host_call(|host| host.focused_element())?;
        if previous == Some(handle) {
            return Ok(Val::undef());
        }
        if let Some(previous) = previous {
            self.dom_fire_focus_event(previous, "blur", false, Some(handle))?;
            self.dom_fire_focus_event(previous, "focusout", true, Some(handle))?;
        }
        self.dom_host_call(|host| host.set_focused_element(Some(handle)))?;
        self.dom_fire_focus_event(handle, "focus", false, previous)?;
        self.dom_fire_focus_event(handle, "focusin", true, previous)?;
        Ok(Val::undef())
    }

    /// `HTMLElement.blur()`.
    ///
    /// Spec: WHATWG HTML §6.6.4 (unfocusing steps) and §6.6.6. An element that
    /// does not hold focus is a no-op; otherwise it loses focus (`blur`, then
    /// `focusout`) and the document's focused element returns to the viewport.
    /// No `focus`/`focusin` pair fires because there is no new focus target.
    pub(crate) fn dom_blur(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_element_handle(this)?;
        if self.dom_host_call(|host| host.focused_element())? != Some(handle) {
            return Ok(Val::undef());
        }
        self.dom_fire_focus_event(handle, "blur", false, None)?;
        self.dom_fire_focus_event(handle, "focusout", true, None)?;
        self.dom_host_call(|host| host.set_focused_element(None))?;
        Ok(Val::undef())
    }

    fn dom_fire_focus_event(
        &mut self,
        handle: u64,
        type_name: &str,
        bubbles: bool,
        related: Option<u64>,
    ) -> Result<(), Fail<'gc>> {
        let target = self.dom_wrap(handle)?;
        let name = self.new_string(type_name)?;
        let init = self.new_object()?;
        self.set_str(init, "bubbles", Val::bool(bubbles), true)?;
        self.set_str(init, "cancelable", Val::bool(false), true)?;
        self.set_str(init, "composed", Val::bool(true), true)?;
        let rel_val = match related {
            Some(rel) => self.dom_wrap(rel)?,
            None => Val::null(),
        };
        self.set_str(init, "relatedTarget", rel_val, true)?;
        let event = self.dom_focus_event_constructor(name, init, Val::undef(), true, 2)?;
        self.dom_dispatch_event(target, event, 1)?;
        Ok(())
    }

    /// `Document.activeElement`.
    ///
    /// Spec: WHATWG HTML §6.6.6. With no focused element the getter falls back
    /// to the body element and then the document element; a document with
    /// neither is `null`.
    pub(crate) fn dom_active_element(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_document_handle(this)?;
        let focused = self.dom_host_call(|host| host.focused_element())?;
        let handle = match focused {
            Some(handle) => Some(handle),
            None => match self.dom_host_call(|host| host.body())? {
                Some(body) => Some(body),
                None => self.dom_host_call(|host| host.document_element())?,
            },
        };
        match handle {
            Some(handle) => self.dom_wrap(handle),
            None => Ok(Val::null()),
        }
    }

    /// Fires one synthetic, untrusted, composed event at `handle`.
    ///
    /// The event is built through the same `Event` constructor path as
    /// `new Event(type, init)`, so it carries the realm's `Event.prototype` and
    /// the regular `target`/`currentTarget`/`eventPhase` bookkeeping of
    /// [`Interp::dom_dispatch_event`]. The dispatch return value is discarded:
    /// `click()`/`focus()`/`blur()` are `undefined`.
    fn dom_fire_synthetic(
        &mut self,
        handle: u64,
        type_name: &str,
        bubbles: bool,
        cancelable: bool,
    ) -> Result<(), Fail<'gc>> {
        let target = self.dom_wrap(handle)?;
        let name = self.new_string(type_name)?;
        let init = self.new_object()?;
        self.set_str(init, "bubbles", Val::bool(bubbles), true)?;
        self.set_str(init, "cancelable", Val::bool(cancelable), true)?;
        self.set_str(init, "composed", Val::bool(true), true)?;
        let event = if type_name == "click" {
            self.dom_mouse_event_constructor(name, init, Val::undef(), true, 2)?
        } else {
            self.dom_event_constructor(name, init, Val::undef(), true, false, false, 2)?
        };
        self.dom_dispatch_event(target, event, 1)?;
        Ok(())
    }

    /// One element's click-in-progress flag, WHATWG HTML §6.5.
    fn dom_click_in_progress(&mut self, handle: u64) -> Result<bool, Fail<'gc>> {
        let guard = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CLICK_IN_PROGRESS_ROOT)
            .map_err(fail_gc)?;
        let value = self.get_str(Val::from_cell(guard), &format!("c{handle}"))?;
        self.to_boolean(value)
    }

    fn dom_set_click_in_progress(&mut self, handle: u64, on: bool) -> Result<(), Fail<'gc>> {
        let guard = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CLICK_IN_PROGRESS_ROOT)
            .map_err(fail_gc)?;
        self.set_str(
            Val::from_cell(guard),
            &format!("c{handle}"),
            Val::bool(on),
            true,
        )
    }

    /// `new DocumentFragment()`, `new Text(data = "")`, `new Comment(data = "")`.
    ///
    /// Spec: WHATWG DOM §4.12, §4.11, §4.14 and WHATWG Web IDL §3.7.1. These
    /// three are the DOM interfaces with a Web IDL constructor; the new node
    /// belongs to the realm document. `Node`, `Element`, `CharacterData`,
    /// `DocumentType`, `HTMLElement`, and the `HTML*Element` interfaces stay
    /// host-only, so calling or constructing them still throws `TypeError:
    /// Illegal constructor`.
    pub(crate) fn dom_node_constructor(
        &mut self,
        kind: DomConstructor,
        data: Val<'gc>,
        new_target: Val<'gc>,
        construct: bool,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let name = match kind {
            DomConstructor::Fragment => "DocumentFragment",
            DomConstructor::Text => "Text",
            DomConstructor::Comment => "Comment",
        };
        if !construct {
            return Err(self.type_error(&format!("Constructor {name} requires 'new'")));
        }
        let handle = match kind {
            DomConstructor::Fragment => {
                let _ = arg_count;
                self.dom_host_call(|host| host.create_document_fragment())?
            }
            DomConstructor::Text | DomConstructor::Comment => {
                // Web IDL: an optional argument's default also applies to an
                // explicit `undefined`.
                let text = if arg_count == 0 || self.is_undefined(data) {
                    String::new()
                } else {
                    self.to_string(data)?
                };
                match kind {
                    DomConstructor::Text => self.dom_host_call(|host| host.create_text(&text))?,
                    _ => self.dom_host_call(|host| host.create_comment(&text))?,
                }
            }
        };
        let node = self.dom_wrap(handle)?;
        crate::native::apply_new_target(self, node, new_target)
    }

    /// The receiver's handle, requiring the `CharacterData` brand.
    ///
    /// Spec: WHATWG DOM §4.10. `CharacterData` is abstract, so only `Text` and
    /// `Comment` wrappers satisfy the check; the mixin members are installed on
    /// the `CharacterData.prototype` both share.
    fn dom_character_data_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let node_type = self.dom_host_call(|host| host.node_type(handle))?;
        if !matches!(
            node_type,
            NODE_TYPE_TEXT | NODE_TYPE_CDATA | NODE_TYPE_PI | NODE_TYPE_COMMENT
        ) {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(handle)
    }

    /// The node's data as UTF-16 code units (WHATWG DOM §4.10, "length").
    fn dom_data_units(&mut self, handle: u64) -> Result<Vec<u16>, Fail<'gc>> {
        let data = self.dom_host_call(|host| host.text_content(handle))?;
        Ok(data.encode_utf16().collect())
    }

    /// Web IDL `unsigned long` conversion (WHATWG Web IDL §3.2.7).
    ///
    /// `CharacterData` offsets and counts are `unsigned long`, so a negative
    /// input wraps modulo 2^32 rather than clamping: `substringData(0, -1)`
    /// counts 4,294,967,295 units and therefore runs to the end of the data.
    pub(crate) fn dom_unsigned_long(&mut self, value: Val<'gc>) -> Result<u32, Fail<'gc>> {
        let number = self.to_number(value)?;
        if !number.is_finite() {
            return Ok(0);
        }
        let modulo = number.trunc() % 4_294_967_296.0;
        let positive = if modulo < 0.0 {
            modulo + 4_294_967_296.0
        } else {
            modulo
        };
        // `positive` is an integer in `[0, 2^32)`, so the cast cannot saturate.
        Ok(positive as u32)
    }

    /// A `DOMException` for an out-of-range `CharacterData` offset.
    ///
    /// Spec: WHATWG DOM §4.10, `IndexSizeError` when "offset is greater than
    /// node's length".
    fn dom_index_size_error(&mut self) -> Fail<'gc> {
        self.dom_exception(
            "IndexSizeError",
            "The offset is larger than the data length",
        )
    }

    /// `CharacterData.data` setter.
    ///
    /// Spec: WHATWG DOM §4.10 and Web IDL `[LegacyNullToEmptyString]`: `null`
    /// becomes the empty string, while `undefined` stringifies to `"undefined"`.
    pub(crate) fn dom_set_data(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_character_data_handle(this)?;
        let data = if self.is_null(value) {
            String::new()
        } else {
            self.to_string(value)?
        };
        let length = self.dom_host_call(|host| host.text_content(handle))?;
        let length = u32::try_from(length.encode_utf16().count()).unwrap_or(u32::MAX);
        self.dom_host_call(|host| host.replace_data_range(handle, 0, length, &data))?;
        Ok(Val::undef())
    }

    /// `CharacterData.length`, in UTF-16 code units.
    pub(crate) fn dom_data_length(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_character_data_handle(this)?;
        let length = self.dom_data_units(handle)?.len();
        Ok(Val::number(f64::from(
            u32::try_from(length).unwrap_or(u32::MAX),
        )))
    }

    /// `CharacterData.appendData(data)`.
    pub(crate) fn dom_append_data(
        &mut self,
        this: Val<'gc>,
        data: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_character_data_handle(this)?;
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        // Spec: WHATWG DOM §4.10 — appendData is replace data at the end.
        let appended = String::from_utf16_lossy(&self.string_units(data)?);
        let length = self.dom_host_call(|host| host.text_content(handle))?;
        let length = u32::try_from(length.encode_utf16().count()).unwrap_or(u32::MAX);
        self.dom_host_call(|host| host.replace_data_range(handle, length, 0, &appended))?;
        Ok(Val::undef())
    }

    /// `CharacterData.insertData(offset, data)`.
    pub(crate) fn dom_insert_data(
        &mut self,
        this: Val<'gc>,
        offset: Val<'gc>,
        data: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_character_data_handle(this)?;
        if arg_count < 2 {
            return Err(self.type_error("2 arguments required, but fewer present"));
        }
        let offset = self.dom_unsigned_long(offset)?;
        // Spec: WHATWG DOM §4.10 — insert data is replace data with a zero count.
        let inserted = String::from_utf16_lossy(&self.string_units(data)?);
        self.dom_host_call(|host| host.replace_data_range(handle, offset, 0, &inserted))?;
        Ok(Val::undef())
    }

    /// `CharacterData.deleteData(offset, count)`.
    pub(crate) fn dom_delete_data(
        &mut self,
        this: Val<'gc>,
        offset: Val<'gc>,
        count: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_character_data_handle(this)?;
        if arg_count < 2 {
            return Err(self.type_error("2 arguments required, but fewer present"));
        }
        let offset = self.dom_unsigned_long(offset)?;
        let count = self.dom_unsigned_long(count)?;
        // Spec: WHATWG DOM §4.10 — delete data is replace data with empty data;
        // the host clamps a count that runs past the data.
        self.dom_host_call(|host| host.replace_data_range(handle, offset, count, ""))?;
        Ok(Val::undef())
    }

    /// `CharacterData.replaceData(offset, count, data)`.
    pub(crate) fn dom_replace_data(
        &mut self,
        this: Val<'gc>,
        offset: Val<'gc>,
        count: Val<'gc>,
        data: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_character_data_handle(this)?;
        if arg_count < 3 {
            return Err(self.type_error("3 arguments required, but fewer present"));
        }
        let offset = self.dom_unsigned_long(offset)?;
        let count = self.dom_unsigned_long(count)?;
        let replacement = String::from_utf16_lossy(&self.string_units(data)?);
        self.dom_host_call(|host| host.replace_data_range(handle, offset, count, &replacement))?;
        Ok(Val::undef())
    }

    /// `CharacterData.substringData(offset, count)`: UTF-16 code units, so a
    /// range may split a surrogate pair (WHATWG DOM §4.10).
    pub(crate) fn dom_substring_data(
        &mut self,
        this: Val<'gc>,
        offset: Val<'gc>,
        count: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_character_data_handle(this)?;
        if arg_count < 2 {
            return Err(self.type_error("2 arguments required, but fewer present"));
        }
        let offset = self.dom_unsigned_long(offset)?;
        let count = self.dom_unsigned_long(count)?;
        let units = self.dom_data_units(handle)?;
        let length = u32::try_from(units.len()).unwrap_or(u32::MAX);
        if offset > length {
            return Err(self.dom_index_size_error());
        }
        let at = usize::try_from(offset).unwrap_or(usize::MAX);
        let end = usize::try_from(offset.saturating_add(count))
            .unwrap_or(usize::MAX)
            .min(units.len());
        self.new_string_units(&units[at..end])
    }

    /// The receiver's handle for the `ChildNode` mixin.
    ///
    /// Spec: WHATWG DOM §4.2.4. `ChildNode` is included by `Element`,
    /// `CharacterData` (`Text`/`Comment`), and `DocumentType`; this lane installs
    /// it on the first two, so a doctype receiver is an illegal invocation.
    fn dom_child_node_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        let node_type = self.dom_host_call(|host| host.node_type(handle))?;
        if !matches!(
            node_type,
            NODE_TYPE_ELEMENT | NODE_TYPE_TEXT | NODE_TYPE_CDATA | NODE_TYPE_PI | NODE_TYPE_COMMENT
        ) {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(handle)
    }

    /// The node handles among `args`, without converting strings.
    ///
    /// Spec: WHATWG DOM §4.2.4 — `before`/`after`/`replaceWith` skip siblings that
    /// appear in `nodes`. A string is never a sibling, so only branded wrappers
    /// contribute here; the string is still stringified later by
    /// [`Interp::dom_convert_nodes`].
    fn dom_argument_node_handles(&mut self, args: &[Val<'gc>]) -> Result<Vec<u64>, Fail<'gc>> {
        let mut handles = Vec::new();
        for value in args {
            if let Some(cell) = value.cell
                && self.kind(cell)? == KIND_DOM_NODE
            {
                handles.push(self.dom_cell_handle(cell)?);
            }
        }
        Ok(handles)
    }

    /// "Converting nodes into a node", WHATWG DOM §4.4.
    ///
    /// One argument is returned as that node (a string becomes one new `Text`);
    /// zero or several arguments are appended in order to a fresh
    /// `DocumentFragment`, which also moves any that are already in the tree so
    /// the insertion point is measured after the move. An empty fragment
    /// pre-inserts nothing, which is the zero-argument no-op.
    fn dom_convert_nodes(&mut self, args: &[Val<'gc>], document: u64) -> Result<u64, Fail<'gc>> {
        if let [single] = args {
            let node = self.dom_node_or_text(*single, document)?;
            return self.dom_adopt_into_parent(document, node);
        }
        let fragment = self.dom_host_call(|host| host.create_document_fragment_in(document))?;
        for value in args {
            let node = self.dom_node_or_text(*value, document)?;
            let node = self.dom_adopt_into_parent(fragment, node)?;
            self.dom_host_call(|host| host.append_child(fragment, node))?;
        }
        Ok(fragment)
    }

    /// The first preceding sibling of `handle` that is not in `excluded`.
    fn dom_viable_previous_sibling(
        &mut self,
        handle: u64,
        excluded: &[u64],
    ) -> Result<Option<u64>, Fail<'gc>> {
        let mut cursor = self.dom_host_call(|host| host.previous_sibling(handle))?;
        while let Some(sibling) = cursor {
            if !excluded.contains(&sibling) {
                return Ok(Some(sibling));
            }
            cursor = self.dom_host_call(|host| host.previous_sibling(sibling))?;
        }
        Ok(None)
    }

    /// The first following sibling of `handle` that is not in `excluded`.
    fn dom_viable_next_sibling(
        &mut self,
        handle: u64,
        excluded: &[u64],
    ) -> Result<Option<u64>, Fail<'gc>> {
        let mut cursor = self.dom_host_call(|host| host.next_sibling(handle))?;
        while let Some(sibling) = cursor {
            if !excluded.contains(&sibling) {
                return Ok(Some(sibling));
            }
            cursor = self.dom_host_call(|host| host.next_sibling(sibling))?;
        }
        Ok(None)
    }

    /// `ChildNode.before(...nodes)`, WHATWG DOM §4.2.4.
    pub(crate) fn dom_before(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_child_node_handle(this)?;
        let Some(parent) = self.dom_host_call(|host| host.parent(handle))? else {
            return Ok(Val::undef());
        };
        let excluded = self.dom_argument_node_handles(args)?;
        let viable = self.dom_viable_previous_sibling(handle, &excluded)?;
        let document = self.dom_document_of(parent)?;
        let node = self.dom_convert_nodes(args, document)?;
        let reference = match viable {
            Some(sibling) => self.dom_host_call(|host| host.next_sibling(sibling))?,
            None => self.dom_host_call(|host| host.first_child(parent))?,
        };
        let roots = self.dom_mutation_inserted_roots(node)?;
        self.dom_host_call(|host| host.insert_before(parent, node, reference))?;
        self.ce_after_tree_mutation(Val::undef(), &roots)
    }

    /// `ChildNode.after(...nodes)`, WHATWG DOM §4.2.4.
    pub(crate) fn dom_after(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_child_node_handle(this)?;
        let Some(parent) = self.dom_host_call(|host| host.parent(handle))? else {
            return Ok(Val::undef());
        };
        let excluded = self.dom_argument_node_handles(args)?;
        let viable = self.dom_viable_next_sibling(handle, &excluded)?;
        let document = self.dom_document_of(parent)?;
        let node = self.dom_convert_nodes(args, document)?;
        let roots = self.dom_mutation_inserted_roots(node)?;
        self.dom_host_call(|host| host.insert_before(parent, node, viable))?;
        self.ce_after_tree_mutation(Val::undef(), &roots)
    }

    /// `ChildNode.replaceWith(...nodes)`, WHATWG DOM §4.2.4.
    ///
    /// The parent is re-checked after conversion: when the receiver itself is one
    /// of the arguments it has moved into the temporary fragment, so the
    /// pre-insert branch runs instead of the replace branch.
    pub(crate) fn dom_replace_with(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_child_node_handle(this)?;
        let Some(parent) = self.dom_host_call(|host| host.parent(handle))? else {
            return Ok(Val::undef());
        };
        let excluded = self.dom_argument_node_handles(args)?;
        let viable = self.dom_viable_next_sibling(handle, &excluded)?;
        let document = self.dom_document_of(parent)?;
        let node = self.dom_convert_nodes(args, document)?;
        let inserted_roots = self.dom_mutation_inserted_roots(node)?;
        let mut roots = Vec::with_capacity(inserted_roots.len() + 1);
        if self.dom_host_call(|host| host.parent(handle))? == Some(parent) {
            self.dom_pre_remove_node(handle)?;
            self.dom_host_call(|host| host.replace_child(parent, node, handle))?;
            // The removal runs before the replacement is inserted; queue the
            // disconnected reaction root first to preserve CEReactions order.
            roots.push(handle);
        } else {
            self.dom_host_call(|host| host.insert_before(parent, node, viable))?;
        }
        roots.extend(inserted_roots);
        self.ce_after_tree_mutation(Val::undef(), &roots)
    }

    /// `HTMLDialogElement.open` getter (WHATWG HTML §4.11): whether the
    /// null-namespace `open` content attribute is present. A namespaced
    /// `open` never opens the dialog.
    pub(crate) fn dom_dialog_open(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let open = self.dom_host_call(|host| host.has_attribute_ns(element, None, "open"))?;
        Ok(Val::bool(open))
    }

    /// `HTMLDialogElement.open` setter: boolean reflection of the `open`
    /// content attribute.
    pub(crate) fn dom_set_dialog_open(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let open = self.to_boolean(value)?;
        if open {
            self.dom_host_call(|host| host.set_attribute_ns(element, None, "open", ""))?;
        } else {
            self.dom_host_call(|host| host.remove_attribute_ns(element, None, "open"))?;
        }
        Ok(Val::undef())
    }

    /// `HTMLIFrameElement.src` getter (WHATWG HTML §4.8): the null-namespace
    /// `src` content attribute, or the empty string when absent.
    pub(crate) fn dom_iframe_src(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let src = self
            .dom_host_call(|host| host.get_attribute_ns(element, None, "src"))?
            .unwrap_or_default();
        self.new_string(&src)
    }

    /// `HTMLIFrameElement.src` setter: reflects the `src` content attribute.
    pub(crate) fn dom_set_iframe_src(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let src = self.to_string(value)?;
        self.dom_host_call(|host| host.set_attribute_ns(element, None, "src", &src))?;
        Ok(Val::undef())
    }

    /// Document base URL for `document` (WHATWG HTML §2.5.1.2).
    pub(crate) fn dom_document_base_url(
        &mut self,
        document: u64,
        ignore_base_elements: bool,
    ) -> Result<ae_url::Url, Fail<'gc>> {
        let fallback = self.nav_current_url()?;
        if ignore_base_elements {
            return Ok(fallback);
        }
        if let Some(cached) = self.dom_host_call_raw(|host| host.document_base_href(document))? {
            if let Some(raw) = cached
                && let Ok(resolved) = ae_url::Url::parse_with_base(&raw, Some(&fallback))
            {
                return Ok(resolved);
            }
            return Ok(fallback);
        }
        for base_el in self.dom_host_call(|host| host.get_elements_by_tag_name(document, "base"))? {
            if self
                .dom_host_call(|host| host.namespace_uri(base_el))?
                .as_deref()
                != Some(HTML_NAMESPACE_URI)
            {
                continue;
            }
            if let Some(raw) =
                self.dom_host_call(|host| host.get_attribute_ns(base_el, None, "href"))?
            {
                if let Ok(resolved) = ae_url::Url::parse_with_base(&raw, Some(&fallback)) {
                    return Ok(resolved);
                }
                return Ok(fallback);
            }
        }
        Ok(fallback)
    }

    /// `HTMLAnchorElement.href` / `HTMLAreaElement.href` / `HTMLLinkElement.href` /
    /// `HTMLBaseElement.href` getter (WHATWG HTML §4.6.3, §4.2.4, §4.2.3).
    pub(crate) fn dom_hyperlink_href(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let local = self.dom_host_call(|host| host.local_name(element))?;
        let ns = self.dom_host_call(|host| host.namespace_uri(element))?;
        if ns.as_deref() != Some(HTML_NAMESPACE_URI)
            || !matches!(local.as_str(), "a" | "area" | "link" | "base")
        {
            return Err(self.type_error("Illegal invocation"));
        }
        let is_base = local == "base";
        let raw = self.dom_host_call(|host| host.get_attribute_ns(element, None, "href"))?;
        let Some(raw) = raw else {
            if is_base {
                let document = self.dom_document_of(element)?;
                let base_url = self.dom_document_base_url(document, true)?;
                return self.new_string(&base_url.href());
            }
            return self.new_string("");
        };
        let document = self.dom_document_of(element)?;
        let base_url = self.dom_document_base_url(document, is_base)?;
        match ae_url::Url::parse_with_base(&raw, Some(&base_url)) {
            Ok(url) => self.new_string(&url.href()),
            Err(_) => self.new_string(&raw),
        }
    }

    /// `href` setter for `a` / `area` / `link` / `base`.
    pub(crate) fn dom_set_hyperlink_href(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let local = self.dom_host_call(|host| host.local_name(element))?;
        let ns = self.dom_host_call(|host| host.namespace_uri(element))?;
        if ns.as_deref() != Some(HTML_NAMESPACE_URI)
            || !matches!(local.as_str(), "a" | "area" | "link" | "base")
        {
            return Err(self.type_error("Illegal invocation"));
        }
        let href = self.to_string(value)?;
        self.dom_host_call(|host| host.set_attribute_ns(element, None, "href", &href))?;
        Ok(Val::undef())
    }

    fn dom_hyperlink_utils_url(
        &mut self,
        this: Val<'gc>,
    ) -> Result<(u64, Option<ae_url::Url>), Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let local = self.dom_host_call(|host| host.local_name(element))?;
        let ns = self.dom_host_call(|host| host.namespace_uri(element))?;
        if ns.as_deref() != Some(HTML_NAMESPACE_URI) || !matches!(local.as_str(), "a" | "area") {
            return Err(self.type_error("Illegal invocation"));
        }
        let Some(raw) = self.dom_host_call(|host| host.get_attribute_ns(element, None, "href"))?
        else {
            return Ok((element, None));
        };
        let document = self.dom_document_of(element)?;
        let base_url = self.dom_document_base_url(document, false)?;
        let parsed = ae_url::Url::parse_with_base(&raw, Some(&base_url)).ok();
        Ok((element, parsed))
    }

    /// `HTMLHyperlinkElementUtils` component getters (WHATWG HTML §4.6.4).
    pub(crate) fn dom_hyperlink_part(
        &mut self,
        this: Val<'gc>,
        part: super::web_url::UrlPart,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (_, parsed) = self.dom_hyperlink_utils_url(this)?;
        let Some(url) = parsed else {
            return self.new_string(if part == super::web_url::UrlPart::Protocol {
                ":"
            } else {
                ""
            });
        };
        let text = Self::url_part_string(&url, part)?;
        self.new_string(&text)
    }

    /// `HTMLHyperlinkElementUtils` component setters (WHATWG HTML §4.6.4).
    pub(crate) fn dom_set_hyperlink_part(
        &mut self,
        this: Val<'gc>,
        part: super::web_url::UrlPart,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (element, parsed) = self.dom_hyperlink_utils_url(this)?;
        let text = self.to_string(value)?;
        let Some(mut url) = parsed else {
            return Ok(Val::undef());
        };
        Self::apply_url_part_mutation(&mut url, part, &text)?;
        let href = url.href();
        self.dom_host_call(|host| host.set_attribute_ns(element, None, "href", &href))?;
        Ok(Val::undef())
    }

    /// String reflection of one null-namespace content attribute, with the
    /// empty string when absent (WHATWG HTML §2.6.4, `[CEReactions]`
    /// reflection).
    pub(crate) fn dom_string_attribute(
        &mut self,
        this: Val<'gc>,
        name: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let value = self
            .dom_host_call(|host| host.get_attribute_ns(element, None, name))?
            .unwrap_or_default();
        self.new_string(&value)
    }

    /// Sets one null-namespace content attribute from a string value.
    pub(crate) fn dom_set_string_attribute(
        &mut self,
        this: Val<'gc>,
        name: &str,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let text = self.to_string(value)?;
        self.dom_host_call(|host| host.set_attribute_ns(element, None, name, &text))?;
        Ok(Val::undef())
    }

    /// Unsigned-long reflection of a dimension attribute: the parsed
    /// non-negative integer, or 0 when absent or invalid (WHATWG HTML §2.6.4).
    pub(crate) fn dom_unsigned_attribute(
        &mut self,
        this: Val<'gc>,
        name: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let raw = self
            .dom_host_call(|host| host.get_attribute_ns(element, None, name))?
            .unwrap_or_default();
        let value = raw.trim().parse::<u32>().ok().map_or(0.0, f64::from);
        Ok(Val::number(value))
    }

    /// Stores an unsigned-long value as its decimal attribute string.
    pub(crate) fn dom_set_unsigned_attribute(
        &mut self,
        this: Val<'gc>,
        name: &str,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let number = self.to_number(value)?;
        // Web IDL `unsigned long` conversion: truncate, then reduce modulo
        // 2^32 (a negative value wraps, it does not clamp).
        let clamped = if number.is_finite() {
            let modulus = 4_294_967_296.0_f64;
            let mut reduced = number.trunc() % modulus;
            if reduced < 0.0 {
                reduced += modulus;
            }
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let narrowed = reduced as u32;
            narrowed
        } else {
            0
        };
        self.dom_host_call(|host| {
            host.set_attribute_ns(element, None, name, &clamped.to_string())
        })?;
        Ok(Val::undef())
    }

    /// `HTMLObjectElement.data` getter (WHATWG HTML §4.8.7): reflects the `data` attribute.
    pub(crate) fn dom_object_data(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let data = self
            .dom_host_call(|host| host.get_attribute_ns(element, None, "data"))?
            .unwrap_or_default();
        self.new_string(&data)
    }

    /// `HTMLObjectElement.data` setter (WHATWG HTML §4.8.7): reflects the `data` attribute.
    pub(crate) fn dom_set_object_data(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let data = self.to_string(value)?;
        self.dom_host_call(|host| host.set_attribute_ns(element, None, "data", &data))?;
        Ok(Val::undef())
    }

    /// Brand-checks an `HTMLIFrameElement` or `HTMLObjectElement` receiver.
    fn dom_frame_owner_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let ns = self.dom_host_call(|host| host.namespace_uri(element))?;
        let local = self.dom_host_call(|host| host.local_name(element))?;
        if ns.as_deref() != Some(HTML_NAMESPACE_URI)
            || !matches!(local.as_str(), "iframe" | "object")
        {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(element)
    }

    /// `HTMLIFrameElement.contentDocument` / `HTMLObjectElement.contentDocument`
    /// (WHATWG HTML §4.8.5 and §4.8.7).
    pub(crate) fn dom_content_document(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_frame_owner_handle(this)?;
        match self.dom_host_call(|host| host.content_document(element))? {
            Some(doc_handle) => self.dom_wrap(doc_handle),
            None => Ok(Val::null()),
        }
    }

    /// `HTMLIFrameElement.contentWindow` / `HTMLObjectElement.contentWindow`
    /// (WHATWG HTML §4.8.5 and §4.8.7).
    pub(crate) fn dom_content_window(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_frame_owner_handle(this)?;
        let Some(doc_handle) = self.dom_host_call(|host| host.content_document(element))? else {
            return Ok(Val::null());
        };
        let cache_cell = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        let key = format!("w{doc_handle}");
        let cached = self.get_str(Val::from_cell(cache_cell), &key)?;
        if !self.is_undefined(cached) {
            return Ok(cached);
        }
        let doc_val = self.dom_wrap(doc_handle)?;
        let parent_win = self.window_object()?;
        let win_val = self.new_object()?;
        let Some(win_cell) = win_val.cell else {
            return Err(host("window proxy object missing cell"));
        };
        self.def_val(
            win_cell,
            &PKey::Str("document".into()),
            doc_val,
            false,
            true,
            true,
        )?;
        self.def_val(
            win_cell,
            &PKey::Str("window".into()),
            win_val,
            false,
            true,
            true,
        )?;
        self.def_val(
            win_cell,
            &PKey::Str("self".into()),
            win_val,
            false,
            true,
            true,
        )?;
        self.def_val(
            win_cell,
            &PKey::Str("parent".into()),
            parent_win,
            false,
            true,
            true,
        )?;
        self.def_val(
            win_cell,
            &PKey::Str("top".into()),
            parent_win,
            false,
            true,
            true,
        )?;
        self.def_val(
            cache_cell,
            &PKey::Str(key.into()),
            win_val,
            true,
            false,
            false,
        )?;
        Ok(win_val)
    }

    /// Window-linked event handler content attributes shared by
    /// `HTMLBodyElement`, `HTMLFrameSetElement`, and `Window` (WHATWG HTML
    /// §7.4.1, body/frameset event handler content attributes forward to the
    /// window). Only these six are modelled.
    const BODY_HANDLER_ATTRS: [&'static str; 6] = [
        "onblur", "onerror", "onfocus", "onload", "onscroll", "onresize",
    ];

    /// The hidden window slot holding one handler function, if any.
    fn dom_handler_slot(index: usize) -> String {
        format!("\0handler:{index}")
    }

    /// Brand-checks an event-handler receiver: the realm global or an element
    /// wrapper (the accessors live on body/frameset prototypes and the
    /// window itself).
    fn dom_handler_receiver(&mut self, this: Val<'gc>) -> Result<(), Fail<'gc>> {
        let window = self.window_object()?;
        if self.is_nullish(this) || self.same_value(this, window)? {
            return Ok(());
        }
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? == KIND_DOM_NODE {
            return Ok(());
        }
        Err(self.type_error("Illegal invocation"))
    }

    /// Reads the window's handler slot: the stored function, else `null`.
    fn dom_handler_get_at(&mut self, index: usize) -> Result<Val<'gc>, Fail<'gc>> {
        let window = self.window_object()?;
        let value = self.get_str(window, &Self::dom_handler_slot(index))?;
        if self.is_undefined(value) || self.is_null(value) {
            return Ok(Val::null());
        }
        Ok(value)
    }

    /// Stores `value` (or clears) in the window's handler slot and syncs the
    /// window's active IDL listener record so `window.dispatchEvent(...)`
    /// invokes `window.onload` / `window.onresize` / etc. in registration order.
    fn dom_handler_store_at(&mut self, value: Val<'gc>, index: usize) -> Result<(), Fail<'gc>> {
        let window = self.window_object()?;
        let cell = window.cell.ok_or_else(|| host("window lost its global"))?;
        self.def_val(
            cell,
            &PKey::Str(Self::dom_handler_slot(index).into()),
            value,
            true,
            false,
            true,
        )?;
        let type_name = &Self::BODY_HANDLER_ATTRS[index][2..];
        if self.is_callable(value)? {
            self.dom_activate_or_update_idl_handler(
                super::window_event::WINDOW_TARGET_KEY,
                type_name,
                value,
            )?;
        } else {
            self.dom_deactivate_idl_handler(super::window_event::WINDOW_TARGET_KEY, type_name)?;
        }
        Ok(())
    }

    /// Compiles an event-handler body to `function(event){ body }` in global
    /// scope, or `None` when it does not parse (a body that never compiles
    /// leaves the handler `null`).
    ///
    /// Spec: WHATWG HTML §8.1.8.1. [`super::dom_event`] uses this for an
    /// element's `on<type>` content attribute; [`Self::dom_forward_body_handler`]
    /// uses it for the window-linked `body`/`frameset` attributes. The body goes
    /// through the `Function`-constructor machinery, whose Dynamic Function
    /// compilation closes over the realm global and needs no calling frame — a
    /// host-fired dispatch compiles a handler before any frame exists, where
    /// `eval` would have nothing to evaluate against.
    pub(crate) fn dom_compile_handler(
        &mut self,
        body: &str,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        let parameter = self.new_string("event")?;
        let source = self.new_string(body)?;
        match self.create_dynamic_function(
            &[parameter, source],
            false,
            false,
            Val::undef(),
            Val::undef(),
            false,
        ) {
            Ok(function) => Ok(Some(function)),
            // A parse or compile failure is not an event: the spec reports it
            // to the global error handler and leaves the handler null.
            Err(Fail::Throw(_)) => Ok(None),
            Err(fail) => Err(fail),
        }
    }

    /// `on*` getter for body/frameset/window (index into
    /// [`Self::BODY_HANDLER_ATTRS`]).
    pub(crate) fn dom_event_handler_get(
        &mut self,
        this: Val<'gc>,
        index: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_handler_receiver(this)?;
        self.dom_handler_get_at(index)
    }

    /// `on*` setter: a callable is stored on the window slot (shared by the
    /// element and window views); anything else, including strings, clears
    /// the slot without compiling.
    pub(crate) fn dom_event_handler_set(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
        index: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_handler_receiver(this)?;
        if self.is_callable(value)? {
            self.dom_handler_store_at(value, index)?;
        } else {
            self.dom_handler_store_at(Val::null(), index)?;
        }
        Ok(Val::undef())
    }

    /// Routes a `body`/`frameset` event-handler content-attribute write to the
    /// window slot: compiling on set, clearing on remove. Only the six
    /// modelled attributes in the HTML namespace forward; namespaced
    /// lookalikes never do. Called from the `setAttribute`/`removeAttribute`
    /// natives after the host write succeeds.
    fn dom_forward_body_handler(
        &mut self,
        element: u64,
        name: &str,
        value: Option<&str>,
    ) -> Result<(), Fail<'gc>> {
        let Some(index) = Self::BODY_HANDLER_ATTRS
            .iter()
            .position(|attr| *attr == name)
        else {
            return Ok(());
        };
        let local = self.dom_host_call(|host| host.local_name(element))?;
        if local != "body" && local != "frameset" {
            return Ok(());
        }
        let namespace = self.dom_host_call(|host| host.namespace_uri(element))?;
        if namespace.as_deref() != Some(HTML_NAMESPACE_URI) {
            return Ok(());
        }
        match value {
            Some(body) => match self.dom_compile_handler(body)? {
                Some(function) => self.dom_handler_store_at(function, index),
                None => self.dom_handler_store_at(Val::null(), index),
            },
            None => self.dom_handler_store_at(Val::null(), index),
        }
    }

    /// `Element.classList`, and the associated `DOMTokenList` identity.
    ///
    /// Spec: WHATWG DOM §4.6 and §7.1. `classList` is `[SameObject]`, so the
    /// wrapper is cached by element handle in a hidden root exactly like node
    /// wrappers. The token set is not stored: every member reads the `class`
    /// attribute, so the object reflects tree mutations made through any path.
    pub(crate) fn dom_class_list(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        self.dom_token_list_for(element, 0)
    }

    /// A `[SameObject]` `DOMTokenList` for `element` over the content
    /// attribute selected by `attr_index` (see [`Self::TOKEN_LIST_ATTRS`]).
    ///
    /// Spec: WHATWG DOM §7.1. The wrapper holds only the element handle and
    /// the discriminant; every read is live, so the object reflects tree
    /// mutations made through any path.
    fn dom_token_list_for(
        &mut self,
        element: u64,
        attr_index: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let attr = Self::TOKEN_LIST_ATTRS
            .get(attr_index)
            .copied()
            .ok_or_else(|| host("unknown DOMTokenList attribute"))?;
        let _ = attr;
        let cache = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_TOKEN_LIST_CACHE_ROOT)
            .map_err(fail_gc)?;
        let key = format!("t{element}:{attr_index}");
        let cached = self.get_str(Val::from_cell(cache), &key)?;
        if !self.is_undefined(cached) {
            return Ok(cached);
        }
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_TOKEN_LIST_PROTO_ROOT)
            .map_err(fail_gc)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_TOKEN_LIST);
            cell.proto = token.field(proto);
            cell.text = element.to_string();
            cell.primitive_id = attr_index as u32;
            cell
        })?;
        let value = Val::from_cell(cell);
        self.def_val(cache, &PKey::Str(key.into()), value, true, false, false)?;
        Ok(value)
    }

    /// The `(localName, namespace)` support rule for the `relList`/`sizes`/
    /// `sandbox`/`htmlFor` reflections (WHATWG HTML §4.6): `relList` serves
    /// `a`/`area`/`link` in the HTML namespace plus `a` in the SVG and MathML
    /// namespaces; `htmlFor` serves `output`, `sandbox` serves `iframe`, and
    /// `sizes` serves `link`, all in the HTML namespace only.
    fn dom_token_list_supported(
        &mut self,
        element: u64,
        attr_index: usize,
    ) -> Result<bool, Fail<'gc>> {
        let local_name = self.dom_host_call(|host| host.local_name(element))?;
        let namespace = self.dom_host_call(|host| host.namespace_uri(element))?;
        let is_html = namespace.as_deref() == Some(HTML_NAMESPACE_URI);
        Ok(match attr_index {
            1 => {
                (local_name == "a"
                    && matches!(
                        namespace.as_deref(),
                        Some(SVG_NAMESPACE_URI | MATHML_NAMESPACE_URI)
                    ))
                    || (is_html && matches!(local_name.as_str(), "a" | "area" | "form" | "link"))
            }
            2 => is_html && local_name == "link",
            3 => is_html && local_name == "iframe",
            4 => is_html && local_name == "output",
            6 => is_html && matches!(local_name.as_str(), "link" | "script" | "style"),
            _ => true,
        })
    }

    /// `Element.relList` (WHATWG HTML §4.6): the `rel` tokens, or `undefined`
    /// outside the supported (namespace, local name) pairs.
    pub(crate) fn dom_rel_list(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        if !self.dom_token_list_supported(element, 1)? {
            return Ok(Val::undef());
        }
        self.dom_token_list_for(element, 1)
    }

    /// `Element.sizes` (WHATWG HTML §4.6): the `sizes` tokens of an HTML
    /// `link`, else `undefined`.
    pub(crate) fn dom_sizes(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        if !self.dom_token_list_supported(element, 2)? {
            return Ok(Val::undef());
        }
        self.dom_token_list_for(element, 2)
    }

    /// `Element.sandbox` (WHATWG HTML §4.6): the `sandbox` tokens of an HTML
    /// `iframe`, else `undefined`.
    pub(crate) fn dom_sandbox(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        if !self.dom_token_list_supported(element, 3)? {
            return Ok(Val::undef());
        }
        self.dom_token_list_for(element, 3)
    }

    /// `Element.htmlFor` (WHATWG HTML §4.6): the `for` tokens of an HTML
    /// `output`, else `undefined`.
    pub(crate) fn dom_html_for(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        if !self.dom_token_list_supported(element, 4)? {
            return Ok(Val::undef());
        }
        self.dom_token_list_for(element, 4)
    }

    /// `blocking` DOMTokenList reflection (WHATWG HTML §4.6): the `blocking`
    /// tokens of an HTML `link`, `script`, or `style` element.
    pub(crate) fn dom_blocking(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        if !self.dom_token_list_supported(element, 6)? {
            return Ok(Val::undef());
        }
        self.dom_token_list_for(element, 6)
    }

    /// `Element.part` (CSS Shadow Parts §5.1): the live token list over the
    /// `part` content attribute.
    pub(crate) fn dom_part(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        self.dom_token_list_for(element, 5)
    }

    /// `Element.part` assignment: `[PutForwards=value]`, so the assigned string
    /// replaces the `part` content attribute through `part.value`.
    pub(crate) fn dom_set_part(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let text = self.to_string(value)?;
        self.dom_host_call(|host| host.set_attribute(element, "part", &text))?;
        Ok(Val::undef())
    }

    /// `Element.classList` assignment: `[PutForwards=value]`, so assigning the
    /// string `"a b"` behaves as `element.classList.value = "a b"`.
    pub(crate) fn dom_set_class_list(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let text = self.to_string(value)?;
        self.dom_host_call(|host| host.set_class_name(element, &text))?;
        Ok(Val::undef())
    }

    /// The associated element handle of a `DOMTokenList` receiver, with the Web
    /// IDL brand check.
    fn dom_token_list_element(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_TOKEN_LIST {
            return Err(self.type_error("Illegal invocation"));
        }
        self.dom_cell_handle(cell)
    }

    /// The live token set: the associated content attribute split on ASCII
    /// whitespace, in order and without duplicates (WHATWG DOM §7.1, "ordered
    /// set parser"). `classList` reads `class`; `relList`, `sizes`,
    /// `sandbox`, and `htmlFor` read their own attribute.
    pub(crate) fn dom_live_token_set(
        &mut self,
        element: u64,
        attr: &str,
    ) -> Result<Vec<String>, Fail<'gc>> {
        let value = self
            .dom_host_call(|host| host.get_attribute(element, attr))?
            .unwrap_or_default();
        Ok(ascii_whitespace_tokens(&value))
    }

    /// The token list update steps (WHATWG DOM §7.1): serialize the ordered set
    /// back to the associated content attribute, or leave an already-absent
    /// attribute alone when the set is empty.
    fn dom_update_token_set(
        &mut self,
        element: u64,
        attr: &str,
        tokens: &[String],
    ) -> Result<(), Fail<'gc>> {
        let present = self
            .dom_host_call(|host| host.get_attribute(element, attr))?
            .is_some();
        if tokens.is_empty() && !present {
            return Ok(());
        }
        let value = tokens.join(" ");
        self.dom_host_call(|host| host.set_attribute(element, attr, &value))?;
        Ok(())
    }

    /// Token-list content attributes by wrapper discriminant: `class` plus the
    /// `relList`/`sizes`/`sandbox`/`htmlFor` attributes (WHATWG DOM §7.1,
    /// WHATWG HTML §4.6). `htmlFor` reflects the `for` content attribute.
    const TOKEN_LIST_ATTRS: [&'static str; 7] = [
        "class", "rel", "sizes", "sandbox", "for", "part", "blocking",
    ];

    /// The content attribute of a `DOMTokenList` receiver.
    fn dom_token_list_attr(&mut self, this: Val<'gc>) -> Result<&'static str, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        self.dom_token_list_attr_cell(cell)
    }

    /// The content attribute of a `DOMTokenList` cell.
    pub(crate) fn dom_token_list_attr_cell(
        &mut self,
        cell: Gc<'gc, JsCell>,
    ) -> Result<&'static str, Fail<'gc>> {
        if self.kind(cell)? != KIND_DOM_TOKEN_LIST {
            return Err(self.type_error("Illegal invocation"));
        }
        let index = self.scope.get(cell).map_err(fail_gc)?.primitive_id as usize;
        Self::TOKEN_LIST_ATTRS
            .get(index)
            .copied()
            .ok_or_else(|| host("DOMTokenList holds a corrupt attribute"))
    }

    /// Validates one `DOMTokenList` token argument.
    ///
    /// Spec: WHATWG DOM §7.1: the empty string is a `SyntaxError`, and ASCII
    /// whitespace inside a token is an `InvalidCharacterError`.
    fn dom_validate_token(&mut self, value: Val<'gc>) -> Result<String, Fail<'gc>> {
        let token = self.to_string(value)?;
        if token.is_empty() {
            return Err(self.dom_exception("SyntaxError", "The token provided must not be empty"));
        }
        if contains_ascii_whitespace(&token) {
            return Err(self.dom_exception(
                "InvalidCharacterError",
                "The token provided contains ASCII whitespace, which is not valid in tokens",
            ));
        }
        Ok(token)
    }

    /// `DOMTokenList.length`.
    pub(crate) fn dom_token_list_length(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_token_list_element(this)?;
        let attr = self.dom_token_list_attr(this)?;
        let tokens = self.dom_live_token_set(element, attr)?;
        Ok(Val::number(f64::from(
            u32::try_from(tokens.len()).unwrap_or(u32::MAX),
        )))
    }

    /// `DOMTokenList.value` getter and `toString`: the attribute verbatim, with
    /// an absent attribute answering the empty string.
    pub(crate) fn dom_token_list_value(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_token_list_element(this)?;
        let attr = self.dom_token_list_attr(this)?;
        match self.dom_host_call(|host| host.get_attribute(element, attr))? {
            Some(value) => self.new_string(&value),
            None => self.new_string(""),
        }
    }

    /// `DOMTokenList.value` setter: sets the associated content attribute
    /// verbatim.
    pub(crate) fn dom_set_token_list_value(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_token_list_element(this)?;
        let attr = self.dom_token_list_attr(this)?;
        let text = self.to_string(value)?;
        self.dom_host_call(|host| host.set_attribute(element, attr, &text))?;
        Ok(Val::undef())
    }

    /// The indexed getter of `DOMTokenList` (`getter DOMString? item(unsigned long index)`).
    ///
    /// Spec: WHATWG DOM §7.1 and Web IDL §3.7.6. Only the supported property
    /// indices `0 <= index < length` answer; any other index falls through to the
    /// ordinary lookup, which is `undefined` rather than `null`.
    pub(crate) fn dom_token_list_index(
        &mut self,
        cell: Gc<'gc, JsCell>,
        index: u32,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        let element = self.dom_cell_handle(cell)?;
        let attr = self.dom_token_list_attr_cell(cell)?;
        let tokens = self.dom_live_token_set(element, attr)?;
        match usize::try_from(index).ok().and_then(|i| tokens.get(i)) {
            Some(token) => Ok(Some(self.new_string(token)?)),
            None => Ok(None),
        }
    }

    /// `DOMTokenList.item(index)`.
    pub(crate) fn dom_token_list_item(
        &mut self,
        this: Val<'gc>,
        index: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_token_list_element(this)?;
        let attr = self.dom_token_list_attr(this)?;
        let index = self.dom_unsigned_long(index)?;
        let tokens = self.dom_live_token_set(element, attr)?;
        match usize::try_from(index).ok().and_then(|i| tokens.get(i)) {
            Some(token) => self.new_string(token),
            None => Ok(Val::null()),
        }
    }

    /// `DOMTokenList.contains(token)`: no token validation in the current spec.
    pub(crate) fn dom_token_list_contains(
        &mut self,
        this: Val<'gc>,
        token: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_token_list_element(this)?;
        let attr = self.dom_token_list_attr(this)?;
        let token = self.to_string(token)?;
        let tokens = self.dom_live_token_set(element, attr)?;
        Ok(Val::bool(tokens.contains(&token)))
    }

    /// `DOMTokenList.add(...tokens)`.
    pub(crate) fn dom_token_list_add(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_token_list_element(this)?;
        let attr = self.dom_token_list_attr(this)?;
        let mut incoming = Vec::with_capacity(args.len());
        for value in args {
            incoming.push(self.dom_validate_token(*value)?);
        }
        let mut tokens = self.dom_live_token_set(element, attr)?;
        for token in incoming {
            if !tokens.contains(&token) {
                tokens.push(token);
            }
        }
        self.dom_update_token_set(element, attr, &tokens)?;
        Ok(Val::undef())
    }

    /// `DOMTokenList.remove(...tokens)`.
    pub(crate) fn dom_token_list_remove(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_token_list_element(this)?;
        let attr = self.dom_token_list_attr(this)?;
        let mut remove = Vec::with_capacity(args.len());
        for value in args {
            remove.push(self.dom_validate_token(*value)?);
        }
        let mut tokens = self.dom_live_token_set(element, attr)?;
        tokens.retain(|token| !remove.iter().any(|removed| removed == token));
        self.dom_update_token_set(element, attr, &tokens)?;
        Ok(Val::undef())
    }

    /// `DOMTokenList.toggle(token, force)`.
    ///
    /// Spec: WHATWG DOM §7.1. `force` is `boolean?`: an omitted or `undefined`
    /// force toggles, `null` behaves as `false`, and a present token with `force
    /// true` returns `true` without running the update steps.
    pub(crate) fn dom_token_list_toggle(
        &mut self,
        this: Val<'gc>,
        token: Val<'gc>,
        force: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_token_list_element(this)?;
        let attr = self.dom_token_list_attr(this)?;
        let token = self.dom_validate_token(token)?;
        let force = if self.is_undefined(force) {
            None
        } else if self.is_null(force) {
            Some(false)
        } else {
            Some(self.to_boolean(force)?)
        };
        let mut tokens = self.dom_live_token_set(element, attr)?;
        let position = tokens.iter().position(|existing| *existing == token);
        match (position, force) {
            (Some(index), None | Some(false)) => {
                tokens.remove(index);
                self.dom_update_token_set(element, attr, &tokens)?;
                Ok(Val::bool(false))
            }
            (Some(_), Some(true)) => Ok(Val::bool(true)),
            (None, None | Some(true)) => {
                tokens.push(token);
                self.dom_update_token_set(element, attr, &tokens)?;
                Ok(Val::bool(true))
            }
            (None, Some(false)) => Ok(Val::bool(false)),
        }
    }

    /// `DOMTokenList.replace(token, newToken)`.
    ///
    /// Spec: WHATWG DOM §7.1. Both tokens are validated before either whitespace
    /// check so `replace(" ", "")` is a `SyntaxError`, matching the required
    /// "either is the empty string" ordering.
    pub(crate) fn dom_token_list_replace(
        &mut self,
        this: Val<'gc>,
        token: Val<'gc>,
        new_token: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_token_list_element(this)?;
        let attr = self.dom_token_list_attr(this)?;
        let token = self.to_string(token)?;
        let new_token = self.to_string(new_token)?;
        if token.is_empty() || new_token.is_empty() {
            return Err(self.dom_exception("SyntaxError", "The token provided must not be empty"));
        }
        if contains_ascii_whitespace(&token) || contains_ascii_whitespace(&new_token) {
            return Err(self.dom_exception(
                "InvalidCharacterError",
                "The token provided contains ASCII whitespace, which is not valid in tokens",
            ));
        }
        let mut tokens = self.dom_live_token_set(element, attr)?;
        // WHATWG DOM §7.1 step 3: a token that is not in the token set is a
        // no-op, even when the replacement is present.
        if !tokens.contains(&token) {
            return Ok(Val::bool(false));
        }
        // WHATWG DOM §7.1 "replace within" (WHATWG Infra §5.2): the replacement
        // takes the position of the first instance of *either* token, and every
        // other instance of either token is dropped. So replacing `c` with `a`
        // in "a b c" leaves "a b", not "a b a".
        let Some(position) = tokens
            .iter()
            .position(|existing| *existing == token || *existing == new_token)
        else {
            return Ok(Val::bool(false));
        };
        let before = tokens[..position]
            .iter()
            .filter(|existing| **existing != token && **existing != new_token)
            .count();
        tokens.retain(|existing| *existing != token && *existing != new_token);
        tokens.insert(before, new_token);
        self.dom_update_token_set(element, attr, &tokens)?;
        Ok(Val::bool(true))
    }

    /// `DOMTokenList.supports(token)` (WHATWG DOM §7.1; supported tokens per
    /// WHATWG HTML §4.6.6 and §4.8.5).
    pub(crate) fn dom_token_list_supports(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_token_list_element(this)?;
        let attr = self.dom_token_list_attr(this)?;
        let Some(&raw_token) = args.first() else {
            return Err(self.type_error("DOMTokenList.supports requires 1 argument"));
        };
        let ns = self.dom_host_call(|host| host.namespace_uri(element))?;
        let local = self.dom_host_call(|host| host.local_name(element))?;
        let supported: Option<&[&str]> = if ns.as_deref() == Some(HTML_NAMESPACE_URI) {
            match (local.as_str(), attr) {
                ("link", "rel") => Some(&[
                    "alternate",
                    "canonical",
                    "compression-dictionary",
                    "dns-prefetch",
                    "expect",
                    "icon",
                    "manifest",
                    "modulepreload",
                    "next",
                    "pingback",
                    "preconnect",
                    "prefetch",
                    "preload",
                    "prev",
                    "search",
                    "stylesheet",
                ]),
                ("a" | "area", "rel") => Some(&[
                    "alternate",
                    "author",
                    "bookmark",
                    "external",
                    "help",
                    "license",
                    "next",
                    "nofollow",
                    "noopener",
                    "noreferrer",
                    "opener",
                    "prev",
                    "privacy-policy",
                    "search",
                    "tag",
                    "terms-of-service",
                ]),
                ("form", "rel") => Some(&[
                    "external",
                    "help",
                    "license",
                    "next",
                    "nofollow",
                    "noopener",
                    "noreferrer",
                    "opener",
                    "prev",
                    "search",
                ]),
                ("link" | "script" | "style", "blocking") => Some(&["render"]),
                ("iframe", "sandbox") => Some(&[
                    "allow-downloads",
                    "allow-forms",
                    "allow-modals",
                    "allow-orientation-lock",
                    "allow-pointer-lock",
                    "allow-popups",
                    "allow-popups-to-escape-sandbox",
                    "allow-presentation",
                    "allow-same-origin",
                    "allow-scripts",
                    "allow-top-navigation",
                    "allow-top-navigation-by-user-activation",
                    "allow-top-navigation-to-custom-protocols",
                ]),
                _ => None,
            }
        } else {
            None
        };
        let Some(tokens) = supported else {
            return Err(self.type_error(&format!(
                "DOMTokenList has no supported tokens for attribute '{attr}'"
            )));
        };
        let token = self.to_string(raw_token)?.to_ascii_lowercase();
        Ok(Val::bool(tokens.contains(&token.as_str())))
    }

    /// `DOMTokenList.forEach(callback, thisArg)` (WHATWG Web IDL §3.7.4).
    pub(crate) fn dom_token_list_for_each(
        &mut self,
        this: Val<'gc>,
        callback: Val<'gc>,
        this_arg: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_token_list_element(this)?;
        let attr = self.dom_token_list_attr(this)?;
        if !self.is_callable(callback)? {
            return Err(self.type_error("DOMTokenList.forEach callback is not callable"));
        }
        let tokens = self.dom_live_token_set(element, attr)?;
        self.with_native_roots(|vm| {
            let this_root = vm.root_native(this);
            let callback_root = vm.root_native(callback);
            let this_arg_root = vm.root_native(this_arg);
            for (index, token) in tokens.iter().enumerate() {
                let value = vm.new_string(token)?;
                let index = Val::number(f64::from(u32::try_from(index).unwrap_or(u32::MAX)));
                vm.call_value(
                    callback_root.get(vm),
                    this_arg_root.get(vm),
                    &[value, index, this_root.get(vm)],
                    CallMode::Call,
                )?;
            }
            Ok(Val::undef())
        })
    }

    /// `DOMTokenList.prototype.values`/`keys`/`entries`/`@@iterator`.
    ///
    /// The interface is iterable, so the snapshot is an ordinary array and the
    /// result is that array's own iterator method (WHATWG DOM §7.1, Web IDL
    /// §3.7.5).
    pub(crate) fn dom_token_list_iterator(
        &mut self,
        this: Val<'gc>,
        method: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_token_list_element(this)?;
        let attr = self.dom_token_list_attr(this)?;
        let tokens = self.dom_live_token_set(element, attr)?;
        let snapshot = self.new_array()?;
        for (index, token) in tokens.iter().enumerate() {
            let value = self.new_string(token)?;
            self.set_str(snapshot, &index.to_string(), value, false)?;
        }
        let next = self.get_str(snapshot, method)?;
        self.call_value(next, snapshot, &[], CallMode::Call)
    }

    /// `Document.implementation`, `[SameObject]` (WHATWG DOM §4.7).
    ///
    /// Every `Document` has its own implementation object; the realm document's
    /// install-time instance is cached under the document handle, and a document
    /// that `DOMParser`/`createHTMLDocument` adds gets one on first access. Its
    /// cell carries the document handle so `createDocumentType` can create the
    /// doctype in the same document.
    pub(crate) fn dom_implementation(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let cache_cell = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        let key = format!("i{document}");
        let cached = self.get_str(Val::from_cell(cache_cell), &key)?;
        if !self.is_undefined(cached) {
            return Ok(cached);
        }
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_IMPLEMENTATION_PROTO_ROOT)
            .map_err(fail_gc)?;
        let cell = self.alloc_with(|token| {
            let mut implementation = JsCell::blank(KIND_DOM_IMPLEMENTATION);
            implementation.proto = token.field(proto);
            implementation.text = document.to_string();
            implementation
        })?;
        let value = Val::from_cell(cell);
        self.def_val(
            cache_cell,
            &PKey::Str(key.into()),
            value,
            true,
            false,
            false,
        )?;
        Ok(value)
    }

    /// The `DOMImplementation` brand check and its document handle.
    ///
    /// Spec: WHATWG DOM §4.7. The cell's text is the owning `Document`'s node
    /// handle, so a doctype created through this interface lands in that document.
    fn dom_implementation_cell(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_IMPLEMENTATION {
            return Err(self.type_error("Illegal invocation"));
        }
        let text = self.scope.get(cell).map_err(fail_gc)?.text.clone();
        text.parse::<u64>()
            .map_err(|_| host("DOMImplementation holds a corrupt document handle"))
    }

    /// `DOMImplementation.hasFeature(feature, version)`.
    ///
    /// Spec: WHATWG DOM §4.7 returns `true` unconditionally: the legacy
    /// `hasFeature` result is always true, and both arguments are ignored.
    pub(crate) fn dom_has_feature(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_implementation_cell(this)?;
        Ok(Val::bool(true))
    }

    /// `DOMImplementation.createDocumentType(name, publicId, systemId)`.
    pub(crate) fn dom_implementation_create_document_type(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
        public_id: Val<'gc>,
        system_id: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_implementation_cell(this)?;
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let name = self.to_string(name)?;
        let public_id = self.dom_optional_string(public_id)?;
        let system_id = self.dom_optional_string(system_id)?;
        let handle = self.dom_host_call(|host| {
            host.create_document_type_in(document, &name, &public_id, &system_id)
        })?;
        self.dom_wrap(handle)
    }

    /// `DOMImplementation.createDocument(namespace, qualifiedName, doctype)`.
    ///
    /// Spec: WHATWG DOM §4.5.1. `namespace` is nullable (`null`/`undefined`
    /// mean the null namespace); `qualifiedName` is
    /// `LegacyNullToEmptyString`; `doctype` is nullable and, when given, must
    /// be a branded wrapper whose data the host recreates in the new
    /// document. The result wraps with the `XMLDocument` prototype. Web IDL
    /// still checks required arguments first, so fewer than two arguments is
    /// a `TypeError`, not a host error.
    pub(crate) fn dom_implementation_multi_document(
        &mut self,
        this: Val<'gc>,
        namespace: Val<'gc>,
        qualified_name: Val<'gc>,
        doctype: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_implementation_cell(this)?;
        if arg_count < 2 {
            return Err(self.type_error(&format!(
                "2 arguments required, but only {arg_count} present"
            )));
        }
        let namespace = if self.is_null(namespace) || self.is_undefined(namespace) {
            None
        } else {
            Some(self.to_string(namespace)?)
        };
        let qualified_name = if self.is_null(qualified_name) || self.is_undefined(qualified_name) {
            String::new()
        } else {
            self.to_string(qualified_name)?
        };
        let doctype = if self.is_null(doctype) || self.is_undefined(doctype) {
            None
        } else {
            Some(self.dom_node_argument(doctype)?)
        };
        let handle = self.dom_host_call(|host| {
            host.create_document(namespace.as_deref(), &qualified_name, doctype)
        })?;
        self.dom_wrap_xml_document(handle)
    }

    /// Wraps `handle` with the `XMLDocument` prototype (WHATWG DOM §4.5,
    /// `createDocument` results).
    ///
    /// The wrapper shares the node cache with [`Self::dom_wrap`]: the first
    /// wrap of a handle wins, so `document === node.ownerDocument` keeps
    /// holding inside documents created by `createDocument`.
    pub(crate) fn dom_wrap_xml_document(&mut self, handle: u64) -> Result<Val<'gc>, Fail<'gc>> {
        let cache_cell = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        let key = format!("n{handle}");
        let cached = self.get_str(Val::from_cell(cache_cell), &key)?;
        if !self.is_undefined(cached) {
            return Ok(cached);
        }
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_XML_DOCUMENT_PROTO_ROOT)
            .map_err(fail_gc)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_NODE);
            cell.proto = token.field(proto);
            cell.text = handle.to_string();
            cell
        })?;
        let value = Val::from_cell(cell);
        self.def_val(
            cache_cell,
            &PKey::Str(key.into()),
            value,
            true,
            false,
            false,
        )?;
        Ok(value)
    }

    /// `DOMImplementation.createHTMLDocument(title)`.
    ///
    /// Spec: WHATWG DOM §4.7. Returns a new `text/html` document with an
    /// `html`/`head`/`body` skeleton and, when `title` was given (even as the
    /// empty string), a `title` child of `head` carrying it. An omitted or
    /// explicitly `undefined` title adds no element.
    pub(crate) fn dom_implementation_create_html_document(
        &mut self,
        this: Val<'gc>,
        title: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_implementation_cell(this)?;
        let title = if arg_count == 0 || self.is_undefined(title) {
            None
        } else {
            Some(self.to_string(title)?)
        };
        let handle = self.dom_host_call(|host| host.create_html_document(title.as_deref()))?;
        self.dom_wrap(handle)
    }

    /// `new Document()` (WHATWG DOM §4.5).
    ///
    /// Creates an empty XML document with no browsing context: no doctype, no
    /// document element, `contentType` `"application/xml"`, and case-sensitive
    /// `createElement` (the host records it as non-HTML).
    pub(crate) fn dom_document_constructor(
        &mut self,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor Document requires 'new'"));
        }
        let handle = self.dom_host_call(|host| host.create_document(None, "", None))?;
        let document = self.dom_wrap(handle)?;
        crate::native::apply_new_target(self, document, new_target)
    }

    /// `Document.URL` (WHATWG DOM §4.5).
    ///
    /// Returns the active session history URL for the realm's primary document
    /// and `"about:blank"` for browsing-context-less documents.
    pub(crate) fn dom_document_url(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let primary = self.dom_host_call(|host| Ok(host.handle_of_document()))?;
        if document == primary {
            let url = self.nav_current_url()?;
            return self.new_string(&url.href());
        }
        self.new_string("about:blank")
    }

    /// `Document.documentURI` (WHATWG DOM §4.5). Same answer as `URL`.
    pub(crate) fn dom_document_uri(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_document_url(this)
    }

    /// Spec: WHATWG DOM §4.5. Only quirks documents report `BackCompat`.
    pub(crate) fn dom_document_compat_mode(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let quirks = self.dom_host_call(|host| host.document_in_quirks_mode(document))?;
        self.new_string(if quirks { "BackCompat" } else { "CSS1Compat" })
    }

    /// `Document.readyState` (WHATWG HTML §3.1.3, §13.2.7).
    ///
    /// Tracks the primary document's readiness (`"loading"` -> `"interactive"`
    /// -> `"complete"`); secondary documents (`DOMParser`, `createHTMLDocument`)
    /// report `"complete"`.
    pub(crate) fn dom_document_ready_state(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let primary = self.dom_primary_document_handle()?;
        let state = if document == primary {
            self.document_ready_state
        } else {
            "complete"
        };
        self.new_string(state)
    }

    /// `Document.characterSet` (WHATWG DOM §4.5). The tier decodes everything
    /// as UTF-8.
    pub(crate) fn dom_document_character_set(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_document_handle(this)?;
        self.new_string("UTF-8")
    }

    /// `Document.contentType` (WHATWG DOM §4.5). Answered from the host's
    /// per-document metadata: `"text/html"` for the realm document,
    /// `"application/xml"` for `new Document()`, and the namespace mapping
    /// of §4.5.1 for `createDocument` results.
    pub(crate) fn dom_document_content_type(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let content_type = self.dom_host_call(|host| host.document_content_type(document))?;
        self.new_string(&content_type)
    }

    /// `Document.referrer` (WHATWG HTML §3.1.3).
    pub(crate) fn dom_document_referrer(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_document_handle(this)?;
        self.new_string("")
    }

    /// `get Document.prototype.domain` (WHATWG HTML §7.5.1).
    ///
    /// Returns the serialized host of the active document's origin, or `""` for
    /// opaque origins (such as `about:blank`) and browsing-context-less documents.
    pub(crate) fn dom_document_domain(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let primary = self.dom_host_call(|host| Ok(host.handle_of_document()))?;
        if document != primary {
            return self.new_string("");
        }
        let url = self.nav_current_url()?;
        self.new_string(&url.hostname())
    }

    /// `set Document.prototype.domain` (WHATWG HTML §7.5.1).
    ///
    /// Under modern default `Origin-Agent-Cluster` semantics, assigning
    /// `document.domain` converts the value to a string and is a no-op.
    pub(crate) fn dom_document_set_domain(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_document_handle(this)?;
        let _ = self.to_string(value)?;
        Ok(Val::undef())
    }

    /// `Document.defaultView` (WHATWG HTML §7.3.1).
    ///
    /// Returns the active `Window` for the realm's primary document, the cached
    /// nested `contentWindow` for an attached frame document, or `null` when
    /// the document has no browsing context (e.g. `new Document()`,
    /// `DOMParser`, or `createHTMLDocument`).
    pub(crate) fn dom_document_default_view(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let primary = self.dom_host_call(|host| Ok(host.handle_of_document()))?;
        if document == primary {
            return self.window_object();
        }
        let cache_cell = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        let key = format!("w{document}");
        let cached = self.get_str(Val::from_cell(cache_cell), &key)?;
        if !self.is_undefined(cached) {
            return Ok(cached);
        }
        Ok(Val::null())
    }

    /// `get Document.prototype.cookie` (WHATWG HTML §3.1.3).
    pub(crate) fn dom_document_cookie(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let cookie = self.dom_host_call(|host| host.document_cookie(document))?;
        self.new_string(&cookie)
    }

    /// `set Document.prototype.cookie` (WHATWG HTML §3.1.3).
    pub(crate) fn dom_document_set_cookie(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let text = self.to_string(value)?;
        self.dom_host_call(|host| host.document_set_cookie(document, &text))?;
        Ok(Val::undef())
    }

    /// `Element.hasAttributes()` (WHATWG DOM §4.6).
    pub(crate) fn dom_has_attributes(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_attribute_receiver_handle(this)?;
        let names = self.dom_host_call(|host| host.attribute_names(element))?;
        Ok(Val::bool(!names.is_empty()))
    }

    /// The insertion point of an `insertAdjacent*` call.
    ///
    /// Spec: WHATWG DOM §4.6, "insert adjacent", and DOM Parsing
    /// `insertAdjacentHTML`. The position is matched ASCII case-insensitively;
    /// any other string is a `SyntaxError`. `None` means a `beforebegin`/
    /// `afterend` call on a parentless node, whose answer is a no-op.
    fn dom_insert_adjacent_target(
        &mut self,
        element: u64,
        position: &str,
    ) -> Result<Option<(u64, Option<u64>)>, Fail<'gc>> {
        match position.to_ascii_lowercase().as_str() {
            "beforebegin" => match self.dom_host_call(|host| host.parent(element))? {
                Some(parent) => Ok(Some((parent, Some(element)))),
                None => Ok(None),
            },
            "afterbegin" => {
                let first = self.dom_host_call(|host| host.first_child(element))?;
                Ok(Some((element, first)))
            }
            "beforeend" => Ok(Some((element, None))),
            "afterend" => match self.dom_host_call(|host| host.parent(element))? {
                Some(parent) => {
                    let next = self.dom_host_call(|host| host.next_sibling(element))?;
                    Ok(Some((parent, next)))
                }
                None => Ok(None),
            },
            _ => Err(self.dom_exception(
                "SyntaxError",
                "The value provided is not one of 'beforebegin', 'afterbegin', 'beforeend', or 'afterend'",
            )),
        }
    }

    /// `Element.insertAdjacentElement(position, element)`.
    pub(crate) fn dom_insert_adjacent_element(
        &mut self,
        this: Val<'gc>,
        position: Val<'gc>,
        element: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let anchor = self.dom_element_handle(this)?;
        let position = self.to_string(position)?;
        let inserted = self.dom_node_argument(element)?;
        if self.dom_host_call(|host| host.node_type(inserted))? != NODE_TYPE_ELEMENT {
            return Err(self.type_error("parameter is not of type 'Element'"));
        }
        let Some((parent, reference)) = self.dom_insert_adjacent_target(anchor, &position)? else {
            return Ok(Val::null());
        };
        if self.dom_host_call(|host| host.parent(inserted))?.is_some() {
            self.dom_pre_remove_node(inserted)?;
        }
        let inserted = self.dom_adopt_into_parent(parent, inserted)?;
        let roots = vec![inserted];
        self.dom_host_call(|host| host.insert_before(parent, inserted, reference))?;
        let result = self.dom_wrap(inserted)?;
        self.ce_after_tree_mutation(result, &roots)
    }

    /// `Element.insertAdjacentText(position, data)`.
    pub(crate) fn dom_insert_adjacent_text(
        &mut self,
        this: Val<'gc>,
        position: Val<'gc>,
        data: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let anchor = self.dom_element_handle(this)?;
        let position = self.to_string(position)?;
        let data = self.to_string(data)?;
        let Some((parent, reference)) = self.dom_insert_adjacent_target(anchor, &position)? else {
            return Ok(Val::undef());
        };
        let document = self.dom_document_of(parent)?;
        let text = self.dom_host_call(|host| host.create_text_in(document, &data))?;
        self.dom_host_call(|host| host.insert_before(parent, text, reference))?;
        Ok(Val::undef())
    }

    /// `Element.insertAdjacentHTML(position, text)`.
    ///
    /// Spec: DOM Parsing and Serialization, `insertAdjacentHTML`. The markup is
    /// parsed in the context element's tag and namespace through the same
    /// `innerHTML` fragment parser, then the parsed children are moved into a
    /// fragment and inserted adjacent. HTML elements parse exactly; a scratch
    /// element is created through `create_element`, so a foreign-namespace or
    /// foreign-tag context approximates the parser context.
    pub(crate) fn dom_insert_adjacent_html(
        &mut self,
        this: Val<'gc>,
        position: Val<'gc>,
        text: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let anchor = self.dom_element_handle(this)?;
        let position = self.to_string(position)?;
        let html = self.to_string(text)?;
        let Some((parent, reference)) = self.dom_insert_adjacent_target(anchor, &position)? else {
            return Ok(Val::undef());
        };
        if self.dom_host_call(|host| host.node_type(parent))? == NODE_TYPE_DOCUMENT {
            return Err(self.dom_exception(
                "NoModificationAllowedError",
                "The insertion point is a document",
            ));
        }
        let context = if parent == anchor
            || self.dom_host_call(|host| host.node_type(parent))? != NODE_TYPE_ELEMENT
        {
            anchor
        } else {
            parent
        };
        let context_name = self.dom_host_call(|host| host.local_name(context))?;
        let document = self.dom_document_of(context)?;
        let scratch = self.dom_host_call(|host| host.create_element_in(document, &context_name))?;
        self.dom_host_call(|host| host.set_inner_html(scratch, &html))?;
        let fragment = self.dom_host_call(|host| host.create_document_fragment_in(document))?;
        for child in self.dom_host_call(|host| host.child_nodes(scratch))? {
            self.dom_host_call(|host| host.append_child(fragment, child))?;
        }
        let roots = self.dom_host_call(|host| host.child_nodes(fragment))?;
        self.dom_host_call(|host| host.insert_before(parent, fragment, reference))?;
        self.ce_after_tree_mutation(Val::undef(), &roots)
    }

    pub(crate) fn dom_host_call<T>(
        &mut self,
        call: impl FnOnce(&mut dyn DomHost) -> Result<T, DomHostError>,
    ) -> Result<T, Fail<'gc>> {
        let value = self.dom_host_call_raw(call)?;
        self.dom_note_activity();
        self.queue_pending_stylesheet_links();
        Ok(value)
    }

    /// [`Interp::dom_host_call`] without queueing the mutation observer microtask.
    ///
    /// Notification itself must not create work, or a `takeRecords` call inside
    /// delivery would enqueue another delivery pass forever.
    pub(crate) fn dom_host_call_raw<T>(
        &mut self,
        call: impl FnOnce(&mut dyn DomHost) -> Result<T, DomHostError>,
    ) -> Result<T, Fail<'gc>> {
        let Some(dom) = self.dom_host.as_mut() else {
            return Err(host("DOM host is not installed"));
        };
        match call(dom.as_mut()) {
            Ok(value) => Ok(value),
            Err(error) => Err(self.dom_host_fail(error)),
        }
    }

    /// Queues the mutation observer microtask (WHATWG DOM §4.3, queue a mutation
    /// observer microtask) when the realm has observers.
    ///
    /// A DOM operation is a superset of the mutations that can queue a record;
    /// queuing on any operation is unobservable (a pass with no records invokes
    /// nothing) and keeps the ordering promise jobs see exact: a record queued
    /// during a script block or microtask is notified before a promise reaction
    /// queued after that operation.
    fn dom_note_activity(&mut self) {
        let Ok(observers) = self
            .scope
            .handle_from_named_root::<JsCell>(crate::native::DOM_OBSERVERS_ROOT)
        else {
            return;
        };
        let has_observers = self
            .scope
            .get(observers)
            .map(|cell| cell.length > 0.0)
            .unwrap_or(false);
        if !has_observers
            || self
                .microtasks
                .iter()
                .any(|job| matches!(job, super::Microtask::MutationObservers))
        {
            return;
        }
        self.microtasks
            .push_back(super::Microtask::MutationObservers);
    }

    fn dom_host_fail(&mut self, error: DomHostError) -> Fail<'gc> {
        let (name, message) = match error {
            DomHostError::TypeMismatch(message) => return self.type_error(&message),
            DomHostError::NotFound(message) => ("NotFoundError", message),
            DomHostError::HierarchyRequest(message) => ("HierarchyRequestError", message),
            DomHostError::InvalidCharacter(message) => ("InvalidCharacterError", message),
            DomHostError::Namespace(message) => ("NamespaceError", message),
            DomHostError::NotSupported(message) => ("NotSupportedError", message),
            DomHostError::IndexSize(message) => ("IndexSizeError", message),
            DomHostError::Syntax(message) => ("SyntaxError", message),
            DomHostError::InvalidNodeType(message) => ("InvalidNodeTypeError", message),
            DomHostError::WrongDocument(message) => ("WrongDocumentError", message),
            DomHostError::InvalidState(message) => ("InvalidStateError", message),
            DomHostError::Host(message) => ("UnknownError", message),
        };
        self.dom_exception(name, &message)
    }

    /// A `DOMException` with `name`.
    ///
    /// Spec: WHATWG DOM §2.9 (`DOMException` names) and WHATWG Web IDL §4.4.
    /// The instance is minted with the realm's `DOMException` prototype, so
    /// `error instanceof DOMException` and the inherited `Error` members hold.
    pub(crate) fn dom_exception(&mut self, name: &str, message: &str) -> Fail<'gc> {
        match self.dom_exception_value(name, message) {
            Ok(value) => Fail::Throw(value),
            Err(fail) => fail,
        }
    }
}

impl<'gc> Interp<'gc> {
    /// The Web IDL metadata carried by a reflected attribute accessor function.
    fn dom_reflect_metadata(&mut self, callee: Val<'gc>) -> Result<(String, u32, f64), Fail<'gc>> {
        let Some(cell) = callee.cell else {
            return Err(host("reflected attribute accessor lost its metadata"));
        };
        let cell = self.scope.get(cell).map_err(fail_gc)?;
        Ok((cell.text.clone(), cell.primitive_id, cell.number))
    }

    /// Reads the receiver element for a reflected property, applying the Web
    /// IDL brand check: a prototype or wrong object is `TypeError`.
    fn dom_reflect_element(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        self.dom_element_handle(this)
    }

    /// `Element` content-attribute reflection getter (WHATWG HTML §2.6.5).
    ///
    /// The accessor function's hidden metadata selects the attribute or state
    /// slot; every kind brand-checks the element receiver first.
    pub(crate) fn dom_reflect_get(
        &mut self,
        callee: Val<'gc>,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (name, kind, default) = self.dom_reflect_metadata(callee)?;
        let element = self.dom_reflect_element(this)?;
        use crate::native::{
            REFLECT_BOOL, REFLECT_CONST_BOOL, REFLECT_CONST_NUMBER, REFLECT_CONST_STRING,
            REFLECT_NULLABLE_STRING, REFLECT_NUMBER, REFLECT_READONLY_ATTR_STRING,
            REFLECT_STATE_ATTR_BOOL, REFLECT_STATE_BOOL, REFLECT_STATE_NUMBER,
            REFLECT_STATE_OBJECT, REFLECT_STRING, REFLECT_TAB_INDEX, REFLECT_TEXT,
            REFLECT_TEXT_LENGTH,
        };
        match kind {
            REFLECT_STRING => {
                match self.dom_host_call(|host| host.get_attribute(element, &name))? {
                    Some(value) => self.new_string(&value),
                    None => self.new_string(""),
                }
            }
            REFLECT_READONLY_ATTR_STRING => {
                match self.dom_host_call(|host| host.get_attribute(element, &name))? {
                    Some(value) => self.new_string(&value),
                    None => self.new_string(""),
                }
            }
            REFLECT_NULLABLE_STRING => {
                match self.dom_host_call(|host| host.get_attribute(element, &name))? {
                    Some(value) => self.new_string(&value),
                    None => Ok(Val::null()),
                }
            }
            REFLECT_BOOL => {
                let present = self
                    .dom_host_call(|host| host.get_attribute(element, &name))?
                    .is_some();
                Ok(Val::bool(present))
            }
            REFLECT_TAB_INDEX => {
                let attribute =
                    self.dom_host_call(|host| host.get_attribute(element, "tabindex"))?;
                if let Some(text) = attribute {
                    let parsed = text.trim().parse::<i32>().map_or(0.0, f64::from);
                    return Ok(Val::number(parsed));
                }
                let focusable = self.dom_host_call(|host| host.is_focusable(element))?;
                Ok(Val::number(if focusable { 0.0 } else { -1.0 }))
            }
            REFLECT_CONST_STRING => self.new_string(&name),
            REFLECT_TEXT_LENGTH => {
                let value = self.dom_host_call(|host| host.control_value(element))?;
                let length = value.encode_utf16().count();
                let length = u32::try_from(length).unwrap_or(u32::MAX);
                Ok(Val::number(f64::from(length)))
            }
            REFLECT_NUMBER => {
                let value = self.dom_host_call(|host| host.get_attribute(element, &name))?;
                let parsed = value
                    .as_deref()
                    .and_then(|text| text.trim().parse::<f64>().ok())
                    .filter(|n| n.is_finite())
                    .map_or(default, f64::trunc);
                Ok(Val::number(parsed))
            }
            REFLECT_TEXT => self.dom_text_content(this),
            REFLECT_STATE_BOOL => {
                let stored = self.get_str(this, &name)?;
                if self.is_undefined(stored) {
                    Ok(Val::bool(default != 0.0))
                } else {
                    Ok(Val::bool(self.to_boolean(stored)?))
                }
            }
            REFLECT_STATE_ATTR_BOOL => {
                let (key, attr) = name.split_once('|').unwrap_or((name.as_str(), ""));
                let stored = self.get_str(this, key)?;
                if self.is_undefined(stored) {
                    let present = self
                        .dom_host_call(|host| host.get_attribute(element, attr))?
                        .is_some();
                    Ok(Val::bool(present))
                } else {
                    Ok(Val::bool(self.to_boolean(stored)?))
                }
            }
            REFLECT_STATE_NUMBER => {
                let stored = self.get_str(this, &name)?;
                if self.is_undefined(stored) {
                    Ok(Val::number(default))
                } else {
                    Ok(Val::number(self.to_number(stored)?))
                }
            }
            REFLECT_STATE_OBJECT => {
                let stored = self.get_str(this, &name)?;
                if self.is_undefined(stored) {
                    Ok(Val::null())
                } else {
                    Ok(stored)
                }
            }
            REFLECT_CONST_BOOL => Ok(Val::bool(default != 0.0)),
            REFLECT_CONST_NUMBER => Ok(Val::number(default)),
            _ => Err(host("unknown reflected attribute kind")),
        }
    }

    /// `Element` content-attribute reflection setter (WHATWG HTML §2.6.5).
    pub(crate) fn dom_reflect_set(
        &mut self,
        callee: Val<'gc>,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (name, kind, _default) = self.dom_reflect_metadata(callee)?;
        let _element = self.dom_reflect_element(this)?;
        use crate::native::{
            REFLECT_BOOL, REFLECT_NULLABLE_STRING, REFLECT_NUMBER, REFLECT_STATE_ATTR_BOOL,
            REFLECT_STATE_BOOL, REFLECT_STATE_NUMBER, REFLECT_STATE_OBJECT, REFLECT_STRING,
            REFLECT_TAB_INDEX, REFLECT_TEXT,
        };
        match kind {
            REFLECT_STRING | REFLECT_NULLABLE_STRING => {
                if kind == REFLECT_NULLABLE_STRING
                    && (self.is_null(value) || self.is_undefined(value))
                {
                    let attr = self.new_string(&name)?;
                    self.dom_remove_attribute_observed(this, attr)?;
                } else {
                    let text = self.to_string(value)?;
                    let attr = self.new_string(&name)?;
                    let text_value = self.new_string(&text)?;
                    self.dom_set_attribute_observed(this, attr, text_value)?;
                }
                Ok(Val::undef())
            }
            REFLECT_BOOL => {
                let attr = self.new_string(&name)?;
                if self.to_boolean(value)? {
                    let empty = self.new_string("")?;
                    self.dom_set_attribute_observed(this, attr, empty)?;
                } else {
                    self.dom_remove_attribute_observed(this, attr)?;
                }
                Ok(Val::undef())
            }
            REFLECT_NUMBER | REFLECT_TAB_INDEX => {
                let number = self.to_number(value)?;
                let integer = if number.is_finite() {
                    number.trunc()
                } else {
                    0.0
                };
                let attr = self.new_string(&name)?;
                let text = self.new_string(&format!("{integer}"))?;
                self.dom_set_attribute_observed(this, attr, text)?;
                Ok(Val::undef())
            }
            REFLECT_TEXT => self.dom_set_text_content(this, value),
            REFLECT_STATE_BOOL => {
                let flag = self.to_boolean(value)?;
                self.set_str(this, &name, Val::bool(flag), true)?;
                Ok(Val::undef())
            }
            REFLECT_STATE_ATTR_BOOL => {
                let key = name.split_once('|').map_or(name.as_str(), |(key, _)| key);
                let flag = self.to_boolean(value)?;
                self.set_str(this, key, Val::bool(flag), true)?;
                Ok(Val::undef())
            }
            REFLECT_STATE_NUMBER => {
                let number = self.to_number(value)?;
                let accepted = match name.as_str() {
                    "__aeMediaTime" => number.is_finite() && number >= 0.0,
                    "__aeMediaVol" => number.is_finite() && (0.0..=1.0).contains(&number),
                    "__aeMediaRate" | "__aeMediaDefaultRate" => number.is_finite(),
                    _ => number.is_finite(),
                };
                if accepted {
                    self.set_str(this, &name, Val::number(number), true)?;
                }
                Ok(Val::undef())
            }
            REFLECT_STATE_OBJECT => {
                self.set_str(this, &name, value, true)?;
                Ok(Val::undef())
            }
            _ => Err(host("reflected attribute is read-only")),
        }
    }
}
