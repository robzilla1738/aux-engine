//! HTML collection and list interfaces beyond the core DOM collections:
//! `HTMLOptionsCollection`, `HTMLAllCollection`, `RadioNodeList`, and
//! `DOMStringList`.
//!
//! Spec: WHATWG HTML §4.2.1 (`HTMLAllCollection`, use the `all` property on
//! `Document`), §4.10.4 (`RadioNodeList`), §4.10.7
//! (`HTMLOptionsCollection`), §2.7 (`DOMStringList`), and §7.2.4
//! (`Location.ancestorOrigins`).

use std::collections::HashSet;

use ae_gc::{Gc, GcError, GcScope};

use super::exec_run::fail_gc;
use super::{Fail, Interp, PKey, Val, host};
use crate::cell::{JsCell, KIND_DOM_COLLECTION};
use crate::native::{
    DOM_HTML_ALL_COLLECTION_PROTO_ROOT, DOM_HTML_COLLECTION_PROTO_ROOT,
    DOM_HTML_OPTIONS_COLLECTION_PROTO_ROOT, DOM_NODE_LIST_PROTO_ROOT,
    DOM_RADIO_NODE_LIST_PROTO_ROOT, DOM_STRING_LIST_PROTO_ROOT, Method, def_brand,
    def_dom_accessor, def_dom_attribute, def_gc, def_interface, install_enumerable, ordinary,
    set_proto,
};

const HTML_NAMESPACE_URI: &str = "http://www.w3.org/1999/xhtml";

/// `primitive_id` marks the four custom collection kinds on
/// `KIND_DOM_COLLECTION` cells. NodeList/HTMLCollection use 0/1/2/3.
const PRIMITIVE_OPTIONS: u32 = 1;
const PRIMITIVE_ALL: u32 = 7;
const PRIMITIVE_RADIO: u32 = 6;
const PRIMITIVE_STRING_LIST: u32 = 5;

/// `HTMLOptionsCollection.length` setter.
pub(crate) const N_COLL_OPTIONS_LENGTH_SET: u32 = 5700;
/// `HTMLOptionsCollection.add(element, before)`.
pub(crate) const N_COLL_OPTIONS_ADD: u32 = 5701;
/// `HTMLOptionsCollection.remove(index)`.
pub(crate) const N_COLL_OPTIONS_REMOVE: u32 = 5702;
/// `HTMLOptionsCollection.selectedIndex` getter.
pub(crate) const N_COLL_OPTIONS_SELECTED_INDEX: u32 = 5703;
/// `HTMLOptionsCollection.selectedIndex` setter.
pub(crate) const N_COLL_OPTIONS_SELECTED_INDEX_SET: u32 = 5704;
/// `RadioNodeList.value` getter.
pub(crate) const N_COLL_RADIO_VALUE: u32 = 5705;
/// `RadioNodeList.value` setter.
pub(crate) const N_COLL_RADIO_VALUE_SET: u32 = 5706;
/// `HTMLAllCollection.namedItem(name)`.
pub(crate) const N_COLL_ALL_NAMED_ITEM: u32 = 5707;
/// `HTMLAllCollection.item(nameOrIndex)`.
pub(crate) const N_COLL_ALL_ITEM: u32 = 5708;
/// `DOMStringList.length`.
pub(crate) const N_COLL_STRING_LENGTH: u32 = 5709;
/// `DOMStringList.item(index)`.
pub(crate) const N_COLL_STRING_ITEM: u32 = 5710;
/// `DOMStringList.contains(string)`.
pub(crate) const N_COLL_STRING_CONTAINS: u32 = 5711;
/// `Document.all` getter.
pub(crate) const N_COLL_DOCUMENT_ALL: u32 = 5712;

/// Whether `id` belongs to this collections extension module.
pub(crate) fn owns(id: u32) -> bool {
    (N_COLL_OPTIONS_LENGTH_SET..=N_COLL_DOCUMENT_ALL).contains(&id)
}

