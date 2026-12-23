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

mod sheets;

use super::exec_run::fail_gc;
use super::{CallMode, Fail, Interp, PKey, Val, host};
use super::{Microtask, cssom, web_url, window_event};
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
use ae_gc::Gc;

mod element;
mod members;
mod node;
mod wrap;

pub(crate) use self::wrap::*;

const NODE_TYPE_ELEMENT: u16 = 1;

const NODE_TYPE_TEXT: u16 = 3;

/// `Node.CDATA_SECTION_NODE` (WHATWG DOM §4.4). A `Text` subclass.
const NODE_TYPE_CDATA: u16 = 4;

const NODE_TYPE_PI: u16 = 7;

const NODE_TYPE_COMMENT: u16 = 8;

const NODE_TYPE_DOCUMENT: u16 = 9;

const NODE_TYPE_DOCUMENT_TYPE: u16 = 10;

const NODE_TYPE_FRAGMENT: u16 = 11;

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
