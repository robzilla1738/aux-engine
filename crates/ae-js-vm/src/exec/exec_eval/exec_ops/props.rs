use super::*;

/// ECMA-262 §9.5/§15.7.1: private element access is direct slot access that
/// never dispatches proxy traps — the elements live on the proxy object
/// itself, and the unguessable compiled keys can never reach user-defined
/// trap code either way, so bypassing the dispatch is observably exact.
pub(super) fn private_keyed(key: &PKey) -> bool {
    matches!(key, PKey::Str(text) if crate::exec::compiled_private_key(text))
}

pub(in crate::exec) struct PropView {
    pub(super) index: usize,
    pub(in crate::exec) accessor: bool,
    pub(in crate::exec) writable: bool,
    pub(super) enumerable: bool,
    pub(in crate::exec) configurable: bool,
    pub(super) imm: u64,
    pub(super) edge: u32,
    pub(in crate::exec) getter: u32,
    pub(in crate::exec) setter: u32,
}

#[derive(Clone, Copy)]
pub(super) struct ElementView {
    pub(super) writable: bool,
    pub(super) enumerable: bool,
    pub(super) configurable: bool,
    pub(super) imm: u64,
    pub(super) edge: u32,
}

/// Whether `unwind` to `target`/`pc` leaves this try region.
///
/// Environment depth alone is not enough. A `try` written in a switch case
/// records the switch environment, which is also the break depth, and the
/// break lands at or past `end_pc`. `for (using …) break` has that same
/// depth but lands before `TryEnd`, and that `TryEnd` is what enters the
/// dispose finally.
///
/// A `while`, `for-in`, or `for-of` body block that declares no lexical
/// binding runs in the enclosing environment, so a `try` written directly in
/// such a body records the very depth its loop's `continue` unwinds to. The
/// only remaining evidence that the jump left the region is where it lands:
/// those loop heads sit *before* the `try` instruction, so a destination at
/// or before `start_pc` is always outside the region. In-region jumps — a
/// nested loop's own `continue`, a labelled `break` within the region — land
/// strictly inside `(start_pc, end_pc)`.
pub(super) fn unwind_exits_try(
    start_pc: u32,
    env_len: usize,
    end_pc: u32,
    target: usize,
    pc: u32,
) -> bool {
    env_len > target || (env_len == target && (pc >= end_pc || pc <= start_pc))
}

impl<'gc> Interp<'gc> {
    pub(crate) fn get(
        &mut self,
        obj: Val<'gc>,
        key: PKey,
        receiver: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.get_key(obj, &key, receiver)
    }

    /// [`Self::get`] with a borrowed property key, for interpreter paths that
    /// already hold the key (`GetProp`/`GetPropMemo`) and do not need to copy
    /// the `String` into the call.
    pub(crate) fn get_key(
        &mut self,
        obj: Val<'gc>,
        key: &PKey,
        receiver: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if let Some(cell) = obj.cell
            && let Some(value) = self.plain_get(obj, cell, key, receiver)?
        {
            return Ok(value);
        }
        if self.is_nullish(obj) {
            let label = match key {
                PKey::Str(name) => name.clone(),
                PKey::Index(idx) => idx.to_string().into(),
                PKey::Sym(_) => "Symbol".into(),
            };
            return Err(self.type_error(&format!(
                "Cannot read properties of null or undefined (reading '{label}')"
            )));
        }
        if self.is_primitive_string(obj)? {
            if is_length(key) {
                return Ok(Val::number(self.string_unit_count(obj)? as f64));
            }
            if let PKey::Index(index) = key
                && let Some(unit) = self.string_unit(obj, *index)?
            {
                return self.new_string_units(&[unit]);
            }
            let proto = self.string_proto;
            if let Some(value) = self.plain_get_from_proto(proto, key, receiver)? {
                return Ok(value);
            }
            return self.walk_get(Some(self.string_proto), key, receiver);
        }
        if self.symbol_id(obj).is_some() {
            return self.walk_get(Some(self.symbol_proto), key, receiver);
        }
        if self.bigint_id(obj).is_some() {
            return self.walk_get(Some(self.bigint_proto), key, receiver);
        }
        if !self.is_object(obj)? {
            let boxed = self.to_object(obj)?;
            return self.get_key(boxed, key, receiver);
        }
        // ECMA-262 §10.4.4.3 — arguments exotic `[[Get]]`: a linked index
        // answers straight from the formal binding ahead of the ordinary
        // walk, regardless of the receiver.
        if let Some(index) = Self::key_index(key) {
            if let Some((env, pos)) = self.mapped_link(obj, index)? {
                return self.read_binding(env, pos, false);
            }
        }
        let Some(cell) = obj.cell else {
            return Ok(Val::undef());
        };
        if self.kind(cell)? == crate::cell::KIND_MODULE_NS {
            if let Some(name) = module_runtime::namespace_name(key) {
                return self.namespace_get(cell, name.as_ref());
            }
        }
        // WHATWG DOM §7.1 and Web IDL §3.7.6: `DOMTokenList`'s indexed getter
        // answers only the supported indices (`0 <= index < length`); anything
        // else is the ordinary lookup, which is `undefined`.
        if self.kind(cell)? == crate::cell::KIND_DOM_TOKEN_LIST
            && let Some(index) = Self::key_index(key)
            && let Some(value) = self.dom_token_list_index(cell, index)?
        {
            return Ok(value);
        }
        // WHATWG DOM §4.8/§4.9 and Web IDL §3.9.1: `NodeList`/`HTMLCollection`/
        // `NamedNodeMap`/`DOMStringMap` expose their supported indices and names
        // through `[[GetOwnProperty]]`, which the ordinary walk consults in
        // `own_get`; no separate fast path is needed here.
        // Legacy live-caller magic: reading `caller` on a function object
        // bypasses the inherited %ThrowTypeError% poison and resolves the
        // receiver's active invocation instead, unless an own property
        // shadows the lookup (test262 `features: caller` consensus).
        if matches!(key, PKey::Str(text) if text.as_str() == "caller")
            && self.scope.get(cell).map_err(fail_gc)?.kind() == KIND_FUNCTION
            && self.prop_at(cell, key)?.is_none()
        {
            return self.function_caller_get(obj);
        }
        if self.kind(cell)? != crate::cell::KIND_DOM_NODE {
            return self.walk_get(Some(cell), key, receiver);
        }
        // A property getter can invoke script and move the receiver. Only
        // DOM nodes need the original object after the ordinary lookup.
        let (resolved, cell) = self.with_native_roots(|vm| {
            let node = vm.root_native(obj);
            let value = vm.walk_get(Some(cell), key, receiver)?;
            let node = node.get(vm).cell.ok_or_else(|| host("missing DOM node"))?;
            Ok((value, node))
        })?;
        // WHATWG HTML §4.10.4: `HTMLFormElement`'s named getter is
        // `[LegacyOverrideBuiltIns]`. A name that no property (own or
        // inherited) defines falls through to the form's controls.
        if let PKey::Str(name) = key
            && self.is_undefined(resolved)
            && let Some(value) = self.form_named_get(cell, name)?
        {
            return Ok(value);
        }
        Ok(resolved)
    }