/// Dispatches the collection-extension native calls.
pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let arg = |index: usize| args.get(index).copied().unwrap_or_else(Val::undef);
    match id {
        N_COLL_OPTIONS_LENGTH_SET => vm.coll_options_length_set(this, arg(0)),
        N_COLL_OPTIONS_ADD => vm.coll_options_add(this, args),
        N_COLL_OPTIONS_REMOVE => vm.coll_options_remove(this, arg(0)),
        N_COLL_OPTIONS_SELECTED_INDEX => vm.coll_options_selected_index(this),
        N_COLL_OPTIONS_SELECTED_INDEX_SET => vm.coll_options_set_selected_index(this, arg(0)),
        N_COLL_RADIO_VALUE => vm.coll_radio_value(this),
        N_COLL_RADIO_VALUE_SET => vm.coll_set_radio_value(this, arg(0)),
        N_COLL_ALL_NAMED_ITEM => vm.coll_all_named_item(this, arg(0)),
        N_COLL_ALL_ITEM => vm.coll_all_item(this, args),
        N_COLL_STRING_LENGTH => vm.coll_string_length(this),
        N_COLL_STRING_ITEM => vm.coll_string_item(this, arg(0)),
        N_COLL_STRING_CONTAINS => vm.coll_string_contains(this, arg(0)),
        N_COLL_DOCUMENT_ALL => vm.coll_document_all(this),
        _ => Err(host("unknown collections extension native id")),
    }
}

/// Prototypes created by [`install`].
pub(crate) struct InstalledCollections<'gc> {
    pub html_options_collection_proto: Gc<'gc, JsCell>,
    pub html_all_collection_proto: Gc<'gc, JsCell>,
    pub radio_node_list_proto: Gc<'gc, JsCell>,
    pub string_list_proto: Gc<'gc, JsCell>,
}

