//! `Attr` and `NamedNodeMap` inside the interpreter.
//!
//! Spec: WHATWG DOM §4.9 (`Attr`, `NamedNodeMap`, `Element.attributes`,
//! `createAttribute`, `createAttributeNS`, `getAttributeNode`, `setAttributeNode`,
//! `removeAttributeNode`). The host owns the attribute list as an ordered
//! `(name, local name, prefix, namespace, value)` table; this bridge gives that
//! table a JavaScript object identity.
//!
//! An [`crate::cell::KIND_DOM_ATTR`] wrapper is attached when it names an
//! attribute of a live element, in which case every value read goes back to the
//! host so the wrapper tracks `setAttribute`/`removeAttribute` and serialization
//! round-trips. It is detached when `createAttribute` created it or when the
//! owning element dropped it, and then it owns its value locally — exactly the
//! node-detachment rule of §4.9. Attached wrappers live in the shared
//! handle-to-wrapper cache under an `(element, namespace, local name)` key, so
//! repeated `attributes.item()`, `getNamedItem()`, and `getAttributeNode()` calls
//! observe one object. Detached attributes are not cached: `createAttribute`
//! returns a fresh `Attr` per call.
//!
//! [`crate::cell::KIND_DOM_ATTR_MAP`] is the `[SameObject]` `element.attributes`
//! map. Its `length`, `item`, and named lookups read the host on every call, so
//! it is live. Numeric index properties are refreshed whenever the map is
//! obtained through `element.attributes` or when `length` is read; that is the
//! closest an ordinary (non-exotic) object can get to the Web IDL indexed
//! property getter without a proxy.
//!
//! `Attr` deliberately does not inherit `Node.prototype`: the host has no
//! attribute nodes, so there is no handle a `Node` member could brand-check.
//! Its §4.9 members (`name`, `localName`, `prefix`, `namespaceURI`, `value`,
//! `ownerElement`, `specified`) are installed on `Attr.prototype` directly.

use ae_gc::Gc;

use super::dom::HTML_NAMESPACE_URI;
use super::exec_run::fail_gc;
use super::{Fail, Interp, PKey, Val, host};
use crate::AttributeName;
use crate::cell::{JsCell, KIND_DOM_ATTR, KIND_DOM_ATTR_MAP};
use crate::native::{DOM_ATTR_PROTO_ROOT, DOM_CACHE_ROOT, DOM_NAMED_NODE_MAP_PROTO_ROOT};

/// An `Attr` that owns its value locally.
const ATTR_DETACHED: u32 = 0;
/// An `Attr` whose value lives in the host's attribute list.
const ATTR_ATTACHED: u32 = 1;
/// Separator inside cache keys; no DOM name or namespace may contain it.
const KEY_SEPARATOR: char = '\u{1}';

/// `NamedNodeMap` interface member names, which a named property never shadows
/// (WHATWG Web IDL §3.8.2, named property visibility).
const ATTRIBUTE_MAP_MEMBERS: &[&str] = &[
    "length",
    "item",
    "getNamedItem",
    "getNamedItemNS",
    "setNamedItem",
    "setNamedItemNS",
    "removeNamedItem",
    "removeNamedItemNS",
];

/// Whether `name` is a Web IDL array index, in which case the index property
/// (not a named property) answers it.
fn dom_attribute_map_is_index(name: &str) -> bool {
    if name.is_empty() || !name.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    if name.len() > 1 && name.starts_with('0') {
        return false;
    }
    name.parse::<u32>().is_ok_and(|index| index != u32::MAX)
}

/// Whether `name` is a `NamedNodeMap` interface member.
fn dom_attribute_map_is_member(name: &str) -> bool {
    ATTRIBUTE_MAP_MEMBERS.contains(&name)
}

/// The attribute parts read off a wrapper cell.
pub(crate) struct AttrParts {
    pub(crate) mode: u32,
    /// Qualified name (`prefix:local` when there is a prefix).
    pub(crate) name: String,
    pub(crate) local_name: String,
    pub(crate) prefix: Option<String>,
    pub(crate) namespace: Option<String>,
    /// Owner element handle when attached, the value when detached.
    pub(crate) text: String,
    /// Handle of the document that created the wrapper, or the document it was
    /// last detached from. `Attr.ownerDocument` answers it while detached.
    pub(crate) document: Option<u64>,
}

