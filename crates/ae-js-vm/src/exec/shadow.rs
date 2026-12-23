//! Shadow trees inside the interpreter.
//!
//! Spec: WHATWG DOM §4.8 (`ShadowRoot`, attach a shadow root) and §4.4
//! (`Node.getRootNode`). The host owns the tree: the VM converts the
//! `ShadowRootInit` dictionary, validates the enum members, and brands the
//! receiver, while [`DomHost::attach_shadow`] decides whether the element may
//! host a root. A shadow root's `parentNode` is `null`, so
//! [`DomHost::shadow_root_info`] is the only way the VM can cross from a shadow
//! tree back to its host for `getRootNode({composed:true})`.
//!
//! Wrappers created here are ordinary [`KIND_DOM_NODE`] cells, so a `ShadowRoot`
//! is a real node wrapper: `appendChild`, `childNodes`, `textContent`,
//! `addEventListener`, and the `ParentNode` queries all work through the
//! `DocumentFragment.prototype` chain. The wrapper is cached in the hidden
//! handle cache under the same key [`super::dom::Interp::dom_wrap`] uses, so the
//! root keeps one JavaScript identity. The host computes slot distribution
//! from the reflected `name` and `slot` attributes at render time.

use ae_gc::Gc;

use super::exec_run::fail_gc;
use super::{Fail, Interp, PKey, Val};
use crate::ShadowRootInfo;
use crate::cell::{JsCell, KIND_DOM_NODE};
use crate::native::{DOM_CACHE_ROOT, DOM_SHADOW_ROOT_PROTO_ROOT};

const NODE_TYPE_ELEMENT: u16 = 1;

impl<'gc> Interp<'gc> {
    /// Wraps `handle` as a `ShadowRoot`, returning the cached wrapper when one
    /// already exists.
    ///
    /// Spec: WHATWG DOM §4.8. The wrapper is a normal node wrapper whose
    /// prototype is `ShadowRoot.prototype`, and it shares the node-wrapper cache
    /// key so every path to the same root returns the same object.
    pub(crate) fn dom_shadow_wrap(&mut self, handle: u64) -> Result<Val<'gc>, Fail<'gc>> {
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
            .handle_from_named_root::<JsCell>(DOM_SHADOW_ROOT_PROTO_ROOT)
            .map_err(fail_gc)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_NODE);
            cell.set_proto(token.field(proto));
            cell.set_text(handle.to_string());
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

    /// The handle stored in a node wrapper, without the brand check.
    fn dom_shadow_cell_handle(&mut self, cell: Gc<'gc, JsCell>) -> Result<u64, Fail<'gc>> {
        let text = self.scope.get(cell).map_err(fail_gc)?.text().to_owned();
        text.parse::<u64>()
            .map_err(|_| super::host("DOM wrapper holds a corrupt handle"))
    }

    /// The receiver's handle as an element, with the Web IDL brand check.
    fn dom_shadow_element(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let handle = self.dom_handle(this)?;
        if self.dom_host_call(|host| host.node_type(handle))? != NODE_TYPE_ELEMENT {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(handle)
    }

    /// The receiver as a shadow root: its handle and host-reported identity.
    ///
    /// Spec: WHATWG DOM §4.8. Every `ShadowRoot` member brands the receiver as a
    /// node *and* as a shadow root, so a `DocumentFragment` or element receiver
    /// is `Illegal invocation`.
    pub(crate) fn dom_shadow_receiver(
        &mut self,
        this: Val<'gc>,
    ) -> Result<(u64, ShadowRootInfo), Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_NODE {
            return Err(self.type_error("Illegal invocation"));
        }
        let handle = self.dom_shadow_cell_handle(cell)?;
        match self.dom_host_call(|host| host.shadow_root_info(handle))? {
            Some(info) => Ok((handle, info)),
            None => Err(self.type_error("Illegal invocation")),
        }
    }

    /// Converts a Web IDL dictionary argument: `null`/`undefined` is the empty
    /// dictionary, a non-object is a `TypeError`.
    fn dom_shadow_dictionary(&mut self, value: Val<'gc>) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        if self.is_nullish(value) {
            return Ok(None);
        }
        if self.is_object(value)? {
            return Ok(Some(value));
        }
        Err(self.type_error("The ShadowRootInit argument is not an object"))
    }