/// Installs the collection interfaces and `Document.prototype.all`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn install<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    document_proto: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    node_list_proto: Gc<'gc, JsCell>,
    node_list_ctor: Gc<'gc, JsCell>,
    html_collection_proto: Gc<'gc, JsCell>,
    html_collection_ctor: Gc<'gc, JsCell>,
) -> Result<InstalledCollections<'gc>, GcError> {
    // HTMLOptionsCollection : HTMLCollection
    let options_proto = ordinary(scope)?;
    set_proto(scope, options_proto, html_collection_proto)?;
    def_brand(scope, options_proto, string_proto, "HTMLOptionsCollection")?;
    def_dom_accessor(
        scope,
        options_proto,
        "length",
        crate::native::N_DOM_COLLECTION_LENGTH,
        Some(N_COLL_OPTIONS_LENGTH_SET),
        function_proto,
    )?;
    def_dom_accessor(
        scope,
        options_proto,
        "selectedIndex",
        N_COLL_OPTIONS_SELECTED_INDEX,
        Some(N_COLL_OPTIONS_SELECTED_INDEX_SET),
        function_proto,
    )?;
    install_enumerable(
        scope,
        options_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "add",
                id: N_COLL_OPTIONS_ADD,
                length: 1,
            },
            Method {
                name: "remove",
                id: N_COLL_OPTIONS_REMOVE,
                length: 1,
            },
        ],
    )?;
    let options_ctor = def_interface(
        scope,
        "HTMLOptionsCollection",
        options_proto,
        function_proto,
        Some(html_collection_ctor),
    )?;
    def_gc(
        scope,
        global,
        "HTMLOptionsCollection",
        options_ctor,
        true,
        false,
        true,
    )?;

    // HTMLAllCollection (no inheritance).
    let all_proto = ordinary(scope)?;
    set_proto(scope, all_proto, object_proto)?;
    def_brand(scope, all_proto, string_proto, "HTMLAllCollection")?;
    def_dom_attribute(
        scope,
        all_proto,
        "length",
        crate::native::N_DOM_COLLECTION_LENGTH,
        function_proto,
    )?;
    install_enumerable(
        scope,
        all_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "namedItem",
                id: N_COLL_ALL_NAMED_ITEM,
                length: 1,
            },
            Method {
                name: "item",
                id: N_COLL_ALL_ITEM,
                length: 0,
            },
        ],
    )?;
    let all_ctor = def_interface(scope, "HTMLAllCollection", all_proto, function_proto, None)?;
    def_gc(
        scope,
        global,
        "HTMLAllCollection",
        all_ctor,
        true,
        false,
        true,
    )?;
    def_dom_attribute(
        scope,
        document_proto,
        "all",
        N_COLL_DOCUMENT_ALL,
        function_proto,
    )?;

    // RadioNodeList : NodeList
    let radio_proto = ordinary(scope)?;
    set_proto(scope, radio_proto, node_list_proto)?;
    def_brand(scope, radio_proto, string_proto, "RadioNodeList")?;
    def_dom_accessor(
        scope,
        radio_proto,
        "value",
        N_COLL_RADIO_VALUE,
        Some(N_COLL_RADIO_VALUE_SET),
        function_proto,
    )?;
    let radio_ctor = def_interface(
        scope,
        "RadioNodeList",
        radio_proto,
        function_proto,
        Some(node_list_ctor),
    )?;
    def_gc(
        scope,
        global,
        "RadioNodeList",
        radio_ctor,
        true,
        false,
        true,
    )?;

    // DOMStringList.
    let string_list_proto = ordinary(scope)?;
    set_proto(scope, string_list_proto, object_proto)?;
    def_brand(scope, string_list_proto, string_proto, "DOMStringList")?;
    def_dom_attribute(
        scope,
        string_list_proto,
        "length",
        N_COLL_STRING_LENGTH,
        function_proto,
    )?;
    install_enumerable(
        scope,
        string_list_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "item",
                id: N_COLL_STRING_ITEM,
                length: 1,
            },
            Method {
                name: "contains",
                id: N_COLL_STRING_CONTAINS,
                length: 1,
            },
        ],
    )?;
    let string_list_ctor = def_interface(
        scope,
        "DOMStringList",
        string_list_proto,
        function_proto,
        None,
    )?;
    def_gc(
        scope,
        global,
        "DOMStringList",
        string_list_ctor,
        true,
        false,
        true,
    )?;

    let _ = DOM_NODE_LIST_PROTO_ROOT;
    Ok(InstalledCollections {
        html_options_collection_proto: options_proto,
        html_all_collection_proto: all_proto,
        radio_node_list_proto: radio_proto,
        string_list_proto,
    })
}

