//! Property and identifier access that needs no exotic behavior.
//!
//! Spec: ECMA-262 §10.1.8 (`OrdinaryGet`), §10.1.9 (`OrdinarySet`), §10.4.2
//! (array exotic objects), and §9.1.1.1 (declarative environment records).
//!
//! Almost every access a script makes ends on an ordinary object, an array, or
//! a function whose prototype chain holds nothing else. The general algorithms
//! ask each object on the chain a series of questions about exotic behavior,
//! and every question validates the same cell again. The routines here read a
//! chain with one validated access per object. They run no script and change
//! nothing until the outcome is certain; whenever an object could behave in any
//! way other than the plain one they answer `Defer`, and the caller runs the
//! general algorithm from the start.

use ae_gc::Gc;

use super::{is_length, is_named};
use crate::cell::{
    BIND_IMPORT, JsCell, KIND_ARRAY, KIND_BOOL, KIND_DATE, KIND_DOM_EVENT, KIND_DOM_EVENT_TARGET,
    KIND_DOM_NODE, KIND_ERROR, KIND_FUNCTION, KIND_GENERATOR, KIND_ITER, KIND_MAP, KIND_NUMBER,
    KIND_ORDINARY, KIND_PROMISE, KIND_SET, KIND_STRING, KIND_WEAKMAP, KIND_WEAKSET, Slot,
};
use crate::exec::exec_run::{
    element_edge, fail_gc, parse_key, prop_pos_pkey, prop_value_edge, write_slot,
};
use crate::exec::{CallMode, Fail, Interp, PKey, Val, host};

/// Longest prototype or scope chain read here. Longer chains, and therefore any
/// cycle, are left to the general walks and their visited sets.
const MAX_LINKS: usize = 32;