    /// Reads one dictionary member, with `undefined` meaning "not present".
    fn dom_shadow_member(
        &mut self,
        dictionary: Option<Val<'gc>>,
        name: &str,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        let Some(dictionary) = dictionary else {
            return Ok(None);
        };
        let value = self.get_str(dictionary, name)?;
        if self.is_undefined(value) {
            return Ok(None);
        }
        Ok(Some(value))
    }

    /// Reads a Web IDL enumeration member: stringify, then require one of
    /// `allowed`, otherwise `TypeError`.
    fn dom_shadow_enum(
        &mut self,
        dictionary: Option<Val<'gc>>,
        name: &str,
        type_name: &str,
        allowed: &[&str],
    ) -> Result<Option<String>, Fail<'gc>> {
        let Some(value) = self.dom_shadow_member(dictionary, name)? else {
            return Ok(None);
        };
        let text = self.to_string(value)?;
        if !allowed.contains(&text.as_str()) {
            return Err(self.type_error(&format!(
                "The provided value '{text}' is not a valid enum value of type {type_name}"
            )));
        }
        Ok(Some(text))
    }

    /// `Element.attachShadow(init)`.
    ///
    /// Spec: WHATWG DOM §4.8. `mode` is required; `delegatesFocus` defaults to
    /// `false`; `slotAssignment` defaults to `"named"`. The host rejects an
    /// element that cannot host a shadow tree or already has a root with
    /// `NotSupportedError`.
    pub(crate) fn dom_attach_shadow(
        &mut self,
        this: Val<'gc>,
        init: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_shadow_element(this)?;
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let dictionary = self.dom_shadow_dictionary(init)?;
        let mode = self
            .dom_shadow_enum(dictionary, "mode", "ShadowRootMode", &["open", "closed"])?
            .ok_or_else(|| self.type_error("Required member mode is undefined"))?;
        let delegates_focus = match self.dom_shadow_member(dictionary, "delegatesFocus")? {
            Some(value) => self.to_boolean(value)?,
            None => false,
        };
        let slot_assignment = self
            .dom_shadow_enum(
                dictionary,
                "slotAssignment",
                "SlotAssignmentMode",
                &["named", "manual"],
            )?
            .unwrap_or_else(|| "named".to_owned());
        let serializable = match self.dom_shadow_member(dictionary, "serializable")? {
            Some(value) => self.to_boolean(value)?,
            None => false,
        };
        let clonable = match self.dom_shadow_member(dictionary, "clonable")? {
            Some(value) => self.to_boolean(value)?,
            None => false,
        };
        let root = self.dom_host_call(|host| {
            host.attach_shadow(
                element,
                &mode,
                delegates_focus,
                &slot_assignment,
                serializable,
                clonable,
            )
        })?;
        self.dom_shadow_wrap(root)
    }

    /// `Element.shadowRoot`: the open root, or `null`.
    ///
    /// Spec: WHATWG DOM §4.8. A closed root stays hidden, so the host answers
    /// `None` for it.
    pub(crate) fn dom_shadow_root(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_shadow_element(this)?;
        match self.dom_host_call(|host| host.shadow_root(element))? {
            Some(root) => self.dom_shadow_wrap(root),
            None => Ok(Val::null()),
        }
    }

    /// `Node.getRootNode(options)`.
    ///
    /// Spec: WHATWG DOM §4.4. Without `composed`, the walk stops at the root of
    /// the node's own tree (a shadow root for a node inside a shadow tree).
    /// With `composed: true` it continues through the shadow-including chain to
    /// the document. The returned node keeps its normal wrapper identity.
    pub(crate) fn dom_get_root_node(
        &mut self,
        this: Val<'gc>,
        options: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let mut node = self.dom_handle(this)?;
        let dictionary = self.dom_shadow_dictionary(options)?;
        let composed = match self.dom_shadow_member(dictionary, "composed")? {
            Some(value) => self.to_boolean(value)?,
            None => false,
        };
        loop {
            if let Some(parent) = self.dom_host_call(|host| host.parent(node))? {
                node = parent;
                continue;
            }
            if !composed {
                break;
            }
            let Some(info) = self.dom_host_call(|host| host.shadow_root_info(node))? else {
                break;
            };
            node = info.host;
        }
        if self
            .dom_host_call(|host| host.shadow_root_info(node))?
            .is_some()
        {
            self.dom_shadow_wrap(node)
        } else {
            self.dom_wrap(node)
        }
    }

    /// `ShadowRoot.host`.
    pub(crate) fn dom_shadow_host(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let (_, info) = self.dom_shadow_receiver(this)?;
        self.dom_wrap(info.host)
    }

    /// `ShadowRoot.mode`.
    pub(crate) fn dom_shadow_mode(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let (_, info) = self.dom_shadow_receiver(this)?;
        self.new_string(&info.mode)
    }

    /// `ShadowRoot.slotAssignment`.
    pub(crate) fn dom_shadow_slot_assignment(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (_, info) = self.dom_shadow_receiver(this)?;
        self.new_string(&info.slot_assignment)
    }

    /// `Element.assignedSlot` / `Text.assignedSlot` (WHATWG DOM §4.2.2).
    pub(crate) fn dom_assigned_slot(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_NODE {
            return Err(self.type_error("Illegal invocation"));
        }
        let handle = self.dom_shadow_cell_handle(cell)?;
        let kind = self.dom_host_call(|host| host.node_type(handle))?;
        if !matches!(kind, 1 | 3 | 4) {
            return Err(self.type_error("Illegal invocation"));
        }
        match self.dom_host_call(|host| host.assigned_slot_node(handle))? {
            Some(slot) => self.dom_wrap(slot),
            None => Ok(Val::null()),
        }
    }

    /// `ShadowRoot.delegatesFocus` (WHATWG DOM §4.8).
    pub(crate) fn dom_shadow_delegates_focus(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (_, info) = self.dom_shadow_receiver(this)?;
        Ok(Val::bool(info.delegates_focus))
    }

    /// `ShadowRoot.serializable` (WHATWG DOM §4.8).
    pub(crate) fn dom_shadow_serializable(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (_, info) = self.dom_shadow_receiver(this)?;
        Ok(Val::bool(info.serializable))
    }

    /// `ShadowRoot.clonable` (WHATWG DOM §4.8).
    pub(crate) fn dom_shadow_clonable(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let (_, info) = self.dom_shadow_receiver(this)?;
        Ok(Val::bool(info.clonable))
    }

    /// `ShadowRoot.innerHTML` getter.
    pub(crate) fn dom_shadow_inner_html(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let (root, _) = self.dom_shadow_receiver(this)?;
        let html = self.dom_host_call(|host| host.shadow_inner_html(root))?;
        self.new_string(&html)
    }

    /// `ShadowRoot.innerHTML` setter.
    pub(crate) fn dom_set_shadow_inner_html(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (root, _) = self.dom_shadow_receiver(this)?;
        let html = self.to_string(value)?;
        let mut roots = self.dom_host_call(|host| host.child_nodes(root))?;
        self.dom_host_call(|host| host.set_shadow_inner_html(root, &html))?;
        roots.push(root);
        self.ce_after_tree_mutation(Val::undef(), &roots)
    }

    fn dom_slot_element(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let element = self.dom_shadow_element(this)?;
        if self.dom_host_call(|host| host.local_name(element))? != "slot"
            || self
                .dom_host_call(|host| host.namespace_uri(element))?
                .as_deref()
                != Some(super::dom::HTML_NAMESPACE_URI)
        {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(element)
    }

    /// Spec: WHATWG HTML §4.12.4. `HTMLSlotElement.name` reflects the
    /// null-namespace name attribute. The empty string names the default slot.
    pub(crate) fn dom_slot_name(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_slot_element(this)?;
        let name = self
            .dom_host_call(|host| host.get_attribute_ns(element, None, "name"))?
            .unwrap_or_default();
        self.new_string(&name)
    }

    pub(crate) fn dom_set_slot_name(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_slot_element(this)?;
        let name = self.new_string("name")?;
        self.dom_set_attribute_ns_observed(this, Val::null(), name, value)
    }

    /// `HTMLSlotElement.prototype.assign(...nodes)` (WHATWG HTML §4.12.4).
    pub(crate) fn dom_slot_assign(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let slot = self.dom_slot_element(this)?;
        let mut nodes = Vec::with_capacity(args.len());
        for &arg in args {
            let handle = self.dom_node_argument(arg)?;
            let kind = self.dom_host_call(|host| host.node_type(handle))?;
            if !matches!(kind, 1 | 3) {
                return Err(
                    self.type_error("HTMLSlotElement.assign arguments must be Element or Text")
                );
            }
            nodes.push(handle);
        }
        self.dom_host_call(|host| host.assign_slot(slot, &nodes))?;
        Ok(Val::undef())
    }

    /// `HTMLSlotElement.prototype.assignedNodes(options)` and
    /// `HTMLSlotElement.prototype.assignedElements(options)` (WHATWG HTML §4.12.4).
    pub(crate) fn dom_slot_assigned(
        &mut self,
        this: Val<'gc>,
        options: Val<'gc>,
        elements_only: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let slot = self.dom_slot_element(this)?;
        let flatten = if self.is_undefined(options) || self.is_null(options) {
            false
        } else if self.is_object(options)? {
            let prop = self.get_str(options, "flatten")?;
            self.to_boolean(prop)?
        } else {
            return Err(self.type_error("AssignedNodesOptions must be an object"));
        };
        let handles = if elements_only {
            self.dom_host_call(|host| host.slot_assigned_elements(slot, flatten))?
        } else {
            self.dom_host_call(|host| host.slot_assigned_nodes(slot, flatten))?
        };
        let arr = self.new_array()?;
        for (idx, handle) in handles.into_iter().enumerate() {
            let wrapped = self.dom_wrap(handle)?;
            let idx_u32 = u32::try_from(idx).unwrap_or(u32::MAX);
            self.create_data_index(arr, idx_u32, wrapped)?;
        }
        Ok(arr)
    }

    /// `Element.slot` getter (WHATWG HTML §4.4): the null-namespace `slot`
    /// content attribute, or the empty string when absent. A namespaced
    /// `slot` never assigns (it is not the content attribute).
    pub(crate) fn dom_slot(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_shadow_element(this)?;
        let slot = self
            .dom_host_call(|host| host.get_attribute_ns(element, None, "slot"))?
            .unwrap_or_default();
        self.new_string(&slot)
    }

    /// `Element.slot` setter: an empty string removes the attribute, as the
    /// reflected-content-attribute rules require (WHATWG HTML §2.6.5).
    pub(crate) fn dom_set_slot(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_shadow_element(this)?;
        let slot = self.to_string(value)?;
        if slot.is_empty() {
            self.dom_host_call(|host| host.remove_attribute_ns(element, None, "slot"))?;
        } else {
            self.dom_host_call(|host| host.set_attribute_ns(element, None, "slot", &slot))?;
        }
        Ok(Val::undef())
    }

    /// `Element.prototype.setHTMLUnsafe(html)` and
    /// `ShadowRoot.prototype.setHTMLUnsafe(html)` (WHATWG HTML §13.2.6.4).
    pub(crate) fn dom_set_html_unsafe(
        &mut self,
        this: Val<'gc>,
        html: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let target = if let Ok((root, _)) = self.dom_shadow_receiver(this) {
            root
        } else {
            self.dom_shadow_element(this)?
        };
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let markup = self.to_string(html)?;
        self.dom_host_call(|host| host.set_html_unsafe(target, &markup))?;
        Ok(Val::undef())
    }

    /// `Document.parseHTMLUnsafe(html)` (WHATWG HTML §13.2.6.3).
    pub(crate) fn dom_parse_html_unsafe(
        &mut self,
        html: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let markup = self.to_string(html)?;
        let handle = self.dom_host_call(|host| host.parse_html_document(&markup))?;
        self.dom_wrap(handle)
    }
}