impl<'gc> Interp<'gc> {
    fn collection_primitive(&self, cell: Gc<'gc, JsCell>) -> Result<u32, Fail<'gc>> {
        Ok(self.scope.get(cell).map_err(fail_gc)?.primitive_id())
    }

    fn collection_kind_cell(
        &mut self,
        this: Val<'gc>,
        primitive: u32,
    ) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_COLLECTION || self.collection_primitive(cell)? != primitive
        {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    fn options_select_wrapper(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_COLLECTION {
            return Err(self.type_error("Illegal invocation"));
        }
        let select = self.get_str(this, "\0select")?;
        if self.is_undefined(select) || self.is_null(select) {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(select)
    }

    /// Builds an `HTMLOptionsCollection` over `select_wrapper` and its current
    /// options.
    pub(crate) fn collections_options_collection(
        &mut self,
        select_wrapper: Val<'gc>,
        handles: &[u64],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let value = self.dom_collection(
            handles,
            DOM_HTML_OPTIONS_COLLECTION_PROTO_ROOT,
            PRIMITIVE_OPTIONS,
        )?;
        if let Some(cell) = value.cell {
            self.def_val(
                cell,
                &PKey::Str("\0select".into()),
                select_wrapper,
                false,
                false,
                false,
            )?;
            self.collections_define_named(cell, handles)?;
        }
        Ok(value)
    }

    /// Builds a `RadioNodeList` over `handles`.
    pub(crate) fn collections_radio_node_list(
        &mut self,
        handles: &[u64],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_collection(handles, DOM_RADIO_NODE_LIST_PROTO_ROOT, PRIMITIVE_RADIO)
    }

    /// Builds a `DOMStringList` snapshot.
    pub(crate) fn collections_string_list(
        &mut self,
        values: &[String],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let units: Vec<Vec<u16>> = values
            .iter()
            .map(|value| value.encode_utf16().collect())
            .collect();
        self.collections_string_list_units(&units)
    }

    /// [`Self::collections_string_list`] from exact code units.
    pub(crate) fn collections_string_list_units(
        &mut self,
        values: &[Vec<u16>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_STRING_LIST_PROTO_ROOT)
            .map_err(fail_gc)?;
        let items = self.new_array()?;
        let mut strings = Vec::with_capacity(values.len());
        for (index, text) in values.iter().enumerate() {
            let string = self.new_string_units(text)?;
            self.set_str(items, &index.to_string(), string, false)?;
            strings.push(string);
        }
        let items_cell = items
            .cell
            .ok_or_else(|| host("DOMStringList items are not an object"))?;
        let length = u32::try_from(values.len()).unwrap_or(u32::MAX);
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_COLLECTION);
            cell.set_proto(token.field(proto));
            cell.set_target(token.field(items_cell));
            cell.set_length(f64::from(length));
            cell.set_primitive_id(PRIMITIVE_STRING_LIST);
            cell
        })?;
        for (index, string) in strings.into_iter().enumerate() {
            let key = PKey::Index(u32::try_from(index).unwrap_or(u32::MAX));
            self.def_val(cell, &key, string, false, true, true)?;
        }
        Ok(Val::from_cell(cell))
    }

    /// `Document.all` collection over every element in the document tree.
    fn coll_document_all(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let handles = self.collections_elements_under(document)?;
        let value =
            self.dom_collection(&handles, DOM_HTML_ALL_COLLECTION_PROTO_ROOT, PRIMITIVE_ALL)?;
        if let Some(cell) = value.cell {
            self.collections_define_named(cell, &handles)?;
        }
        Ok(value)
    }