/// Outcome of a plain property read.
enum PlainRead<'gc> {
    /// A data property, an array element, or an array length.
    Value(Val<'gc>),
    /// An accessor property with this getter.
    Getter(Val<'gc>),
    /// No object on the chain has the property.
    Missing,
    /// The general algorithm has to answer.
    Defer,
}

/// What an object's own properties say about a write of `value` to `key`.
enum PlainOwn {
    /// A writable data property at this position.
    Property(usize),
    /// A writable array element.
    Element(u32),
    /// No own property.
    Absent,
    /// The general algorithm has to answer.
    Defer,
}

/// Whether own properties of this kind live only in the property list, plus the
/// element table and length of an array and the lazy name of a function.
fn stores_plain_properties(kind: u8) -> bool {
    matches!(
        kind,
        KIND_ORDINARY
            | KIND_FUNCTION
            | KIND_ARRAY
            | KIND_ERROR
            | KIND_DATE
            | KIND_MAP
            | KIND_SET
            | KIND_WEAKMAP
            | KIND_WEAKSET
            | KIND_PROMISE
            | KIND_ITER
            | KIND_NUMBER
            | KIND_BOOL
            | KIND_DOM_EVENT_TARGET
            | KIND_GENERATOR
            | KIND_DOM_EVENT
            | KIND_DOM_NODE
    )
}

/// Whether `object` can be asked about `key` by reading its tables alone.
///
/// A String wrapper, such as `String.prototype`, adds only `length` and its
/// indices to the property list (ECMA-262 §10.4.3).
fn is_plain_for(object: &JsCell, key: &PKey) -> bool {
    stores_plain_properties(object.kind())
        || (object.kind() == KIND_STRING
            && !object.is_primitive_string()
            && !matches!(key, PKey::Index(_))
            && !is_length(key))
}

/// Whether `key` names the function's own `name` while that property is still
/// implied by the cell instead of stored in the property list.
fn is_implied_name(object: &JsCell, key: &PKey) -> bool {
    object.kind() == KIND_FUNCTION && !object.fn_name_deleted() && is_named(key, "name")
}

fn plain_own(object: &JsCell, key: &PKey) -> PlainOwn {
    if !stores_plain_properties(object.kind()) {
        return PlainOwn::Defer;
    }
    let position = prop_pos_pkey(object, key);
    if object.kind() == KIND_ARRAY {
        if is_length(key) {
            return PlainOwn::Defer;
        }
        if let PKey::Index(index) = key {
            // A property at an index is an accessor that replaced an element.
            if position.is_some() {
                return PlainOwn::Defer;
            }
            return match object.elements_map().and_then(|map| map.get(*index)) {
                Some(element) if element.writable => PlainOwn::Element(*index),
                Some(_) => PlainOwn::Defer,
                None => PlainOwn::Absent,
            };
        }
    }
    match position.and_then(|at| object.props().get(at).map(|prop| (at, prop))) {
        Some((at, prop)) if prop.writable && !prop.accessor => PlainOwn::Property(at),
        Some(_) => PlainOwn::Defer,
        None if is_implied_name(object, key) => PlainOwn::Defer,
        None => PlainOwn::Absent,
    }
}

impl<'gc> Interp<'gc> {
    /// The value in `slot` of an object obtained from the current scope.
    pub(crate) fn read_slot(&self, slot: &Slot) -> Result<Val<'gc>, Fail<'gc>> {
        let target = self.scope.resolve_field(&slot.edge).map_err(fail_gc)?;
        Ok(target.map_or_else(|| Val::bits(slot.imm), Val::from_cell))
    }

    fn plain_read(&self, start: Gc<'gc, JsCell>, key: &PKey) -> Result<PlainRead<'gc>, Fail<'gc>> {
        let mut saw_global = false;
        let mut current = start;
        for link in 0..MAX_LINKS {
            saw_global |= current == self.global;
            let object = self.scope.get(current).map_err(fail_gc)?;
            if !is_plain_for(object, key) {
                return Ok(PlainRead::Defer);
            }
            let found = prop_pos_pkey(object, key).and_then(|at| object.props().get(at));
            if let Some(prop) = found
                && prop.accessor
            {
                let getter = self.scope.resolve_field(&prop.getter).map_err(fail_gc)?;
                return Ok(match getter {
                    Some(getter) => PlainRead::Getter(Val::from_cell(getter)),
                    None => PlainRead::Value(Val::undef()),
                });
            }
            if object.kind() == KIND_ARRAY {
                if is_length(key) {
                    return Ok(PlainRead::Value(Val::number(object.length())));
                }
                if let PKey::Index(index) = key
                    && let Some(element) = object.elements_map().and_then(|map| map.get(*index))
                {
                    return Ok(PlainRead::Value(self.read_slot(&element.slot)?));
                }
            }
            if let Some(prop) = found {
                return Ok(PlainRead::Value(self.read_slot(&prop.value)?));
            }
            // A function object answers an own-less `caller` itself, ahead of the
            // accessor it inherits.
            if is_implied_name(object, key)
                || (link == 0 && object.kind() == KIND_FUNCTION && is_named(key, "caller"))
            {
                return Ok(PlainRead::Defer);
            }
            match self.scope.resolve_field(object.proto()).map_err(fail_gc)? {
                Some(proto) => current = proto,
                // The global object also answers for elements by `id` and `name`
                // (WHATWG HTML §7.3.3), which only the general walk consults.
                None if saw_global => return Ok(PlainRead::Defer),
                None => return Ok(PlainRead::Missing),
            }
        }
        Ok(PlainRead::Defer)
    }

    /// `[[Get]]` of `key` on the object `obj`, or `None` to run the general
    /// algorithm.
    pub(super) fn plain_get(
        &mut self,
        obj: Val<'gc>,
        cell: Gc<'gc, JsCell>,
        key: &PKey,
        receiver: Val<'gc>,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        let read = self.plain_read(cell, key)?;
        let value = match read {
            PlainRead::Value(value) => value,
            PlainRead::Missing => Val::undef(),
            PlainRead::Getter(getter) => {
                if !self.is_callable(getter)? {
                    return Ok(None);
                }
                if self.kind(cell)? != KIND_DOM_NODE {
                    return self
                        .call_value(getter, receiver, &[], CallMode::Call)
                        .map(Some);
                }
                // The getter can run script that moves the node.
                return self.with_native_roots(|vm| {
                    let node = vm.root_native(obj);
                    let value = vm.call_value(getter, receiver, &[], CallMode::Call)?;
                    let node = node.get(vm).cell.ok_or_else(|| host("missing DOM node"))?;
                    vm.or_form_control(node, key, value).map(Some)
                });
            }
            PlainRead::Defer => return Ok(None),
        };
        self.or_form_control(cell, key, value).map(Some)
    }

    /// `value`, or the form control named by `key` when an ordinary read of a
    /// form element found nothing (WHATWG HTML §4.10.3, the named getter of
    /// `HTMLFormElement`).
    fn or_form_control(
        &mut self,
        cell: Gc<'gc, JsCell>,
        key: &PKey,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if self.is_undefined(value)
            && let PKey::Str(name) = key
            && self.kind(cell)? == KIND_DOM_NODE
            && let Some(control) = self.form_named_get(cell, name)?
        {
            return Ok(control);
        }
        Ok(value)
    }

    /// `[[Get]]` on a primitive whose wrapper prototype is `proto`.
    pub(super) fn plain_get_from_proto(
        &mut self,
        proto: Gc<'gc, JsCell>,
        key: &PKey,
        receiver: Val<'gc>,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        match self.plain_read(proto, key)? {
            PlainRead::Value(value) => Ok(Some(value)),
            PlainRead::Missing => Ok(Some(Val::undef())),
            PlainRead::Getter(getter) if self.is_callable(getter)? => self
                .call_value(getter, receiver, &[], CallMode::Call)
                .map(Some),
            PlainRead::Getter(_) | PlainRead::Defer => Ok(None),
        }
    }

    /// Resolves and reads an identifier when every enclosing scope is
    /// declarative (ECMA-262 §9.1.2.1, §9.1.1.1.6) or the name is a data
    /// property of the global object. `None` runs the general algorithm.
    pub(super) fn plain_name(&mut self, name: &str) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        let mut current = self.envs.last().copied();
        for _ in 0..MAX_LINKS {
            let Some(env) = current else {
                let key = parse_key(name);
                let Some(global) = self.name_global()?.cell else {
                    return Ok(None);
                };
                return Ok(match self.plain_read(global, &key)? {
                    PlainRead::Value(value) => Some(value),
                    PlainRead::Getter(_) | PlainRead::Missing | PlainRead::Defer => None,
                });
            };
            let object = self.scope.get(env).map_err(fail_gc)?;
            if object.with_obj() {
                return Ok(None);
            }
            if let Some(at) = object.binding_pos(name) {
                return Ok(match object.bindings_slice().get(at) {
                    Some(binding) if binding.initialized && binding.kind != BIND_IMPORT => {
                        Some(self.read_slot(&binding.slot)?)
                    }
                    _ => None,
                });
            }
            current = self.scope.resolve_field(object.parent()).map_err(fail_gc)?;
        }
        Ok(None)
    }

    /// `[[Set]]` of `key` on `cell` with `cell` itself as the receiver. Returns
    /// whether the write happened; otherwise nothing changed and the general
    /// algorithm has to run.
    pub(super) fn plain_set(
        &mut self,
        cell: Gc<'gc, JsCell>,
        key: &PKey,
        value: Val<'gc>,
    ) -> Result<bool, Fail<'gc>> {
        let object = self.scope.get(cell).map_err(fail_gc)?;
        match plain_own(object, key) {
            PlainOwn::Property(at) => {
                self.scope
                    .mutate_cell_field(
                        cell,
                        |object| prop_value_edge(object, at),
                        |object, token| {
                            if let Some(prop) = object.props_mut().get_mut(at) {
                                write_slot(token, &mut prop.value, value);
                            }
                        },
                    )
                    .map_err(fail_gc)?;
                Ok(true)
            }
            PlainOwn::Element(index) => {
                self.scope
                    .mutate_cell_field(
                        cell,
                        |object| element_edge(object, index),
                        |object, token| {
                            let element = object.elements_map_mut().get_or_insert_default(index);
                            write_slot(token, &mut element.slot, value);
                        },
                    )
                    .map_err(fail_gc)?;
                Ok(true)
            }
            PlainOwn::Absent => {
                // OrdinarySet consults the whole chain before it adds a
                // property: an inherited setter or a read-only property wins.
                let mut parent = self.scope.resolve_field(object.proto()).map_err(fail_gc)?;
                for _ in 0..MAX_LINKS {
                    let Some(proto) = parent else {
                        return self.plain_append(cell, key, value);
                    };
                    let object = self.scope.get(proto).map_err(fail_gc)?;
                    let implied = object.kind() == KIND_ARRAY
                        && (is_length(key)
                            || matches!(key, PKey::Index(index)
                                if object.elements_map().is_some_and(|map| map.get(*index).is_some())));
                    if !is_plain_for(object, key)
                        || implied
                        || is_implied_name(object, key)
                        || prop_pos_pkey(object, key).is_some()
                    {
                        return Ok(false);
                    }
                    parent = self.scope.resolve_field(object.proto()).map_err(fail_gc)?;
                }
                Ok(false)
            }
            PlainOwn::Defer => Ok(false),
        }
    }

    /// `CreateDataProperty` (ECMA-262 §7.3.5) for a property the object does
    /// not have. Returns whether the property was added; otherwise nothing
    /// changed and the general algorithm has to run.
    pub(super) fn plain_create(
        &mut self,
        cell: Gc<'gc, JsCell>,
        key: &PKey,
        value: Val<'gc>,
    ) -> Result<bool, Fail<'gc>> {
        let object = self.scope.get(cell).map_err(fail_gc)?;
        match plain_own(object, key) {
            PlainOwn::Absent => self.plain_append(cell, key, value),
            PlainOwn::Property(_) | PlainOwn::Element(_) | PlainOwn::Defer => Ok(false),
        }
    }

    /// Adds a writable, enumerable, configurable property that `cell` is known
    /// not to have.
    fn plain_append(
        &mut self,
        cell: Gc<'gc, JsCell>,
        key: &PKey,
        value: Val<'gc>,
    ) -> Result<bool, Fail<'gc>> {
        let object = self.scope.get(cell).map_err(fail_gc)?;
        if !object.extensible() {
            return Ok(false);
        }
        if object.kind() == KIND_ARRAY
            && let PKey::Index(index) = *key
        {
            // ECMA-262 §10.4.2.1: an element past the end extends the length.
            let grown = f64::from(index.saturating_add(1));
            if object.length() < grown && !object.length_writable() {
                return Ok(false);
            }
            self.scope
                .mutate_cell_field(
                    cell,
                    |object| element_edge(object, index),
                    |object, token| {
                        let element = object.elements_map_mut().get_or_insert_default(index);
                        write_slot(token, &mut element.slot, value);
                        element.writable = true;
                        element.enumerable = true;
                        element.configurable = true;
                        if object.length() < grown {
                            object.set_length(grown);
                        }
                    },
                )
                .map_err(fail_gc)?;
            return Ok(true);
        }
        self.push_data(cell, key, value, true, true, true)?;
        Ok(true)
    }
}