    /// Spec: ECMA-262 §7.3.18 LengthOfArrayLike.
    pub(crate) fn length_of_array_like(&mut self, obj: Val<'gc>) -> Result<f64, Fail<'gc>> {
        let length = self.get_str(obj, "length")?;
        self.to_length(length)
    }

    pub(crate) fn number_property(&mut self, obj: Val<'gc>, name: &str) -> Result<f64, Fail<'gc>> {
        let value = self.get_str(obj, name)?;
        self.to_number(value)
    }

    pub(crate) fn string_property(
        &mut self,
        obj: Val<'gc>,
        name: &str,
    ) -> Result<String, Fail<'gc>> {
        let value = self.get_str(obj, name)?;
        self.to_string(value)
    }

    pub(crate) fn get_str(&mut self, obj: Val<'gc>, name: &str) -> Result<Val<'gc>, Fail<'gc>> {
        let key = parse_key(name);
        self.get(obj, key, obj)
    }

    pub(crate) fn set(
        &mut self,
        obj: Val<'gc>,
        key: PKey,
        value: Val<'gc>,
        receiver: Val<'gc>,
        strict: bool,
    ) -> Result<(), Fail<'gc>> {
        if self.is_nullish(obj) {
            let label = match &key {
                PKey::Str(name) => name.clone(),
                PKey::Index(idx) => idx.to_string().into(),
                PKey::Sym(_) => "Symbol".into(),
            };
            return Err(self.type_error(&format!(
                "Cannot set properties of null or undefined (setting '{label}')"
            )));
        }
        if !self.is_object(obj)? {
            // PutValue on a property reference with a primitive base boxes the
            // base and runs [[Set]] with the primitive as the receiver, so an
            // inherited setter still fires (ECMA-262 §7.3.3, §10.1.9.2).
            let boxed = self.to_object(obj)?;
            let Some(cell) = boxed.cell else {
                return self.strict_fail(strict, "Cannot assign to a primitive");
            };
            return if self.walk_set(cell, &key, value, obj)? {
                Ok(())
            } else {
                self.strict_fail(strict, "Cannot assign to property")
            };
        }
        let Some(cell) = obj.cell else {
            return self.strict_fail(strict, "Cannot assign to a primitive");
        };
        if self.kind(cell)? == crate::cell::KIND_MODULE_NS {
            return self.strict_fail(strict, "Cannot assign to a module namespace property");
        }
        if self.walk_set(cell, &key, value, receiver)? {
            Ok(())
        } else {
            self.strict_fail(strict, "Cannot assign to property")
        }
    }