    fn collections_elements_under(&mut self, root: u64) -> Result<Vec<u64>, Fail<'gc>> {
        let mut found = Vec::new();
        let mut stack = self.dom_host_call(|host| host.child_nodes(root))?;
        stack.reverse();
        let mut seen = HashSet::new();
        while let Some(node) = stack.pop() {
            if !seen.insert(node) {
                continue;
            }
            if self.dom_host_call(|host| host.node_type(node))? == 1 {
                found.push(node);
            }
            let mut children = self.dom_host_call(|host| host.child_nodes(node))?;
            children.reverse();
            stack.extend(children);
        }
        Ok(found)
    }

    fn collections_define_named(
        &mut self,
        cell: Gc<'gc, JsCell>,
        handles: &[u64],
    ) -> Result<(), Fail<'gc>> {
        let mut seen = HashSet::new();
        for handle in handles {
            let id = self
                .dom_host_call(|host| host.get_attribute(*handle, "id"))?
                .unwrap_or_default();
            let name = self
                .dom_host_call(|host| host.get_attribute(*handle, "name"))?
                .unwrap_or_default();
            let mut candidates = Vec::new();
            if !id.is_empty() {
                candidates.push(id);
            }
            if !name.is_empty() {
                let namespace = self.dom_host_call(|host| host.namespace_uri(*handle))?;
                if namespace.as_deref() == Some(HTML_NAMESPACE_URI) {
                    candidates.push(name);
                }
            }
            for candidate in candidates {
                if matches!(
                    candidate.as_str(),
                    "length"
                        | "item"
                        | "namedItem"
                        | "constructor"
                        | "add"
                        | "remove"
                        | "selectedIndex"
                ) || candidate.parse::<u32>().is_ok()
                {
                    continue;
                }
                if !seen.insert(candidate.clone()) {
                    continue;
                }
                let wrapper = self.dom_wrap(*handle)?;
                self.def_val(
                    cell,
                    &PKey::Str(candidate.into()),
                    wrapper,
                    false,
                    false,
                    true,
                )?;
            }
        }
        Ok(())
    }

    fn collections_refresh(
        &mut self,
        cell: Gc<'gc, JsCell>,
        handles: &[u64],
    ) -> Result<(), Fail<'gc>> {
        let items = self.new_array()?;
        let mut wrappers = Vec::with_capacity(handles.len());
        for (index, handle) in handles.iter().enumerate() {
            let wrapper = self.dom_wrap(*handle)?;
            self.set_str(items, &index.to_string(), wrapper, false)?;
            wrappers.push(wrapper);
        }
        let items_cell = items
            .cell
            .ok_or_else(|| host("collection items are not an object"))?;
        let length = u32::try_from(wrappers.len()).unwrap_or(u32::MAX);
        self.scope
            .mutate_cell(cell, |cell, token| {
                cell.set_target(token.field(items_cell));
                cell.set_length(f64::from(length));
            })
            .map_err(fail_gc)?;
        self.scope
            .mutate_cell(cell, |cell, _| {
                cell.retain_props(|prop| {
                    !matches!(&prop.key, crate::cell::Key::Str(name) if name.parse::<u32>().is_ok())
                });
            })
            .map_err(fail_gc)?;
        for (index, wrapper) in wrappers.into_iter().enumerate() {
            let key = PKey::Index(u32::try_from(index).unwrap_or(u32::MAX));
            self.def_val(cell, &key, wrapper, false, true, true)?;
        }
        Ok(())
    }

    fn coll_options_length_set(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let select = self.options_select_wrapper(this)?;
        let handle = self.dom_element_handle(select)?;
        let new_len = self.dom_unsigned_long(value)?;
        self.forms_set_select_length_handle(handle, new_len)?;
        let options = self.select_options(handle)?;
        if let Some(cell) = this.cell {
            self.collections_refresh(cell, &options)?;
        }
        Ok(Val::undef())
    }

    fn coll_options_add(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let select = self.options_select_wrapper(this)?;
        let element = args.first().copied().unwrap_or_else(Val::undef);
        let before = args.get(1).copied().unwrap_or_else(Val::undef);
        self.dom_select_add(select, element, before, args.len())?;
        let handle = self.dom_element_handle(select)?;
        let options = self.select_options(handle)?;
        if let Some(cell) = this.cell {
            self.collections_refresh(cell, &options)?;
        }
        Ok(Val::undef())
    }

    fn coll_options_remove(
        &mut self,
        this: Val<'gc>,
        index: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let select = self.options_select_wrapper(this)?;
        self.dom_select_remove(select, index, 1)?;
        let handle = self.dom_element_handle(select)?;
        let options = self.select_options(handle)?;
        if let Some(cell) = this.cell {
            self.collections_refresh(cell, &options)?;
        }
        Ok(Val::undef())
    }

    fn coll_options_selected_index(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let select = self.options_select_wrapper(this)?;
        self.dom_select_selected_index(select)
    }

    fn coll_options_set_selected_index(
        &mut self,
        this: Val<'gc>,
        index: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let select = self.options_select_wrapper(this)?;
        self.dom_set_select_selected_index(select, index)
    }

    fn radio_handles(&mut self, this: Val<'gc>) -> Result<Vec<u64>, Fail<'gc>> {
        let cell = self.collection_kind_cell(this, PRIMITIVE_RADIO)?;
        Ok(self.dom_collection_handles(cell)?.to_vec())
    }

    fn coll_radio_value(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handles = self.radio_handles(this)?;
        for handle in handles {
            let local = self.dom_host_call(|host| host.local_name(handle))?;
            if local != "input" {
                continue;
            }
            let type_name = self
                .dom_host_call(|host| host.get_attribute(handle, "type"))?
                .unwrap_or_default()
                .to_ascii_lowercase();
            if type_name != "radio" {
                continue;
            }
            let wrapper = self.dom_wrap(handle)?;
            let checked = self.dom_input_checked(wrapper)?;
            if self.to_boolean(checked)? {
                return self.dom_control_value(wrapper);
            }
        }
        self.new_string("")
    }

    fn coll_set_radio_value(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handles = self.radio_handles(this)?;
        let target = self.to_string(value)?;
        let mut matched = false;
        for handle in handles {
            let local = self.dom_host_call(|host| host.local_name(handle))?;
            if local != "input" {
                continue;
            }
            let type_name = self
                .dom_host_call(|host| host.get_attribute(handle, "type"))?
                .unwrap_or_default()
                .to_ascii_lowercase();
            if type_name != "radio" {
                continue;
            }
            let wrapper = self.dom_wrap(handle)?;
            let current = self.dom_control_value(wrapper)?;
            let current = self.to_string(current)?;
            let should_check = !matched && current == target;
            if should_check {
                matched = true;
            }
            self.dom_set_input_checked(wrapper, Val::bool(should_check))?;
        }
        Ok(Val::undef())
    }

    fn coll_all_named_item(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.collection_kind_cell(this, PRIMITIVE_ALL)?;
        let target = self.to_string(name)?;
        if target.is_empty() {
            return Ok(Val::null());
        }
        let handles = self.dom_collection_handles(cell)?;
        let mut matches = Vec::new();
        for &handle in handles.iter() {
            let id = self.dom_host_call(|host| host.get_attribute(handle, "id"))?;
            let mut matched = id.as_deref() == Some(target.as_str());
            if !matched {
                let namespace = self.dom_host_call(|host| host.namespace_uri(handle))?;
                if namespace.as_deref() == Some(HTML_NAMESPACE_URI) {
                    let name_attr =
                        self.dom_host_call(|host| host.get_attribute(handle, "name"))?;
                    matched = name_attr.as_deref() == Some(target.as_str());
                }
            }
            if matched {
                matches.push(handle);
            }
        }
        match matches.len() {
            0 => Ok(Val::null()),
            1 => self.dom_wrap(matches[0]),
            _ => self.dom_collection(&matches, DOM_HTML_COLLECTION_PROTO_ROOT, 1),
        }
    }

    fn coll_all_item(&mut self, this: Val<'gc>, args: &[Val<'gc>]) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.collection_kind_cell(this, PRIMITIVE_ALL)?;
        let Some(&arg) = args.first() else {
            return Ok(Val::null());
        };
        if self.is_undefined(arg) {
            return Ok(Val::null());
        }
        let text = self.to_string(arg)?;
        if let Ok(index) = text.parse::<u32>() {
            let handles = self.dom_collection_handles(cell)?;
            return match handles.get(index as usize) {
                Some(handle) => self.dom_wrap(*handle),
                None => Ok(Val::null()),
            };
        }
        self.coll_all_named_item(this, arg)
    }

    fn string_list_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        self.collection_kind_cell(this, PRIMITIVE_STRING_LIST)
    }

    fn coll_string_length(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.string_list_cell(this)?;
        let items = self.dom_collection_items(this)?;
        let length = self.length_of(items)?;
        Ok(Val::number(length.max(0.0)))
    }

    fn coll_string_item(&mut self, this: Val<'gc>, index: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.string_list_cell(this)?;
        let items = self.dom_collection_items(this)?;
        let index = self.dom_unsigned_long(index)?;
        let length = self.length_of(items)?;
        if f64::from(index) >= length {
            return Ok(Val::null());
        }
        self.get_index(items, index)
    }

    fn coll_string_contains(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.string_list_cell(this)?;
        let items = self.dom_collection_items(this)?;
        let target = self.to_string(value)?;
        let length = self.length_of(items)?;
        let count = u32::try_from(length.max(0.0) as u64).unwrap_or(0);
        for index in 0..count {
            let entry = self.get_index(items, index)?;
            if self.to_string(entry)? == target {
                return Ok(Val::bool(true));
            }
        }
        Ok(Val::bool(false))
    }
}