impl<'gc> Interp<'gc> {
    /// The shared handle-to-wrapper cache root.
    fn dom_cache_cell(&mut self) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        self.scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)
    }

    fn dom_cache_lookup(&mut self, key: &str) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        let cache = self.dom_cache_cell()?;
        let cached = self.get_str(Val::from_cell(cache), key)?;
        Ok(if self.is_undefined(cached) {
            None
        } else {
            Some(cached)
        })
    }

    fn dom_cache_store(&mut self, key: &str, value: Val<'gc>) -> Result<(), Fail<'gc>> {
        let cache = self.dom_cache_cell()?;
        // Configurable so `dom_cache_remove_if` can retire a detached attribute
        // wrapper; the cache is a hidden object no script can observe.
        self.def_val(cache, &PKey::Str(key.into()), value, true, false, true)
    }

    /// Removes `key` only when it still maps to `cell`.
    ///
    /// A replacement `setAttributeNode` stores the new wrapper under the key
    /// before the old wrapper is detached; detaching must not evict the new one.
    fn dom_cache_remove_if(&mut self, key: &str, cell: Gc<'gc, JsCell>) -> Result<(), Fail<'gc>> {
        let Some(cached) = self.dom_cache_lookup(key)? else {
            return Ok(());
        };
        if cached.cell != Some(cell) {
            return Ok(());
        }
        let cache = self.dom_cache_cell()?;
        self.delete(Val::from_cell(cache), PKey::Str(key.into()), false)?;
        Ok(())
    }

    /// The cache key for the attribute of `element` with this identity.
    fn dom_attr_key(element: u64, namespace: Option<&str>, local_name: &str) -> String {
        format!(
            "a{element}{KEY_SEPARATOR}{}{KEY_SEPARATOR}{local_name}",
            namespace.unwrap_or_default()
        )
    }

    /// Allocates an `Attr` wrapper. Attached wrappers are registered by the
    /// caller; detached ones have no identity beyond the object.
    pub(crate) fn dom_attr_allocate(
        &mut self,
        parts: AttrParts,
    ) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_ATTR_PROTO_ROOT)
            .map_err(fail_gc)?;
        self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_ATTR);
            cell.set_proto(token.field(proto));
            cell.set_name(parts.name);
            cell.extra_mut().set_keys(vec![
                parts.local_name,
                parts.prefix.unwrap_or_default(),
                parts.namespace.unwrap_or_default(),
                parts
                    .document
                    .map(|handle| handle.to_string())
                    .unwrap_or_default(),
            ]);
            cell.set_primitive_id(parts.mode);
            cell.set_text(parts.text);
            cell
        })
    }

    /// The `Attr` receiver cell, with the Web IDL brand check.
    fn dom_attr_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_ATTR {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    /// The `Attr` argument cell, with the Web IDL typed-argument message.
    fn dom_attr_argument(&mut self, value: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = value.cell else {
            return Err(self.type_error("parameter is not of type 'Attr'"));
        };
        if self.kind(cell)? != KIND_DOM_ATTR {
            return Err(self.type_error("parameter is not of type 'Attr'"));
        }
        Ok(cell)
    }

    pub(crate) fn dom_attr_parts(&mut self, cell: Gc<'gc, JsCell>) -> Result<AttrParts, Fail<'gc>> {
        let object = self.scope.get(cell).map_err(fail_gc)?;
        let mut keys = object.keys_slice().iter();
        let local_name = keys.next().cloned().unwrap_or_default();
        let prefix = keys.next().filter(|part| !part.is_empty()).cloned();
        let namespace = keys.next().filter(|part| !part.is_empty()).cloned();
        let document = keys.next().and_then(|part| part.parse::<u64>().ok());
        Ok(AttrParts {
            mode: object.primitive_id(),
            name: object.name().to_owned(),
            local_name,
            prefix,
            namespace,
            text: object.text().to_owned(),
            document,
        })
    }

    /// The owner element of an attached wrapper, or `None` when detached.
    pub(crate) fn dom_attr_element(&mut self, parts: &AttrParts) -> Option<u64> {
        if parts.mode != ATTR_ATTACHED {
            return None;
        }
        parts.text.parse::<u64>().ok()
    }

    /// Whether the host still lists this attribute on its owner element.
    pub(crate) fn dom_attr_present(&mut self, parts: &AttrParts) -> Result<bool, Fail<'gc>> {
        let Some(element) = self.dom_attr_element(parts) else {
            return Ok(false);
        };
        self.dom_host_call(|host| {
            host.has_attribute_ns(element, parts.namespace.as_deref(), &parts.local_name)
        })
    }

    /// Wraps an attached attribute, reusing the cached wrapper for the same
    /// `(element, namespace, local name)` identity.
    pub(crate) fn dom_wrap_attribute(
        &mut self,
        element: u64,
        attribute: &AttributeName,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let key = Self::dom_attr_key(
            element,
            attribute.namespace.as_deref(),
            &attribute.local_name,
        );
        if let Some(cached) = self.dom_cache_lookup(&key)? {
            return Ok(cached);
        }
        let cell = self.dom_attr_allocate(AttrParts {
            mode: ATTR_ATTACHED,
            name: attribute.name.clone(),
            local_name: attribute.local_name.clone(),
            prefix: attribute.prefix.clone(),
            namespace: attribute.namespace.clone(),
            text: element.to_string(),
            document: None,
        })?;
        let value = Val::from_cell(cell);
        self.dom_cache_store(&key, value)?;
        Ok(value)
    }

    /// Turns `cell` into a detached attribute that owns `value`.
    fn dom_attr_detach(&mut self, cell: Gc<'gc, JsCell>, value: String) -> Result<(), Fail<'gc>> {
        let parts = self.dom_attr_parts(cell)?;
        let mut document = parts.document;
        if let Some(element) = self.dom_attr_element(&parts) {
            let key = Self::dom_attr_key(element, parts.namespace.as_deref(), &parts.local_name);
            self.dom_cache_remove_if(&key, cell)?;
            // The wrapper keeps belonging to the element's document after the
            // host removes the attribute (WHATWG DOM §4.9, `ownerDocument`).
            document = Some(self.dom_host_call(|host| host.owner_document(element))?);
        }
        self.scope
            .mutate_cell(cell, |object, _| {
                object.set_primitive_id(ATTR_DETACHED);
                object.set_text(value);
                let keys = object.extra_mut().keys_mut();
                keys.truncate(3);
                keys.push(
                    document
                        .map(|handle| handle.to_string())
                        .unwrap_or_default(),
                );
            })
            .map_err(fail_gc)
    }

    /// Marks `cell` attached to `element` and publishes it in the wrapper cache.
    fn dom_attr_attach(&mut self, cell: Gc<'gc, JsCell>, element: u64) -> Result<(), Fail<'gc>> {
        let parts = self.dom_attr_parts(cell)?;
        let key = Self::dom_attr_key(element, parts.namespace.as_deref(), &parts.local_name);
        self.scope
            .mutate_cell(cell, |object, _| {
                object.set_primitive_id(ATTR_ATTACHED);
                object.set_text(element.to_string());
            })
            .map_err(fail_gc)?;
        self.dom_cache_store(&key, Val::from_cell(cell))
    }

    /// The current value of an attribute wrapper: the host's value while it is
    /// attached, otherwise the wrapper's own value.
    pub(crate) fn dom_attr_current_value(
        &mut self,
        parts: &AttrParts,
    ) -> Result<String, Fail<'gc>> {
        let Some(element) = self.dom_attr_element(parts) else {
            return Ok(parts.text.clone());
        };
        let stored = self.dom_host_call(|host| {
            host.get_attribute_ns(element, parts.namespace.as_deref(), &parts.local_name)
        })?;
        Ok(stored.unwrap_or_default())
    }

    /// `Document.createAttribute(localName)`.
    ///
    /// Spec: WHATWG DOM §4.9. An XML document keeps the name as given; an
    /// HTML document ASCII-lowercases it first. The host validates the Name
    /// production whole (no prefix extraction, no namespace checks): `"a:0"`,
    /// `":"`, and `"~"` are all accepted and only a name that is not a
    /// valid attribute local name throws `InvalidCharacterError`. The new
    /// attribute is detached and has the empty-string value.
    pub(crate) fn dom_create_attribute(
        &mut self,
        this: Val<'gc>,
        local_name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let name = self.to_string(local_name)?;
        if name.is_empty() {
            return Err(self.dom_exception(
                "InvalidCharacterError",
                "the local name is not a valid DOM name",
            ));
        }
        let is_html = self.dom_host_call(|host| host.document_is_html(document))?;
        let folded = if is_html {
            name.to_ascii_lowercase()
        } else {
            name
        };
        let attribute = self.dom_host_call(|host| host.create_attribute(&folded, ""))?;
        let cell = self.dom_attr_allocate(AttrParts {
            mode: ATTR_DETACHED,
            name: attribute.name,
            local_name: attribute.local_name,
            prefix: attribute.prefix,
            namespace: attribute.namespace,
            text: String::new(),
            document: Some(document),
        })?;
        Ok(Val::from_cell(cell))
    }

    /// `Document.createAttributeNS(namespace, qualifiedName)`.
    ///
    /// Spec: WHATWG DOM §4.9. Unlike `createAttribute`, a namespaced local name
    /// keeps its case; the host validates and extracts the parts.
    pub(crate) fn dom_create_attribute_ns(
        &mut self,
        this: Val<'gc>,
        namespace: Val<'gc>,
        qualified_name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let namespace = self.dom_namespace_argument(namespace)?;
        let name = self.to_string(qualified_name)?;
        let attribute =
            self.dom_host_call(|host| host.create_attribute_ns(namespace.as_deref(), &name, ""))?;
        let cell = self.dom_attr_allocate(AttrParts {
            mode: ATTR_DETACHED,
            name: attribute.name,
            local_name: attribute.local_name,
            prefix: attribute.prefix,
            namespace: attribute.namespace,
            text: String::new(),
            document: Some(document),
        })?;
        Ok(Val::from_cell(cell))
    }

    /// Whether `element` is in the HTML namespace, where §4.9 lowercases a
    /// qualified-name lookup before matching.
    pub(crate) fn dom_attr_is_html_element(&mut self, element: u64) -> Result<bool, Fail<'gc>> {
        Ok(self
            .dom_host_call(|host| host.namespace_uri(element))?
            .as_deref()
            == Some(HTML_NAMESPACE_URI))
    }

    /// `Element.getAttributeNode(qualifiedName)`.
    ///
    /// Spec: WHATWG DOM §4.9. The host validates the name (and lowercases it for
    /// an HTML element), so presence is decided there; the wrapper then takes
    /// the stored identity from the ordered attribute list.
    pub(crate) fn dom_get_attribute_node(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let name = self.to_string(name)?;
        if self
            .dom_host_call(|host| host.get_attribute(element, &name))?
            .is_none()
        {
            return Ok(Val::null());
        }
        let lowered = if self.dom_attr_is_html_element(element)? {
            Some(name.to_ascii_lowercase())
        } else {
            None
        };
        let names = self.dom_host_call(|host| host.attribute_names_ns(element))?;
        let found = names
            .iter()
            .find(|attribute| {
                attribute.namespace.is_none()
                    && (attribute.name == name || lowered.as_deref() == Some(&attribute.name))
            })
            .cloned();
        match found {
            Some(attribute) => self.dom_wrap_attribute(element, &attribute),
            None => Ok(Val::null()),
        }
    }

    /// `Element.getAttributeNodeNS(namespace, localName)`, WHATWG DOM §4.9.
    pub(crate) fn dom_get_attribute_node_ns(
        &mut self,
        this: Val<'gc>,
        namespace: Val<'gc>,
        local_name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let namespace = self.dom_namespace_argument(namespace)?;
        let local_name = self.to_string(local_name)?;
        let names = self.dom_host_call(|host| host.attribute_names_ns(element))?;
        let found = names
            .iter()
            .find(|attribute| {
                attribute.namespace == namespace && attribute.local_name == local_name
            })
            .cloned();
        match found {
            Some(attribute) => self.dom_wrap_attribute(element, &attribute),
            None => Ok(Val::null()),
        }
    }

    /// Attaches `attribute` to `element` and returns the attribute it replaced.
    ///
    /// Spec: WHATWG DOM §4.9, `set an attribute`. A detached attribute writes
    /// its owned value into the element; an attribute already owned by another
    /// element is `InUseAttributeError`.
    fn dom_set_attribute_node_impl(
        &mut self,
        element: u64,
        attribute: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_attr_argument(attribute)?;
        let parts = self.dom_attr_parts(cell)?;
        if let Some(owner) = self.dom_attr_element(&parts) {
            if owner == element {
                return Ok(attribute);
            }
            return Err(self.dom_exception(
                "InUseAttributeError",
                "the attribute is in use by another element",
            ));
        }
        let names = self.dom_host_call(|host| host.attribute_names_ns(element))?;
        let replaced = names
            .iter()
            .find(|existing| {
                existing.namespace == parts.namespace && existing.local_name == parts.local_name
            })
            .cloned();
        let old = match &replaced {
            Some(existing) => {
                let key = Self::dom_attr_key(
                    element,
                    existing.namespace.as_deref(),
                    &existing.local_name,
                );
                let wrapper = self.dom_cache_lookup(&key)?;
                let value = self.dom_host_call(|host| {
                    host.get_attribute_ns(
                        element,
                        existing.namespace.as_deref(),
                        &existing.local_name,
                    )
                })?;
                Some((wrapper, value.unwrap_or_default()))
            }
            None => None,
        };
        self.dom_host_call(|host| {
            host.set_attribute_ns(
                element,
                parts.namespace.as_deref(),
                &parts.name,
                &parts.text,
            )
        })?;
        let returned = match &old {
            Some((Some(wrapper), _)) => Some(*wrapper),
            _ => None,
        };
        if let Some((Some(old_wrapper), old_value)) = old {
            if let Some(old_cell) = old_wrapper.cell {
                self.dom_attr_detach(old_cell, old_value)?;
            }
        }
        self.dom_attr_attach(cell, element)?;
        Ok(returned.unwrap_or_else(Val::null))
    }

    /// `Element.setAttributeNode(attr)` and `NamedNodeMap.setNamedItem(attr)`.
    pub(crate) fn dom_set_attribute_node(
        &mut self,
        this: Val<'gc>,
        attribute: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        self.dom_set_attribute_node_impl(element, attribute)
    }

    /// `Element.setAttributeNodeNS(attr)` and
    /// `NamedNodeMap.setNamedItemNS(attr)`; identity is
    /// `(namespace, local name)`, which is what the shared implementation uses.
    pub(crate) fn dom_set_attribute_node_ns(
        &mut self,
        this: Val<'gc>,
        attribute: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_set_attribute_node(this, attribute)
    }

    /// `Element.removeAttributeNode(attr)`, WHATWG DOM §4.9.
    pub(crate) fn dom_remove_attribute_node(
        &mut self,
        this: Val<'gc>,
        attribute: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let cell = self.dom_attr_argument(attribute)?;
        let parts = self.dom_attr_parts(cell)?;
        if self.dom_attr_element(&parts) != Some(element) || !self.dom_attr_present(&parts)? {
            return Err(self.dom_exception(
                "NotFoundError",
                "the attribute is not an attribute of this element",
            ));
        }
        let value = self.dom_attr_current_value(&parts)?;
        self.dom_host_call(|host| {
            host.remove_attribute_ns(element, parts.namespace.as_deref(), &parts.local_name)
        })?;
        self.dom_attr_detach(cell, value)?;
        Ok(attribute)
    }

    /// Detaches the cached wrapper for `attribute`, if one was handed out.
    fn dom_detach_cached_attribute(
        &mut self,
        element: u64,
        attribute: &AttributeName,
        value: String,
    ) -> Result<(), Fail<'gc>> {
        let key = Self::dom_attr_key(
            element,
            attribute.namespace.as_deref(),
            &attribute.local_name,
        );
        let Some(wrapper) = self.dom_cache_lookup(&key)? else {
            return Ok(());
        };
        let Some(cell) = wrapper.cell else {
            return Ok(());
        };
        self.dom_attr_detach(cell, value)
    }

    /// Whether the receiver is a `ProcessingInstruction`.
    ///
    /// Spec: WICG declarative-partial-updates — a processing instruction has the
    /// `Element` attribute family but no namespaced attributes and no `Attr`
    /// wrappers, so the snapshot helpers do not apply to it.
    fn dom_is_processing_instruction(&mut self, handle: u64) -> Result<bool, Fail<'gc>> {
        Ok(self.dom_host_call(|host| host.node_type(handle))? == 7)
    }

    /// Every attribute of `element` with its current value.
    fn dom_attribute_values(
        &mut self,
        element: u64,
    ) -> Result<Vec<(AttributeName, String)>, Fail<'gc>> {
        let names = self.dom_host_call(|host| host.attribute_names_ns(element))?;
        let mut values = Vec::with_capacity(names.len());
        for attribute in names {
            let value = self.dom_host_call(|host| {
                host.get_attribute_ns(
                    element,
                    attribute.namespace.as_deref(),
                    &attribute.local_name,
                )
            })?;
            values.push((attribute, value.unwrap_or_default()));
        }
        Ok(values)
    }

    /// `Element.removeAttribute(name)` plus attribute-wrapper detachment: the
    /// host removes the attribute and any cached `Attr` becomes detached at its
    /// last value, as §4.9 requires.
    pub(crate) fn dom_remove_attribute_with_wrappers(
        &mut self,
        element: u64,
        name: &str,
    ) -> Result<(), Fail<'gc>> {
        if self.dom_is_processing_instruction(element)? {
            return self.dom_host_call(|host| host.remove_attribute(element, name));
        }
        let before = self.dom_attribute_values(element)?;
        self.dom_host_call(|host| host.remove_attribute(element, name))?;
        let after = self.dom_host_call(|host| host.attribute_names_ns(element))?;
        for (attribute, value) in before {
            let present = after.iter().any(|remaining| {
                remaining.namespace == attribute.namespace
                    && remaining.local_name == attribute.local_name
            });
            if !present {
                self.dom_detach_cached_attribute(element, &attribute, value)?;
            }
        }
        Ok(())
    }

    /// `Element.removeAttributeNS(namespace, localName)` plus wrapper detachment.
    pub(crate) fn dom_remove_attribute_ns_with_wrappers(
        &mut self,
        element: u64,
        namespace: Option<&str>,
        local_name: &str,
    ) -> Result<(), Fail<'gc>> {
        if self.dom_is_processing_instruction(element)? {
            return self
                .dom_host_call(|host| host.remove_attribute_ns(element, namespace, local_name));
        }
        let before = self.dom_attribute_values(element)?;
        self.dom_host_call(|host| host.remove_attribute_ns(element, namespace, local_name))?;
        for (attribute, value) in before {
            if attribute.namespace.as_deref() == namespace && attribute.local_name == local_name {
                self.dom_detach_cached_attribute(element, &attribute, value)?;
            }
        }
        Ok(())
    }

    /// The `[SameObject]` `element.attributes` map, created on first access.
    fn dom_attribute_map(&mut self, element: u64) -> Result<Val<'gc>, Fail<'gc>> {
        let key = format!("m{element}");
        if let Some(cached) = self.dom_cache_lookup(&key)? {
            return Ok(cached);
        }
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_NAMED_NODE_MAP_PROTO_ROOT)
            .map_err(fail_gc)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_ATTR_MAP);
            cell.set_proto(token.field(proto));
            cell.set_text(element.to_string());
            cell
        })?;
        let value = Val::from_cell(cell);
        self.dom_cache_store(&key, value)?;
        Ok(value)
    }

    /// The element a `NamedNodeMap` receiver belongs to.
    pub(crate) fn dom_attribute_map_element(
        &mut self,
        this: Val<'gc>,
    ) -> Result<(Gc<'gc, JsCell>, u64), Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_ATTR_MAP {
            return Err(self.type_error("Illegal invocation"));
        }
        let text = self.scope.get(cell).map_err(fail_gc)?.text().to_owned();
        let element = text
            .parse::<u64>()
            .map_err(|_| host("NamedNodeMap holds a corrupt handle"))?;
        Ok((cell, element))
    }

    /// Rebuilds the map's own index and named properties from the live
    /// attribute list.
    ///
    /// Spec: WHATWG DOM §4.9 (`NamedNodeMap`) and WHATWG Web IDL §3.8.2
    /// (legacy platform objects). Named properties are own, non-enumerable,
    /// read-only properties in attribute order; an HTML element in an HTML
    /// document only exposes qualified names that are already ASCII-lowercase.
    /// Numeric property names and interface member names are not named
    /// properties, so an attribute called `0` or `length` never shadows the
    /// index property or the interface member.
    fn dom_attribute_map_refresh(
        &mut self,
        map: Gc<'gc, JsCell>,
        element: u64,
    ) -> Result<usize, Fail<'gc>> {
        let names = self.dom_host_call(|host| host.attribute_names_ns(element))?;
        let previous = self.scope.get(map).map_err(fail_gc)?.primitive_id() as usize;
        let previous_names = self.scope.get(map).map_err(fail_gc)?.keys_slice().to_vec();
        for index in names.len()..previous {
            // The refresh is engine bookkeeping: Web IDL §3.9.4 would report a
            // supported index undeletable, so remove the stale slot directly.
            self.remove_own_property(map, &PKey::Index(index as u32))?;
        }
        for (index, attribute) in names.iter().enumerate() {
            let wrapper = self.dom_wrap_attribute(element, attribute)?;
            self.def_val(map, &PKey::Index(index as u32), wrapper, false, true, true)?;
        }
        let html = self.dom_attr_is_html_element(element)?;
        let mut supported: Vec<String> = Vec::new();
        for attribute in &names {
            let name = &attribute.name;
            if html && name.to_ascii_lowercase() != *name {
                continue;
            }
            if dom_attribute_map_is_index(name) || dom_attribute_map_is_member(name) {
                continue;
            }
            if !supported.contains(name) {
                supported.push(name.clone());
            }
        }
        for name in &previous_names {
            if !supported.contains(name) {
                self.delete(Val::from_cell(map), PKey::Str(name.as_str().into()), false)?;
            }
        }
        for name in &supported {
            let Some(attribute) = names.iter().find(|attribute| &attribute.name == name) else {
                continue;
            };
            let wrapper = self.dom_wrap_attribute(element, attribute)?;
            self.def_val(
                map,
                &PKey::Str(name.as_str().into()),
                wrapper,
                false,
                false,
                true,
            )?;
        }
        let length = names.len();
        let count = u32::try_from(length).unwrap_or(u32::MAX);
        self.scope
            .mutate_cell(map, |object, _| {
                object.set_primitive_id(count);
                object.extra_mut().set_keys(supported);
            })
            .map_err(fail_gc)?;
        Ok(length)
    }

    /// `Element.attributes`, WHATWG DOM §4.9: the `[SameObject]` map, live and
    /// with freshly refreshed index properties.
    pub(crate) fn dom_attributes_map(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let map = self.dom_attribute_map(element)?;
        if let Some(cell) = map.cell {
            self.dom_attribute_map_refresh(cell, element)?;
        }
        Ok(map)
    }

    /// `NamedNodeMap.length`, live from the attribute list.
    pub(crate) fn dom_attribute_map_length(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (map, element) = self.dom_attribute_map_element(this)?;
        let length = self.dom_attribute_map_refresh(map, element)?;
        Ok(Val::number(f64::from(
            u32::try_from(length).unwrap_or(u32::MAX),
        )))
    }

    /// `NamedNodeMap.item(index)`.
    pub(crate) fn dom_attribute_map_item(
        &mut self,
        this: Val<'gc>,
        index: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (_, element) = self.dom_attribute_map_element(this)?;
        let integer = self.to_integer(index)?;
        let names = self.dom_host_call(|host| host.attribute_names_ns(element))?;
        if integer < 0.0 {
            return Ok(Val::null());
        }
        let position = integer as usize;
        let Some(attribute) = names.get(position) else {
            return Ok(Val::null());
        };
        let attribute = attribute.clone();
        self.dom_wrap_attribute(element, &attribute)
    }

    /// The stored attribute matched by `getNamedItem`, honoring the HTML
    /// ASCII-lowercase rule of §4.9.
    fn dom_attribute_map_named(
        &mut self,
        element: u64,
        name: &str,
    ) -> Result<Option<AttributeName>, Fail<'gc>> {
        let names = self.dom_host_call(|host| host.attribute_names_ns(element))?;
        let lowered = if self.dom_attr_is_html_element(element)? {
            Some(name.to_ascii_lowercase())
        } else {
            None
        };
        Ok(names
            .iter()
            .find(|attribute| {
                attribute.namespace.is_none()
                    && (attribute.name == name || lowered.as_deref() == Some(&attribute.name))
            })
            .cloned())
    }

    /// `NamedNodeMap.getNamedItem(qualifiedName)`.
    pub(crate) fn dom_attribute_map_get_named_item(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (_, element) = self.dom_attribute_map_element(this)?;
        let name = self.to_string(name)?;
        match self.dom_attribute_map_named(element, &name)? {
            Some(attribute) => self.dom_wrap_attribute(element, &attribute),
            None => Ok(Val::null()),
        }
    }

    /// `NamedNodeMap.getNamedItemNS(namespace, localName)`.
    pub(crate) fn dom_attribute_map_get_named_item_ns(
        &mut self,
        this: Val<'gc>,
        namespace: Val<'gc>,
        local_name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (_, element) = self.dom_attribute_map_element(this)?;
        let namespace = self.dom_namespace_argument(namespace)?;
        let local_name = self.to_string(local_name)?;
        let names = self.dom_host_call(|host| host.attribute_names_ns(element))?;
        let found = names
            .iter()
            .find(|attribute| {
                attribute.namespace == namespace && attribute.local_name == local_name
            })
            .cloned();
        match found {
            Some(attribute) => self.dom_wrap_attribute(element, &attribute),
            None => Ok(Val::null()),
        }
    }

    /// `NamedNodeMap.setNamedItem(attr)` / `setNamedItemNS(attr)`.
    pub(crate) fn dom_attribute_map_set_named_item(
        &mut self,
        this: Val<'gc>,
        attribute: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (map, element) = self.dom_attribute_map_element(this)?;
        let replaced = self.dom_set_attribute_node_impl(element, attribute)?;
        self.dom_attribute_map_refresh(map, element)?;
        Ok(replaced)
    }

    /// `NamedNodeMap.removeNamedItem(qualifiedName)`.
    pub(crate) fn dom_attribute_map_remove_named_item(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (map, element) = self.dom_attribute_map_element(this)?;
        let name = self.to_string(name)?;
        let Some(attribute) = self.dom_attribute_map_named(element, &name)? else {
            return Err(self.dom_exception("NotFoundError", "no attribute with that name"));
        };
        let wrapper = self.dom_wrap_attribute(element, &attribute)?;
        let value = self
            .dom_host_call(|host| host.get_attribute_ns(element, None, &attribute.local_name))?
            .unwrap_or_default();
        self.dom_host_call(|host| host.remove_attribute_ns(element, None, &attribute.local_name))?;
        if let Some(cell) = wrapper.cell {
            self.dom_attr_detach(cell, value)?;
        }
        self.dom_attribute_map_refresh(map, element)?;
        Ok(wrapper)
    }

    /// `NamedNodeMap.removeNamedItemNS(namespace, localName)`.
    pub(crate) fn dom_attribute_map_remove_named_item_ns(
        &mut self,
        this: Val<'gc>,
        namespace: Val<'gc>,
        local_name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (map, element) = self.dom_attribute_map_element(this)?;
        let namespace = self.dom_namespace_argument(namespace)?;
        let local_name = self.to_string(local_name)?;
        let names = self.dom_host_call(|host| host.attribute_names_ns(element))?;
        let found = names
            .iter()
            .find(|attribute| {
                attribute.namespace == namespace && attribute.local_name == local_name
            })
            .cloned();
        let Some(attribute) = found else {
            return Err(self.dom_exception("NotFoundError", "no attribute with that name"));
        };
        let wrapper = self.dom_wrap_attribute(element, &attribute)?;
        let value = self
            .dom_host_call(|host| {
                host.get_attribute_ns(
                    element,
                    attribute.namespace.as_deref(),
                    &attribute.local_name,
                )
            })?
            .unwrap_or_default();
        self.dom_host_call(|host| {
            host.remove_attribute_ns(
                element,
                attribute.namespace.as_deref(),
                &attribute.local_name,
            )
        })?;
        if let Some(cell) = wrapper.cell {
            self.dom_attr_detach(cell, value)?;
        }
        self.dom_attribute_map_refresh(map, element)?;
        Ok(wrapper)
    }

    /// `Attr.name`, WHATWG DOM §4.9.
    pub(crate) fn dom_attr_name(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_attr_cell(this)?;
        let name = self.scope.get(cell).map_err(fail_gc)?.name().to_owned();
        self.new_string(&name)
    }

    /// `Attr.localName`, WHATWG DOM §4.9.
    pub(crate) fn dom_attr_local_name(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_attr_cell(this)?;
        let parts = self.dom_attr_parts(cell)?;
        self.new_string(&parts.local_name)
    }

    /// `Attr.prefix`, WHATWG DOM §4.9.
    pub(crate) fn dom_attr_prefix(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_attr_cell(this)?;
        let parts = self.dom_attr_parts(cell)?;
        match parts.prefix {
            Some(prefix) => self.new_string(&prefix),
            None => Ok(Val::null()),
        }
    }

    /// `Attr.namespaceURI`, WHATWG DOM §4.9.
    pub(crate) fn dom_attr_namespace_uri(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_attr_cell(this)?;
        let parts = self.dom_attr_parts(cell)?;
        match parts.namespace {
            Some(namespace) => self.new_string(&namespace),
            None => Ok(Val::null()),
        }
    }

    /// `Attr.value` getter, WHATWG DOM §4.9.
    pub(crate) fn dom_attr_value(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_attr_cell(this)?;
        let parts = self.dom_attr_parts(cell)?;
        let value = self.dom_attr_current_value(&parts)?;
        self.new_string(&value)
    }

    /// `Attr.value` setter, WHATWG DOM §4.9. An attached attribute writes
    /// through the host; one whose element dropped it falls back to owning the
    /// value.
    pub(crate) fn dom_attr_set_value(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_attr_cell(this)?;
        let value = self.to_string(value)?;
        let parts = self.dom_attr_parts(cell)?;
        if self.dom_attr_present(&parts)? {
            let element = self.dom_attr_element(&parts).unwrap_or_default();
            self.dom_host_call(|host| {
                host.set_attribute_ns(element, parts.namespace.as_deref(), &parts.name, &value)
            })?;
        } else {
            self.dom_attr_detach(cell, value)?;
        }
        Ok(Val::undef())
    }

    /// `Attr.ownerElement`, WHATWG DOM §4.9: the owning element or `null`.
    pub(crate) fn dom_attr_owner_element(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_attr_cell(this)?;
        let parts = self.dom_attr_parts(cell)?;
        if !self.dom_attr_present(&parts)? {
            return Ok(Val::null());
        }
        match self.dom_attr_element(&parts) {
            Some(element) => self.dom_wrap(element),
            None => Ok(Val::null()),
        }
    }

    /// `Attr.specified`, WHATWG DOM §4.9. Every attribute in this host was
    /// explicitly created, so it is always `true`.
    pub(crate) fn dom_attr_specified(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_attr_cell(this)?;
        Ok(Val::bool(true))
    }
}