    /// Boolean-returning object-model `[[Set]]` entry point used by `Reflect.set`.
    pub(crate) fn set_property_status(
        &mut self,
        obj: Val<'gc>,
        key: PKey,
        value: Val<'gc>,
        receiver: Val<'gc>,
    ) -> Result<bool, Fail<'gc>> {
        let Some(cell) = obj.cell else {
            return Ok(false);
        };
        if self.kind(cell)? == crate::cell::KIND_MODULE_NS {
            return Ok(false);
        }
        self.walk_set(cell, &key, value, receiver)
    }

    pub(crate) fn set_str(
        &mut self,
        obj: Val<'gc>,
        name: &str,
        value: Val<'gc>,
        strict: bool,
    ) -> Result<(), Fail<'gc>> {
        let key = parse_key(name);
        self.set(obj, key, value, obj, strict)
    }

    pub(crate) fn val_key(&mut self, val: Val<'gc>) -> Result<PKey, Fail<'gc>> {
        self.to_property_key(val)
    }

    pub(crate) fn def_val(
        &mut self,
        obj: Gc<'gc, JsCell>,
        key: &PKey,
        value: Val<'gc>,
        writable: bool,
        enumerable: bool,
        configurable: bool,
    ) -> Result<(), Fail<'gc>> {
        if let Some(view) = self.prop_at(obj, key)? {
            if !view.accessor {
                let idx = view.index;
                self.scope
                    .mutate_cell_field(
                        obj,
                        |cell| prop_value_edge(cell, idx),
                        |cell, token| {
                            let Some(prop) = cell.props_mut().get_mut(idx) else {
                                return;
                            };
                            prop.writable = writable;
                            prop.enumerable = enumerable;
                            prop.configurable = configurable;
                            write_slot(token, &mut prop.value, value);
                        },
                    )
                    .map_err(fail_gc)?;
                return Ok(());
            }
            self.scope
                .mutate_cell(obj, |cell, token| {
                    let Some(prop) = cell.props_mut().get_mut(view.index) else {
                        return;
                    };
                    prop.accessor = false;
                    prop.writable = writable;
                    prop.enumerable = enumerable;
                    prop.configurable = configurable;
                    prop.getter = token.field_option(None);
                    prop.setter = token.field_option(None);
                    write_slot(token, &mut prop.value, value);
                })
                .map_err(fail_gc)?;
            return Ok(());
        }
        self.push_data(obj, key, value, writable, enumerable, configurable)
    }

    pub(in crate::exec) fn def_accessor(
        &mut self,
        obj: Val<'gc>,
        key: &PKey,
        getter: Option<Val<'gc>>,
        setter: Option<Val<'gc>>,
        enumerable: bool,
    ) -> Result<(), Fail<'gc>> {
        self.def_accessor_with_configurable(obj, key, getter, setter, enumerable, true)
    }

    /// Defines an accessor with explicit `[[Configurable]]`, used by Web IDL
    /// `[LegacyUnforgeable]` attributes (`configurable: false`).
    pub(in crate::exec) fn def_accessor_with_configurable(
        &mut self,
        obj: Val<'gc>,
        key: &PKey,
        getter: Option<Val<'gc>>,
        setter: Option<Val<'gc>>,
        enumerable: bool,
        configurable: bool,
    ) -> Result<(), Fail<'gc>> {
        let Some(cell) = obj.cell else {
            return Err(self.type_error("Cannot define a property on a primitive"));
        };
        if let Some(view) = self.prop_at(cell, key)? {
            if view.accessor {
                self.scope
                    .mutate_cell(cell, |object, token| {
                        let Some(prop) = object.props_mut().get_mut(view.index) else {
                            return;
                        };
                        prop.enumerable = enumerable;
                        prop.configurable = configurable;
                        if let Some(getter) = getter {
                            prop.getter = token.field_option(getter.cell);
                        }
                        if let Some(setter) = setter {
                            prop.setter = token.field_option(setter.cell);
                        }
                    })
                    .map_err(fail_gc)?;
                return Ok(());
            }
        }
        let stored = stored_key(key);
        self.scope
            .mutate_cell(cell, |object, token| {
                let existing = prop_pos_pkey(object, key);
                let mut prop = Prop::data(stored, value::undef());
                prop.accessor = true;
                prop.writable = false;
                prop.enumerable = enumerable;
                prop.configurable = configurable;
                prop.value = crate::cell::Slot::undef();
                if let Some(getter) = getter {
                    prop.getter = token.field_option(getter.cell);
                }
                if let Some(setter) = setter {
                    prop.setter = token.field_option(setter.cell);
                }
                // ECMA-262 §10.1.6.3 / §6.2.6: redefining an existing property
                // — a static accessor overwriting the constructor's own
                // `name` in particular — keeps its key order slot; only
                // genuinely new properties append.
                if let Some(pos) = existing {
                    object.props_mut()[pos] = prop;
                } else {
                    object.push_prop(prop);
                }
            })
            .map_err(fail_gc)?;
        Ok(())
    }

    /// Canonical integer index for the parameter-map machinery: numeric
    /// string keys arrive as [`PKey::Index`] through `parse_key`, but direct
    /// string construction can carry them spelled out.
    pub(super) fn key_index(key: &PKey) -> Option<u32> {
        match key {
            PKey::Index(index) => Some(*index),
            PKey::Str(text) => canonical_u32(text.as_bytes()),
            PKey::Sym(_) => None,
        }
    }

    /// Resolves the parameter-map link of an arguments exotic object: the
    /// environment cell and binding position backing `index`, when linked.
    /// ECMA-262 §10.4.4 — the link exists while the positional name rides
    /// the cell's key list with the parameter environment as its target.
    pub(super) fn mapped_link(
        &mut self,
        obj: Val<'gc>,
        index: u32,
    ) -> Result<Option<(Gc<'gc, JsCell>, usize)>, Fail<'gc>> {
        let Some(cell) = obj.cell else {
            return Ok(None);
        };
        if self.kind(cell)? != KIND_ARGUMENTS {
            return Ok(None);
        }
        let Some(env) = self
            .scope
            .read_field(cell, |object| object.target())
            .map_err(fail_gc)?
        else {
            return Ok(None);
        };
        let name = {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            object
                .keys_slice()
                .get(index as usize)
                .cloned()
                .unwrap_or_default()
        };
        if name.is_empty() {
            return Ok(None);
        }
        let Some(pos) = self.find_binding(env, &name)? else {
            return Ok(None);
        };
        Ok(Some((env, pos)))
    }

    /// Severs the parameter-map link at `index` — the spec's `map.[[Delete]]`.
    pub(super) fn mapped_unlink(&mut self, obj: Val<'gc>, index: u32) {
        let Some(cell) = obj.cell else {
            return;
        };
        let _ = self.scope.mutate_cell_payload(cell, |object| {
            if let Some(extra) = object.allocated_extra_mut()
                && let Some(slot) = extra.keys_mut().get_mut(index as usize)
            {
                slot.clear();
            }
        });
    }

    /// ECMA-262 §10.4.4.5 — arguments exotic `[[Delete]]`: the ordinary
    /// removal, then the map entry when the link still exists.
    pub(crate) fn delete(
        &mut self,
        obj: Val<'gc>,
        key: PKey,
        strict: bool,
    ) -> Result<bool, Fail<'gc>> {
        let link = Self::key_index(&key);
        let linked = match link {
            Some(index) => self.mapped_link(obj, index)?.is_some(),
            None => false,
        };
        let result = self.delete_inner(obj, key, strict)?;
        if result && linked {
            if let Some(index) = link {
                self.mapped_unlink(obj, index);
            }
        }
        Ok(result)
    }

    fn delete_inner(&mut self, obj: Val<'gc>, key: PKey, strict: bool) -> Result<bool, Fail<'gc>> {
        if self.is_nullish(obj) {
            return Err(match &key {
                PKey::Str(name) => self.type_error(&format!(
                    "Cannot delete properties of null or undefined (deleting '{name}')"
                )),
                _ => self.type_error("Cannot delete properties of null or undefined"),
            });
        }
        if self.is_primitive_string(obj)? {
            if self.is_string_unit_key(obj, &key)? {
                return self.reject_delete(strict);
            }
            return Ok(true);
        }
        if !self.is_object(obj)? {
            return Ok(true);
        }
        let Some(cell) = obj.cell else {
            return Ok(true);
        };
        let kind = self.kind(cell)?;
        // Web IDL §3.9.4. Supported indices cannot be deleted.
        if kind == crate::cell::KIND_DOM_RECT_LIST && Self::key_index(&key).is_some() {
            return if self.prop_at(cell, &key)?.is_some() {
                self.reject_delete(strict)
            } else {
                Ok(true)
            };
        }
        if kind == crate::cell::KIND_MODULE_NS {
            let exported = match module_runtime::namespace_name(&key) {
                Some(name) => self.namespace_has(cell, name.as_ref())?,
                None => matches!(key, PKey::Sym(id) if id == crate::native::SYM_TO_STRING_TAG),
            };
            if exported {
                return self.reject_delete(strict);
            }
            return Ok(true);
        }
        if kind == KIND_PROXY {
            let deleted = self.proxy_delete(cell, &key)?;
            if !deleted {
                return self.reject_delete(strict);
            }
            return Ok(true);
        }
        if kind == KIND_TYPED_ARRAY
            && let Some(index) = self.typed_numeric_index(&key)
        {
            if self.typed_array_has_index(cell, index)? {
                return self.reject_delete(strict);
            }
            return Ok(true);
        }
        if kind == KIND_ARRAY && is_length(&key) {
            return self.reject_delete(strict);
        }
        // Arguments length is configurable — deletion is an ordinary removal.
        if kind == KIND_REGEXP && is_named(&key, "lastIndex") {
            return self.reject_delete(strict);
        }
        if kind == KIND_STRING && self.is_string_unit_key(Val::from_cell(cell), &key)? {
            return self.reject_delete(strict);
        }
        // Web IDL §3.9.4: a supported index or a visible named property with no
        // deleter reports failure; an unsupported index succeeds immediately.
        if let Some(deleted) = self.dom_legacy_delete(cell, &key)? {
            if !deleted {
                return self.reject_delete(strict);
            }
            return Ok(true);
        }
        if let Some(view) = self.prop_at(cell, &key)? {
            if !view.configurable {
                return self.reject_delete(strict);
            }
            self.remove_prop(cell, view.index)?;
            if kind == KIND_FUNCTION && is_named(&key, "name") {
                self.scope
                    .mutate_cell_payload(cell, |object| object.set_fn_name_deleted(true))
                    .map_err(fail_gc)?;
            }
            return Ok(true);
        }
        if kind == KIND_FUNCTION && is_named(&key, "name") && !self.fn_name_deleted(cell)? {
            // ECMA-262 §10.2.4: %ThrowTypeError%'s virtualized `name` is the
            // one non-configurable function name, so delete is rejected.
            if self.scope.get(cell).map_err(fail_gc)?.native_id()
                == crate::native::N_THROW_TYPE_ERROR
            {
                return self.reject_delete(strict);
            }
            self.scope
                .mutate_cell_payload(cell, |object| object.set_fn_name_deleted(true))
                .map_err(fail_gc)?;
            return Ok(true);
        }
        if let PKey::Index(index) = key {
            if (kind == KIND_ARRAY || kind == KIND_ARGUMENTS)
                && let Some(element) = self.element_at(cell, index)?
            {
                if !element.configurable {
                    return self.reject_delete(strict);
                }
                self.scope
                    .mutate_cell_field(
                        cell,
                        |object| element_edge(object, index),
                        |object, _| {
                            if let Some(elements) = object.elements_map_mut_opt() {
                                elements.remove(index);
                            }
                        },
                    )
                    .map_err(fail_gc)?;
                return Ok(true);
            }
        }
        if kind == KIND_WEB_STORAGE
            && self.storage_named_visible(cell, &key)?
            && let Some(key_units) = Self::storage_units_key(&key)
        {
            // Web IDL §3.9.4 step 2: invoke the named property deleter. A
            // missing key is a successful no-op in HTML §12.2.1.
            self.storage_remove_units(cell, key_units)?;
        }
        Ok(true)
    }

    pub(crate) fn get_index(&mut self, obj: Val<'gc>, index: u32) -> Result<Val<'gc>, Fail<'gc>> {
        self.get(obj, PKey::Index(index), obj)
    }

    pub(crate) fn set_index(
        &mut self,
        obj: Val<'gc>,
        index: u32,
        value: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        self.set(obj, PKey::Index(index), value, obj, true)
    }

    /// `CreateDataPropertyOrThrow` (ECMA-262 §7.3.5–7.3.6). Unlike ordinary
    /// `[[Set]]`, this operation defines or redefines an own data property and
    /// never invokes an inherited accessor setter.
    pub(crate) fn create_data_property_or_throw(
        &mut self,
        obj: Val<'gc>,
        key: &PKey,
        value: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        if !self.create_data_property(obj, key, value)? {
            return Err(self.type_error("Cannot create data property"));
        }
        Ok(())
    }

    /// Array-index convenience form of `CreateDataPropertyOrThrow`, used when
    /// building arrays required by ECMA-262 §7.3.17 (`CreateArrayFromList`).
    pub(crate) fn create_data_index(
        &mut self,
        obj: Val<'gc>,
        index: u32,
        value: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        self.create_data_property_or_throw(obj, &PKey::Index(index), value)
    }

    /// Spec: ECMA-262 §6.1.7, §7.3.6. Only indices below 2^32-1
    /// use array-index storage. A user constructor may return any object.
    pub(crate) fn create_data_index64(
        &mut self,
        obj: Val<'gc>,
        index: u64,
        value: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        if index < u64::from(u32::MAX) {
            self.create_data_index(obj, index as u32, value)
        } else {
            self.create_data_str(obj, &index.to_string(), value)
        }
    }

    /// String-keyed convenience form of `CreateDataPropertyOrThrow` for the
    /// fresh result objects created by built-in algorithms.
    pub(crate) fn create_data_str(
        &mut self,
        obj: Val<'gc>,
        name: &str,
        value: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        self.create_data_property_or_throw(obj, &parse_key(name), value)
    }

    pub(super) fn create_data_property(
        &mut self,
        obj: Val<'gc>,
        key: &PKey,
        value: Val<'gc>,
    ) -> Result<bool, Fail<'gc>> {
        // `CreateDataProperty` (ECMA-262 §10.1.6.2 variant): defined directly
        // as `O.[[DefineOwnProperty]]` with a full data descriptor, so the
        // write routes through the same trap-aware internal method as every
        // other definition — proxy handlers observe it exactly once, and
        // typed-array, storage, and array exotic behavior all apply.
        if let Some(cell) = obj.cell
            && self.plain_create(cell, key, value)?
        {
            return Ok(true);
        }
        self.define_own_property(
            obj,
            key,
            PropertyDesc {
                value: Some(value),
                writable: Some(true),
                enumerable: Some(true),
                configurable: Some(true),
                getter: None,
                setter: None,
            },
        )
    }

    /// Sparse-scan fast path for array iteration methods (ECMA-262 §23.1.3).
    ///
    /// Holes in ordinary indexed storage are observable only through the prototype
    /// chain. When `this` uses ordinary `BTreeMap` element storage and every
    /// prototype-chain object is ordinary with no indexed properties — empty element
    /// storage and no all-digit string keys, conservatively treating digit-leading
    /// keys as potential canonical indices — per-index hole checks cannot be
    /// observed, so iteration may jump directly to the next present own element.
    /// Returns `Some(next)` with the next present own-element index at or after
    /// `index` (`len` when none remain), or `None` when the fast path does not
    /// apply and the caller must use spec-exact per-index stepping.
    /// Whether indexed lookups on `this` can skip holes entirely: ordinary
    /// element storage with no numeric props of its own and an ordinary
    /// prototype chain carrying no indexed properties anywhere. When this
    /// holds, holes are unobservable except through their absence.
    pub(crate) fn sparse_scan_eligible(&mut self, this: Val<'gc>) -> Result<bool, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Ok(false);
        };
        let kind = self.kind(cell)?;
        if !matches!(kind, KIND_ARRAY | KIND_ORDINARY | KIND_ARGUMENTS) {
            return Ok(false);
        }
        // Own numeric properties in `props` are not disqualifying: the scan
        // jumps land on them exactly as jump targets. Non-canonical numeric
        // keys can never be produced by integer scan positions.
        let mut current = self.proto_of(cell)?;
        let mut depth = 0u32;
        while let Some(proto) = current {
            depth = depth.saturating_add(1);
            if depth > 64 {
                return Ok(false);
            }
            let pkind = self.kind(proto)?;
            if !matches!(pkind, KIND_ARRAY | KIND_ORDINARY) {
                return Ok(false);
            }
            let chain_has_indexed = {
                let guard = self.scope.get(proto).map_err(fail_gc)?;
                !guard.elements_is_empty()
                    || guard.props().iter().any(|prop| {
                        matches!(&prop.key, Key::Str(text) if text.as_bytes().first().is_some_and(u8::is_ascii_digit))
                    })
            };
            if chain_has_indexed {
                return Ok(false);
            }
            current = self.proto_of(proto)?;
        }
        Ok(true)
    }

    pub(crate) fn sparse_jump(
        &mut self,
        this: Val<'gc>,
        index: u32,
        len: u32,
    ) -> Result<Option<u32>, Fail<'gc>> {
        if !self.sparse_scan_eligible(this)? {
            return Ok(None);
        }
        let Some(cell) = this.cell else {
            return Ok(None);
        };
        let next = {
            let guard = self.scope.get(cell).map_err(fail_gc)?;
            // Keys can live in either keyspace: `elements` holds array-index
            // keys while object-literal numeric properties land in `props` as
            // strings. Both are exact landing targets; holes are skipped.
            let mut best = guard
                .elements_map()
                .and_then(|map| map.next_in_range(index, len))
                .unwrap_or(len);
            for prop in guard.props() {
                if let Key::Str(text) = &prop.key {
                    if let Some(value) = canonical_scan_key(text) {
                        if value < u64::from(len) && value >= u64::from(index) {
                            let narrow = value as u32;
                            if narrow < best {
                                best = narrow;
                            }
                        }
                    }
                }
            }
            best
        };
        Ok(Some(next))
    }

    /// Backward counterpart of [`Interp::sparse_jump`]: the greatest present
    /// own element index in `0..=index`, or `u32::MAX` when none exists in
    /// range (the scan is finished). Same eligibility rules; re-validated by
    /// callers per jump so mutation during iteration stays spec-exact.
    /// Property key for a scan position in the extended integer domain:
    /// positions below 2^32-1 are array indices; positions at or above it are
    /// canonical numeric strings (ECMA-262 §6.1.7, §22.1.3).
    pub(crate) fn has_index64(&mut self, obj: Val<'gc>, index: u64) -> Result<bool, Fail<'gc>> {
        if index < 4_294_967_295 {
            self.has(obj, &PKey::Index(index as u32))
        } else {
            self.has(obj, &PKey::Str(index.to_string().into()))
        }
    }

    pub(crate) fn get_index64(&mut self, obj: Val<'gc>, index: u64) -> Result<Val<'gc>, Fail<'gc>> {
        if index < 4_294_967_295 {
            self.get(obj, PKey::Index(index as u32), obj)
        } else {
            self.get(obj, PKey::Str(index.to_string().into()), obj)
        }
    }

    /// Spec: ECMA-262 §23.1.3, shift, unshift and splice. A move can skip
    /// a position only if both the source and destination are absent and no
    /// user code can observe the hole or change the remaining keys.
    pub(crate) fn move_indices(
        &mut self,
        this: Val<'gc>,
        positions: std::ops::Range<u64>,
        source: u64,
        destination: u64,
    ) -> Result<impl DoubleEndedIterator<Item = u64> + use<>, Fail<'gc>> {
        let mut events = Vec::new();
        if self.sparse_scan_eligible(this)?
            && let Some(cell) = this.cell
        {
            let guard = self.scope.get(cell).map_err(fail_gc)?;
            let mut record = |key: u64| {
                for offset in [source, destination] {
                    if let Some(index) = key.checked_sub(offset)
                        && positions.contains(&index)
                    {
                        events.push(index);
                    }
                }
            };
            if let Some(elements) = guard.elements_map() {
                for key in elements.keys_vec() {
                    record(u64::from(key));
                }
            }
            for prop in guard.props() {
                if let Key::Str(text) = &prop.key
                    && let Some(key) = canonical_scan_key(text)
                {
                    if prop.accessor {
                        return Ok(positions.chain(Vec::new()));
                    }
                    record(key);
                }
            }
            events.sort_unstable();
            events.dedup();
            return Ok((0..0).chain(events));
        }
        Ok(positions.chain(events))
    }

    /// Reverse sparse-scan jump in the extended u64 scan domain. Returns the
    /// next scan position at or below `index` that can observably hold a
    /// property: the greatest key present either in `elements` or in own
    /// digit-leading canonical numeric `props`. `u64::MAX` signals "scan
    /// exhausted". The prototype chain must carry no indexed properties —
    /// verified by the eligibility guard — so holes are unobservable and may
    /// be skipped; own keys are landed on exactly, preserving accessor and
    /// mutation semantics because the guard re-validates on every hop.
    pub(crate) fn sparse_jump_rev(
        &mut self,
        this: Val<'gc>,
        index: u64,
    ) -> Result<Option<u64>, Fail<'gc>> {
        if !self.sparse_scan_eligible(this)? {
            return Ok(None);
        }
        let Some(cell) = this.cell else {
            return Ok(None);
        };
        let mut best = u64::MAX;
        {
            let guard = self.scope.get(cell).map_err(fail_gc)?;
            if let Some(elements) = guard.elements_map() {
                let cap = u32::try_from(index).unwrap_or(u32::MAX);
                if let Some(key) = elements.prev_at_most(cap) {
                    best = u64::from(key);
                }
            }
            for prop in guard.props() {
                if let Key::Str(text) = &prop.key {
                    if let Some(value) = canonical_scan_key(text) {
                        if value <= index && (best == u64::MAX || value > best) {
                            best = value;
                        }
                    }
                }
            }
        }
        Ok(Some(best))
    }

    /// Forward sparse-scan jump in the extended u64 scan domain: smallest
    /// observable key at or above `index`, or `u64::MAX` when exhausted.
    pub(crate) fn sparse_jump_fwd64(
        &mut self,
        this: Val<'gc>,
        index: u64,
    ) -> Result<Option<u64>, Fail<'gc>> {
        if !self.sparse_scan_eligible(this)? {
            return Ok(None);
        }
        let Some(cell) = this.cell else {
            return Ok(None);
        };
        let mut best = u64::MAX;
        {
            let guard = self.scope.get(cell).map_err(fail_gc)?;
            if index <= 4_294_967_294
                && let Some(elements) = guard.elements_map()
                && let Some(key) = elements.next_from(index as u32)
            {
                best = u64::from(key);
            }
            for prop in guard.props() {
                if let Key::Str(text) = &prop.key {
                    if let Some(value) = canonical_scan_key(text) {
                        if value >= index && value < best {
                            best = value;
                        }
                    }
                }
            }
        }
        if best == u64::MAX && index <= 4_294_967_294 {
            // No keys at or above the position: jump past the dense domain end.
            return Ok(Some(u64::MAX));
        }
        Ok(Some(best))
    }

    /// Whether the value is an object of the given cell kind.
    pub(crate) fn cell_kind_is(&mut self, val: Val<'gc>, kind: u8) -> Result<bool, Fail<'gc>> {
        let Some(cell) = val.cell else {
            return Ok(false);
        };
        Ok(self.kind(cell)? == kind)
    }

    /// The `number` slot of an object cell — used by primitive-wrapper
    /// exotic objects (Date, Number, Boolean) for their internal values.
    pub(crate) fn cell_number(&mut self, val: Val<'gc>) -> Result<f64, Fail<'gc>> {
        let Some(cell) = val.cell else {
            return Err(self.type_error("not an object"));
        };
        Ok(self.scope.get(cell).map_err(fail_gc)?.number())
    }

    /// Write the `number` slot of an object cell.
    pub(crate) fn set_cell_number(&mut self, val: Val<'gc>, n: f64) -> Result<(), Fail<'gc>> {
        let Some(cell) = val.cell else {
            return Err(self.type_error("not an object"));
        };
        self.scope
            .mutate_cell(cell, |c, _| {
                c.set_number(n);
            })
            .map_err(fail_gc)?;
        Ok(())
    }

    pub(crate) fn has_index(&mut self, obj: Val<'gc>, index: u32) -> Result<bool, Fail<'gc>> {
        self.has(obj, &PKey::Index(index))
    }

    pub(crate) fn delete_index(&mut self, obj: Val<'gc>, index: u32) -> Result<(), Fail<'gc>> {
        let _removed = self.delete(obj, PKey::Index(index), true)?;
        Ok(())
    }

    pub(crate) fn set_index64(
        &mut self,
        obj: Val<'gc>,
        index: u64,
        value: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        if index < 4_294_967_295 {
            self.set(obj, PKey::Index(index as u32), value, obj, true)
        } else {
            self.set(obj, PKey::Str(index.to_string().into()), value, obj, true)
        }
    }

    pub(crate) fn delete_index64(&mut self, obj: Val<'gc>, index: u64) -> Result<(), Fail<'gc>> {
        if index < 4_294_967_295 {
            let _removed = self.delete(obj, PKey::Index(index as u32), true)?;
        } else {
            let _removed = self.delete(obj, PKey::Str(index.to_string().into()), true)?;
        }
        Ok(())
    }

    pub(crate) fn length_of(&mut self, obj: Val<'gc>) -> Result<f64, Fail<'gc>> {
        if let Some(cell) = obj.cell {
            let kind = self.kind(cell)?;
            if kind == KIND_TYPED_ARRAY {
                // LengthOfArrayLike is Get(O, "length"): an own data property
                // created with defineProperty shadows the typed-array length
                // accessor on the prototype.
                if let Some(desc) = self.own_property(obj, &PKey::Str("length".into()))? {
                    if !desc.accessor {
                        return self.to_number(desc.value);
                    }
                    if let Some(getter) = desc.getter
                        && self.is_callable(getter)?
                    {
                        let value = self.call_value(getter, obj, &[], CallMode::Call)?;
                        return self.to_number(value);
                    }
                }
                return self.typed_array_length_value(cell);
            }
            if kind == KIND_ARRAY {
                return Ok(self.scope.get(cell).map_err(fail_gc)?.length());
            }
        }
        let length = self.get_str(obj, "length")?;
        self.to_number(length)
    }

    pub(crate) fn set_length(&mut self, obj: Val<'gc>, len: f64) -> Result<(), Fail<'gc>> {
        if let Some(cell) = obj.cell {
            let kind = self.kind(cell)?;
            if kind == KIND_ARRAY || kind == KIND_ARGUMENTS {
                // OrdinarySetWithOwnDescriptor (ECMA-262 §10.1.9.2 step 3.a):
                // a [[Set]] against a non-writable length fails immediately —
                // before the define-path validation that would accept a
                // same-value write as a no-op.
                if kind == KIND_ARRAY {
                    let writable = self.scope.get(cell).map_err(fail_gc)?.length_writable();
                    if !writable {
                        return Err(self.type_error("Cannot assign to read-only array length"));
                    }
                }
                if self.define_own_property(
                    obj,
                    &PKey::Str("length".into()),
                    PropertyDesc::data_value(Val::number(len)),
                )? {
                    return Ok(());
                }
                return Err(self.type_error("Cannot assign to read-only array length"));
            }
        }
        self.set_str(obj, "length", Val::number(len), true)
    }

    /// Appends to a fresh specification-internal array. This models appending
    /// to a spec List followed by `CreateArrayFromList` (ECMA-262 §7.3.17), not
    /// the user-visible `Array.prototype.push` algorithm, so inherited setters
    /// must not run.
    pub(crate) fn create_data_push(
        &mut self,
        arr: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        let len = value::to_uint32(self.length_of(arr)?);
        self.create_data_index(arr, len, value)
    }

    pub(crate) fn array_hole(&mut self, arr: Val<'gc>) -> Result<(), Fail<'gc>> {
        let len = value::to_uint32(self.length_of(arr)?);
        let Some(cell) = arr.cell else {
            return Err(host("array hole on a primitive"));
        };
        self.set_array_length_min(cell, len.saturating_add(1))
    }

    pub(crate) fn spread_array(&mut self, arr: Val<'gc>, src: Val<'gc>) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let arr_root = vm.root_native(arr);
            let iter = vm.get_iterator(src)?;
            let iter_root = vm.root_native(iter);
            let mut result_slot = vm.native_slot(Val::undef());
            loop {
                let next = vm.get_str(iter_root.get(vm), "next")?;
                let result = vm.call_value(next, iter_root.get(vm), &[], CallMode::Call)?;
                result_slot.set(vm, result);
                let done_val = vm.get_str(result_slot.get(vm), "done")?;
                let done = vm.to_boolean(done_val)?;
                if done {
                    vm.mark_closed(iter_root.get(vm))?;
                    return Ok(());
                }
                let value = vm.get_str(result_slot.get(vm), "value")?;
                vm.create_data_push(arr_root.get(vm), value)?;
            }
        })
    }

    pub(crate) fn spread_object(&mut self, obj: Val<'gc>, src: Val<'gc>) -> Result<(), Fail<'gc>> {
        self.copy_data(src, obj, &[])
    }

    pub(crate) fn spread_args(&mut self, src: Val<'gc>) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let iter = vm.get_iterator(src)?;
            let iter_root = vm.root_native(iter);
            let mut result_slot = vm.native_slot(Val::undef());
            loop {
                let next = vm.get_str(iter_root.get(vm), "next")?;
                let result = vm.call_value(next, iter_root.get(vm), &[], CallMode::Call)?;
                result_slot.set(vm, result);
                let done_val = vm.get_str(result_slot.get(vm), "done")?;
                if vm.to_boolean(done_val)? {
                    vm.mark_closed(iter_root.get(vm))?;
                    return Ok(());
                }
                let value = vm.get_str(result_slot.get(vm), "value")?;
                vm.arg_stack.push(value);
            }
        })
    }

    pub(crate) fn rest_object(
        &mut self,
        src: Val<'gc>,
        keys: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let src_root = vm.root_native(src);
            let keys_root = vm.root_native(keys);
            let obj = vm.new_object()?;
            let obj_root = vm.root_native(obj);
            // The exclusion array holds the keys exactly as they were evaluated
            // during destructuring; each converts to a property key the same way
            // the original property access did, so computed keys — strings,
            // numbers, and symbols alike — exclude precisely (ECMA-262 §13.15.5.1).
            let mut skip = Vec::new();
            if vm.is_object(keys_root.get(vm))? {
                let len_raw = vm.get_str(keys_root.get(vm), "length")?;
                let len_num = vm.to_number(len_raw)?;
                let len = if len_num.is_nan() || len_num <= 0.0 {
                    0u32
                } else {
                    len_num.floor() as u32
                };
                for index in 0..len {
                    let element = vm.get_str(keys_root.get(vm), &index.to_string())?;
                    if vm.is_undefined(element) {
                        continue;
                    }
                    skip.push(vm.to_property_key(element)?);
                }
            }
            vm.copy_data(src_root.get(vm), obj_root.get(vm), &skip)?;
            Ok(obj_root.get(vm))
        })
    }

    /// `ToPropKey` — convert a value to the property-key representation used
    /// for memoized member references: symbols pass through, everything else
    /// becomes a string (ECMA-262 §7.1.19, applied once per reference).
    pub(crate) fn prop_key_val(&mut self, val: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let prim = if self.is_object(val)? {
            self.to_primitive(val, Hint::String)?
        } else {
            val
        };
        if self.symbol_id(prim).is_some() || self.is_string(prim)? {
            return Ok(prim);
        }
        let text = self.to_string(prim)?;
        self.new_string(&text)
    }

    /// Numeric-index write used by helper state arrays.
    pub(crate) fn write_index(
        &mut self,
        arr: Val<'gc>,
        index: u32,
        value: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        self.create_data_property_or_throw(arr, &PKey::Index(index), value)
    }

    /// Spec: ECMA-262 §7.3.24 (`CopyDataProperties`).
    /// Roots `src` and `dst` across property key enumeration, descriptor lookup,
    /// getter invocation, and destination property creation so nursery
    /// evacuation inside user getters or proxies never invalidates handles.
    fn copy_data(&mut self, src: Val<'gc>, dst: Val<'gc>, skip: &[PKey]) -> Result<(), Fail<'gc>> {
        if self.is_nullish(src) {
            return Ok(());
        }
        self.with_native_roots(|vm| {
            let dst_root = vm.root_native(dst);
            let src_obj = if vm.is_object(src)? {
                src
            } else {
                vm.to_object(src)?
            };
            let src_root = vm.root_native(src_obj);
            for key in vm.own_property_keys(src_root.get(vm))? {
                if skip.iter().any(|skip_key| match (skip_key, &key) {
                    (PKey::Index(a), PKey::Index(b)) => a == b,
                    (PKey::Str(a), PKey::Str(b)) => a == b,
                    (PKey::Sym(a), PKey::Sym(b)) => a == b,
                    _ => false,
                }) {
                    continue;
                }
                if !vm
                    .own_property(src_root.get(vm), &key)?
                    .is_some_and(|desc| desc.enumerable)
                {
                    continue;
                }
                let src_val = src_root.get(vm);
                let value = vm.get(src_val, key.clone(), src_val)?;
                vm.create_data_property_or_throw(dst_root.get(vm), &key, value)?;
            }
            Ok(())
        })
    }

    pub(crate) fn array_push_val(
        &mut self,
        arr: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        self.create_data_push(arr, value)
    }

    pub(crate) fn read_index(&mut self, arr: Val<'gc>, index: u32) -> Result<Val<'gc>, Fail<'gc>> {
        self.get(arr, PKey::Index(index), arr)
    }

    /// The text of a primitive string whose code units it stands for exactly.
    pub(super) fn exact_text(&self, val: Val<'gc>) -> Result<Option<&str>, Fail<'gc>> {
        let Some(cell) = val.cell else {
            return Ok(None);
        };
        let object = self.scope.get(cell).map_err(fail_gc)?;
        Ok(object
            .is_primitive_string()
            .then(|| object.exact_text())
            .flatten())
    }

    /// Concatenation of two operands that need no `ToPrimitive`, when at least
    /// one is a String and both texts are exact. Well-formed texts join into
    /// the same string as their code units do (ECMA-262 §13.15.3 step 1.c).
    pub(super) fn concat_text(
        &mut self,
        left: Val<'gc>,
        right: Val<'gc>,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        let joined = match (self.exact_text(left)?, self.exact_text(right)?) {
            (Some(left), Some(right)) => {
                let mut joined = String::with_capacity(left.len().saturating_add(right.len()));
                joined.push_str(left);
                joined.push_str(right);
                joined
            }
            // Only an object can run script on conversion, and an object is a
            // cell.
            (Some(_), None) if right.cell.is_none() => {
                let suffix = self.to_string(right)?;
                let object = self
                    .scope
                    .get(left.cell.ok_or_else(|| host("missing string"))?);
                let text = object.map_err(fail_gc)?.text();
                let mut joined = String::with_capacity(text.len().saturating_add(suffix.len()));
                joined.push_str(text);
                joined.push_str(&suffix);
                joined
            }
            (None, Some(_)) if left.cell.is_none() => {
                let mut joined = self.to_string(left)?;
                let object = self
                    .scope
                    .get(right.cell.ok_or_else(|| host("missing string"))?);
                joined.push_str(object.map_err(fail_gc)?.text());
                joined
            }
            _ => return Ok(None),
        };
        self.new_string_owned(joined).map(Some)
    }
}

/// The number whose decimal spelling (ECMA-262 §7.1.21) is exactly `text`.
///
/// Runs for every string-keyed access on an exotic object, so it rejects an
/// ordinary name at its first byte and never allocates.
fn canonical_u32(text: &[u8]) -> Option<u32> {
    match text {
        [b'0'] => return Some(0),
        [b'1'..=b'9', ..] if text.len() <= 10 => {}
        _ => return None,
    }
    text.iter().try_fold(0_u32, |value, byte| {
        let digit = byte.is_ascii_digit().then(|| u32::from(byte - b'0'))?;
        value.checked_mul(10)?.checked_add(digit)
    })
}

pub(super) fn is_length(key: &PKey) -> bool {
    matches!(key, PKey::Str(text) if text == "length")
}

pub(super) fn is_named(key: &PKey, name: &str) -> bool {
    matches!(key, PKey::Str(text) if text == name)
}

pub(super) fn same_opt(left: Option<Gc<'_, JsCell>>, right: Option<Gc<'_, JsCell>>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => left.compressed().raw() == right.compressed().raw(),
        _ => false,
    }
}

pub(super) fn same_val(left: Val<'_>, right: Val<'_>) -> bool {
    match (left.cell, right.cell) {
        (Some(left), Some(right)) => left.compressed().raw() == right.compressed().raw(),
        (None, None) => left.bits == right.bits,
        _ => false,
    }
}

/// Parses a canonical numeric property key in the scan domain: ASCII digits in
/// canonical form (no leading zeros except `"0"` itself) with a value below
/// 2^53. Non-canonical numeric strings are never produced by integer scan
/// positions, so they cannot participate in array-method scans.
fn canonical_scan_key(text: &str) -> Option<u64> {
    let bytes = text.as_bytes();
    if bytes.is_empty() || !bytes[0].is_ascii_digit() {
        return None;
    }
    if bytes.len() > 1 && bytes[0] == b'0' {
        return None;
    }
    if bytes.len() > 16 {
        return None;
    }
    let mut value = 0u64;
    for b in bytes {
        if !b.is_ascii_digit() {
            return None;
        }
        value = value.checked_mul(10)?.checked_add(u64::from(b - b'0'))?;
    }
    if value >= 9_007_199_254_740_991 {
        return None;
    }
    Some(value)
}
