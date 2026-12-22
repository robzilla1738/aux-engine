//! Property, environment, call, and iteration operations.
//!
//! Spec: ECMA-262 §7.1 (conversion), §7.2.14 (`instanceof`), §7.3 (Get, Set, Has),
//! §9.1 (environment records), §10.2 (function objects), §10.3 (`this`),
//! §13.11–§13.15 (operators), §14.7 (iteration), §14.15 (`try`), §22.2 (RegExp),
//! §25.5 (JSON).

use std::collections::{BTreeSet, HashSet};

mod array_from;
mod array_map;
mod module_runtime;
mod plain_access;

use ae_gc::{EphemeronMapId, Gc};
use ae_js_bytecode::{
    BIN_ADD, BIN_AND, BIN_BIT_AND, BIN_BIT_OR, BIN_BIT_XOR, BIN_DIV, BIN_EQ, BIN_GT, BIN_GTE,
    BIN_IN, BIN_INSTANCEOF, BIN_LT, BIN_LTE, BIN_MUL, BIN_NE, BIN_NULLISH, BIN_OR, BIN_POW,
    BIN_REM, BIN_SEQ, BIN_SHL, BIN_SHR, BIN_SNE, BIN_SUB, BIN_USHR, CALL_EVAL, CALL_METHOD,
    CALL_NEW, DECL_CONST, DECL_FNNAME, DECL_FUNCTION, DECL_GLOBAL, DECL_LET, DECL_VAR, UN_BITNOT,
    UN_DEC, UN_INC, UN_MINUS, UN_NOT, UN_NUMERIC, UN_PLUS, UN_STR, UN_TYPEOF, UN_VOID,
    compile_script_with_super,
};
use ae_regex::RegExp;
use icu_normalizer::{ComposingNormalizer, DecomposingNormalizer};

use crate::bigint::{BigInt, BigIntError};
use crate::cell::{
    BIND_CONST, BIND_LET, BIND_VAR, Binding, ITER_ARR_ENTRY, ITER_ARR_KEY, ITER_MAP_KEY,
    ITER_MAP_VALUE, ITER_RE_MATCHALL, ITER_SET_ENTRY, ITER_SET_VALUE, ITER_TA_ENTRY, ITER_TA_KEY,
    ITER_TA_VALUE, JsCell, KIND_ARGUMENTS, KIND_ARRAY, KIND_ENV, KIND_ERROR, KIND_FUNCTION,
    KIND_HTMLDDA, KIND_ITER, KIND_MAP, KIND_ORDINARY, KIND_PROXY, KIND_REGEXP, KIND_SET,
    KIND_STRING, KIND_TYPED_ARRAY, KIND_WEAK_BOX, KIND_WEAKMAP, KIND_WEAKSET, KIND_WEB_STORAGE,
    Key, MapEntry, Prop, Slot,
};
use crate::name::{Name, UniqueNames};
use crate::native::{
    self, N_BOUND, SYM_ASYNC_ITERATOR, SYM_ITERATOR, SYM_TO_STRING_TAG, SYM_UNSCOPABLES,
    WEAK_SYMBOL_KEYS,
};
use crate::value::{self, TAG_UNINIT};

/// ECMA-262 §9.5/§15.7.1: private element access is direct slot access that
/// never dispatches proxy traps — the elements live on the proxy object
/// itself, and the unguessable compiled keys can never reach user-defined
/// trap code either way, so bypassing the dispatch is observably exact.
fn private_keyed(key: &PKey) -> bool {
    matches!(key, PKey::Str(text) if crate::exec::compiled_private_key(text))
}

use super::super::exec_run::{
    ChainSeen, advance_string_index, binding_edge, element_edge, fail_gc, json_escape,
    json_escape_units, parse_key, prop_matches, prop_pos_pkey, prop_value_edge, slice_units,
    stored_key, utf16_units, write_slot,
};
use super::super::{
    ABSENT, CallMode, Fail, Frame, Hint, Interp, NO_DST, OwnProperty, PKey, Pending, Phase,
    PropertyDesc, ReMatch, TryRec, Val, VariableEnv, host, link,
};
use ae_js_syntax::{Stmt, parse_dynamic_function, parse_script_units};

/// `ToNumeric` result (ECMA-262 §7.1.3).
enum Numeric {
    Number(f64),
    BigInt(BigInt),
}

pub(in crate::exec) struct PropView {
    index: usize,
    pub(in crate::exec) accessor: bool,
    pub(in crate::exec) writable: bool,
    enumerable: bool,
    pub(in crate::exec) configurable: bool,
    imm: u64,
    edge: u32,
    pub(in crate::exec) getter: u32,
    pub(in crate::exec) setter: u32,
}

#[derive(Clone, Copy)]
struct ElementView {
    writable: bool,
    enumerable: bool,
    configurable: bool,
    imm: u64,
    edge: u32,
}

/// Boundary marker and parent edge of one environment record.
///
/// Identifier lookup reads the flags and bindings it needs from the same
/// verified cell, so only the fields that survive a partial read live here.
struct EnvSnap<'gc> {
    derived: bool,
    parent: Option<Gc<'gc, JsCell>>,
}

struct BindingView {
    index: usize,
    kind: u8,
    mutable: bool,
    initialized: bool,
    imm: u64,
    edge: u32,
}

enum Found<'gc> {
    Binding { env: Gc<'gc, JsCell>, index: usize },
    Object(Val<'gc>),
}

struct FuncSnap<'gc> {
    native_id: u32,
    func_id: u32,
    strict: bool,
    arrow: bool,
    constructable: bool,
    derived: bool,
    class_ctor: bool,
    env: Option<Gc<'gc, JsCell>>,
    this_val: Val<'gc>,
    target_val: Val<'gc>,
}

enum Invoke<'gc> {
    Done(Val<'gc>),
    Pushed,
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
fn unwind_exits_try(start_pc: u32, env_len: usize, end_pc: u32, target: usize, pc: u32) -> bool {
    env_len > target || (env_len == target && (pc >= end_pc || pc <= start_pc))
}

/// The four Unicode normalization forms of UAX #15.
#[derive(Clone, Copy, Debug)]
enum NormalizeForm {
    Nfc,
    Nfd,
    Nfkc,
    Nfkd,
}

impl NormalizeForm {
    /// Normalize UTF-16 code units, keeping unpaired surrogates verbatim.
    ///
    /// ICU4X normalizers accept `&str`, so ill-formed runs are split out and
    /// copied through unchanged. A lone surrogate can neither decompose nor
    /// compose, so treating it as a boundary matches the normalization of a
    /// code-point stream that still contains it.
    fn normalize_units(self, units: &[u16]) -> Vec<u16> {
        let mut out = Vec::with_capacity(units.len());
        let mut index = 0;
        while index < units.len() {
            let start = index;
            while index < units.len() {
                let unit = units[index];
                if (0xD800..0xDC00).contains(&unit) {
                    if index + 1 < units.len() && (0xDC00..0xE000).contains(&units[index + 1]) {
                        index += 2;
                        continue;
                    }
                    break;
                }
                if (0xDC00..0xE000).contains(&unit) {
                    break;
                }
                index += 1;
            }
            if start < index {
                let run: String = char::decode_utf16(units[start..index].iter().copied())
                    .map(|decoded| decoded.unwrap_or(char::REPLACEMENT_CHARACTER))
                    .collect();
                out.extend(self.normalize_str(&run).encode_utf16());
            }
            if index < units.len() {
                out.push(units[index]);
                index += 1;
            }
        }
        out
    }

    fn normalize_str(self, text: &str) -> String {
        let normalized = match self {
            Self::Nfc => ComposingNormalizer::new_nfc().normalize(text),
            Self::Nfd => DecomposingNormalizer::new_nfd().normalize(text),
            Self::Nfkc => ComposingNormalizer::new_nfkc().normalize(text),
            Self::Nfkd => DecomposingNormalizer::new_nfkd().normalize(text),
        };
        normalized.into_owned()
    }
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
            && self.scope.get(cell).map_err(fail_gc)?.kind == KIND_FUNCTION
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
                            let Some(prop) = cell.props.get_mut(idx) else {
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
                    let Some(prop) = cell.props.get_mut(view.index) else {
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

    pub(in super::super) fn def_accessor(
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
    pub(in super::super) fn def_accessor_with_configurable(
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
                        let Some(prop) = object.props.get_mut(view.index) else {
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
                    object.props[pos] = prop;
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
    fn key_index(key: &PKey) -> Option<u32> {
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
    fn mapped_link(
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
            .read_field(cell, |object| &object.target)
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
    fn mapped_unlink(&mut self, obj: Val<'gc>, index: u32) {
        let Some(cell) = obj.cell else {
            return;
        };
        let _ = self.scope.mutate_cell_payload(cell, |object| {
            if let Some(extra) = &mut object.extra
                && let Some(slot) = extra.keys.get_mut(index as usize)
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
                    .mutate_cell_payload(cell, |object| object.fn_name_deleted = true)
                    .map_err(fail_gc)?;
            }
            return Ok(true);
        }
        if kind == KIND_FUNCTION && is_named(&key, "name") && !self.fn_name_deleted(cell)? {
            // ECMA-262 §10.2.4: %ThrowTypeError%'s virtualized `name` is the
            // one non-configurable function name, so delete is rejected.
            if self.scope.get(cell).map_err(fail_gc)?.native_id == crate::native::N_THROW_TYPE_ERROR
            {
                return self.reject_delete(strict);
            }
            self.scope
                .mutate_cell_payload(cell, |object| object.fn_name_deleted = true)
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

    fn create_data_property(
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
                    || guard.props.iter().any(|prop| {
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
            for prop in &guard.props {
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
            for prop in &guard.props {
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
            for prop in &guard.props {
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
            for prop in &guard.props {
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
        Ok(self.scope.get(cell).map_err(fail_gc)?.number)
    }

    /// Write the `number` slot of an object cell.
    pub(crate) fn set_cell_number(&mut self, val: Val<'gc>, n: f64) -> Result<(), Fail<'gc>> {
        let Some(cell) = val.cell else {
            return Err(self.type_error("not an object"));
        };
        self.scope
            .mutate_cell(cell, |c, _| {
                c.number = n;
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
                return Ok(self.scope.get(cell).map_err(fail_gc)?.length);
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
                    let writable = self.scope.get(cell).map_err(fail_gc)?.length_writable;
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

    /// Enumerable string-keyed values or key/value pairs used by
    /// `Object.values` and `Object.entries` (ECMA-262 §20.1.2.21–22).
    pub(crate) fn object_values_or_entries(
        &mut self,
        source: Val<'gc>,
        entries: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let source = self.to_object(source)?;
        let keys = self.own_property_keys(source)?;
        let out = self.new_array()?;
        let mut out_index = 0u32;
        for key in keys {
            let key_text = match &key {
                PKey::Index(index) => index.to_string(),
                PKey::Str(text) => text.clone().into(),
                PKey::Sym(_) => continue,
            };
            let enumerable = self
                .own_property(source, &key)?
                .is_some_and(|desc| desc.enumerable);
            if !enumerable {
                continue;
            }
            let value = self.get(source, key, source)?;
            let item = if entries {
                let key_value = self.new_string(&key_text)?;
                let pair = self.new_array()?;
                self.create_data_index(pair, 0, key_value)?;
                self.create_data_index(pair, 1, value)?;
                pair
            } else {
                value
            };
            self.create_data_index(out, out_index, item)?;
            out_index = out_index.saturating_add(1);
        }
        Ok(out)
    }

    /// `FromPropertyDescriptor` (ECMA-262 §6.2.6.4) for ordinary descriptor objects.
    pub(crate) fn property_descriptor_object(
        &mut self,
        desc: &OwnProperty<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let out = self.new_object()?;
        if desc.accessor {
            let getter = desc.getter.unwrap_or_else(Val::undef);
            let setter = desc.setter.unwrap_or_else(Val::undef);
            self.create_data_str(out, "get", getter)?;
            self.create_data_str(out, "set", setter)?;
        } else {
            self.create_data_str(out, "value", desc.value)?;
            self.create_data_str(out, "writable", Val::bool(desc.writable))?;
        }
        self.create_data_str(out, "enumerable", Val::bool(desc.enumerable))?;
        self.create_data_str(out, "configurable", Val::bool(desc.configurable))?;
        Ok(out)
    }

    /// `Object.getOwnPropertyDescriptors` (ECMA-262 §20.1.2.9): every own key,
    /// including symbols, receives its own descriptor object.
    pub(crate) fn object_get_own_property_descriptors(
        &mut self,
        source: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let source = self.to_object(source)?;
        let out = self.new_object()?;
        for key in self.own_property_keys(source)? {
            let Some(desc) = self.own_property(source, &key)? else {
                continue;
            };
            let desc_obj = self.property_descriptor_object(&desc)?;
            self.create_data_property_or_throw(out, &key, desc_obj)?;
        }
        Ok(out)
    }

    /// `ObjectDefineProperties` (ECMA-262 §20.1.2.3.1). Enumerable own string
    /// and symbol keys of the properties object are read in own-key order;
    /// every descriptor object is observed and converted before any target
    /// definition is applied.
    pub(crate) fn object_define_properties(
        &mut self,
        obj: Val<'gc>,
        props: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !self.is_object(obj)? {
            return Err(self.type_error("Object.defineProperties target is not an object"));
        }
        let props = self.to_object(props)?;
        let keys = self.own_property_keys(props)?;
        let mut descriptors = Vec::new();
        for key in keys {
            let enumerable = self
                .own_property(props, &key)?
                .is_some_and(|desc| desc.enumerable);
            if !enumerable {
                continue;
            }
            let desc_obj = self.get(props, key.clone(), props)?;
            let desc = self.property_descriptor(desc_obj)?;
            descriptors.push((key, desc));
        }
        // ObjectDefineProperties reads and converts every descriptor before
        // defining any of them, so definitions cannot affect subsequent
        // descriptor observation or conversion.
        for (key, desc) in descriptors {
            if !self.define_own_property(obj, &key, desc)? {
                return Err(self.type_error("Cannot define property"));
            }
        }
        Ok(obj)
    }

    pub(crate) fn own_keys(
        &mut self,
        obj: Val<'gc>,
        enumerable_only: bool,
    ) -> Result<Vec<String>, Fail<'gc>> {
        let mut keys = Vec::new();
        for key in self.own_property_keys(obj)? {
            let text = match key {
                PKey::Index(index) => index.to_string(),
                PKey::Str(text) => text.into(),
                PKey::Sym(_) => continue,
            };
            if enumerable_only {
                let key = parse_key(&text);
                if !self
                    .own_property(obj, &key)?
                    .is_some_and(|desc| desc.enumerable)
                {
                    continue;
                }
            }
            keys.push(text);
        }
        Ok(keys)
    }

    /// Own property keys in the order required by ECMA-262 §10.1.11.1:
    /// integer indices ascending, then string keys in insertion order, then symbols.
    pub(crate) fn own_property_keys(&mut self, obj: Val<'gc>) -> Result<Vec<PKey>, Fail<'gc>> {
        let Some(cell) = obj.cell else {
            return Ok(Vec::new());
        };
        let kind = self.kind(cell)?;
        if kind == crate::cell::KIND_MODULE_NS {
            return self.namespace_keys(cell);
        }
        if kind == KIND_PROXY {
            return self.proxy_own_keys(cell);
        }
        // WHATWG Web IDL §3.9.7: a live `NodeList`/`HTMLCollection`/`CSSRuleList`
        // exposes its supported property indices as own properties, followed by
        // any own string properties and symbols.
        if (kind == crate::cell::KIND_DOM_COLLECTION && self.dom_collection_is_live(cell)?)
            || kind == crate::cell::KIND_CSS_RULE_LIST
        {
            let count = if kind == crate::cell::KIND_CSS_RULE_LIST {
                self.css_rule_list_len(cell)?
            } else {
                self.dom_collection_member_count(cell)?
            };
            let mut indexed: Vec<u32> = (0..count).collect();
            let mut named = Vec::new();
            for text in self.string_keys(cell, false)? {
                if let PKey::Index(index) = parse_key(&text) {
                    if index >= count {
                        indexed.push(index);
                    }
                } else {
                    named.push(text);
                }
            }
            indexed.sort_unstable();
            indexed.dedup();
            let mut keys: Vec<PKey> = indexed.into_iter().map(PKey::Index).collect();
            if let Some(shape) = self.dom_legacy_shape(cell)? {
                keys.extend(self.dom_legacy_named_keys(cell, shape)?);
            }
            keys.extend(named.into_iter().map(PKey::Str));
            let object = self.scope.get(cell).map_err(fail_gc)?;
            for prop in &object.props {
                if let Key::Sym(id) = prop.key {
                    keys.push(PKey::Sym(id));
                }
            }
            return Ok(keys);
        }
        let strings = self.string_keys(cell, false)?;
        let mut indexed = Vec::new();
        let mut named = Vec::new();
        for text in strings {
            if let PKey::Index(index) = parse_key(&text) {
                indexed.push((index, text));
            } else {
                named.push(text);
            }
        }
        indexed.sort_by_key(|(index, _)| *index);
        if kind == KIND_FUNCTION
            && !self.fn_name_deleted(cell)?
            && !named.iter().any(|text| text == "name")
        {
            let at = named
                .iter()
                .position(|text| text == "length")
                .map_or(0, |index| index.saturating_add(1));
            named.insert(at, "name".into());
        }
        let mut keys = Vec::new();
        for (index, _) in indexed {
            keys.push(PKey::Index(index));
        }
        // Web IDL §3.9.6: supported property names follow the indices and
        // precede the object's own string and symbol keys.
        if let Some(shape) = self.dom_legacy_shape(cell)? {
            keys.extend(self.dom_legacy_named_keys(cell, shape)?);
        }
        for text in named {
            keys.push(PKey::Str(text));
        }
        let object = self.scope.get(cell).map_err(fail_gc)?;
        for prop in &object.props {
            if let Key::Sym(id) = prop.key {
                keys.push(PKey::Sym(id));
            }
        }
        Ok(keys)
    }

    /// Convert a property key back into a JavaScript value for `CreateArrayFromList`.
    pub(crate) fn key_value(&mut self, key: &PKey) -> Result<Val<'gc>, Fail<'gc>> {
        match key {
            PKey::Sym(id) => Ok(Val::symbol(*id)),
            PKey::Index(index) => self.new_string(&index.to_string()),
            PKey::Str(text) => self.new_string(text),
        }
    }

    /// `[[GetOwnProperty]]` for the object shapes this tier implements.
    ///
    /// Spec: ECMA-262 §10.1.5.1, §10.4.2, §10.4.3.1, and §10.4.5.1.
    /// Typed-array integer indices are enumerable, writable, and
    /// non-configurable. String indices are enumerable while `length` is not;
    /// both are non-writable and non-configurable.
    /// ECMA-262 §10.4.4.1 — arguments exotic `[[GetOwnProperty]]`: while the
    /// index is linked the descriptor's value comes live from the binding.
    pub(crate) fn own_property(
        &mut self,
        obj: Val<'gc>,
        key: &PKey,
    ) -> Result<Option<OwnProperty<'gc>>, Fail<'gc>> {
        let mut found = self.own_property_inner(obj, key)?;
        if let (Some(prop), Some(index)) = (found.as_mut(), Self::key_index(key)) {
            if let Some((env, pos)) = self.mapped_link(obj, index)? {
                prop.value = self.read_binding(env, pos, false)?;
            }
        }
        Ok(found)
    }
    fn own_property_inner(
        &mut self,
        obj: Val<'gc>,
        key: &PKey,
    ) -> Result<Option<OwnProperty<'gc>>, Fail<'gc>> {
        let Some(cell) = obj.cell else {
            return Ok(None);
        };
        let kind = self.kind(cell)?;
        if kind == crate::cell::KIND_MODULE_NS
            && let Some(name) = module_runtime::namespace_name(key)
        {
            return self.namespace_own_str(cell, name.as_ref());
        }
        if kind == KIND_PROXY && !private_keyed(key) {
            return self.proxy_get_own_property(cell, key);
        }
        // WHATWG Web IDL §3.9.4: every supported property index of a live
        // `NodeList`/`HTMLCollection` is a non-writable, enumerable,
        // configurable own data property whose value is the live member. An own
        // property (script shadow) takes precedence. §3.9.1 adds the named
        // properties of `HTMLCollection`, `NamedNodeMap`, and `DOMStringMap`.
        if kind == crate::cell::KIND_DOM_COLLECTION
            && self.dom_collection_is_live(cell)?
            && self.prop_at(cell, key)?.is_none()
            && let Some(index) = Self::key_index(key)
            && let Some(value) = self.dom_collection_index(cell, index)?
        {
            return Ok(Some(OwnProperty {
                value,
                getter: None,
                setter: None,
                writable: false,
                enumerable: true,
                configurable: true,
                accessor: false,
            }));
        }
        if kind == crate::cell::KIND_CSS_RULE_LIST
            && self.prop_at(cell, key)?.is_none()
            && let Some(index) = Self::key_index(key)
            && let Some(value) = self.css_rule_list_index(cell, index)?
        {
            return Ok(Some(OwnProperty {
                value,
                getter: None,
                setter: None,
                writable: false,
                enumerable: true,
                configurable: true,
                accessor: false,
            }));
        }
        if let Some(own) = self.dom_legacy_named_own_property(cell, key)? {
            return Ok(Some(own));
        }
        if kind == KIND_TYPED_ARRAY
            && let Some(index) = self.typed_numeric_index(key)
        {
            if !self.typed_array_has_index(cell, index)? {
                return Ok(None);
            }
            // Immutable-arraybuffer proposal: an element of an immutable
            // buffer is a non-writable, non-configurable data property; every
            // mutable buffer keeps the fully writable/configurable shape.
            let mutable = !self.typed_array_immutable(cell)?;
            return Ok(Some(OwnProperty {
                value: self.typed_array_get(cell, index)?,
                getter: None,
                setter: None,
                writable: mutable,
                enumerable: true,
                configurable: mutable,
                accessor: false,
            }));
        }
        if kind == KIND_ARRAY && is_length(key) {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            return Ok(Some(OwnProperty {
                value: Val::number(object.length),
                getter: None,
                setter: None,
                writable: object.length_writable,
                enumerable: false,
                configurable: kind == KIND_ARGUMENTS,
                accessor: false,
            }));
        }
        if kind == KIND_REGEXP {
            if is_named(key, "lastIndex") {
                let (imm, raw, writable) = {
                    let object = self.scope.get(cell).map_err(fail_gc)?;
                    (
                        object.regexp_last_imm(),
                        object.regexp_last_field().raw().raw(),
                        object.regexp_li_writable,
                    )
                };
                let value = self.read_edge(cell, imm, raw, JsCell::regexp_last_field)?;
                return Ok(Some(OwnProperty {
                    value,
                    getter: None,
                    setter: None,
                    writable,
                    enumerable: false,
                    configurable: false,
                    accessor: false,
                }));
            }
        }

        if kind == KIND_STRING {
            if is_length(key) {
                let length = self.with_string_units(Val::from_cell(cell), <[u16]>::len)?;
                return Ok(Some(OwnProperty {
                    value: Val::number(length as f64),
                    getter: None,
                    setter: None,
                    writable: false,
                    enumerable: false,
                    configurable: false,
                    accessor: false,
                }));
            }
            // A string index reads one UTF-16 code unit; a surrogate pair
            // therefore surfaces as two lone-surrogate strings.
            if let PKey::Index(index) = key
                && let Some(unit) = self.with_string_units(Val::from_cell(cell), |units| {
                    units.get(value::u32_as_usize(*index)).copied()
                })?
            {
                return Ok(Some(OwnProperty {
                    value: self.new_string_units(&[unit])?,
                    getter: None,
                    setter: None,
                    writable: false,
                    enumerable: true,
                    configurable: false,
                    accessor: false,
                }));
            }
        }
        if let Some(view) = self.prop_at(cell, key)? {
            if view.accessor {
                let getter = if view.getter == 0 {
                    None
                } else {
                    Some(
                        self.read_edge(cell, value::undef(), view.getter, move |object| {
                            object
                                .props
                                .get(view.index)
                                .map(|prop| &prop.getter)
                                .unwrap_or(&object.proto)
                        })?,
                    )
                };
                let setter = if view.setter == 0 {
                    None
                } else {
                    Some(
                        self.read_edge(cell, value::undef(), view.setter, move |object| {
                            object
                                .props
                                .get(view.index)
                                .map(|prop| &prop.setter)
                                .unwrap_or(&object.proto)
                        })?,
                    )
                };
                return Ok(Some(OwnProperty {
                    value: Val::undef(),
                    getter,
                    setter,
                    writable: false,
                    enumerable: view.enumerable,
                    configurable: view.configurable,
                    accessor: true,
                }));
            }
            let value = self.read_edge(cell, view.imm, view.edge, move |object| {
                object
                    .props
                    .get(view.index)
                    .map(|prop| &prop.value.edge)
                    .unwrap_or(&object.proto)
            })?;
            return Ok(Some(OwnProperty {
                value,
                getter: None,
                setter: None,
                writable: view.writable,
                enumerable: view.enumerable,
                configurable: view.configurable,
                accessor: false,
            }));
        }
        if kind == KIND_FUNCTION && is_named(key, "name") && !self.fn_name_deleted(cell)? {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            let name = object.name.clone();
            // ECMA-262 §10.2.4: %ThrowTypeError% alone carries a
            // non-configurable name among virtualized function names.
            let configurable = object.native_id != crate::native::N_THROW_TYPE_ERROR;
            return Ok(Some(OwnProperty {
                value: self.new_string(&name)?,
                getter: None,
                setter: None,
                writable: false,
                enumerable: false,
                configurable,
                accessor: false,
            }));
        }
        if (kind == KIND_ARRAY || kind == KIND_ARGUMENTS)
            && let PKey::Index(index) = key
            && let Some(element) = self.element_at(cell, *index)?
        {
            let value = self.read_edge(cell, element.imm, element.edge, move |object| {
                object
                    .elements_map()
                    .and_then(|map| map.get(*index))
                    .map(|element| &element.slot.edge)
                    .unwrap_or(&object.proto)
            })?;
            return Ok(Some(OwnProperty {
                value,
                getter: None,
                setter: None,
                writable: element.writable,
                enumerable: element.enumerable,
                configurable: element.configurable,
                accessor: false,
            }));
        }
        if kind == KIND_WEB_STORAGE
            && !is_named(key, "length")
            && self.storage_named_visible(cell, key)?
            && let Some(value) = self.storage_lookup(cell, key)?
        {
            // Web IDL §3.9.1/§3.7.4.1: visible named properties are
            // writable, enumerable, configurable data descriptors.
            return Ok(Some(OwnProperty {
                value,
                getter: None,
                setter: None,
                writable: true,
                enumerable: true,
                configurable: true,
                accessor: false,
            }));
        }
        Ok(None)
    }

    /// Spec: ECMA-262 §20.1.3.4 steps 3–5. Only the receiver's own
    /// property descriptor participates; the prototype chain is not consulted.
    pub(crate) fn own_property_is_enumerable(
        &mut self,
        obj: Val<'gc>,
        key: &PKey,
    ) -> Result<bool, Fail<'gc>> {
        Ok(self
            .own_property(obj, key)?
            .is_some_and(|desc| desc.enumerable))
    }

    /// Find an accessor by walking the prototype chain for the legacy
    /// `__lookupGetter__` and `__lookupSetter__` methods (ECMA-262 §20.1.3.9.3–4).
    pub(crate) fn lookup_accessor(
        &mut self,
        obj: Val<'gc>,
        key: &PKey,
        getter: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        // The walk ascends through [[GetPrototypeOf]] at every step rather
        // than reading raw cell links, so a proxy in the chain answers with
        // its trap result — including an abrupt completion, which the legacy
        // lookup methods must propagate (ECMA-262 §B.2.2.4-5 step 4.c).
        let mut current = obj;
        let mut seen = ChainSeen::new();
        while let Some(cell) = current.cell {
            let raw = cell.compressed().raw();
            if seen.visit(raw) {
                break;
            }
            if let Some(desc) = self.own_property(current, key)? {
                if !desc.accessor {
                    return Ok(Val::undef());
                }
                return Ok(if getter {
                    desc.getter.unwrap_or_else(Val::undef)
                } else {
                    desc.setter.unwrap_or_else(Val::undef)
                });
            }
            current = self.get_prototype(current)?;
        }
        Ok(Val::undef())
    }

    pub(crate) fn get_prototype(&mut self, obj: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = obj.cell else {
            return Ok(Val::null());
        };
        if self.kind(cell)? == KIND_PROXY {
            return self.proxy_get_prototype(cell);
        }
        Ok(match self.proto_of(cell)? {
            Some(proto) => Val::from_cell(proto),
            None => Val::null(),
        })
    }

    pub(crate) fn set_prototype(
        &mut self,
        obj: Val<'gc>,
        proto: Val<'gc>,
        strict: bool,
    ) -> Result<(), Fail<'gc>> {
        if self.is_nullish(obj) {
            return Err(self.type_error("Object.setPrototypeOf called on null or undefined"));
        }
        if !self.is_null(proto) && !self.is_object(proto)? {
            return Err(self.type_error("Object prototype may only be an Object or null"));
        }
        if !self.is_object(obj)? {
            return self.strict_fail(strict, "Cannot set prototype of a primitive");
        }
        if self.set_prototype_status(obj, proto)? {
            Ok(())
        } else {
            self.strict_fail(strict, "Cannot set prototype")
        }
    }

    /// Ordinary `[[SetPrototypeOf]]` (ECMA-262 §10.1.2.1), including the
    /// same-value, extensibility, and cycle Boolean failure cases.
    pub(crate) fn set_prototype_status(
        &mut self,
        obj: Val<'gc>,
        proto: Val<'gc>,
    ) -> Result<bool, Fail<'gc>> {
        let Some(cell) = obj.cell else {
            return Ok(false);
        };
        if self.kind(cell)? == KIND_PROXY {
            return self.proxy_set_prototype(cell, proto);
        }
        let (_, extensible) = self.flags(cell)?;
        let next = proto.cell;
        let current = self.proto_of(cell)?;
        if same_opt(current, next) {
            return Ok(true);
        }
        // ECMA-262 §9.4.7: the Object prototype object is an immutable
        // prototype exotic object — its [[SetPrototypeOf]] answers true only
        // for the value it already holds, never for a chain mutation.
        if cell.compressed().raw() == self.object_proto.compressed().raw() {
            return Ok(false);
        }
        if !extensible {
            return Ok(false);
        }
        if let Some(next_cell) = next
            && self.proto_cycle(cell, next_cell)?
        {
            return Ok(false);
        }
        self.scope
            .write_field(cell, |object| &object.proto, next)
            .map_err(fail_gc)?;
        Ok(true)
    }

    /// `ToPropertyDescriptor` (ECMA-262 §6.2.6.5), including inherited
    /// descriptor fields and the exact evaluation order required by the spec.
    pub(crate) fn property_descriptor(
        &mut self,
        obj: Val<'gc>,
    ) -> Result<PropertyDesc<'gc>, Fail<'gc>> {
        if !self.is_object(obj)? {
            return Err(self.type_error("Property description must be an object"));
        }
        self.with_native_roots(|vm| {
            let obj = vm.root_native(obj);
            let mut desc = PropertyDesc::empty();
            let mut data = None;
            let mut get = None;
            if vm.has(obj.get(vm), &PKey::Str("enumerable".into()))? {
                let value = vm.get_str(obj.get(vm), "enumerable")?;
                desc.enumerable = Some(vm.to_boolean(value)?);
            }
            if vm.has(obj.get(vm), &PKey::Str("configurable".into()))? {
                let value = vm.get_str(obj.get(vm), "configurable")?;
                desc.configurable = Some(vm.to_boolean(value)?);
            }
            if vm.has(obj.get(vm), &PKey::Str("value".into()))? {
                let value = vm.get_str(obj.get(vm), "value")?;
                data = Some(vm.root_native(value));
            }
            if vm.has(obj.get(vm), &PKey::Str("writable".into()))? {
                let value = vm.get_str(obj.get(vm), "writable")?;
                desc.writable = Some(vm.to_boolean(value)?);
            }
            if vm.has(obj.get(vm), &PKey::Str("get".into()))? {
                let getter = vm.get_str(obj.get(vm), "get")?;
                if !vm.is_undefined(getter) && !vm.is_callable(getter)? {
                    return Err(vm.type_error("Getter must be a function"));
                }
                get = Some(vm.root_native(getter));
            }
            if vm.has(obj.get(vm), &PKey::Str("set".into()))? {
                let setter = vm.get_str(obj.get(vm), "set")?;
                if !vm.is_undefined(setter) && !vm.is_callable(setter)? {
                    return Err(vm.type_error("Setter must be a function"));
                }
                desc.setter = Some(setter);
            }
            desc.value = data.map(|value| value.get(vm));
            desc.getter = get.map(|getter| getter.get(vm));
            if desc.is_accessor() && desc.is_data() {
                return Err(vm.type_error("Invalid property descriptor"));
            }
            Ok(desc)
        })
    }

    /// Object-model `[[DefineOwnProperty]]` returning the spec Boolean rather
    /// than throwing for an incompatible descriptor.
    ///
    /// Spec: ECMA-262 §10.1.6, §10.4.2.1, and §10.4.5.4.
    /// ECMA-262 §10.4.4.2 — arguments exotic `[[DefineOwnProperty]]`: a bare
    /// writable:false redefinition snapshots the live binding value into the
    /// property first; a successful define then writes through to the binding
    /// or severs the link for accessor shapes and writability loss.
    pub(crate) fn define_own_property(
        &mut self,
        obj: Val<'gc>,
        key: &PKey,
        desc: PropertyDesc<'gc>,
    ) -> Result<bool, Fail<'gc>> {
        if let Some(cell) = obj.cell
            && self.kind(cell)? == crate::cell::KIND_MODULE_NS
            && let Some(name) = module_runtime::namespace_name(key)
        {
            // An export's descriptor is writable, enumerable, and
            // non-configurable. A request that does not change those
            // attributes succeeds; anything else is rejected. Absent
            // exports cannot be created.
            if !self.namespace_has(cell, name.as_ref())? {
                return Ok(false);
            }
            let changes_value =
                desc.value.is_some() || desc.getter.is_some() || desc.setter.is_some();
            let conflicts = desc.writable == Some(false)
                || desc.enumerable == Some(false)
                || desc.configurable == Some(true);
            return Ok(!changes_value && !conflicts);
        }
        let index = Self::key_index(key);
        let link = match index {
            Some(at) => self.mapped_link(obj, at)?,
            None => None,
        };
        let is_accessor = desc.getter.is_some() || desc.setter.is_some();
        let is_data = desc.value.is_some() || desc.writable.is_some();
        let desc_value = desc.value;
        let write_false = desc.writable == Some(false);
        let mut adjusted = desc;
        if link.is_some() && is_data && adjusted.value.is_none() && write_false {
            if let Some((env, pos)) = link {
                adjusted.value = Some(self.read_binding(env, pos, false)?);
            }
        }
        let allowed = self.define_own_property_inner(obj, key, adjusted)?;
        if !allowed {
            return Ok(false);
        }
        if let (Some((env, pos)), Some(at)) = (link, index) {
            if is_accessor {
                self.mapped_unlink(obj, at);
            } else {
                if let Some(value) = desc_value {
                    self.write_binding(env, pos, value, false)?;
                }
                if write_false {
                    self.mapped_unlink(obj, at);
                }
            }
        }
        Ok(true)
    }
    fn define_own_property_inner(
        &mut self,
        obj: Val<'gc>,
        key: &PKey,
        desc: PropertyDesc<'gc>,
    ) -> Result<bool, Fail<'gc>> {
        let Some(cell) = obj.cell else {
            return Ok(false);
        };
        let kind = self.kind(cell)?;
        // Web IDL §3.9.3. DOMRectList has no indexed setter.
        if kind == crate::cell::KIND_DOM_RECT_LIST && Self::key_index(key).is_some() {
            return Ok(false);
        }
        if kind == KIND_PROXY && !private_keyed(key) {
            return self.proxy_define_property(cell, key, desc);
        }
        if kind == KIND_TYPED_ARRAY
            && let Some(index) = self.typed_numeric_index(key)
        {
            return self.define_typed_index(cell, key, index, desc);
        }
        if kind == KIND_WEB_STORAGE
            && let Some(key_units) = Self::storage_units_key(key)
        {
            // Web IDL §3.9.3 step 2: accessor descriptors cannot describe a
            // named storage property; data descriptors invoke the named setter.
            if desc.is_accessor() || !desc.is_data() {
                return Err(self.type_error("Cannot redefine a Web Storage named property"));
            }
            let value = desc.value.unwrap_or_else(Val::undef);
            let value = self.to_string(value)?;
            self.storage_set_units(cell, key_units, utf16_units(&value))?;
            return Ok(true);
        }
        if kind == KIND_ARRAY {
            return self.array_define_own_property(cell, key, desc);
        }
        // Web IDL §3.9.3: the legacy platform object internal method decides
        // whether a supported index or name is definable at all.
        if let Some(allowed) = self.dom_legacy_define(cell, key, desc)? {
            return Ok(allowed);
        }
        self.ordinary_define_property(cell, key, desc)
    }

    fn ordinary_define_property(
        &mut self,
        cell: Gc<'gc, JsCell>,
        key: &PKey,
        desc: PropertyDesc<'gc>,
    ) -> Result<bool, Fail<'gc>> {
        let current = self.own_property(Val::from_cell(cell), key)?;
        let extensible = self.flags(cell)?.1;
        self.validate_apply_property_descriptor(cell, key, extensible, desc, current)
    }

    /// `ValidateAndApplyPropertyDescriptor` (ECMA-262 §10.1.6.3).
    pub(crate) fn validate_apply_property_descriptor(
        &mut self,
        cell: Gc<'gc, JsCell>,
        key: &PKey,
        extensible: bool,
        desc: PropertyDesc<'gc>,
        current: Option<OwnProperty<'gc>>,
    ) -> Result<bool, Fail<'gc>> {
        let Some(current) = current else {
            if !extensible {
                return Ok(false);
            }
            let enumerable = desc.enumerable.unwrap_or(false);
            let configurable = desc.configurable.unwrap_or(false);
            if desc.is_accessor() {
                self.write_complete_property(
                    cell,
                    key,
                    true,
                    Val::undef(),
                    false,
                    enumerable,
                    configurable,
                    desc.getter.unwrap_or_else(Val::undef),
                    desc.setter.unwrap_or_else(Val::undef),
                )?;
            } else {
                self.write_complete_property(
                    cell,
                    key,
                    false,
                    desc.value.unwrap_or_else(Val::undef),
                    desc.writable.unwrap_or(false),
                    enumerable,
                    configurable,
                    Val::undef(),
                    Val::undef(),
                )?;
            }
            return Ok(true);
        };
        if !desc.has_any() {
            return Ok(true);
        }
        if !current.configurable {
            if desc.configurable == Some(true) {
                return Ok(false);
            }
            if desc
                .enumerable
                .is_some_and(|enumerable| enumerable != current.enumerable)
            {
                return Ok(false);
            }
            if !desc.is_generic() && desc.is_accessor() != current.accessor {
                return Ok(false);
            }
            if current.accessor {
                let current_getter = current.getter.unwrap_or_else(Val::undef);
                let current_setter = current.setter.unwrap_or_else(Val::undef);
                if let Some(getter) = desc.getter
                    && !self.same_value(getter, current_getter)?
                {
                    return Ok(false);
                }
                if let Some(setter) = desc.setter
                    && !self.same_value(setter, current_setter)?
                {
                    return Ok(false);
                }
            } else if !current.writable {
                if desc.writable == Some(true) {
                    return Ok(false);
                }
                if let Some(value) = desc.value
                    && !self.same_value(value, current.value)?
                {
                    return Ok(false);
                }
            }
        }

        let target_accessor = if desc.is_generic() {
            current.accessor
        } else {
            desc.is_accessor()
        };
        let enumerable = desc.enumerable.unwrap_or(current.enumerable);
        let configurable = desc.configurable.unwrap_or(current.configurable);
        let (value, writable, getter, setter) = if target_accessor != current.accessor {
            if target_accessor {
                (
                    Val::undef(),
                    false,
                    desc.getter.unwrap_or_else(Val::undef),
                    desc.setter.unwrap_or_else(Val::undef),
                )
            } else {
                (
                    desc.value.unwrap_or_else(Val::undef),
                    desc.writable.unwrap_or(false),
                    Val::undef(),
                    Val::undef(),
                )
            }
        } else if target_accessor {
            (
                Val::undef(),
                false,
                desc.getter.or(current.getter).unwrap_or_else(Val::undef),
                desc.setter.or(current.setter).unwrap_or_else(Val::undef),
            )
        } else {
            (
                desc.value.unwrap_or(current.value),
                desc.writable.unwrap_or(current.writable),
                Val::undef(),
                Val::undef(),
            )
        };
        self.write_complete_property(
            cell,
            key,
            target_accessor,
            value,
            writable,
            enumerable,
            configurable,
            getter,
            setter,
        )?;
        Ok(true)
    }

    #[allow(clippy::too_many_arguments)]
    fn write_complete_property(
        &mut self,
        cell: Gc<'gc, JsCell>,
        key: &PKey,
        accessor: bool,
        value: Val<'gc>,
        writable: bool,
        enumerable: bool,
        configurable: bool,
        getter: Val<'gc>,
        setter: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        let kind = self.kind(cell)?;
        if kind == KIND_ARRAY && is_length(key) {
            let Some(number) = self.as_number(value) else {
                return Err(host("array length is not numeric"));
            };
            self.scope
                .mutate_cell_payload(cell, |object| {
                    object.length = number;
                    object.length_writable = writable;
                })
                .map_err(fail_gc)?;
            return Ok(());
        }
        // String indices, string length, and RegExp source/flags are immutable
        // virtual properties. Validation has already rejected every observable
        // mutation, so a successful validating descriptor is a no-op.
        if kind == KIND_STRING && self.is_string_unit_key(Val::from_cell(cell), key)? {
            return Ok(());
        }
        if kind == KIND_REGEXP && is_named(key, "lastIndex") && !accessor {
            // Attribute mutations ride along: freeze and defineProperty can
            // strip writability — validation upstream has already merged the
            // descriptor against the current attributes, so the bit arriving
            // here is the correct end state. The value is stored uncoerced;
            // `ToLength` happens where a matcher reads it.
            self.scope
                .mutate_cell(cell, |object, token| {
                    object.regexp_li_writable = writable;
                    write_slot(token, &mut object.extra_mut().regexp_last, value);
                })
                .map_err(fail_gc)?;
            return Ok(());
        }
        if (kind == KIND_ARRAY || kind == KIND_ARGUMENTS)
            && let PKey::Index(index) = key
        {
            if accessor {
                let stored = stored_key(key);
                self.scope
                    .mutate_cell(cell, |object, token| {
                        if let Some(elements) = object.elements_map_mut_opt() {
                            elements.remove(*index);
                        }
                        let mut prop = Prop::data(stored, value::undef());
                        prop.accessor = true;
                        prop.writable = false;
                        prop.enumerable = enumerable;
                        prop.configurable = configurable;
                        prop.getter = token.field_option(getter.cell);
                        prop.setter = token.field_option(setter.cell);
                        if let Some(pos) = prop_pos_pkey(object, key) {
                            object.props[pos] = prop;
                        } else {
                            object.push_prop(prop);
                        }
                    })
                    .map_err(fail_gc)?;
            } else {
                // A same-named string property has to disappear, which rewrites
                // a second edge; only that rare shape needs the whole-object
                // transaction.
                let shadowed = {
                    let object = self.scope.get(cell).map_err(fail_gc)?;
                    object.props.iter().any(|prop| prop_matches(&prop.key, key))
                };
                if shadowed {
                    self.scope
                        .mutate_cell(cell, |object, token| {
                            object.retain_props(|prop| !prop_matches(&prop.key, key));
                            let element = object.elements_map_mut().get_or_insert_default(*index);
                            write_slot(token, &mut element.slot, value);
                            element.writable = writable;
                            element.enumerable = enumerable;
                            element.configurable = configurable;
                        })
                        .map_err(fail_gc)?;
                } else {
                    // One-element store: barrier only the element's own edge.
                    self.scope
                        .mutate_cell_field(
                            cell,
                            |object| element_edge(object, *index),
                            |object, token| {
                                let element =
                                    object.elements_map_mut().get_or_insert_default(*index);
                                write_slot(token, &mut element.slot, value);
                                element.writable = writable;
                                element.enumerable = enumerable;
                                element.configurable = configurable;
                            },
                        )
                        .map_err(fail_gc)?;
                }
            }
            return Ok(());
        }
        if !accessor {
            let existing = {
                let object = self.scope.get(cell).map_err(fail_gc)?;
                prop_pos_pkey(object, key).map(|pos| (pos, object.props[pos].accessor))
            };
            match existing {
                None => {
                    return self.push_data(cell, key, value, writable, enumerable, configurable);
                }
                Some((pos, false)) => {
                    self.scope
                        .mutate_cell_field(
                            cell,
                            |object| prop_value_edge(object, pos),
                            |object, token| {
                                if let Some(prop) = object.props.get_mut(pos) {
                                    prop.writable = writable;
                                    prop.enumerable = enumerable;
                                    prop.configurable = configurable;
                                    write_slot(token, &mut prop.value, value);
                                }
                            },
                        )
                        .map_err(fail_gc)?;
                    return Ok(());
                }
                Some((_, true)) => {}
            }
        }
        let stored = stored_key(key);
        self.scope
            .mutate_cell(cell, |object, token| {
                let mut prop = Prop::data(stored, value::undef());
                prop.accessor = accessor;
                prop.writable = writable;
                prop.enumerable = enumerable;
                prop.configurable = configurable;
                if accessor {
                    prop.getter = token.field_option(getter.cell);
                    prop.setter = token.field_option(setter.cell);
                } else {
                    write_slot(token, &mut prop.value, value);
                }
                if let Some(pos) = prop_pos_pkey(object, key) {
                    object.props[pos] = prop;
                } else {
                    object.push_prop(prop);
                }
            })
            .map_err(fail_gc)?;
        Ok(())
    }

    fn array_define_own_property(
        &mut self,
        cell: Gc<'gc, JsCell>,
        key: &PKey,
        desc: PropertyDesc<'gc>,
    ) -> Result<bool, Fail<'gc>> {
        if is_length(key) {
            return self.array_set_length(cell, desc);
        }
        if let PKey::Index(index) = key {
            let (length, length_writable) = {
                let object = self.scope.get(cell).map_err(fail_gc)?;
                (object.length, object.length_writable)
            };
            if f64::from(*index) >= length && !length_writable {
                return Ok(false);
            }
            if !self.ordinary_define_property(cell, key, desc)? {
                return Ok(false);
            }
            if f64::from(*index) >= length {
                self.set_array_length_min(cell, index.saturating_add(1))?;
            }
            return Ok(true);
        }
        self.ordinary_define_property(cell, key, desc)
    }

    /// `ArraySetLength` (ECMA-262 §10.4.2.4).
    fn array_set_length(
        &mut self,
        cell: Gc<'gc, JsCell>,
        desc: PropertyDesc<'gc>,
    ) -> Result<bool, Fail<'gc>> {
        let key = PKey::Str("length".into());
        let Some(value) = desc.value else {
            return self.ordinary_define_property(cell, &key, desc);
        };
        let first = self.to_number(value)?;
        let new_length = value::to_uint32(first);
        let number_length = self.to_number(value)?;
        let canonical = f64::from(new_length);
        if canonical != number_length {
            return Err(self.range_error("Invalid array length"));
        }
        let mut new_desc = desc;
        new_desc.value = Some(Val::number(canonical));
        let (old_length, old_writable) = {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            (object.length, object.length_writable)
        };
        if canonical >= old_length {
            return self.ordinary_define_property(cell, &key, new_desc);
        }
        if !old_writable {
            return Ok(false);
        }
        let new_writable = new_desc.writable.unwrap_or(true);
        if !new_writable {
            new_desc.writable = Some(true);
        }
        if !self.ordinary_define_property(cell, &key, new_desc)? {
            return Ok(false);
        }
        let indexes = self.array_index_keys(cell)?;
        // ECMA-262 §10.4.2.4 step 15 deletes the truncated indices from the
        // highest down and stops at the first one it cannot delete. The
        // receiver is a real array, so no proxy trap or user code runs
        // between those deletions: every removable tail index is dropped in
        // one barrier transaction instead of one full-object trace each.
        let mut removable = Vec::new();
        let mut pinned = None;
        {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            for index in indexes.into_iter().rev() {
                if index < new_length {
                    continue;
                }
                let blocked = object
                    .props
                    .iter()
                    .find(|prop| prop_matches(&prop.key, &PKey::Index(index)))
                    .is_some_and(|prop| !prop.configurable)
                    || object
                        .elements_map()
                        .and_then(|map| map.get(index))
                        .is_some_and(|element| !element.configurable);
                if blocked {
                    pinned = Some(index);
                    break;
                }
                removable.push(index);
            }
        }
        if !removable.is_empty() {
            self.scope
                .mutate_cell(cell, |object, _| {
                    for index in &removable {
                        if let Some(elements) = object.elements_map_mut_opt() {
                            elements.remove(*index);
                        }
                        object
                            .props
                            .retain(|prop| !prop_matches(&prop.key, &PKey::Index(*index)));
                    }
                })
                .map_err(fail_gc)?;
        }
        if let Some(index) = pinned {
            self.scope
                .mutate_cell(cell, |object, _| {
                    object.length = f64::from(index) + 1.0;
                    if !new_writable {
                        object.length_writable = false;
                    }
                })
                .map_err(fail_gc)?;
            return Ok(false);
        }
        if !new_writable {
            let mut readonly = PropertyDesc::empty();
            readonly.writable = Some(false);
            let _applied = self.ordinary_define_property(cell, &key, readonly)?;
        }
        Ok(true)
    }

    fn array_index_keys(&mut self, cell: Gc<'gc, JsCell>) -> Result<Vec<u32>, Fail<'gc>> {
        let object = self.scope.get(cell).map_err(fail_gc)?;
        let mut keys = BTreeSet::new();
        if let Some(elements) = object.elements_map() {
            keys.extend(elements.keys_vec());
        }
        for prop in &object.props {
            if let Key::Str(text) = &prop.key
                && let PKey::Index(index) = parse_key(text)
            {
                keys.insert(index);
            }
        }
        Ok(keys.into_iter().collect())
    }

    /// `DefinePropertyOrThrow` used by `Object.defineProperty` and object literals.
    /// The object-model Boolean is produced by [`Self::define_own_property`].
    pub(crate) fn define_property(
        &mut self,
        obj: Val<'gc>,
        key: Val<'gc>,
        desc: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !self.is_object(obj)? {
            return Err(self.type_error("Object.defineProperty called on non-object"));
        }
        let key = self.val_key(key)?;
        let desc = self.property_descriptor(desc)?;
        if !self.define_own_property(obj, &key, desc)? {
            return Err(self.type_error("Cannot define property"));
        }
        Ok(obj)
    }

    /// `DefinePropertyOrThrow` for the legacy Object prototype accessor
    /// methods (ECMA-262 §20.1.3.9.1–2 and §7.3.8). The descriptor is always
    /// an enumerable, configurable accessor; typed-array integer indices reject accessors.
    pub(crate) fn define_legacy_accessor(
        &mut self,
        obj: Val<'gc>,
        key: &PKey,
        func: Val<'gc>,
        getter: bool,
    ) -> Result<(), Fail<'gc>> {
        if obj.cell.is_none() {
            return Err(self.type_error("Cannot define a property on a primitive"));
        }
        // ECMA-262 §B.2.2.1-2: the legacy accessors define through
        // DefinePropertyOrThrow, so proxy traps observe the defineProperty
        // call and [[DefineOwnProperty]] validation applies wholesale —
        // non-extensible receivers, non-configurable collisions, and typed
        // array indices all reject through the shared path. Legacy accessors
        // are enumerable and configurable by specification.
        let (getter_func, setter_func) = if getter {
            (Some(func), None)
        } else {
            (None, Some(func))
        };
        let defined = self.define_own_property(
            obj,
            key,
            crate::exec::PropertyDesc {
                value: None,
                writable: None,
                getter: getter_func,
                setter: setter_func,
                enumerable: Some(true),
                configurable: Some(true),
            },
        )?;
        if !defined {
            return Err(self.type_error("Cannot define accessor on the receiver"));
        }
        Ok(())
    }

    /// `SetIntegrityLevel` (ECMA-262 §10.1.4.4 fragment): prevent extensions,
    /// then make every own property non-configurable and — for `frozen` —
    /// every data property non-writable. Elements and named properties share
    /// the attribute model, so both keyspaces are rewritten.
    pub(crate) fn set_integrity_level(
        &mut self,
        obj: Val<'gc>,
        frozen: bool,
    ) -> Result<bool, Fail<'gc>> {
        // ECMA-262 §10.1.4.4: the keys arrive through [[OwnPropertyKeys]] and
        // each redefinition through [[DefineOwnProperty]] — both internal
        // methods dispatch through proxy traps, so sealing a proxy reconfigures
        // its target rather than mutating the proxy shell.
        if !self.prevent_extensions(obj)? {
            return Ok(false);
        }
        let keys = self.own_property_keys(obj)?;
        for key in keys {
            // Frozen objects strip writability only from data properties —
            // applying the field to an accessor would reclassify it as a
            // data descriptor and convert the property. Seal never carries
            // the writable bit at all (ECMA-262 §10.1.4.4 step 7.b).
            let current = self.own_property(obj, &key)?;
            if frozen && current.is_none() {
                continue;
            }
            let mut desc = crate::exec::PropertyDesc::empty();
            desc.configurable = Some(false);
            if frozen && current.is_some_and(|prop| !prop.accessor) {
                desc.writable = Some(false);
            }
            if !self.define_own_property(obj, &key, desc)? {
                return Err(self.type_error("Cannot define property during integrity-level update"));
            }
        }
        Ok(true)
    }

    /// `TestIntegrityLevel` (ECMA-262 §10.1.4.5): extensible objects are never
    /// frozen or sealed; otherwise every own property must be non-configurable
    /// and — for the frozen test — data properties non-writable.
    pub(crate) fn test_integrity_level(
        &mut self,
        obj: Val<'gc>,
        frozen: bool,
    ) -> Result<bool, Fail<'gc>> {
        // ECMA-262 §10.1.4.5: extensibility, the key list, and every
        // descriptor read all travel through the object's own internal
        // methods, so a proxy answers for its target rather than for the
        // empty shell it presents structurally.
        if !self.is_object(obj)? {
            return Ok(true);
        }
        if self.extensible(obj)? {
            return Ok(false);
        }
        let keys = self.own_property_keys(obj)?;
        for key in keys {
            let Some(desc) = self.own_property(obj, &key)? else {
                continue;
            };
            if desc.configurable {
                return Ok(false);
            }
            if frozen && !desc.accessor && desc.writable {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(crate) fn prevent_extensions(&mut self, obj: Val<'gc>) -> Result<bool, Fail<'gc>> {
        let Some(cell) = obj.cell else {
            return Ok(false);
        };
        if self.kind(cell)? == KIND_PROXY {
            return self.proxy_prevent_extensions(cell);
        }
        // Web IDL §3.9.5: [[PreventExtensions]] on a legacy platform object
        // returns false, so the object remains extensible.
        if self.kind(cell)? == KIND_WEB_STORAGE {
            return Ok(false);
        }
        self.scope
            .mutate_cell_payload(cell, |object| object.extensible = false)
            .map_err(fail_gc)?;
        Ok(true)
    }

    pub(crate) fn extensible(&mut self, obj: Val<'gc>) -> Result<bool, Fail<'gc>> {
        if !self.is_object(obj)? {
            return Ok(false);
        }
        let Some(cell) = obj.cell else {
            return Ok(false);
        };
        if self.kind(cell)? == KIND_PROXY {
            return self.proxy_is_extensible(cell);
        }
        Ok(self.flags(cell)?.1)
    }

    pub(crate) fn brand(&mut self, obj: Val<'gc>) -> Result<String, Fail<'gc>> {
        // ECMA-262 §20.1.3.6 ordering: the built-in tag resolves first, and
        // for a proxy that means unwrapping IsArray against its target — a
        // revoked proxy throws here, before the @@toStringTag read ever
        // reaches the handler.
        let Some(cell) = obj.cell else {
            return Ok("Object".to_owned());
        };
        if self.kind(cell)? == KIND_PROXY {
            let builtin = if self.is_array(obj)? {
                "Array"
            } else if self.is_callable(obj)? {
                "Function"
            } else {
                "Object"
            };
            let tag = self.get(obj, PKey::Sym(SYM_TO_STRING_TAG), obj)?;
            if let Some(text) = self.primitive_string(tag)? {
                return Ok(text);
            }
            return Ok(builtin.to_owned());
        }
        let tag = self.get(obj, PKey::Sym(SYM_TO_STRING_TAG), obj)?;
        if let Some(text) = self.primitive_string(tag)? {
            return Ok(text);
        }
        let kind = self.kind(cell)?;
        if kind == KIND_ERROR {
            // ECMA-262 §20.1.3.6 step 12: the Error tag applies only to
            // objects carrying the [[ErrorData]] slot — error *prototype*
            // objects lack it and fall through to plain "Object", and every
            // error instance tags uniformly as "Error" regardless of subtype.
            if self.scope.get(cell).map_err(fail_gc)?.iter_done {
                return Ok("Error".to_owned());
            }
        }
        // ECMA-262 §20.1.3.6: the built-in tag list is closed — everything
        // beyond these exotic slots, including Map/Set/WeakMap/ArrayBuffer and
        // the wrapper-less primitives, takes its tag from the prototype's
        // @@toStringTag or falls back to plain "Object".
        Ok(match kind {
            KIND_ARRAY => "Array",
            KIND_ARGUMENTS => "Arguments",
            KIND_FUNCTION => "Function",
            KIND_STRING => "String",
            KIND_REGEXP => "RegExp",
            crate::cell::KIND_NUMBER => "Number",
            crate::cell::KIND_BOOL => "Boolean",
            crate::cell::KIND_DATE => "Date",
            _ => "Object",
        }
        .to_owned())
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

    /// Spec: ECMA-262 §10.5.13–14. GetMethod can move the call
    /// operands before the trap or the forwarding call receives them.
    /// The receiver is new.target when constructing and this otherwise.
    fn proxy_call(
        &mut self,
        cell: Gc<'gc, JsCell>,
        receiver: Val<'gc>,
        mut args: Vec<Val<'gc>>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let name = if construct { "construct" } else { "apply" };
        let (receiver, (target, handler, trap)) = self.with_native_roots(|vm| {
            let receiver = vm.root_native(receiver);
            let roots: Vec<_> = args.iter().map(|arg| vm.root_native(*arg)).collect();
            let trap = vm.proxy_trap(cell, name)?;
            for (arg, root) in args.iter_mut().zip(roots) {
                *arg = root.get(vm);
            }
            Ok((receiver.get(vm), trap))
        })?;
        let Some(trap) = trap else {
            if construct {
                return self.construct_with_new_target(target, args, receiver);
            }
            return self.call_value(target, receiver, &args, CallMode::Call);
        };
        let array = self.new_array()?;
        for (index, arg) in args.into_iter().enumerate() {
            let index = u32::try_from(index).map_err(|_| host("argument count overflow"))?;
            self.create_data_index(array, index, arg)?;
        }
        let trap_args = if construct {
            [target, array, receiver]
        } else {
            [target, receiver, array]
        };
        let result = self.call_value(trap, handler, &trap_args, CallMode::Call)?;
        if construct && !self.is_object(result)? {
            return Err(self.type_error("Proxy construct trap must return an object"));
        }
        Ok(result)
    }

    /// `[[GetPrototypeOf]]` on a proxy (ECMA-262 §10.5.1): a non-extensible
    /// target pins the reported prototype to the target's own.
    fn proxy_get_prototype(&mut self, cell: Gc<'gc, JsCell>) -> Result<Val<'gc>, Fail<'gc>> {
        let (target, handler, trap) = self.proxy_trap(cell, "getPrototypeOf")?;
        let Some(trap) = trap else {
            return self.get_prototype(target);
        };
        let result = self.call_value(trap, handler, &[target], CallMode::Call)?;
        if !self.is_null(result) && !self.is_object(result)? {
            return Err(self.type_error("Proxy getPrototypeOf trap must return an object or null"));
        }
        if !self.extensible(target)? {
            let target_proto = self.get_prototype(target)?;
            let same = self.same_value(result, target_proto)?;
            if !same {
                return Err(self.type_error(
                    "Proxy getPrototypeOf trap must report the target prototype for a non-extensible target",
                ));
            }
        }
        Ok(result)
    }

    /// `[[SetPrototypeOf]]` on a proxy (ECMA-262 §10.5.2).
    fn proxy_set_prototype(
        &mut self,
        cell: Gc<'gc, JsCell>,
        proto: Val<'gc>,
    ) -> Result<bool, Fail<'gc>> {
        let (target, handler, trap) = self.proxy_trap(cell, "setPrototypeOf")?;
        let Some(trap) = trap else {
            return self.set_prototype_status(target, proto);
        };
        let result = self.call_value(trap, handler, &[target, proto], CallMode::Call)?;
        if !self.to_boolean(result)? {
            return Ok(false);
        }
        if !self.extensible(target)? {
            let target_proto = self.get_prototype(target)?;
            let same = self.same_value(proto, target_proto)?;
            if !same {
                return Err(self.type_error(
                    "Proxy setPrototypeOf trap cannot change the prototype of a non-extensible target",
                ));
            }
        }
        Ok(true)
    }

    /// `[[IsExtensible]]` on a proxy (ECMA-262 §10.5.3): the report must agree
    /// with the target exactly.
    fn proxy_is_extensible(&mut self, cell: Gc<'gc, JsCell>) -> Result<bool, Fail<'gc>> {
        let (target, handler, trap) = self.proxy_trap(cell, "isExtensible")?;
        let Some(trap) = trap else {
            return self.extensible(target);
        };
        let result = self.call_value(trap, handler, &[target], CallMode::Call)?;
        let report = self.to_boolean(result)?;
        if report != self.extensible(target)? {
            return Err(self.type_error(
                "Proxy isExtensible trap must report the same extensibility as the target",
            ));
        }
        Ok(report)
    }

    /// `[[PreventExtensions]]` on a proxy (ECMA-262 §10.5.4): a success report
    /// is only legal once the target is genuinely non-extensible.
    fn proxy_prevent_extensions(&mut self, cell: Gc<'gc, JsCell>) -> Result<bool, Fail<'gc>> {
        let (target, handler, trap) = self.proxy_trap(cell, "preventExtensions")?;
        let Some(trap) = trap else {
            return self.prevent_extensions(target);
        };
        let result = self.call_value(trap, handler, &[target], CallMode::Call)?;
        if !self.to_boolean(result)? {
            return Ok(false);
        }
        if self.extensible(target)? {
            return Err(self.type_error(
                "Proxy preventExtensions trap cannot succeed while the target is extensible",
            ));
        }
        Ok(true)
    }

    /// `[[HasProperty]]` on a proxy (ECMA-262 §10.5.7).
    fn proxy_has(&mut self, cell: Gc<'gc, JsCell>, key: &PKey) -> Result<bool, Fail<'gc>> {
        let (target, handler, trap) = self.proxy_trap(cell, "has")?;
        let Some(trap) = trap else {
            return self.has(target, key);
        };
        let key_val = self.key_value(key)?;
        self.with_native_roots(|vm| {
            let rooted_target = vm.root_native(target);
            let result = vm.call_value(trap, handler, &[target, key_val], CallMode::Call)?;
            if vm.to_boolean(result)? {
                return Ok(true);
            }
            // A false report is illegal when the target has the key as a
            // non-configurable own property, or when the target is non-extensible
            // and has it at all (ECMA-262 §10.5.7 steps 9-12).
            if let Some(own) = vm.own_property(rooted_target.get(vm), key)? {
                if !own.configurable {
                    return Err(
                        vm.type_error("Proxy has trap cannot hide a non-configurable property")
                    );
                }
                if !vm.extensible(rooted_target.get(vm))? {
                    return Err(vm.type_error(
                        "Proxy has trap cannot hide a property of a non-extensible target",
                    ));
                }
            }
            Ok(false)
        })
    }

    /// `[[Delete]]` on a proxy (ECMA-262 §10.5.10).
    fn proxy_delete(&mut self, cell: Gc<'gc, JsCell>, key: &PKey) -> Result<bool, Fail<'gc>> {
        let (target, handler, trap) = self.proxy_trap(cell, "deleteProperty")?;
        let Some(trap) = trap else {
            // The forward is the target's own Boolean `[[Delete]]` (ECMA-262
            // §10.5.10 step 6) — strictness belongs to the outermost syntactic
            // delete, not to the internal forwarding chain.
            return self.delete(target, key.clone(), false);
        };
        let key_val = self.key_value(key)?;
        self.with_native_roots(|vm| {
            let rooted_target = vm.root_native(target);
            let result = vm.call_value(trap, handler, &[target, key_val], CallMode::Call)?;
            if !vm.to_boolean(result)? {
                return Ok(false);
            }
            if let Some(own) = vm.own_property(rooted_target.get(vm), key)? {
                if !own.configurable {
                    return Err(vm.type_error(
                        "Proxy deleteProperty trap cannot delete a non-configurable property",
                    ));
                }
                // ECMA-262 §10.5.10 step 15: a property that still exists on the
                // target cannot be reported as deleted once the target is
                // non-extensible — the trap may itself have sealed it mid-call.
                if !vm.extensible(rooted_target.get(vm))? {
                    return Err(vm.type_error(
                        "Proxy deleteProperty cannot hide a key of a non-extensible target",
                    ));
                }
            }
            Ok(true)
        })
    }

    /// `[[GetOwnProperty]]` on a proxy (ECMA-262 §10.5.5): the trap returns a
    /// descriptor object or undefined, which completes against the target's
    /// real descriptor under the configurability invariants.
    fn proxy_get_own_property(
        &mut self,
        cell: Gc<'gc, JsCell>,
        key: &PKey,
    ) -> Result<Option<OwnProperty<'gc>>, Fail<'gc>> {
        let (target, handler, trap) = self.proxy_trap(cell, "getOwnPropertyDescriptor")?;
        let Some(trap) = trap else {
            return self.own_property(target, key);
        };
        let key_val = self.key_value(key)?;
        self.with_native_roots(|vm| {
            let rooted_target = vm.root_native(target);
            let result = vm.call_value(trap, handler, &[target, key_val], CallMode::Call)?;
            if !vm.is_undefined(result) && !vm.is_object(result)? {
                return Err(
                    vm.type_error("Proxy descriptor trap must return an object or undefined")
                );
            }
            let result = vm.root_native(result);
            let mut target_desc = vm.own_property(rooted_target.get(vm), key)?;
            if vm.is_undefined(result.get(vm)) {
                // Reporting absence is only legal for a configurable target
                // property of an extensible target (ECMA-262 §10.5.5 steps 10-14).
                if let Some(own) = &target_desc {
                    if !own.configurable {
                        return Err(
                            vm.type_error("Proxy descriptor cannot hide a non-configurable key")
                        );
                    }
                    if !vm.extensible(rooted_target.get(vm))? {
                        return Err(vm.type_error(
                            "Proxy descriptor cannot hide a key of a non-extensible target",
                        ));
                    }
                }
                return Ok(None);
            }
            let fields = target_desc.as_ref().map(|desc| {
                (
                    vm.root_native(desc.value),
                    desc.getter.map(|v| vm.root_native(v)),
                    desc.setter.map(|v| vm.root_native(v)),
                )
            });
            let extensible_target = vm.extensible(rooted_target.get(vm))?;
            let sparse = vm.property_descriptor(result.get(vm))?;
            if let (Some(desc), Some((value, getter, setter))) = (&mut target_desc, fields) {
                desc.value = value.get(vm);
                desc.getter = getter.map(|v| v.get(vm));
                desc.setter = setter.map(|v| v.get(vm));
            }
            vm.validate_proxy_descriptor(extensible_target, target_desc, sparse)
        })
    }

    /// Spec: ECMA-262 §10.5.5. Compare the completed report with the
    /// target descriptor captured before converting the trap result.
    fn validate_proxy_descriptor(
        &mut self,
        extensible_target: bool,
        target_desc: Option<OwnProperty<'gc>>,
        sparse: PropertyDesc<'gc>,
    ) -> Result<Option<OwnProperty<'gc>>, Fail<'gc>> {
        let complete = Self::complete_property_descriptor(&sparse);
        let complete_sparse = PropertyDesc {
            value: (!complete.accessor).then_some(complete.value),
            writable: (!complete.accessor).then_some(complete.writable),
            enumerable: Some(complete.enumerable),
            configurable: Some(complete.configurable),
            getter: complete.getter,
            setter: complete.setter,
        };
        let valid = self.compatible_property_descriptor(
            extensible_target,
            &complete_sparse,
            target_desc.as_ref(),
        )?;
        if !valid {
            return Err(self.type_error(
                "Proxy getOwnPropertyDescriptor trap report is incompatible with the target descriptor",
            ));
        }
        if !complete.configurable {
            let target_ok = target_desc.as_ref().is_some_and(|own| !own.configurable);
            if !target_ok {
                return Err(self.type_error(
                    "Proxy getOwnPropertyDescriptor trap cannot report a property as non-configurable unless the target's is",
                ));
            }
            if !complete.accessor
                && !complete.writable
                && let Some(own) = &target_desc
                && !own.accessor
                && own.writable
            {
                return Err(self.type_error(
                    "Proxy getOwnPropertyDescriptor trap cannot report a non-configurable writable property as non-writable",
                ));
            }
        }
        Ok(Some(complete))
    }

    /// Spec: ECMA-262 §6.2.6.6, CompletePropertyDescriptor. Missing fields
    /// use the specification defaults independently of the target property.
    fn complete_property_descriptor(sparse: &PropertyDesc<'gc>) -> OwnProperty<'gc> {
        let accessor = sparse.is_accessor();
        OwnProperty {
            value: sparse.value.unwrap_or_else(Val::undef),
            writable: sparse.writable.unwrap_or(false),
            getter: accessor.then(|| sparse.getter.unwrap_or_else(Val::undef)),
            setter: accessor.then(|| sparse.setter.unwrap_or_else(Val::undef)),
            enumerable: sparse.enumerable.unwrap_or(false),
            configurable: sparse.configurable.unwrap_or(false),
            accessor,
        }
    }

    /// `[[DefineOwnProperty]]` on a proxy (ECMA-262 §10.5.6).
    fn proxy_define_property(
        &mut self,
        cell: Gc<'gc, JsCell>,
        key: &PKey,
        desc: PropertyDesc<'gc>,
    ) -> Result<bool, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let value = desc.value.map(|v| vm.root_native(v));
            let getter = desc.getter.map(|v| vm.root_native(v));
            let setter = desc.setter.map(|v| vm.root_native(v));
            let descriptor = |vm: &Self| PropertyDesc {
                value: value.map(|v| v.get(vm)),
                getter: getter.map(|v| v.get(vm)),
                setter: setter.map(|v| v.get(vm)),
                ..desc
            };
            let (target, handler, trap) = vm.proxy_trap(cell, "defineProperty")?;
            let Some(trap) = trap else {
                return vm.define_own_property(target, key, descriptor(vm));
            };
            let key_val = vm.key_value(key)?;
            let desc_obj = vm.sparse_descriptor_object(&descriptor(vm))?;
            let rooted_target = vm.root_native(target);
            let result =
                vm.call_value(trap, handler, &[target, key_val, desc_obj], CallMode::Call)?;
            if !vm.to_boolean(result)? {
                return Ok(false);
            }
            let mut own = vm.own_property(rooted_target.get(vm), key)?;
            let values = own.as_ref().map(|prop| {
                (
                    vm.root_native(prop.value),
                    prop.getter.map(|v| vm.root_native(v)),
                    prop.setter.map(|v| vm.root_native(v)),
                )
            });
            let extensible = vm.extensible(rooted_target.get(vm))?;
            if let (Some(prop), Some((value, getter, setter))) = (&mut own, values) {
                prop.value = value.get(vm);
                prop.getter = getter.map(|v| v.get(vm));
                prop.setter = setter.map(|v| v.get(vm));
            }
            vm.check_proxy_definition(descriptor(vm), own, extensible)
        })
    }

    /// Spec: ECMA-262 §10.5.6 steps 12-18, after any nested traps.
    fn check_proxy_definition(
        &mut self,
        desc: PropertyDesc<'gc>,
        target_desc: Option<OwnProperty<'gc>>,
        extensible_target: bool,
    ) -> Result<bool, Fail<'gc>> {
        let setting_config_false = desc.configurable == Some(false);
        match &target_desc {
            None => {
                if !extensible_target {
                    return Err(self.type_error(
                        "Proxy defineProperty trap cannot add a property to a non-extensible target",
                    ));
                }
                if setting_config_false {
                    return Err(self.type_error(
                        "Proxy defineProperty trap cannot define a new non-configurable property",
                    ));
                }
            }
            Some(own) => {
                if !self.compatible_property_descriptor(extensible_target, &desc, Some(own))? {
                    return Err(self.type_error(
                        "Proxy defineProperty trap report is incompatible with the target descriptor",
                    ));
                }
                if setting_config_false && own.configurable {
                    return Err(self.type_error(
                        "Proxy defineProperty trap cannot define a non-configurable property that exists as configurable on the target",
                    ));
                }
                if !own.accessor
                    && !own.configurable
                    && own.writable
                    && desc.writable == Some(false)
                {
                    return Err(self.type_error(
                        "Proxy defineProperty trap cannot report a non-configurable writable property as non-writable",
                    ));
                }
            }
        }
        Ok(true)
    }

    /// `IsCompatiblePropertyDescriptor` (ECMA-262 §10.1.6.3) as a pure
    /// validation — the compatibility rules of ValidateAndApplyPropertyDescriptor
    /// without the write, for the proxy invariant check.
    fn compatible_property_descriptor(
        &mut self,
        extensible: bool,
        desc: &PropertyDesc<'gc>,
        current: Option<&OwnProperty<'gc>>,
    ) -> Result<bool, Fail<'gc>> {
        // `IsCompatiblePropertyDescriptor` (ECMA-262 §10.1.6.3): with no
        // current descriptor the answer is exactly the extensibility of the
        // object; otherwise ValidateAndApply's rejection matrix applies.
        let Some(current) = current else {
            return Ok(extensible);
        };
        if !desc.has_any() {
            return Ok(true);
        }
        if !current.configurable {
            if desc.configurable == Some(true) {
                return Ok(false);
            }
            if desc
                .enumerable
                .is_some_and(|enumerable| enumerable != current.enumerable)
            {
                return Ok(false);
            }
            if !desc.is_generic() && desc.is_accessor() != current.accessor {
                return Ok(false);
            }
            if current.accessor {
                let current_getter = current.getter.unwrap_or_else(Val::undef);
                let current_setter = current.setter.unwrap_or_else(Val::undef);
                if let Some(getter) = desc.getter
                    && !self.same_value(getter, current_getter)?
                {
                    return Ok(false);
                }
                if let Some(setter) = desc.setter
                    && !self.same_value(setter, current_setter)?
                {
                    return Ok(false);
                }
            } else if !current.writable {
                if desc.writable == Some(true) {
                    return Ok(false);
                }
                if let Some(value) = desc.value
                    && !self.same_value(value, current.value)?
                {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    /// The descriptor object handed to a `defineProperty` trap — undefined
    /// when the descriptor is entirely absent (ECMA-262 §10.5.6 step 6).
    fn sparse_descriptor_object(
        &mut self,
        desc: &PropertyDesc<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let is_empty = desc.value.is_none()
            && desc.writable.is_none()
            && desc.getter.is_none()
            && desc.setter.is_none()
            && desc.enumerable.is_none()
            && desc.configurable.is_none();
        if is_empty {
            return Ok(Val::undef());
        }
        let out = self.new_object()?;
        if let Some(value) = desc.value {
            self.create_data_str(out, "value", value)?;
        }
        if let Some(writable) = desc.writable {
            self.create_data_str(out, "writable", Val::bool(writable))?;
        }
        if let Some(getter) = desc.getter {
            self.create_data_str(out, "get", getter)?;
        }
        if let Some(setter) = desc.setter {
            self.create_data_str(out, "set", setter)?;
        }
        if let Some(enumerable) = desc.enumerable {
            self.create_data_str(out, "enumerable", Val::bool(enumerable))?;
        }
        if let Some(configurable) = desc.configurable {
            self.create_data_str(out, "configurable", Val::bool(configurable))?;
        }
        Ok(out)
    }

    /// `[[OwnPropertyKeys]]` on a proxy (ECMA-262 §10.5.11): the trap result
    /// must be a duplicate-free list of string and symbol keys covering every
    /// non-configurable target key, and exactly the target key set when the
    /// target is non-extensible.
    fn proxy_own_keys(&mut self, cell: Gc<'gc, JsCell>) -> Result<Vec<PKey>, Fail<'gc>> {
        let (target, handler, trap) = self.proxy_trap(cell, "ownKeys")?;
        let Some(trap) = trap else {
            return self.own_property_keys(target);
        };
        self.with_native_roots(|vm| {
            let rooted_target = vm.root_native(target);
            let result = vm.call_value(trap, handler, &[target], CallMode::Call)?;
            if !vm.is_object(result)? {
                return Err(vm.type_error("Proxy ownKeys trap must return an object"));
            }
            let result = vm.root_native(result);
            let len_raw = vm.get_str(result.get(vm), "length")?;
            let len = vm.to_length(len_raw)? as u64;
            let mut keys = Vec::new();
            // Spec: ECMA-262 §10.5.11. CreateListFromArrayLike performs every
            // indexed Get and type check before duplicate validation.
            for index in 0..len {
                vm.charge_step()?;
                let element = vm.get_index64(result.get(vm), index)?;
                if !vm.is_primitive_string(element)? && vm.symbol_id(element).is_none() {
                    return Err(
                        vm.type_error("Proxy ownKeys trap must return only strings and symbols")
                    );
                }
                keys.push(vm.to_property_key(element)?);
            }
            let mut unchecked: HashSet<&PKey> = keys.iter().collect();
            if unchecked.len() != keys.len() {
                return Err(vm.type_error("Proxy ownKeys trap must not report duplicate keys"));
            }
            let extensible = vm.extensible(rooted_target.get(vm))?;
            let mut missing_required = false;
            let mut missing_other = false;
            // A proxy target observes all descriptor reads in target key order,
            // even when a missing entry will subsequently cause a TypeError.
            for key in vm.own_property_keys(rooted_target.get(vm))? {
                let desc = vm.own_property(rooted_target.get(vm), &key)?;
                if !unchecked.remove(&key) {
                    if desc.is_some_and(|own| !own.configurable) {
                        missing_required = true;
                    } else {
                        missing_other = true;
                    }
                }
            }
            if missing_required {
                return Err(vm.type_error(
                    "Proxy ownKeys trap must report every non-configurable target key",
                ));
            }
            if !extensible && (missing_other || !unchecked.is_empty()) {
                return Err(vm.type_error(
                    "Proxy ownKeys trap must report exactly the keys of a non-extensible target",
                ));
            }
            Ok(keys)
        })
    }

    /// Data-property portion of an own-property descriptor: the value and
    /// writable flag when the descriptor is a data descriptor.
    fn own_data_value(
        &mut self,
        own: &OwnProperty<'gc>,
    ) -> Result<Option<(Val<'gc>, bool)>, Fail<'gc>> {
        if own.accessor {
            return Ok(None);
        }
        Ok(Some((own.value, own.writable)))
    }

    /// True when the accessor descriptor's getter is absent or undefined.
    fn own_getter_undefined(&mut self, own: &OwnProperty<'gc>) -> Result<bool, Fail<'gc>> {
        Ok(match own.getter {
            Some(getter) => self.is_undefined(getter),
            None => true,
        })
    }

    /// True when the accessor descriptor's setter is absent or undefined.
    fn own_setter_undefined(&mut self, own: &OwnProperty<'gc>) -> Result<bool, Fail<'gc>> {
        Ok(match own.setter {
            Some(setter) => self.is_undefined(setter),
            None => true,
        })
    }

    /// `[[Get]]` on a proxy (ECMA-262 §9.5.8): fire the handler's `get` trap,
    /// forwarding to the target untouched when the trap is absent. The result
    /// is constrained by the target's non-configurable, non-writable own data
    /// properties and its non-configurable getter-less accessors.
    fn proxy_get(
        &mut self,
        cell: Gc<'gc, JsCell>,
        key: &PKey,
        receiver: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (result, own) = self.with_native_roots(|vm| {
            let receiver = vm.root_native(receiver);
            let (target, handler, trap) = vm.proxy_trap(cell, "get")?;
            let receiver = receiver.get(vm);
            let Some(trap) = trap else {
                return Ok((vm.get(target, key.clone(), receiver)?, None));
            };
            let key_val = vm.key_value(key)?;
            let rooted_target = vm.root_native(target);
            let result =
                vm.call_value(trap, handler, &[target, key_val, receiver], CallMode::Call)?;
            let result = vm.root_native(result);
            let own = vm.own_property(rooted_target.get(vm), key)?;
            Ok((result.get(vm), own))
        })?;
        // Invariants (ECMA-262 §9.5.8 steps 10-13): a non-configurable,
        // non-writable data property must report the target's exact value, and
        // a non-configurable accessor with an undefined getter must report
        // undefined.
        if let Some(own) = own {
            if !own.configurable {
                if let Some((own_value, writable)) = self.own_data_value(&own)? {
                    if !writable {
                        let same = self.same_value(result, own_value)?;
                        if !same {
                            return Err(self.type_error(
                                "Proxy get trap must report the exact value of a non-configurable, non-writable property",
                            ));
                        }
                    }
                } else if self.own_getter_undefined(&own)? && !self.is_undefined(result) {
                    return Err(self.type_error(
                        "Proxy get trap must report undefined for a non-configurable accessor without a getter",
                    ));
                }
            }
        }
        Ok(result)
    }

    /// `[[Set]]` on a proxy (ECMA-262 §9.5.9): the boolean trap result decides
    /// the write; invariants pin non-configurable data values and setter-less
    /// accessors.
    fn proxy_set(
        &mut self,
        cell: Gc<'gc, JsCell>,
        key: &PKey,
        value: Val<'gc>,
        receiver: Val<'gc>,
    ) -> Result<bool, Fail<'gc>> {
        let (accepted, value, own) = self.with_native_roots(|vm| {
            let value = vm.root_native(value);
            let receiver = vm.root_native(receiver);
            let (target, handler, trap) = vm.proxy_trap(cell, "set")?;
            let receiver = receiver.get(vm);
            let Some(trap) = trap else {
                let accepted =
                    vm.set_property_status(target, key.clone(), value.get(vm), receiver)?;
                return Ok((accepted, value.get(vm), None));
            };
            let key_val = vm.key_value(key)?;
            let rooted_target = vm.root_native(target);
            let accepted = vm.call_value(
                trap,
                handler,
                &[target, key_val, value.get(vm), receiver],
                CallMode::Call,
            )?;
            let accepted = vm.to_boolean(accepted)?;
            let own = if accepted {
                vm.own_property(rooted_target.get(vm), key)?
            } else {
                None
            };
            Ok((accepted, value.get(vm), own))
        })?;
        if !accepted {
            return Ok(false);
        }
        if let Some(own) = own {
            if !own.configurable {
                if let Some((own_value, writable)) = self.own_data_value(&own)? {
                    if !writable {
                        let same = self.same_value(value, own_value)?;
                        if !same {
                            return Err(self.type_error(
                                "Proxy set trap cannot change a non-configurable, non-writable property",
                            ));
                        }
                    }
                } else if self.own_setter_undefined(&own)? {
                    return Err(self.type_error(
                        "Proxy set trap cannot set a non-configurable accessor without a setter",
                    ));
                }
            }
        }
        Ok(true)
    }

    /// `Proxy` revocation state and target/handler extraction (ECMA-262
    /// §28.2.1.1). A revoked proxy has both references cleared, so every
    /// internal-method dispatch through this helper throws the spec TypeError.
    pub(crate) fn proxy_parts(
        &mut self,
        cell: Gc<'gc, JsCell>,
    ) -> Result<(Val<'gc>, Val<'gc>), Fail<'gc>> {
        let target = self
            .scope
            .read_field(cell, |c| &c.target)
            .map_err(fail_gc)?;
        let handler = self
            .scope
            .read_field(cell, |c| &c.parent)
            .map_err(fail_gc)?;
        match (target, handler) {
            (Some(target), Some(handler)) => Ok((Val::from_cell(target), Val::from_cell(handler))),
            _ => Err(self.type_error("Cannot perform operation on a revoked Proxy")),
        }
    }

    /// Looks up a trap method on the proxy handler (ECMA-262 §28.2.1.1 step 5 —
    /// `GetMethod`). `Ok(None)` means the trap is absent and the operation
    /// forwards to the target untouched.
    pub(crate) fn proxy_trap(
        &mut self,
        cell: Gc<'gc, JsCell>,
        name: &str,
    ) -> Result<(Val<'gc>, Val<'gc>, Option<Val<'gc>>), Fail<'gc>> {
        self.check_stack()?;
        let (target, handler) = self.proxy_parts(cell)?;
        // GetMethod may itself call a getter. Keep both original objects
        // even if script revokes the proxy before returning the trap.
        let (target, handler, trap) = self.with_native_roots(|vm| {
            let target = vm.root_native(target);
            let handler = vm.root_native(handler);
            let trap = vm.get_str(handler.get(vm), name)?;
            Ok((target.get(vm), handler.get(vm), trap))
        })?;
        if self.is_undefined(trap) || self.is_nullish(trap) {
            return Ok((target, handler, None));
        }
        if !self.is_callable(trap)? {
            return Err(self.type_error("Proxy trap is not a function"));
        }
        Ok((target, handler, Some(trap)))
    }

    /// `new Proxy(target, handler)` allocation (ECMA-262 §28.2.1.1).
    pub(crate) fn new_proxy(
        &mut self,
        target: Val<'gc>,
        handler: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !self.is_object(target)? {
            return Err(self.type_error("Proxy target must be an object"));
        }
        if !self.is_object(handler)? {
            return Err(self.type_error("Proxy handler must be an object"));
        }
        // The proxy is callable exactly when its target is, and constructable
        // exactly when its target is a constructor (ECMA-262 §28.2.1.1 — the
        // internal slots copy the target's behavior classes).
        let callable = self.is_callable(target)?;
        let constructable = self.is_constructor(target)?;
        let target_cell = target.cell.ok_or_else(|| host("object without a cell"))?;
        let handler_cell = handler.cell.ok_or_else(|| host("object without a cell"))?;
        let object_proto = self.object_proto;
        // GetFunctionRealm forwards through the proxy to its target
        // (ECMA-262 §7.3.24 note — a proxy exotic object's realm is the
        // target function's), so the capture copies at creation.
        let target_realm = self
            .scope
            .read_field(target_cell, |object| &object.realm)
            .map_err(fail_gc)?;
        let cell = self.alloc_with(move |token| {
            let mut cell = JsCell::blank(KIND_PROXY);
            cell.proto = token.field(object_proto);
            cell.target = token.field(target_cell);
            cell.parent = token.field(handler_cell);
            cell.constructable = constructable;
            cell.strict = callable;
            cell.realm = token.field_option(target_realm);
            cell
        })?;
        Ok(Val::from_cell(cell))
    }

    /// `Proxy.revocable` (ECMA-262 §28.2.2.1).
    pub(crate) fn proxy_revocable_impl(
        &mut self,
        target: Val<'gc>,
        handler: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !self.is_object(target)? {
            return Err(self.type_error("Proxy target must be an object"));
        }
        if !self.is_object(handler)? {
            return Err(self.type_error("Proxy handler must be an object"));
        }
        let proxy = self.new_proxy(target, handler)?;
        let proxy_cell = proxy.cell.ok_or_else(|| host("proxy without a cell"))?;
        let function_proto = self.function_proto;
        let revoke = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_FUNCTION);
            cell.proto = token.field(function_proto);
            cell.native_id = crate::native::N_PROXY_REVOKE;
            cell.target = token.field(proxy_cell);
            cell.length = 0.0;
            cell
        })?;
        // The revocation function carries the standard built-in function
        // metadata (ECMA-262 §28.2.2.1): `length` 0 as a real non-writable
        // property, with `name` synthesised empty from the cell field.
        self.define_own_property(
            Val::from_cell(revoke),
            &PKey::Str("length".into()),
            PropertyDesc {
                value: Some(Val::number(0.0)),
                writable: Some(false),
                enumerable: Some(false),
                configurable: Some(true),
                getter: None,
                setter: None,
            },
        )?;
        let result = self.new_object()?;
        self.create_data_property_or_throw(result, &PKey::Str("proxy".into()), proxy)?;
        self.create_data_property_or_throw(
            result,
            &PKey::Str("revoke".into()),
            Val::from_cell(revoke),
        )?;
        Ok(result)
    }

    /// The revoke closure body (ECMA-262 §28.2.2.1.1): severs the proxy in
    /// place so later operations throw, and repeat calls are harmless no-ops.
    pub(crate) fn proxy_revoke(&mut self, callee: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(callee_cell) = callee.cell else {
            return Ok(Val::undef());
        };
        let proxy = self
            .scope
            .read_field(callee_cell, |c| &c.target)
            .map_err(fail_gc)?;
        if let Some(proxy) = proxy {
            self.scope
                .mutate_cell(proxy, |object, token| {
                    object.target = token.field_option(None);
                    object.parent = token.field_option(None);
                    object.iter_done = true;
                })
                .map_err(fail_gc)?;
            // Drop the closure's own reference as well — revocation is final.
            self.scope
                .mutate_cell(callee_cell, |object, token| {
                    object.target = token.field_option(None);
                })
                .map_err(fail_gc)?;
        }
        Ok(Val::undef())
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

    pub(crate) fn enter_env(
        &mut self,
        with_obj: bool,
        target: Option<Gc<'gc, JsCell>>,
    ) -> Result<(), Fail<'gc>> {
        let (parent, derived) = {
            let frame = self.frames.last().ok_or_else(|| host("no frame"))?;
            if frame.first_env_done {
                (self.envs.last().copied(), false)
            } else {
                (frame.captured_env, !with_obj)
            }
        };
        let env = self.alloc_env(parent, derived, with_obj, target)?;
        self.envs.push(env);
        let frame = self.frames.last_mut().ok_or_else(|| host("no frame"))?;
        if !frame.first_env_done && !with_obj && !frame.eval_frame {
            // The first declarative environment of a bytecode function is its
            // VariableEnvironment (ECMA-262 §9.2.3, FunctionDeclarationInstantiation).
            frame.var_env = VariableEnv::Declarative(env);
        }
        frame.first_env_done = true;
        Ok(())
    }

    pub(crate) fn enter_var_env(&mut self) -> Result<(), Fail<'gc>> {
        // Spec: ECMA-262 §9.2.12 FunctionDeclarationInstantiation — when the
        // formals carry parameter expressions, the body's `var` bindings
        // instantiate in a fresh declarative environment BELOW the parameter
        // environment, so closures created by parameter initializers never
        // observe them. The first-enter rule in enter_env cannot express
        // this second tier, so the frame variable environment moves here
        // explicitly; later nested-block enters must not, which the
        // first_env_done flag already guarantees.
        self.enter_env(false, None)?;
        let env = self
            .envs
            .last()
            .copied()
            .ok_or_else(|| host("no environment"))?;
        // The variable-environment walk keys off the `derived` marker — only
        // boundary environments carry it — so the new tier must take the
        // marker itself; the parameter environment keeps its own copy of the
        // flag without harm since the walk stops at the first boundary it
        // finds. The frame slot stays in step for the eval machinery, which
        // reads it directly rather than walking.
        self.scope
            .mutate_cell_payload(env, |cell| {
                cell.derived = true;
            })
            .map_err(fail_gc)?;
        let frame = self.frames.last_mut().ok_or_else(|| host("no frame"))?;
        frame.var_env = VariableEnv::Declarative(env);
        // The parameter prologue is over: a direct eval in the body no longer
        // treats the current environment as an intervening scope.
        frame.param_phase = false;
        Ok(())
    }

    pub(crate) fn leave_env(&mut self) -> Result<(), Fail<'gc>> {
        let floor = self
            .frames
            .last()
            .map(|frame| frame.entry_envs)
            .unwrap_or(0);
        if self.envs.len() <= floor {
            return Err(host("LeaveEnv below the frame entry environment"));
        }
        self.envs.pop();
        Ok(())
    }

    pub(crate) fn declare(&mut self, name: &str, kind: u8) -> Result<(), Fail<'gc>> {
        if kind == DECL_LET || kind == DECL_CONST || kind == DECL_FNNAME {
            let env = self
                .envs
                .last()
                .copied()
                .ok_or_else(|| host("no environment"))?;
            if self.find_binding(env, name)?.is_some() {
                return Err(
                    self.syntax_error(&format!("Identifier '{name}' has already been declared"))
                );
            }
            if self.env_parent_null(env)? {
                // A lexical declaration at the root conflicts only with a
                // *restricted* global property — a non-configurable one — or
                // with an existing lexical binding; ordinary configurable
                // var-created properties are shadowed exactly as a fresh
                // `<script>` shadows them (ECMA-262 §16.1.7 step 8).
                let key = PKey::Str(name.into());
                if let Some(view) = self.prop_at(self.global, &key)? {
                    if !view.configurable {
                        return Err(self.syntax_error(&format!(
                            "Identifier '{name}' has already been declared"
                        )));
                    }
                }
            }
            let bind_kind = if kind == DECL_CONST {
                BIND_CONST
            } else {
                // Function-expression self-names are immutable through the
                // mutable flag alone — their kind stays lexical so the write
                // path can tell them apart from `const`, whose writes throw
                // even in sloppy mode (ECMA-262 §9.1.1.1.3 consensus).
                BIND_LET
            };
            let mutable = kind == DECL_LET;
            return self.add_binding(env, name, bind_kind, mutable, false, false);
        }
        if kind == DECL_VAR || kind == DECL_GLOBAL || kind == DECL_FUNCTION {
            let eval_target = self
                .frames
                .last()
                .filter(|frame| frame.eval_frame)
                .map(|frame| frame.var_env);
            let target = if let Some(target) = eval_target {
                Some(target)
            } else if kind == DECL_VAR || kind == DECL_FUNCTION {
                // Function declarations are var-scoped. Inside a function
                // they bind in that function's variable environment; at
                // script scope `var_env` is absent and they fall through to
                // the global object (ECMA-262 §14.1.2, §16.1.7).
                self.var_env()?.map(VariableEnv::Declarative)
            } else {
                None
            };
            match target {
                Some(VariableEnv::Declarative(env)) => {
                    if let Some(index) = self.find_binding(env, name)? {
                        let existing_kind = self
                            .scope
                            .get(env)
                            .map_err(fail_gc)?
                            .bindings_slice()
                            .get(index)
                            .map(|binding| binding.kind)
                            .unwrap_or(BIND_VAR);
                        if existing_kind != BIND_VAR {
                            return Err(self.syntax_error(&format!(
                                "Identifier '{name}' has already been declared"
                            )));
                        }
                    } else {
                        // Eval-created variable declarations are deletable
                        // (ECMA-262 §19.2.1.1 steps 13-14 use
                        // CreateMutableBinding with D = true); ordinary
                        // function locals are not.
                        let deletable = self
                            .frames
                            .last()
                            .is_some_and(|frame| frame.eval_frame && !frame.classic_script);
                        self.add_binding(env, name, BIND_VAR, true, true, deletable)?;
                    }
                    return Ok(());
                }
                Some(VariableEnv::Global) | None => {}
            }
        }
        // Script-level `var` and function declarations instantiate on the global
        // object (ECMA-262 §16.1.7, GlobalDeclarationInstantiation). A root lexical
        // declaration of the same name is an early instantiation error.
        if self.find_binding(self.lexical, name)?.is_some() {
            return Err(
                self.syntax_error(&format!("Identifier '{name}' has already been declared"))
            );
        }
        let global = self.global;
        let key = PKey::Str(name.into());
        // CreateGlobalVarBinding is non-configurable for script-level
        // declarations, but eval-instantiated globals are configurable
        // (ECMA-262 §19.2.1.1 steps 13-14 — the attribute depends on the
        // instantiation, not the name). `$262.evalScript` is a classic
        // script, so its bindings stay non-configurable.
        let in_eval = self
            .frames
            .last()
            .is_some_and(|frame| frame.eval_frame && !frame.classic_script);
        let existing = self.prop_at(global, &key)?;
        if kind == DECL_FUNCTION {
            // CreateGlobalFunctionBinding: a configurable property is
            // redefined with the function-binding attributes, while a
            // non-configurable writable data property only receives the new
            // value; anything else is a TypeError (ECMA-262 §9.1.1.4.16).
            match existing {
                None => {
                    if !self.extensible(self.global_val())? {
                        return Err(
                            self.type_error(&format!("cannot declare global function '{name}'"))
                        );
                    }
                    self.def_val(global, &key, Val::undef(), true, true, in_eval)?;
                }
                Some(view) => {
                    if view.configurable {
                        self.def_val(global, &key, Val::undef(), true, true, in_eval)?;
                    } else if view.accessor || !view.writable || !view.enumerable {
                        // CanDeclareGlobalFunction requires an existing
                        // non-configurable property to be a writable *and
                        // enumerable* data property (ECMA-262 §9.1.1.4.16).
                        return Err(
                            self.type_error(&format!("cannot declare global function '{name}'"))
                        );
                    }
                }
            }
            return Ok(());
        }
        if existing.is_none() {
            if !self.extensible(self.global_val())? {
                return Err(self.type_error(&format!("cannot declare global variable '{name}'")));
            }
            self.def_val(global, &key, Val::undef(), true, true, in_eval)?;
        }
        Ok(())
    }

    pub(crate) fn init_name(&mut self, name: &str, value: Val<'gc>) -> Result<(), Fail<'gc>> {
        // Var initialization is an ordinary PutValue against the resolved
        // reference (ECMA-262 §13.7.5.9 — InitializeReferencedBinding is
        // assignment, not environment surgery), so a with-scope object
        // carrying the name absorbs the write exactly as it would for a
        // plain assignment.
        self.with_native_roots(|vm| {
            let value_root = vm.root_native(value);
            match vm.lookup(name)? {
                Some(Found::Binding { env, index }) => {
                    vm.write_binding(env, index, value_root.get(vm), true)
                }
                Some(Found::Object(obj)) => {
                    let obj_root = vm.root_native(obj);
                    // SetMutableBinding (ECMA-262 §8.1.1.2.3) re-checks existence
                    // before writing — a strict reference to a deleted binding
                    // throws rather than recreating the property.
                    let exists = vm.has(obj_root.get(vm), &parse_key(name))?;
                    if !exists && vm.frame_strict() {
                        return Err(vm.reference_error(&format!("{name} is not defined")));
                    }
                    let strict = vm.frame_strict();
                    vm.set_str(obj_root.get(vm), name, value_root.get(vm), strict)
                }
                None => {
                    let global = vm.name_global()?;
                    vm.set(global, parse_key(name), value_root.get(vm), global, false)
                }
            }
        })
    }

    /// The annex-B block-function copy targets the variable environment
    /// directly (ECMA-262 §B.3.2): the walk skips every intervening lexical
    /// binding — catch parameters in particular — and writes the first
    /// `BIND_VAR` binding of the name, falling back to the global object's
    /// own property. A missing binding means the hoist was suppressed and the
    /// copy is a no-op rather than an assignment.
    pub(crate) fn set_var_name(&mut self, name: &str, value: Val<'gc>) -> Result<(), Fail<'gc>> {
        let mut current = self.envs.last().copied();
        let mut seen = ChainSeen::new();
        while let Some(env) = current {
            let raw = env.compressed().raw();
            if seen.visit(raw) {
                break;
            }
            if let Some(index) = self.find_binding(env, name)? {
                let kind = self
                    .scope
                    .get(env)
                    .map_err(fail_gc)?
                    .bindings_slice()
                    .get(index)
                    .map(|binding| binding.kind)
                    .unwrap_or(BIND_LET);
                if kind == BIND_VAR {
                    return self.write_binding(env, index, value, true);
                }
            }
            current = self.env_snap(env)?.parent;
        }
        let global = self.global;
        let key = PKey::Str(name.into());
        if self.prop_at(global, &key)?.is_some() {
            let global_val = Val::from_cell(global);
            self.set(global_val, key.clone(), value, global_val, false)?;
        }
        Ok(())
    }

    pub(crate) fn get_name(&mut self, name: &str) -> Result<Val<'gc>, Fail<'gc>> {
        if let Some(value) = self.plain_name(name)? {
            return Ok(value);
        }
        let found = self.lookup(name)?;
        self.read_found(name, found)
    }

    /// The global object an unresolved identifier reads or writes. A frame
    /// whose function was created in another realm resolves free names
    /// against that realm's global object (ECMA-262 §9.3.1: the running
    /// execution context's Realm is the callee's), so a cross-realm dynamic
    /// function sees the constructor realm's globals.
    fn name_global(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(callee) = self.frames.last().and_then(|frame| frame.callee.cell) else {
            return Ok(self.global_val());
        };
        let global = self.realm_global_of(callee)?.unwrap_or(self.global);
        Ok(Val::from_cell(global))
    }

    /// Get the value of a reference that `lookup` already resolved.
    ///
    /// Object environments re-check the property here (GetBindingValue). That
    /// second `has` is the only extra trap; the lookup itself is not repeated.
    fn read_found(&mut self, name: &str, found: Option<Found<'gc>>) -> Result<Val<'gc>, Fail<'gc>> {
        match found {
            Some(Found::Binding { env, index }) => self.read_binding(env, index, true),
            Some(Found::Object(obj)) => self.with_native_roots(|vm| {
                let obj_root = vm.root_native(obj);
                // Object-environment GetBindingValue (ECMA-262 §8.1.1.2.2)
                // re-checks existence after the lookup's HasBinding — the
                // pair of `has` traps is observable through a proxy, and a
                // binding deleted in between answers undefined in sloppy
                // mode rather than reading through.
                let exists = vm.has(obj_root.get(vm), &parse_key(name))?;
                if !exists {
                    if vm.frame_strict() {
                        return Err(vm.reference_error(&format!("{name} is not defined")));
                    }
                    return Ok(Val::undef());
                }
                vm.get_str(obj_root.get(vm), name)
            }),
            None => self.with_native_roots(|vm| {
                let global = vm.name_global()?;
                let global_root = vm.root_native(global);
                let key = parse_key(name);
                if vm.has(global_root.get(vm), &key)? {
                    let g = global_root.get(vm);
                    vm.get(g, key, g)
                } else {
                    Err(vm.reference_error(&format!("{name} is not defined")))
                }
            }),
        }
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

    /// `ResolveNameRef` — memoize the base of an identifier reference created
    /// once for a compound or logical assignment (ECMA-262 §13.15.2). Object
    /// bases (`with` objects, the global object) capture the object itself;
    /// declarative bindings capture the environment cell — bindings are
    /// push-only within an environment, so the cell plus a fresh env-local
    /// name lookup exactly reproduces the original reference even when a
    /// sloppy direct eval introduces a shadowing binding mid-operation
    /// (ECMA-262 §19.2.1.3).
    pub(crate) fn resolve_name_ref(&mut self, name: &str) -> Result<Val<'gc>, Fail<'gc>> {
        match self.lookup(name)? {
            Some(Found::Object(obj)) => Ok(obj),
            Some(Found::Binding { env, .. }) => Ok(Val::from_cell(env)),
            None => self.with_native_roots(|vm| {
                let global = vm.name_global()?;
                let global_root = vm.root_native(global);
                let key = parse_key(name);
                if vm.has(global_root.get(vm), &key)? {
                    Ok(global_root.get(vm))
                } else {
                    Ok(Val::null())
                }
            }),
        }
    }

    /// Read through a memoized reference base: a non-null base is the object
    /// environment captured at resolution time; null falls back to the exact
    /// declarative/global `GetName` behavior.
    pub(crate) fn get_name_ref(
        &mut self,
        name: &str,
        base: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if let Some(env) = self.env_cell_of(base)? {
            let Some(index) = self.find_binding(env, name)? else {
                return Err(host("memoized binding missing"));
            };
            return self.read_binding(env, index, true);
        }
        if self.is_object(base)? {
            return self.with_native_roots(|vm| {
                let base_root = vm.root_native(base);
                // GetBindingValue re-checks existence before reading — the second
                // `has` trap is observable, and a binding deleted since the
                // lookup answers undefined in sloppy mode rather than reading
                // through (ECMA-262 §8.1.1.2.2).
                let key = parse_key(name);
                if !vm.has(base_root.get(vm), &key)? {
                    if vm.frame_strict() {
                        return Err(vm.reference_error(&format!("{name} is not defined")));
                    }
                    return Ok(Val::undef());
                }
                vm.get_str(base_root.get(vm), name)
            });
        }
        self.get_name(name)
    }

    /// The environment cell behind a memoized reference capsule, if the
    /// capsule is one — environment cells carry `KIND_ENV` and never reach
    /// script-observable object positions, so the kind test is exact.
    fn env_cell_of(&self, val: Val<'gc>) -> Result<Option<Gc<'gc, JsCell>>, Fail<'gc>> {
        let Some(cell) = val.cell else {
            return Ok(None);
        };
        if self.kind(cell)? == KIND_ENV {
            return Ok(Some(cell));
        }
        Ok(None)
    }

    pub(crate) fn set_name_ref(
        &mut self,
        name: &str,
        base: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        if let Some(env) = self.env_cell_of(base)? {
            let Some(index) = self.find_binding(env, name)? else {
                return Err(host("memoized binding missing"));
            };
            let view = self.binding_view(env, index)?;
            if !view.initialized {
                return Err(
                    self.reference_error(&format!("Cannot access '{name}' before initialization"))
                );
            }
            if !view.mutable {
                // `const` writes throw in either mode, but every other
                // immutable binding — function-expression self-names in
                // particular — throws only for strict references and is a
                // silent no-op in sloppy mode (ECMA-262 §9.1.1.1.3).
                if view.kind == BIND_CONST || self.frame_strict() {
                    return Err(
                        self.type_error(&format!("Assignment to constant variable '{name}'"))
                    );
                }
                return Ok(());
            }
            return self.write_binding(env, index, value, true);
        }
        if self.is_object(base)? {
            return self.with_native_roots(|vm| {
                let base_root = vm.root_native(base);
                let value_root = vm.root_native(value);
                let strict = vm.frame_strict();
                // SetMutableBinding re-checks existence unconditionally — the
                // `has` trap pair is observable through a proxy in either mode;
                // only the consequence of a missing binding depends on
                // strictness (ECMA-262 §8.1.1.2.3).
                let key = parse_key(name);
                if !vm.has(base_root.get(vm), &key)? && strict {
                    return Err(vm.reference_error(&format!("{name} is not defined")));
                }
                vm.set_str(base_root.get(vm), name, value_root.get(vm), strict)
            });
        }
        // A null capsule means the reference was unresolvable when it was
        // created. PutValue then throws for a strict reference regardless of
        // any binding the right-hand side may have added since; sloppy code
        // creates the global property (ECMA-262 §6.2.5.6 step 2).
        if self.is_nullish(base) && self.frame_strict() {
            return Err(self.reference_error(&format!("{name} is not defined")));
        }
        self.set_name(name, value)
    }

    pub(crate) fn set_name(&mut self, name: &str, value: Val<'gc>) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let value_root = vm.root_native(value);
            match vm.lookup(name)? {
                Some(Found::Binding { env, index }) => {
                    let view = vm.binding_view(env, index)?;
                    if !view.initialized {
                        return Err(vm.reference_error(&format!(
                            "Cannot access '{name}' before initialization"
                        )));
                    }
                    if !view.mutable {
                        // `const` writes throw in either mode, but every other
                        // immutable binding — function-expression self-names in
                        // particular — follows SetMutableBinding literally: the
                        // write throws only when the reference is strict and is
                        // silently ignored otherwise (ECMA-262 §9.1.1.1.3).
                        if view.kind == BIND_CONST || vm.frame_strict() {
                            return Err(
                                vm.type_error(&format!("Assignment to constant variable '{name}'"))
                            );
                        }
                        return Ok(());
                    }
                    vm.write_binding(env, index, value_root.get(vm), true)
                }
                Some(Found::Object(obj)) => {
                    let obj_root = vm.root_native(obj);
                    // SetMutableBinding (ECMA-262 §8.1.1.2.3) re-checks existence
                    // before writing — a strict reference to a deleted binding
                    // throws rather than recreating the property.
                    let exists = vm.has(obj_root.get(vm), &parse_key(name))?;
                    let strict = vm.frame_strict();
                    if !exists && strict {
                        return Err(vm.reference_error(&format!("{name} is not defined")));
                    }
                    vm.set_str(obj_root.get(vm), name, value_root.get(vm), strict)
                }
                None => {
                    let global = vm.name_global()?;
                    let global_root = vm.root_native(global);
                    let key = parse_key(name);
                    let strict = vm.frame_strict();
                    if strict && !vm.has(global_root.get(vm), &key)? {
                        return Err(vm.reference_error(&format!("{name} is not defined")));
                    }
                    let g = global_root.get(vm);
                    vm.set(g, key, value_root.get(vm), g, strict)
                }
            }
        })
    }

    pub(crate) fn typeof_name(&mut self, name: &str) -> Result<String, Fail<'gc>> {
        match self.lookup(name)? {
            Some(Found::Binding { env, index }) => {
                let value = self.read_binding(env, index, true)?;
                self.type_name(value)
            }
            Some(Found::Object(obj)) => {
                let value = self.get_str(obj, name)?;
                self.type_name(value)
            }
            None => self.with_native_roots(|vm| {
                let global = vm.name_global()?;
                let global_root = vm.root_native(global);
                let key = parse_key(name);
                if vm.has(global_root.get(vm), &key)? {
                    let g = global_root.get(vm);
                    let value = vm.get(g, key, g)?;
                    vm.type_name(value)
                } else {
                    Ok("undefined".to_owned())
                }
            }),
        }
    }

    pub(crate) fn delete_name(&mut self, name: &str) -> Result<bool, Fail<'gc>> {
        match self.lookup(name)? {
            Some(Found::Binding { env, index }) => {
                if self.frame_strict() {
                    return Err(
                        self.syntax_error("Delete of an unqualified identifier in strict mode")
                    );
                }
                // Only eval-instantiated declarations are deletable; deleting
                // one removes the binding so later resolution looks outward
                // (ECMA-262 §9.1.1.1.7 with CreateMutableBinding D = true).
                let deletable = self
                    .scope
                    .get(env)
                    .map_err(fail_gc)?
                    .bindings_slice()
                    .get(index)
                    .is_some_and(|binding| binding.deletable);
                if !deletable {
                    return Ok(false);
                }
                self.scope
                    .mutate_cell(env, |cell, _| {
                        if index < cell.bindings_slice().len() {
                            let _ = cell.remove_binding(index);
                        }
                    })
                    .map_err(fail_gc)?;
                Ok(true)
            }
            Some(Found::Object(obj)) => self.delete(obj, parse_key(name), self.frame_strict()),
            None => self.with_native_roots(|vm| {
                let global = vm.name_global()?;
                let global_root = vm.root_native(global);
                let key = parse_key(name);
                if vm.has(global_root.get(vm), &key)? {
                    let strict = vm.frame_strict();
                    vm.delete(global_root.get(vm), key, strict)
                } else {
                    Ok(true)
                }
            }),
        }
    }

    pub(crate) fn args_rest(&mut self, skip: u32) -> Result<Val<'gc>, Fail<'gc>> {
        let args = self.frame_args()?;
        let array = self.new_array()?;
        let start = value::u32_as_usize(skip);
        let mut index = 0u32;
        if let Some(tail) = args.get(start..) {
            for arg in tail {
                self.create_data_index(array, index, *arg)?;
                index = index.saturating_add(1);
            }
        }
        Ok(array)
    }

    /// The `arguments` object for the calling frame (ECMA-262 §10.4.4).
    /// Unmapped shape: an ordinary-prototyped object whose indices are full
    /// data properties and whose length is a plain writable non-enumerable
    /// configurable data property — none of the array exotic length coupling
    /// applies, so index writes never move length.
    pub(crate) fn make_arguments(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        let args = self.frame_args()?;
        let count = args.len();
        let callee = self.frames.last().ok_or_else(|| host("no frame"))?.callee;
        let global = match callee.cell {
            Some(cell) => self.realm_global_of(cell)?.unwrap_or(self.global),
            None => self.global,
        };
        let proto = if global == self.global {
            self.object_proto
        } else {
            self.realm_intrinsic(global, 2)?
                .ok_or_else(|| host("missing %Object.prototype%"))?
        };
        // ECMA-262 §10.4.4.6 CreateMappedArgumentsObject: a sloppy simple
        // parameter list links the leading indices to the formal bindings of
        // the active parameter environment. The environment is the innermost
        // one at entry — the op runs before any body scope opens — and the
        // positional names ride the cell's key list, empty where a duplicate
        // shadow leaves the index unmapped.
        // CreateMappedArgumentsObject links only the indices backed by an
        // actual argument — positions at or beyond the argument count never
        // enter the map even when a formal exists there (ECMA-262 §10.4.4.7).
        let mapped: Vec<String> = {
            let frame = self.frames.last().ok_or_else(|| host("no frame"))?;
            let formals = &self.byte_func(frame.func)?.mapped_params;
            formals.iter().take(count).cloned().collect()
        };
        let param_env = if mapped.is_empty() {
            None
        } else {
            self.envs.last().copied()
        };
        let cell = self.alloc_with(move |token| {
            let mut cell = JsCell::blank(KIND_ARGUMENTS);
            cell.proto = token.field(proto);
            if let Some(env) = param_env {
                cell.target = token.field(env);
                if !mapped.is_empty() {
                    cell.extra_mut().keys = mapped;
                }
            }
            cell
        })?;
        let obj = Val::from_cell(cell);
        for (index, arg) in args.iter().enumerate() {
            self.create_data_index(obj, index as u32, *arg)?;
        }
        let mut length = PropertyDesc::data_value(Val::number(count as f64));
        length.writable = Some(true);
        length.enumerable = Some(false);
        length.configurable = Some(true);
        self.define_own_property(obj, &PKey::Str("length".into()), length)?;
        // ECMA-262 §10.4.4.6–7 use the callee realm's intrinsic. Looking up
        // the public property could run a user getter before the body.
        let values = self
            .realm_intrinsic(global, crate::native::REALM_ARRAY_VALUES_SLOT)?
            .ok_or_else(|| host("missing %Array.prototype.values%"))?;
        let mut iter_desc = PropertyDesc::data_value(Val::from_cell(values));
        iter_desc.writable = Some(true);
        iter_desc.enumerable = Some(false);
        iter_desc.configurable = Some(true);
        self.define_own_property(obj, &PKey::Sym(crate::native::SYM_ITERATOR), iter_desc)?;
        // Unmapped arguments objects — a strict function or any non-simple
        // parameter list — carry the throwing `callee` accessor pair instead
        // of a data property (ECMA-262 §10.4.4.7 step 15, §10.4.4.5 step 16).
        // The accessor is the single %ThrowTypeError% of the callee's realm,
        // so it is SameValue to that realm's %Function.prototype% poison.
        let frame = self.frames.last().ok_or_else(|| host("no frame"))?;
        let meta = self.meta(frame.func)?;
        if meta.strict || meta.non_simple_params {
            if let Some((get, set)) = self.realm_throw_accessors(global)? {
                let mut callee_desc = PropertyDesc::empty();
                callee_desc.getter = Some(get);
                callee_desc.setter = Some(set);
                callee_desc.enumerable = Some(false);
                callee_desc.configurable = Some(false);
                self.define_own_property(obj, &PKey::Str("callee".into()), callee_desc)?;
            }
        } else {
            let mut callee_desc = PropertyDesc::data_value(callee);
            callee_desc.writable = Some(true);
            callee_desc.enumerable = Some(false);
            callee_desc.configurable = Some(true);
            self.define_own_property(obj, &PKey::Str("callee".into()), callee_desc)?;
        }
        Ok(obj)
    }

    /// The realm's single %ThrowTypeError% accessor pair, recovered from the
    /// `caller` accessor on that realm's %Function.prototype% (ECMA-262
    /// §10.2.4). Use the same realm as the arguments iterator.
    fn realm_throw_accessors(
        &mut self,
        global: Gc<'gc, JsCell>,
    ) -> Result<Option<(Val<'gc>, Val<'gc>)>, Fail<'gc>> {
        let function_proto = if global == self.global {
            Some(self.function_proto)
        } else {
            self.realm_intrinsic(global, 3)?
        };
        let Some(proto) = function_proto else {
            return Ok(None);
        };
        let Some(desc) = self.own_property(Val::from_cell(proto), &PKey::Str("caller".into()))?
        else {
            return Ok(None);
        };
        Ok(match (desc.getter, desc.setter) {
            (Some(get), Some(set)) => Some((get, set)),
            _ => None,
        })
    }

    fn uncallable_hint_for_reg(&self, reg: u32) -> Option<String> {
        let frame = self.frames.last()?;
        let func = self
            .program
            .functions
            .get(crate::value::u32_as_usize(frame.func))?;
        let end = frame.pc.min(func.ops.len());
        let start = end.saturating_sub(24);
        let mut tracked = reg;
        let mut key_reg: Option<u32> = None;
        for op in func.ops[start..end].iter().rev() {
            if let Some(kreg) = key_reg {
                if let ae_js_bytecode::Op::LoadConst { dst, idx } = *op
                    && dst == kreg
                    && let Some(ae_js_bytecode::Constant::String(text)) =
                        self.program.constants.get(crate::value::u32_as_usize(idx))
                {
                    return Some(text.clone());
                }
                continue;
            }
            match *op {
                ae_js_bytecode::Op::Move { dst, src } if dst == tracked => {
                    tracked = src;
                }
                ae_js_bytecode::Op::GetProp { dst, key, .. }
                | ae_js_bytecode::Op::GetPropMemo { dst, key, .. }
                    if dst == tracked =>
                {
                    key_reg = Some(key);
                }
                ae_js_bytecode::Op::GetName { dst, name }
                | ae_js_bytecode::Op::GetNameRef { dst, name, .. }
                    if dst == tracked =>
                {
                    if let Some(ae_js_bytecode::Constant::String(text)) =
                        self.program.constants.get(crate::value::u32_as_usize(name))
                    {
                        return Some(text.clone());
                    }
                    return None;
                }
                _ => {}
            }
        }
        None
    }

    fn uncallable_fail(&mut self, callee: Val<'gc>, hint: Option<String>) -> Fail<'gc> {
        let kind = if callee.cell.is_some() {
            "non-callable value"
        } else if self.is_undefined(callee) {
            "undefined"
        } else if self.is_null(callee) {
            "null"
        } else {
            "primitive"
        };
        match hint {
            Some(name) => self.type_error(&format!(
                "Value is not a function ({kind} reading '{name}')"
            )),
            None => self.type_error(&format!("Value is not a function ({kind})")),
        }
    }

    pub(crate) fn op_call(
        &mut self,
        dst: u32,
        callee: u32,
        this_reg: u32,
        mode: u8,
    ) -> Result<(), Fail<'gc>> {
        let callee_val = self.read_reg(callee)?;
        let this = if mode == CALL_METHOD {
            self.read_reg(this_reg)?
        } else {
            Val::undef()
        };
        let args = self.take_args()?;
        let direct_eval = mode == CALL_EVAL;
        let construct = mode == CALL_NEW;
        let new_target = if construct { callee_val } else { Val::undef() };
        let depth = self.frames.len();
        match self.launch(
            callee_val,
            this,
            args,
            new_target,
            construct,
            dst,
            direct_eval,
        ) {
            Err(fail) => {
                // A host failure leaves the callee's own frames in place, and
                // then `callee` names a register of another frame.
                if self.frames.len() != depth {
                    return Err(fail);
                }
                // The callee may have moved while a builtin ran, so the test
                // for "it was never callable" reads the register again.
                let callee_val = self.read_reg(callee)?;
                if !self.is_callable(callee_val).unwrap_or(true)
                    && callee_val
                        .cell
                        .is_none_or(|c| !matches!(self.kind(c), Ok(KIND_PROXY | KIND_HTMLDDA)))
                {
                    let hint = self.uncallable_hint_for_reg(callee);
                    return Err(self.uncallable_fail(callee_val, hint));
                }
                Err(fail)
            }
            Ok(_) => Ok(()),
        }
    }

    /// Identifier call. A `with` binding supplies that object as `this`;
    /// every other base yields `undefined` (ECMA-262 §13.3.6.1).
    pub(crate) fn call_name(&mut self, dst: u32, name: &str) -> Result<(), Fail<'gc>> {
        // One resolution (ECMA-262 §13.3.6.1). A second lookup would fire
        // `has` and `@@unscopables` again before GetBindingValue.
        self.with_native_roots(|vm| {
            let (callee, this_root) = match vm.plain_name(name)? {
                Some(callee) => (callee, None),
                None => {
                    let found = vm.lookup(name)?;
                    let this_root = match &found {
                        Some(Found::Object(obj)) => Some(vm.root_native(*obj)),
                        _ => None,
                    };
                    (vm.read_found(name, found)?, this_root)
                }
            };
            let callee_root = vm.root_native(callee);
            let args = vm.take_args()?;
            let this = this_root.map_or_else(Val::undef, |r| r.get(vm));
            let callee = callee_root.get(vm);
            match vm.launch(callee, this, args, Val::undef(), false, dst, false) {
                Err(fail)
                    if !vm.is_callable(callee_root.get(vm)).unwrap_or(true)
                        && callee_root.get(vm).cell.is_none_or(|c| {
                            !matches!(vm.kind(c), Ok(KIND_PROXY | KIND_HTMLDDA))
                        }) =>
                {
                    let _ = fail;
                    Err(vm.uncallable_fail(callee_root.get(vm), Some(name.to_owned())))
                }
                other => {
                    let _invoked = other?;
                    Ok(())
                }
            }
        })
    }

    pub(crate) fn call_value(
        &mut self,
        callee: Val<'gc>,
        this: Val<'gc>,
        args: &[Val<'gc>],
        _mode: CallMode,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.invoke(callee, this, copied(args), Val::undef(), false)
    }

    /// Direct eval shares its caller's function environment (ECMA-262 §19.2.1.1).
    /// Arrows carry their own lexical capture, even after the caller returns.
    pub(crate) fn this_owner_index(&self, start: usize) -> usize {
        let mut owner_index = self
            .frames
            .get(start)
            .and_then(|frame| frame.this_owner)
            .unwrap_or(start);
        for _ in 0..self.frames.len() {
            match self
                .frames
                .get(owner_index)
                .and_then(|frame| frame.this_owner)
            {
                Some(next) if next != owner_index => owner_index = next,
                _ => break,
            }
        }
        owner_index
    }

    /// Spec: ECMA-262 §13.3.7.1, GetSuperConstructor. An escaped arrow
    /// uses its defining constructor even if another invocation is active.
    fn super_constructor(&mut self, owner: usize) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = self.frames.get(owner).and_then(|frame| frame.callee.cell) else {
            return Err(self.type_error("super() called outside a class constructor"));
        };
        if !self.scope.get(cell).map_err(fail_gc)?.arrow {
            return Ok(cell);
        }
        self.scope
            .read_field(cell, JsCell::captured_ctor_field)
            .map_err(fail_gc)?
            .ok_or_else(|| self.type_error("super() called outside a class constructor"))
    }

    pub(crate) fn super_call(&mut self, dst: u32) -> Result<(), Fail<'gc>> {
        let owner = self.this_owner_index(self.frames.len().saturating_sub(1));
        let ctor = self.super_constructor(owner)?;
        let new_target = self
            .frames
            .get(owner)
            .ok_or_else(|| host("no frame"))?
            .new_target;
        let super_ctor = self
            .proto_of(ctor)?
            .ok_or_else(|| self.type_error("Super constructor is null"))?;
        let args = self.take_args()?;
        // ECMA-262 §13.3.7.1 — the construction happens FIRST; the error for
        // an already-initialized binding comes from BindThisValue afterwards,
        // so a repeated super() call observably runs the superclass again.
        let result = self.invoke(
            Val::from_cell(super_ctor),
            Val::undef(),
            args,
            new_target,
            true,
        )?;
        if self.bound_this(owner)?.is_some() {
            return Err(self.reference_error("Super constructor may only be called once"));
        }
        if !self.is_object(result)? {
            return Err(self.reference_error("super() did not initialize this"));
        }
        self.set_frame_this(result)?;
        self.write_reg(dst, result)?;
        // The base constructor can collect, so reload the constructor from its frame.
        let callee = Val::from_cell(self.super_constructor(owner)?);
        let snap = self.func_snap(callee)?;
        let inits = self.byte_func(snap.func_id)?.field_inits.clone();
        self.run_inits(&inits, result, snap.env, callee)
    }

    pub(crate) fn do_return(&mut self, value: Val<'gc>) -> Result<(), Fail<'gc>> {
        if let Some(index) = self.open_finally()? {
            self.set_phase(index, Phase::InFinally)?;
            self.set_pending(Pending::Return(value))?;
            let info = self.try_info(index)?;
            self.restore_env(info.env_len)?;
            return self.jump(info.finally_pc);
        }
        self.finish_return(value)
    }

    pub(crate) fn make_closure(&mut self, func: u32) -> Result<Val<'gc>, Fail<'gc>> {
        let meta = self.meta(func)?;
        let env = self.envs.last().copied();
        let proto = if meta.is_async && meta.is_generator {
            self.async_generator_function_proto
        } else if meta.is_async {
            self.async_function_proto
        } else if meta.is_generator {
            self.generator_function_proto
        } else {
            self.function_proto
        };
        let (this_bits, this_cell, this_uninit, target) = if meta.arrow {
            let caller_index = self
                .frames
                .len()
                .checked_sub(1)
                .ok_or_else(|| host("no frame"))?;
            let owner_index = self.this_owner_index(caller_index);
            let frame = self
                .frames
                .get(owner_index)
                .ok_or_else(|| host("missing this owner frame"))?;
            let target = frame.new_target;
            if frame.this_uninit {
                // ECMA-262 §9.1.1.3. Allocate once per activation on first
                // capture. Sibling and nested arrows must share the binding.
                let record = if let Some(record) = frame.this_cell {
                    record
                } else {
                    let record = self.alloc_with(|_| JsCell::blank(KIND_ENV))?;
                    let owner = self
                        .frames
                        .get_mut(owner_index)
                        .ok_or_else(|| host("missing this owner frame"))?;
                    owner.this_cell = Some(record);
                    owner.this_bits = Val::from_cell(record).bits;
                    record
                };
                (value::uninit(), Some(record), true, target)
            } else {
                (frame.this_bits, frame.this_cell, false, target)
            }
        } else {
            (value::undef(), None, false, Val::undef())
        };
        // ECMA-262 §13.3.7.1 — the home object is lexical: an arrow created
        // inside a method or field initializer inherits the enclosing frame's
        // home binding so `super` resolves identically inside and outside the
        // arrow. The capture is transitive because nested arrows copy it again.
        let arrow_home = if meta.arrow {
            let owner_index = self.this_owner_index(self.frames.len().saturating_sub(1));
            self.frames
                .get(owner_index)
                .and_then(|frame| frame.callee.cell)
                .and_then(|cell| {
                    self.scope
                        .read_field(cell, |object| &object.home)
                        .ok()
                        .flatten()
                })
        } else {
            None
        };
        let target_cell = target.cell;
        let target_bits = target.bits;
        let captured_ctor = if meta.arrow {
            let owner_index = self.this_owner_index(self.frames.len().saturating_sub(1));
            let (owner_callee, constructing) = self
                .frames
                .get(owner_index)
                .map(|frame| (frame.callee.cell, frame.constructing))
                .unwrap_or((None, false));
            match owner_callee {
                Some(cell)
                    if self
                        .scope
                        .get(cell)
                        .map(|object| object.arrow)
                        .unwrap_or(false) =>
                {
                    self.scope
                        .read_field(cell, JsCell::captured_ctor_field)
                        .ok()
                        .flatten()
                }
                Some(cell) if constructing => Some(cell),
                _ => None,
            }
        } else {
            None
        };
        let compiled = self.byte_func(func)?;
        let name = compiled.name.clone().unwrap_or_default();
        // The closure carries its `[[SourceText]]` so `Function.prototype
        // .toString` stays correct even after the program that produced it is
        // no longer the running one (eval, other realms, snapshots).
        let source = compiled.source.clone();
        let length = f64::from(meta.length);
        let strict = meta.strict;
        let arrow = meta.arrow;
        let constructable = meta.construct && !meta.arrow;
        let derived = meta.derived;
        // GetFunctionRealm (ECMA-262 §7.3.24): a function created while another
        // realm's function is running belongs to that realm. The interpreter
        // global stays the caller's when `otherRealm.Function` is invoked
        // without swapping intrinsics.
        let realm = if let Some(cell) = self.running_callee_cell() {
            self.scope
                .read_field(cell, |object| &object.realm)
                .ok()
                .flatten()
                .unwrap_or(self.global)
        } else {
            self.global
        };
        let cell = self.alloc_with(move |token| {
            let mut cell = JsCell::blank(KIND_FUNCTION);
            cell.proto = token.field(proto);
            cell.realm = token.field(realm);
            cell.env = token.field_option(env);
            cell.func_id = func;
            cell.name = name;
            cell.source_text = source;
            cell.length = length;
            cell.strict = strict;
            cell.arrow = arrow;
            cell.constructable = constructable;
            cell.derived = derived;
            cell.class_ctor = meta.class_ctor;
            if this_uninit
                || this_bits != value::undef()
                || this_cell.is_some()
                || target_bits != value::undef()
                || target_cell.is_some()
                || captured_ctor.is_some()
            {
                let extra = cell.extra_mut();
                extra.captured_this_imm = if this_uninit {
                    value::uninit()
                } else {
                    this_bits
                };
                extra.captured_this = token.field_option(this_cell);
                extra.captured_target_imm = target_bits;
                extra.captured_target = token.field_option(target_cell);
                extra.captured_ctor = token.field_option(captured_ctor);
            }
            cell.home = token.field_option(arrow_home);
            cell
        })?;
        let function = Val::from_cell(cell);
        self.def_val(
            cell,
            &PKey::Str("length".into()),
            Val::number(length),
            false,
            false,
            true,
        )?;
        let name = self.scope.get(cell).map_err(fail_gc)?.name.clone();
        let name_val = self.new_string(&name)?;
        self.def_val(
            cell,
            &PKey::Str("name".into()),
            name_val,
            false,
            false,
            true,
        )?;
        let is_generator_fn = meta.is_generator && !meta.arrow;
        if is_generator_fn {
            let proto_parent = if meta.is_async {
                self.async_generator_proto
            } else {
                self.generator_proto
            };
            let prototype = self.alloc_ordinary(proto_parent)?;
            self.def_val(
                cell,
                &PKey::Str("prototype".into()),
                prototype,
                true,
                false,
                false,
            )?;
        }
        if constructable {
            let prototype = self.alloc_ordinary(self.object_proto)?;
            let Some(proto_cell) = prototype.cell else {
                return Err(host("prototype allocation"));
            };
            self.def_val(
                proto_cell,
                &PKey::Str("constructor".into()),
                function,
                true,
                false,
                true,
            )?;
            self.def_val(
                cell,
                &PKey::Str("prototype".into()),
                prototype,
                true,
                false,
                false,
            )?;
        }
        Ok(function)
    }

    pub(crate) fn set_home(&mut self, func: Val<'gc>, home: Val<'gc>) -> Result<(), Fail<'gc>> {
        let Some(cell) = func.cell else {
            return Err(self.type_error("Cannot set home on a primitive"));
        };
        self.scope
            .write_field(cell, |object| &object.home, home.cell)
            .map_err(fail_gc)?;
        Ok(())
    }

    /// Ordered super access: the base resolves strictly before the key
    /// conversion runs, so mutations fired by user conversion code cannot
    /// relocate the lookup (ECMA-262 §13.3.7.1 — GetSuperBase precedes
    /// ToPropertyKey).
    pub(in super::super) fn get_super_val(&mut self, raw: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let (proto, receiver) = self.super_base()?;
        let converted = self.prop_key_val(raw)?;
        let key = self.val_key(converted)?;
        self.walk_get(Some(proto), &key, receiver)
    }

    /// Write twin of the ordered read — same base-then-convert contract.
    pub(in super::super) fn set_super_val(
        &mut self,
        raw: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        let (proto, receiver) = self.super_base()?;
        let converted = self.prop_key_val(raw)?;
        let key = self.val_key(converted)?;
        if self.walk_set(proto, &key, value, receiver)? {
            Ok(())
        } else if self.frame_strict() {
            Err(self.type_error("Cannot assign to super property"))
        } else {
            // Non-strict super writes fail silently exactly like ordinary
            // non-strict property writes (ECMA-262 §6.2.5.5 PutValue step
            // 6.c — only strict references throw).
            Ok(())
        }
    }

    /// Memoized super read: conversion writes back to `ck` so a paired write
    /// shares it — converting an already-converted key runs no user code, so
    /// unconditional conversion never double-fires (ECMA-262 §13.3.7.1).
    pub(in super::super) fn get_super_memo(
        &mut self,
        raw: Val<'gc>,
        ck: u32,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (proto, receiver) = self.super_base()?;
        let converted = self.prop_key_val(raw)?;
        self.write_reg(ck, converted)?;
        let key = self.val_key(converted)?;
        self.walk_get(Some(proto), &key, receiver)
    }

    /// Memoized super write — the write twin of the memoized read.
    pub(in super::super) fn set_super_memo(
        &mut self,
        raw: Val<'gc>,
        ck: u32,
        value: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        let (proto, receiver) = self.super_base()?;
        let converted = self.prop_key_val(raw)?;
        self.write_reg(ck, converted)?;
        let key = self.val_key(converted)?;
        if self.walk_set(proto, &key, value, receiver)? {
            Ok(())
        } else if self.frame_strict() {
            Err(self.type_error("Cannot assign to super property"))
        } else {
            // Non-strict super writes fail silently exactly like ordinary
            // non-strict property writes (ECMA-262 §6.2.5.5 PutValue step
            // 6.c — only strict references throw).
            Ok(())
        }
    }

    pub(crate) fn op_try(
        &mut self,
        catch_pc: u32,
        finally_pc: u32,
        end_pc: u32,
    ) -> Result<(), Fail<'gc>> {
        let env_len = self.envs.len();
        let frame = self.frames.last_mut().ok_or_else(|| host("no frame"))?;
        // `fetch` already advanced the pc past this instruction.
        let start_pc = u32::try_from(frame.pc.saturating_sub(1)).unwrap_or(u32::MAX);
        frame.tries.push(TryRec {
            start_pc,
            catch_pc,
            finally_pc,
            end_pc,
            env_len,
            phase: Phase::Trying,
        });
        Ok(())
    }

    pub(crate) fn op_try_end(&mut self) -> Result<(), Fail<'gc>> {
        let (finally_pc, phase, end_pc, index) = {
            let frame = self.frames.last().ok_or_else(|| host("no frame"))?;
            let rec = frame
                .tries
                .last()
                .ok_or_else(|| host("TryEnd without try"))?;
            (rec.finally_pc, rec.phase, rec.end_pc, frame.tries.len() - 1)
        };
        if finally_pc != ABSENT && phase != Phase::InFinally {
            self.set_pending(Pending::Normal)?;
            self.set_phase(index, Phase::InFinally)?;
            return self.jump(finally_pc);
        }
        self.pop_try()?;
        self.jump(end_pc)
    }

    pub(crate) fn op_finally_end(&mut self) -> Result<(), Fail<'gc>> {
        let end_pc = self.try_info(self.try_len()?.saturating_sub(1))?.end_pc;
        let pending = self.take_pending()?;
        self.pop_try()?;
        match pending {
            Pending::None | Pending::Normal => self.jump(end_pc),
            Pending::Throw(value) => {
                self.exception = Some(value);
                Err(Fail::Throw(value))
            }
            Pending::Return(value) => self.do_return(value),
            Pending::Unwind { depth, pc } => self.unwind(depth, pc),
        }
    }

    pub(crate) fn unwind(&mut self, depth: u32, pc: u32) -> Result<(), Fail<'gc>> {
        let (env_base, entry) = {
            let frame = self.frames.last().ok_or_else(|| host("no frame"))?;
            (frame.env_base, frame.entry_envs)
        };
        let target = env_base
            .saturating_add(value::u32_as_usize(depth))
            .max(entry);
        if let Some(index) = self.finally_outside(target, pc)? {
            self.set_phase(index, Phase::InFinally)?;
            self.set_pending(Pending::Unwind { depth, pc })?;
            let info = self.try_info(index)?;
            self.restore_env(info.env_len)?;
            return self.jump(info.finally_pc);
        }
        // Retire try records the jump will not resume. A record whose
        // environment equals the target is still live when the destination
        // is before its end — `for (using …) break` lands on `TryEnd`, which
        // enters the dispose finally. A destination at or past `end_pc`
        // leaves the region; keeping the record makes a later `return`
        // restore past the live stack.
        {
            let frame = self.frames.last_mut().ok_or_else(|| host("no frame"))?;
            while frame.tries.last().is_some_and(|rec| {
                unwind_exits_try(rec.start_pc, rec.env_len, rec.end_pc, target, pc)
            }) {
                frame.tries.pop();
            }
        }
        self.restore_env(target)?;
        self.jump(pc)
    }

    pub(crate) fn for_in(&mut self, obj: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        // Spec: ECMA-262 §14.6.5 (`ForIn/OfHeadEvaluation`) — a null or
        // undefined source completes the loop without iterating rather than
        // throwing; the enumerator is simply empty.
        let keys: Vec<String> = if self.is_nullish(obj) {
            Vec::new()
        } else {
            let names = self.collect_for_in(obj)?;
            names.into_iter().map(String::from).collect()
        };
        let proto = self.iter_proto;
        // The object rides along on the enumerator: properties deleted
        // before their turn must not enumerate, so each step re-validates
        // the key against the live chain (ECMA-262 §14.7.5.11 note — the
        // enumeration visits names, not snapshot values).
        let retained = if self.is_nullish(obj) {
            None
        } else if self.is_object(obj)? {
            Some(obj)
        } else {
            Some(self.to_object(obj)?)
        };
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ITER);
            cell.proto = token.field(proto);
            if !keys.is_empty() {
                cell.extra_mut().keys = keys;
            }
            if let Some(retained_cell) = retained.and_then(|value| value.cell) {
                cell.home = token.field(retained_cell);
            }
            cell
        })?;
        Ok(Val::from_cell(cell))
    }

    pub(crate) fn for_in_next(
        &mut self,
        dst: u32,
        iter: u32,
        done_pc: u32,
    ) -> Result<(), Fail<'gc>> {
        let iter = self.read_reg(iter)?;
        let Some(cell) = iter.cell else {
            return self.jump(done_pc);
        };
        loop {
            let key = {
                let object = self.scope.get(cell).map_err(fail_gc)?;
                object
                    .keys_slice()
                    .get(value::u32_as_usize(object.iter_index))
                    .cloned()
            };
            let Some(key) = key else {
                return self.jump(done_pc);
            };
            self.bump_iter(cell)?;
            // Liveness check: the nearest own appearance of the key on the
            // chain must still exist and still be enumerable — a deletion
            // or a shadowing change since collection skips the key
            // entirely (ECMA-262 §14.7.5.11 note).
            if self.for_in_live(cell, &key)? {
                let value = self.new_string(&key)?;
                return self.write_reg(dst, value);
            }
        }
    }

    /// Whether a collected for-in key still enumerates: the first own
    /// appearance down the prototype chain decides — present and enumerable
    /// enumerates, missing or shadowed by a non-enumerable own property
    /// does not.
    fn for_in_live(&mut self, iter: Gc<'gc, JsCell>, key: &str) -> Result<bool, Fail<'gc>> {
        let Some(start) = self
            .scope
            .read_field(iter, |cell| &cell.home)
            .map_err(fail_gc)?
        else {
            return Ok(true);
        };
        let mut current = Some(Val::from_cell(start));
        let mut seen = ChainSeen::new();
        while let Some(cursor) = current {
            let Some(cursor_cell) = cursor.cell else {
                break;
            };
            let raw = cursor_cell.compressed().raw();
            if seen.visit(raw) {
                break;
            }
            let pkey = parse_key(key);
            if let Some(own) = self.own_property(cursor, &pkey)? {
                return Ok(own.enumerable);
            }
            let parent = self.get_prototype(cursor)?;
            current = if parent.cell.is_some() {
                Some(parent)
            } else {
                None
            };
        }
        Ok(false)
    }

    pub(crate) fn get_iterator(&mut self, src: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let method = self.get(src, PKey::Sym(SYM_ITERATOR), src)?;
        if !self.is_callable(method)? {
            return Err(self.type_error("Value is not iterable"));
        }
        let iter = self.call_value(method, src, &[], CallMode::Call)?;
        if !self.is_object(iter)? {
            return Err(self.type_error("Iterator is not an object"));
        }
        Ok(iter)
    }

    // --- Iterator helpers (ECMA-262 §27.1.3) ---

    /// Creates an iterator helper object: an ordinary object below
    /// %IteratorHelperPrototype% whose `target` field holds the state array
    /// `[iterator, nextMethod, callback]`, whose `length` is the counter (or
    /// remaining count for take/drop), and whose `primitive_id` is the kind.
    pub(crate) fn make_iter_helper(
        &mut self,
        kind: u32,
        iterator: Val<'gc>,
        next: Val<'gc>,
        callback: Val<'gc>,
        counter: f64,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let state = self.new_array()?;
        self.array_push_val(state, iterator)?;
        self.array_push_val(state, next)?;
        self.array_push_val(state, callback)?;
        let Some(state_cell) = state.cell else {
            return Err(self.type_error("helper state is not an object"));
        };
        let proto = self.iterator_helper_proto;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ORDINARY);
            cell.proto = token.field(proto);
            cell.target = token.field(state_cell);
            cell.primitive_id = kind;
            cell.length = counter;
            cell
        })?;
        Ok(Val::from_cell(cell))
    }

    /// Spec: ECMA-262 §22.1.2.1 `Array.from ( items [ , mapfn [ , thisArg ] ] )`.
    /// Iterables are consumed through @@iterator; everything else is read as
    /// an array-like through its length. Each element is optionally mapped
    /// and installed with CreateDataPropertyOrThrow semantics.
    /// `Math.sumPrecise` (exact-sum proposal): iterate the argument with
    /// full iterator protocol, convert each element through `ToNumber`, and
    /// accumulate with exact arithmetic — the result rounds once at the end.
    /// NaN wins over everything; opposite infinities produce NaN; the zero
    /// sign is negative only when no input was anything but `-0`.
    pub(crate) fn math_sum_precise(&mut self, items: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let iter_method = self.get(items, PKey::Sym(SYM_ITERATOR), items)?;
        if self.is_nullish(iter_method) {
            return Err(self.type_error("Math.sumPrecise target is not iterable"));
        }
        if !self.is_callable(iter_method)? {
            return Err(self.type_error("Math.sumPrecise target is not iterable"));
        }
        let iter = self.call_value(iter_method, items, &[], CallMode::Call)?;
        if !self.is_object(iter)? {
            return Err(self.type_error("Math.sumPrecise iterator is not an object"));
        }
        let next = self.get_str(iter, "next")?;
        let mut values: Vec<f64> = Vec::new();
        let mut has_nan = false;
        let mut has_pos_inf = false;
        let mut has_neg_inf = false;
        let mut any_non_neg_zero = false;
        loop {
            let result = self.call_value(next, iter, &[], CallMode::Call)?;
            if !self.is_object(result)? {
                return Err(self.type_error("Math.sumPrecise iterator result is not an object"));
            }
            let done_raw = self.get_str(result, "done")?;
            if self.to_boolean(done_raw)? {
                break;
            }
            let element = self.get_str(result, "value")?;
            // Items must be numbers already — no conversion runs, so a
            // non-number value is a TypeError before any valueOf could fire
            // (Math.sumPrecise proposal, step 6.c).
            if self.as_number(element).is_none() {
                // The error path closes the iterator before propagating —
                // abrupt completion semantics apply even to validation
                // failures (Math.sumPrecise proposal, step 6.c,
                // IteratorClose).
                let failure = self.type_error("Math.sumPrecise encountered a non-number value");
                let _ = self.iter_close(iter);
                return Err(failure);
            }
            let n = self.to_number(element)?;
            if n.is_nan() {
                has_nan = true;
            } else if n == f64::INFINITY {
                has_pos_inf = true;
            } else if n == f64::NEG_INFINITY {
                has_neg_inf = true;
            } else {
                if n != 0.0 || !n.is_sign_negative() {
                    any_non_neg_zero = true;
                }
                values.push(n);
            }
        }
        if has_nan || (has_pos_inf && has_neg_inf) {
            return Ok(Val::number(f64::NAN));
        }
        if has_pos_inf {
            return Ok(Val::number(f64::INFINITY));
        }
        if has_neg_inf {
            return Ok(Val::number(f64::NEG_INFINITY));
        }
        let sum = crate::native::exact_sum_f64(&values);
        // Exact-zero sign: negative only when every input was `-0` (or the
        // iterable was empty) — any positive-zero or nonzero input makes +0.
        let sum = if sum == 0.0 && any_non_neg_zero {
            0.0
        } else {
            sum
        };
        let sum = if sum == 0.0 && !any_non_neg_zero {
            -0.0
        } else {
            sum
        };
        Ok(Val::number(sum))
    }
    /// ECMA-262 §23.1.2.3 `Array.of`: a constructor receiver builds the
    /// result through `Construct(C, [len])`; indices install as data
    /// properties and the length lands as a final set.
    pub(crate) fn array_of(
        &mut self,
        c: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let len = args.len() as u32;
        let out = if self.is_constructor(c)? {
            let len_val = Val::number(f64::from(len));
            self.construct(c, vec![len_val])?
        } else {
            self.new_array()?
        };
        for (index, value) in args.iter().enumerate() {
            self.create_data_property_or_throw(out, &PKey::Index(index as u32), *value)?;
        }
        let len_val = Val::number(f64::from(len));
        self.set(out, PKey::Str("length".into()), len_val, out, true)?;
        Ok(out)
    }

    /// Shared entry for the mapping family (`map`, `filter`, `flatMap`):
    /// receiver object + callable callback, then the helper object.
    /// `Iterator.concat(...items)` (iterator-sequencing proposal): items
    /// validate eagerly — objects with their @@iterator methods read in
    /// order — but iterators are acquired lazily as concatenation proceeds.
    /// State layout reuses the helper slots: 0/1 are the *current* iterator
    /// and next method so return-forwarding closes the active one, slot 3 is
    /// the validated item pairs, the length field is the current index.
    pub(crate) fn iterator_concat(&mut self, args: &[Val<'gc>]) -> Result<Val<'gc>, Fail<'gc>> {
        let items = self.new_array()?;
        for item in args {
            if !self.is_object(*item)? {
                return Err(self.type_error("Iterator.concat arguments must be objects"));
            }
            let method = self.get(*item, PKey::Sym(SYM_ITERATOR), *item)?;
            // The method validates eagerly at the concat call — undefined,
            // null, or non-callable are all TypeErrors before the helper
            // ever exists, not lazily on first step (iterator-concat
            // proposal §27.1.2.2 step 2).
            if !self.is_callable(method)? {
                return Err(self.type_error("Iterator.concat arguments must be iterable"));
            }
            let pair = self.new_array()?;
            self.array_push_val(pair, *item)?;
            self.array_push_val(pair, method)?;
            self.array_push_val(items, pair)?;
        }
        let helper = self.make_iter_helper(8, Val::undef(), Val::undef(), Val::undef(), 0.0)?;
        let Some(cell) = helper.cell else {
            return Err(self.type_error("helper is not an object"));
        };
        let (_, _, _, _, _, state) = self.iter_helper_state(cell)?;
        self.write_index(state, 3, items)?;
        Ok(helper)
    }

    /// `Iterator.zip(iterables, options)` (joint-iteration proposal).
    /// Options validate first — mode is a string primitive in
    /// shortest/longest/strict with no coercion; padding is read only for
    /// longest and must be an object. The input iterables are then consumed
    /// eagerly through GetIteratorFlattenable validation. State slots: 3 =
    /// `[iter, next]` pairs, 4 = mode string, 7 = padding, 8 = padding
    /// iterator once acquired.
    /// Closes every zip input whose exhaustion bit is not set, in reverse
    /// input order (iterator-zip proposal — IteratorClose over the input
    /// list). Closing continues past individual close errors; the first
    /// error is reported after every close has run.
    fn zip_close_reverse(
        &mut self,
        pairs: Val<'gc>,
        count: u32,
        mask_bits: u64,
    ) -> Result<(), Fail<'gc>> {
        let mut first_err = None;
        for index in (0..count).rev() {
            if mask_bits & (1u64 << index) != 0 {
                continue;
            }
            let pair = self.get_index(pairs, index)?;
            let iter = self.get_index(pair, 0)?;
            if let Err(fail) = self.iter_close(iter) {
                if first_err.is_none() {
                    first_err = Some(fail);
                }
            }
        }
        match first_err {
            Some(fail) => Err(fail),
            None => Ok(()),
        }
    }

    pub(crate) fn iterator_zip(
        &mut self,
        iterables: Val<'gc>,
        options: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        // The iterables input validates before the options bag is read at
        // all, and non-object inputs are a TypeError (iterator-zip proposal —
        // GetIteratorFlattenable inputs are objects only, never primitives).
        if !self.is_object(iterables)? {
            return Err(self.type_error("Iterator.zip input is not iterable"));
        }
        let mut mode = "shortest".to_owned();
        let mut padding = Val::undef();
        if !self.is_undefined(options) {
            if !self.is_object(options)? {
                return Err(self.type_error("Iterator.zip options must be an object"));
            }
            let mode_val = self.get_str(options, "mode")?;
            if !self.is_undefined(mode_val) {
                let Some(text) = self.primitive_string(mode_val)? else {
                    return Err(self.type_error("Iterator.zip mode must be a string"));
                };
                if text != "shortest" && text != "longest" && text != "strict" {
                    return Err(
                        self.type_error("Iterator.zip mode must be shortest, longest, or strict")
                    );
                }
                mode = text;
            }
            if mode == "longest" {
                padding = self.get_str(options, "padding")?;
                if !self.is_undefined(padding) && !self.is_object(padding)? {
                    return Err(self.type_error("Iterator.zip padding must be an object"));
                }
            }
        }
        // Eager input resolution: iterate `iterables` to completion now,
        // validating each item through GetIteratorFlattenable.
        let outer_next_method = self.get(iterables, PKey::Sym(SYM_ITERATOR), iterables)?;
        if !self.is_callable(outer_next_method)? {
            return Err(self.type_error("Iterator.zip input is not iterable"));
        }
        let outer = self.call_value(outer_next_method, iterables, &[], CallMode::Call)?;
        if !self.is_object(outer)? {
            return Err(self.type_error("Iterator.zip input iterator is not an object"));
        }
        let outer_next = self.get_str(outer, "next")?;
        let pairs = self.new_array()?;
        // Input resolution runs inside IteratorCloseAll semantics: any abrupt
        // completion after inputs have opened closes the acquired iterators in
        // reverse order and then the iterables iterator itself before the
        // original error propagates (iterator-zip proposal).
        // The close-all list covers the outer iterables iterator only while
        // its own stepping is not the failure source — an iterator whose own
        // next or result validation throws is not closed again, while a
        // failure inside an input's flattenable acquisition closes both the
        // acquired inputs and the outer iterator (IteratorStepValue /
        // IteratorCloseAll in the iterator-zip proposal).
        let mut outer_stepping = false;
        let resolution: Result<(), Fail<'gc>> = (|interp: &mut Self| {
            loop {
                outer_stepping = true;
                let result = interp.call_value(outer_next, outer, &[], CallMode::Call)?;
                let (done, item) = interp.iterator_result_pair(result)?;
                outer_stepping = false;
                if done {
                    break;
                }
                if !interp.is_object(item)? {
                    return Err(interp.type_error("Iterator.zip inputs must be objects"));
                }
                let (iter, next) = interp.acquire_flattenable(item)?;
                let pair = interp.new_array()?;
                interp.array_push_val(pair, iter)?;
                interp.array_push_val(pair, next)?;
                interp.array_push_val(pairs, pair)?;
            }
            Ok(())
        })(self);
        if let Err(fail) = resolution {
            let pair_count = self.length_of(pairs)? as u32;
            let _ = self.zip_close_reverse(pairs, pair_count, 0);
            if !outer_stepping {
                let _ = self.iter_close(outer);
            }
            return Err(fail);
        }
        let helper = self.make_iter_helper(9, Val::undef(), Val::undef(), Val::undef(), 0.0)?;
        let Some(cell) = helper.cell else {
            return Err(self.type_error("helper is not an object"));
        };
        let (_, _, _, _, _, state) = self.iter_helper_state(cell)?;
        self.write_index(state, 3, pairs)?;
        let mode_val = self.new_string(&mode)?;
        self.write_index(state, 4, mode_val)?;
        self.write_index(state, 7, padding)?;
        if mode == "longest" && !self.is_undefined(padding) {
            let pair_count = self.length_of(pairs)? as u32;
            // A minor safepoint inside the padding generator moves the helper.
            // The pin is the copy the collector rewrites; `state` above is not.
            let helper_pin = self.resume_pins.len();
            self.resume_pins.push(cell);
            let drained = self.zip_drain_padding(padding, pair_count);
            let cell = self.resume_pins[helper_pin];
            self.resume_pins.truncate(helper_pin);
            match drained {
                Ok(drained) => {
                    let (_, _, _, _, _, state) = self.iter_helper_state(cell)?;
                    self.write_index(state, 10, drained)?;
                }
                Err(fail) => {
                    // Construction failure closes every input already
                    // resolved, in reverse order; close errors are ignored
                    // in favour of the original (iterator-zip proposal).
                    let (_, _, _, _, _, state) = self.iter_helper_state(cell)?;
                    let pairs = self.read_index(state, 3)?;
                    let _ = self.zip_close_reverse(pairs, pair_count, 0);
                    return Err(fail);
                }
            }
            return Ok(Val::from_cell(cell));
        }
        Ok(helper)
    }

    /// Drains the zip longest-mode padding object positionally at zip() time
    /// (iterator-zip proposal): padding must be iterable — no flattenable
    /// fallback — and is pulled until either one value per input exists, in
    /// which case the unexhausted padding iterator is closed, or it exhausts
    /// naturally first.
    fn zip_drain_padding(&mut self, padding: Val<'gc>, count: u32) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(padding_cell) = padding.cell else {
            return Err(self.type_error("Iterator.zip padding must be an object"));
        };
        // The padding generator's yield backedge scavenges. Locals copied
        // before that safepoint keep the pre-move pointer.
        let pad_pin = self.resume_pins.len();
        self.resume_pins.push(padding_cell);
        let outcome = self.zip_drain_padding_pinned(pad_pin, count);
        self.resume_pins.truncate(pad_pin);
        outcome
    }

    fn zip_drain_padding_pinned(
        &mut self,
        pad_pin: usize,
        count: u32,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let padding = self.resume_pin_val(pad_pin);
        let method = self.get(padding, PKey::Sym(SYM_ITERATOR), padding)?;
        if !self.is_callable(method)? {
            return Err(self.type_error("Iterator.zip padding must be iterable"));
        }
        let padding = self.resume_pin_val(pad_pin);
        let piter = self.call_value(method, padding, &[], CallMode::Call)?;
        if !self.is_object(piter)? {
            return Err(self.type_error("Iterator.zip padding iterator is not an object"));
        }
        let Some(piter_cell) = piter.cell else {
            return Err(self.type_error("Iterator.zip padding iterator is not an object"));
        };
        let pnext = self.get_str(piter, "next")?;
        if !self.is_callable(pnext)? {
            return Err(self.type_error("Iterator.zip padding next is not a function"));
        }
        let Some(pnext_cell) = pnext.cell else {
            return Err(self.type_error("Iterator.zip padding next is not a function"));
        };
        let values = self.new_array()?;
        let Some(values_cell) = values.cell else {
            return Err(self.type_error("Iterator.zip padding values are not an array"));
        };
        let base = self.resume_pins.len();
        self.resume_pins.push(piter_cell);
        self.resume_pins.push(pnext_cell);
        self.resume_pins.push(values_cell);
        let outcome = self.zip_pull_padding(base, count);
        self.resume_pins.truncate(base);
        outcome
    }

    fn zip_pull_padding(&mut self, base: usize, count: u32) -> Result<Val<'gc>, Fail<'gc>> {
        let mut pulled = 0u32;
        let mut exhausted = false;
        while pulled < count {
            let pnext = self.resume_pin_val(base + 1);
            let piter = self.resume_pin_val(base);
            let result = self.call_value(pnext, piter, &[], CallMode::Call)?;
            let (done, value) = self.iterator_result_pair(result)?;
            if done {
                exhausted = true;
                break;
            }
            let values = self.resume_pin_val(base + 2);
            self.array_push_val(values, value)?;
            pulled += 1;
        }
        if !exhausted {
            let piter = self.resume_pin_val(base);
            self.iter_close(piter)?;
        }
        Ok(self.resume_pin_val(base + 2))
    }

    fn resume_pin_val(&self, index: usize) -> Val<'gc> {
        Val::from_cell(self.resume_pins[index])
    }

    /// `Iterator.zipKeyed(iterables, options)` — the keyed zip variant:
    /// input is an object whose own enumerable string keys are snapshotted,
    /// each value validated through GetIteratorFlattenable, and results are
    /// objects keyed by those names rather than arrays. Options validate
    /// identically to zip. Slot 11 carries the keys array; its presence
    /// switches the kind-9 result construction to object mode.
    pub(crate) fn iterator_zip_keyed(
        &mut self,
        iterables: Val<'gc>,
        options: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        // The iterables input validates before anything else — including the
        // options read — because the spec orders its object check first
        // (iterator-zip proposal, keyed variant step 1).
        if !self.is_object(iterables)? {
            return Err(self.type_error("Iterator.zipKeyed iterables must be an object"));
        }
        let mut mode = "shortest".to_owned();
        let mut padding = Val::undef();
        if !self.is_undefined(options) {
            if !self.is_object(options)? {
                return Err(self.type_error("Iterator.zipKeyed options must be an object"));
            }
            let mode_val = self.get_str(options, "mode")?;
            if !self.is_undefined(mode_val) {
                let Some(text) = self.primitive_string(mode_val)? else {
                    return Err(self.type_error("Iterator.zipKeyed mode must be a string"));
                };
                if text != "shortest" && text != "longest" && text != "strict" {
                    return Err(self.type_error(
                        "Iterator.zipKeyed mode must be shortest, longest, or strict",
                    ));
                }
                mode = text;
            }
            if mode == "longest" {
                padding = self.get_str(options, "padding")?;
                if !self.is_undefined(padding) && !self.is_object(padding)? {
                    return Err(self.type_error("Iterator.zipKeyed padding must be an object"));
                }
            }
        }
        if !self.is_object(iterables)? {
            return Err(self.type_error("Iterator.zipKeyed input must be an object"));
        }
        // OwnPropertyKeys snapshot first, then each key revalidates through
        // [[GetOwnProperty]] for enumerability — a key deleted or hidden by an
        // earlier getter is skipped silently rather than erroring, exactly as
        // the keyed-combinator enumeration contract requires (iterator-zip
        // proposal step 10-12). Abrupt completions close every input already
        // acquired in reverse order before propagating.
        let snapshot = self.own_property_keys(iterables)?;
        let keys_arr = self.new_array()?;
        let pairs = self.new_array()?;
        let mut keys: Vec<String> = Vec::new();
        for key in &snapshot {
            let resolution: Result<bool, Fail<'gc>> = (|interp: &mut Self| {
                let Some(desc) = interp.own_property(iterables, key)? else {
                    return Ok(false);
                };
                if !desc.enumerable {
                    return Ok(false);
                }
                let item = interp.get(iterables, key.clone(), iterables)?;
                // Undefined-valued properties skip out of the input set
                // entirely — they contribute neither key nor pair.
                if interp.is_undefined(item) {
                    return Ok(false);
                }
                if !interp.is_object(item)? {
                    return Err(interp.type_error("Iterator.zipKeyed inputs must be objects"));
                }
                let (iter, next) = interp.acquire_flattenable(item)?;
                let pair = interp.new_array()?;
                interp.array_push_val(pair, iter)?;
                interp.array_push_val(pair, next)?;
                interp.array_push_val(pairs, pair)?;
                let key_val = interp.key_value(key)?;
                interp.array_push_val(keys_arr, key_val)?;
                if let PKey::Str(name) = key {
                    keys.push(name.clone().into());
                }
                Ok(true)
            })(self);
            if let Err(fail) = resolution {
                let pair_count = self.length_of(pairs)? as u32;
                let _ = self.zip_close_reverse(pairs, pair_count, 0);
                return Err(fail);
            }
        }
        let helper = self.make_iter_helper(9, Val::undef(), Val::undef(), Val::undef(), 0.0)?;
        let Some(cell) = helper.cell else {
            return Err(self.type_error("helper is not an object"));
        };
        let (_, _, _, _, _, state) = self.iter_helper_state(cell)?;
        self.write_index(state, 3, pairs)?;
        let mode_val = self.new_string(&mode)?;
        self.write_index(state, 4, mode_val)?;
        self.write_index(state, 7, padding)?;
        self.write_index(state, 11, keys_arr)?;
        if mode == "longest" && self.is_object(padding)? {
            // Keyed padding drains eagerly at zipKeyed time: each input key
            // reads `padding[key]` once, in key order, and the positional list
            // the stepper substitutes from is exactly that sequence
            // (iterator-zip proposal step 14).
            let drained = self.new_array()?;
            let key_count = self.length_of(keys_arr)? as u32;
            for index in 0..key_count {
                let read: Result<(), Fail<'gc>> = (|interp: &mut Self| {
                    let key_val = interp.get_index(keys_arr, index)?;
                    let key = interp.val_key(key_val)?;
                    let value = interp.get(padding, key, padding)?;
                    interp.array_push_val(drained, value)?;
                    Ok(())
                })(self);
                if let Err(fail) = read {
                    let pair_count = self.length_of(pairs)? as u32;
                    let _ = self.zip_close_reverse(pairs, pair_count, 0);
                    return Err(fail);
                }
            }
            self.write_index(state, 10, drained)?;
        }
        Ok(helper)
    }

    /// `Object.groupBy` / `Map.groupBy` (array-grouping proposal,
    /// ECMA-262 §7.3.35 `GroupBy`): iterate the items, key each element
    /// through the callback, and collect same-key elements into arrays.
    /// The Object variant coerces keys with `ToPropertyKey` (a symbol stays
    /// a symbol) and builds a null-prototype object; the Map variant keeps
    /// keys exact aside from `-0` canonicalization. A throw from the
    /// callback or from that coercion closes the iterator; a throw from
    /// `IteratorStepValue` does not, because that operation already marks
    /// the record done.
    pub(crate) fn group_by(
        &mut self,
        items: Val<'gc>,
        callback: Val<'gc>,
        use_map: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if self.is_nullish(items) {
            return Err(self.type_error("groupBy items must not be nullish"));
        }
        if !self.is_callable(callback)? {
            return Err(self.type_error("groupBy callback is not a function"));
        }
        let result = if use_map {
            self.new_map()?
        } else {
            let obj = self.new_object()?;
            self.set_prototype(obj, Val::null(), true)?;
            obj
        };
        let iter = self.get_iterator(items)?;
        let next = self.get_str(iter, "next")?;
        let mut index = 0u32;
        loop {
            let iteration = self.call_value(next, iter, &[], CallMode::Call)?;
            let (done, element) = self.iterator_result_pair(iteration)?;
            if done {
                break;
            }
            let index_val = self.num_val(f64::from(index));
            // IfAbruptCloseIterator: the callback throw is not an iterator
            // protocol failure, so `return` still runs (ECMA-262 §7.3.35).
            let key = match self.call_value(
                callback,
                Val::undef(),
                &[element, index_val],
                CallMode::Call,
            ) {
                Ok(key) => key,
                Err(fail) => return Err(self.close_on_fail(iter, fail)),
            };
            if use_map {
                let group = self.map_get(result, key)?;
                if self.is_undefined(group) {
                    let arr = self.new_array()?;
                    self.array_push_val(arr, element)?;
                    self.map_set(result, key, arr)?;
                } else {
                    self.array_push_val(group, element)?;
                }
            } else {
                // `ToPropertyKey` keeps a symbol; `ToString` would throw
                // (ECMA-262 §7.1.19, GroupBy keyCoercion `property`).
                let group_key = match self.to_property_key(key) {
                    Ok(group_key) => group_key,
                    Err(fail) => return Err(self.close_on_fail(iter, fail)),
                };
                let existing = self.get(result, group_key.clone(), result)?;
                if self.is_undefined(existing) {
                    let arr = self.new_array()?;
                    self.array_push_val(arr, element)?;
                    self.create_data_property_or_throw(result, &group_key, arr)?;
                } else {
                    self.array_push_val(existing, element)?;
                }
            }
            index = index.wrapping_add(1);
        }
        Ok(result)
    }

    /// `RegExp.escape` (proposal-regexp-escaping): the input must be a string
    /// primitive — no coercion. Syntax characters and the solidus take a
    /// simple backslash; control characters use their shorthands; other
    /// non-alphanumeric ASCII code units hex-escape, and a leading ASCII
    /// digit or letter hex-escapes so the result can never reparse as a
    /// different token.
    /// Object.fromEntries (ECMA-262 §24.1.1.4? — proposal): iterate the input
    /// with the iterator protocol; each entry must be an object whose "0"/"1"
    /// properties contribute key/value. Entries close the iterator on failure.
    pub(crate) fn object_from_entries(
        &mut self,
        iterable: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let obj = self.new_object()?;
        let iter = self.get_iterator(iterable)?;
        let next = self.get_str(iter, "next")?;
        loop {
            let result = self.call_value(next, iter, &[], CallMode::Call)?;
            if !self.is_object(result)? {
                // IteratorStep's own TypeError — the spec closes nothing here.
                return Err(self.type_error("Iterator result is not an object"));
            }
            let (done, entry) = self.iterator_result_pair(result)?;
            if done {
                break;
            }
            if !self.is_object(entry)? {
                let fail = self.type_error("Iterator entry is not an object");
                return Err(self.close_on_fail(iter, fail));
            }
            let key = match self.get_str(entry, "0") {
                Ok(key) => key,
                Err(fail) => return Err(self.close_on_fail(iter, fail)),
            };
            let value = match self.get_str(entry, "1") {
                Ok(value) => value,
                Err(fail) => return Err(self.close_on_fail(iter, fail)),
            };
            let key = match self.to_property_key(key) {
                Ok(key) => key,
                Err(fail) => return Err(self.close_on_fail(iter, fail)),
            };
            if let Err(fail) = self.create_data_property_or_throw(obj, &key, value) {
                return Err(self.close_on_fail(iter, fail));
            }
        }
        Ok(obj)
    }

    /// Error.isError (ES2025): the internal brand is the error object kind.
    pub(crate) fn error_is_error(&mut self, value: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        Ok(Val::bool(self.cell_kind_is(value, KIND_ERROR)?))
    }

    /// String.prototype.isWellFormed / toWellFormed: Unicode well-formedness
    /// is the absence of unpaired surrogates in the UTF-16 code-unit view. The
    /// receiver is read as units, not as lossy text, so a lone surrogate stays
    /// lone and reports `false`.
    pub(crate) fn str_well_formed(
        &mut self,
        this: Val<'gc>,
        convert: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if self.is_nullish(this) {
            return Err(self.type_error("String.prototype method called on null or undefined"));
        }
        let units = self.string_units(this)?;
        let mut well = true;
        let mut index = 0usize;
        while index < units.len() {
            let unit = units[index];
            if (0xD800..0xDC00).contains(&unit) {
                if index + 1 < units.len() && (0xDC00..0xE000).contains(&units[index + 1]) {
                    index += 2;
                    continue;
                }
                well = false;
                break;
            }
            if (0xDC00..0xE000).contains(&unit) {
                well = false;
                break;
            }
            index += 1;
        }
        if !convert {
            return Ok(Val::bool(well));
        }
        if well {
            return self.new_string_units(&units);
        }
        // ECMA-262 §22.1.3.35 step 4: every unpaired surrogate is replaced by
        // U+FFFD; paired surrogates and ordinary units pass through.
        let mut out: Vec<u16> = Vec::with_capacity(units.len());
        let mut index = 0usize;
        while index < units.len() {
            let unit = units[index];
            if (0xD800..0xDC00).contains(&unit) {
                if index + 1 < units.len() && (0xDC00..0xE000).contains(&units[index + 1]) {
                    out.push(unit);
                    out.push(units[index + 1]);
                    index += 2;
                    continue;
                }
                out.push(0xFFFD);
            } else if (0xDC00..0xE000).contains(&unit) {
                out.push(0xFFFD);
            } else {
                out.push(unit);
            }
            index += 1;
        }
        self.new_string_units(&out)
    }

    /// `String.prototype.normalize` (ECMA-262 §22.1.3.13). Accepts only the
    /// four Unicode normalization forms, case-sensitively; the receiver is
    /// coerced before the form, and the form before any normalization work.
    pub(crate) fn str_normalize(
        &mut self,
        this: Val<'gc>,
        form: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if self.is_nullish(this) {
            return Err(self.type_error("String.prototype.normalize called on null or undefined"));
        }
        let units = self.string_units(this)?;
        let form = if self.is_undefined(form) {
            NormalizeForm::Nfc
        } else {
            let form_units = self.string_units(form)?;
            match form_units.as_slice() {
                [0x004E, 0x0046, 0x0043] => NormalizeForm::Nfc,
                [0x004E, 0x0046, 0x0044] => NormalizeForm::Nfd,
                [0x004E, 0x0046, 0x004B, 0x0043] => NormalizeForm::Nfkc,
                [0x004E, 0x0046, 0x004B, 0x0044] => NormalizeForm::Nfkd,
                _ => return Err(self.range_error("invalid normalization form")),
            }
        };
        let normalized = form.normalize_units(&units);
        self.new_string_units(&normalized)
    }

    /// `RegExp.escape` (`EncodeForRegExpEscape`, proposal-regexp-escaping).
    /// The receiver must be a string; a code point is emitted literally unless
    /// it is a syntax character, a punctuator, whitespace, a line terminator,
    /// or an unpaired surrogate — those become a `\xNN`/`\uNNNN` escape so the
    /// result is a valid pattern under every flag combination.
    pub(crate) fn regexp_escape(&mut self, input: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        if !self.is_primitive_string(input)? {
            return Err(self.type_error("RegExp.escape requires a string"));
        }
        let units = self.string_units(input)?;
        use std::fmt::Write as _;
        let mut out = String::new();
        let mut index = 0usize;
        let mut position = 0usize;
        while let Some(&unit) = units.get(index) {
            // A well-formed pair is one code point; an unpaired surrogate stays
            // a single code unit, which no `String` can hold and which every
            // Unicode-mode pattern needs escaped.
            let low = units
                .get(index + 1)
                .copied()
                .filter(|low| (0xD800..=0xDBFF).contains(&unit) && (0xDC00..=0xDFFF).contains(low));
            let (code, width) = match low {
                Some(low) => (
                    0x1_0000 + ((u32::from(unit) - 0xD800) << 10) + (u32::from(low) - 0xDC00),
                    2,
                ),
                None => (u32::from(unit), 1),
            };
            if width == 1 && (0xD800..=0xDFFF).contains(&unit) {
                // An unpaired surrogate has no `char` and cannot appear
                // literally in a pattern, so it always takes the escape form.
                let _ = write!(out, "\\u{code:04x}");
                index += 1;
                position += 1;
                continue;
            }
            // `code` is a Unicode scalar value here: pairs were combined and
            // unpaired surrogates were handled above.
            let Some(ch) = char::from_u32(code) else {
                index += width;
                position += 1;
                continue;
            };
            if "^$.*+?()[]{}|/\\".contains(ch) {
                out.push('\\');
                out.push(ch);
            } else if let Some(short) = match ch {
                '\t' => Some("\\t"),
                '\n' => Some("\\n"),
                '\u{b}' => Some("\\v"),
                '\u{c}' => Some("\\f"),
                '\r' => Some("\\r"),
                _ => None,
            } {
                out.push_str(short);
            } else if is_ecma_whitespace(code) {
                if code <= 0xFF {
                    let _ = write!(out, "\\x{code:02x}");
                } else {
                    let _ = write!(out, "\\u{code:04x}");
                }
            } else if (code < 0x80 && !(ch.is_ascii_alphanumeric() || ch == '_'))
                || (position == 0 && ch.is_ascii_alphanumeric())
            {
                // Punctuators and an initial ASCII letter or digit are the two
                // remaining cases that must not appear literally.
                let _ = write!(out, "\\x{code:02x}");
            } else {
                out.push(ch);
            }
            index += width;
            position += 1;
        }
        self.new_string(&out)
    }

    pub(crate) fn iter_mapper_entry(
        &mut self,
        this: Val<'gc>,
        callback: Val<'gc>,
        kind: u32,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if this.cell.is_none() {
            return Err(self.type_error("Iterator helper method on incompatible receiver"));
        }
        if !self.is_callable(callback)? {
            let _ = self.iter_close(this);
            return Err(self.type_error("Iterator helper callback is not a function"));
        }
        // GetIteratorDirect is part of the method itself: after the callback
        // validates, the underlying `next` is read eagerly and a throwing
        // getter propagates out of the constructor call (§27.1.4).
        let next_method = self.get_str(this, "next")?;
        self.make_iter_helper(kind, this, next_method, callback, 0.0)
    }

    /// `take`/`drop` entries: the limit is a non-negative integer coerced
    /// through ToIntegerOrInfinity with range validation (§27.1.4.4/5).
    pub(crate) fn iter_limit_entry(
        &mut self,
        this: Val<'gc>,
        limit: Val<'gc>,
        kind: u32,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if this.cell.is_none() {
            return Err(self.type_error("Iterator helper method on incompatible receiver"));
        }
        // Spec: §27.1.4.4/5 — the limit coerces and validates BEFORE the
        // iterator's `next` is read; validation failure closes the iterator
        // via its `return` method without ever touching `next`.
        let n = match self.to_number(limit) {
            Ok(n) => n,
            Err(err) => {
                let _ = self.iter_close(this);
                return Err(err);
            }
        };
        let truncated = n.trunc();
        if n.is_nan()
            || truncated < 0.0
            || (truncated.is_finite() && truncated > 9007199254740991.0)
        {
            let _ = self.iter_close(this);
            return Err(self.range_error("Iterator helper limit must be a non-negative integer"));
        }
        let n = truncated;
        // GetIteratorDirect after the limit validates: the `next` read is
        // part of the method and its getter effects follow the coercions in
        // the effect order the tests pin down (§27.1.4.4/5).
        let next_method = self.get_str(this, "next")?;
        self.make_iter_helper(kind, this, next_method, Val::undef(), n)
    }

    fn iter_helper_state(
        &mut self,
        cell: Gc<'gc, JsCell>,
    ) -> Result<(Val<'gc>, Val<'gc>, Val<'gc>, f64, u32, Val<'gc>), Fail<'gc>> {
        let state_cell = self
            .scope
            .read_field(cell, |c| &c.target)
            .map_err(fail_gc)?
            .ok_or_else(|| host("iterator helper missing its state"))?;
        let (length, kind) = {
            let c = self.scope.get(cell).map_err(fail_gc)?;
            (c.length, c.primitive_id)
        };
        let state_val = Val::from_cell(state_cell);
        let iterator = self.read_index(state_val, 0)?;
        let next = self.read_index(state_val, 1)?;
        let callback = self.read_index(state_val, 2)?;
        Ok((iterator, next, callback, length, kind, state_val))
    }

    fn iter_helper_write_len(
        &mut self,
        cell: Gc<'gc, JsCell>,
        value: f64,
    ) -> Result<(), Fail<'gc>> {
        self.scope
            .mutate_cell_payload(cell, |object| object.length = value)
            .map_err(fail_gc)?;
        Ok(())
    }

    /// `%IteratorHelperPrototype%.next` — unified stepping per helper kind.
    /// Mark a helper as exhausted — subsequent return() calls are no-ops
    /// rather than forwarding to the underlying iterator (§27.1.3.3 note:
    /// once the helper generator has completed, return forwarding stops).
    /// The completion bit lives on the helper cell itself: state-array
    /// slots are observable through no user-visible path, but the cell
    /// representation is exact and infallible.
    fn iter_mark_exhausted_cell(&mut self, cell: Gc<'gc, JsCell>) {
        let _ = self
            .scope
            .mutate_cell_payload(cell, |object| object.iter_done = true);
    }

    /// Reads the helper completion bit from its cell.
    fn iter_helper_completed(&mut self, cell: Gc<'gc, JsCell>) -> Result<bool, Fail<'gc>> {
        Ok(self.scope.get(cell).map_err(fail_gc)?.iter_done)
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

    /// GetIteratorFlattenable (§27.1.1.2): objects with a callable `next`
    /// pass through directly; everything else goes through @@iterator.
    pub(crate) fn acquire_flattenable(
        &mut self,
        val: Val<'gc>,
    ) -> Result<(Val<'gc>, Val<'gc>), Fail<'gc>> {
        if !self.is_object(val)? {
            return Err(self.type_error("flatMap result is not iterable"));
        }
        // GetIteratorFlattenable reads @@iterator before anything else: when
        // the method exists it decides the iterator, and only a missing
        // method treats the input object itself as the iterator record. The
        // `next` read comes last, exactly as GetIteratorDirect performs it.
        let method = self.get(val, PKey::Sym(SYM_ITERATOR), val)?;
        let iter = if self.is_callable(method)? {
            let produced = self.call_value(method, val, &[], CallMode::Call)?;
            if !self.is_object(produced)? {
                return Err(self.type_error("flatMap inner iterator is not an object"));
            }
            produced
        } else {
            if !self.is_nullish(method) {
                return Err(self.type_error("flatMap result is not iterable"));
            }
            val
        };
        // The `next` read happens here exactly as GetIteratorDirect orders it,
        // but its callability is not part of flattenable validation — a plain
        // object without iteration methods still acquires, and the failure
        // surfaces when the missing next is first called (iterator-zip
        // proposal, zip input resolution).
        let next = self.get_str(iter, "next")?;
        Ok((iter, next))
    }

    /// Spec: §27.1.3.3 %IteratorHelperPrototype%.return — unless the helper
    /// has already observed underlying exhaustion, forward the return to the
    /// underlying iterator's own return method when one exists.
    pub(crate) fn iter_helper_return(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Iterator helper return on incompatible receiver"));
        };
        // GeneratorResumeAbrupt validates the same not-executing state as an
        // ordinary resume: a reentrant next or return while the close itself
        // is running is a TypeError (GeneratorValidate step 6) — the flag is
        // the same state-array slot the next wrapper uses.
        let state_probe = self.iter_helper_state(cell)?;
        let executing = self.read_index(state_probe.5, 5)?;
        if !self.is_undefined(executing) {
            return Err(self.type_error("Iterator helper is already running"));
        }
        if self.iter_helper_completed(cell)? {
            return self.iter_result(Val::undef(), true);
        }
        // Only a helper that already started resumes as a generator body —
        // suspended-start completion is terminal without execution, so the
        // executing flag (and its reentrancy validation) applies exactly
        // when the generator has a suspended body to resume.
        let started = self.read_index(state_probe.5, 6)?;
        if self.is_undefined(started) {
            return self.iter_helper_return_inner(cell);
        }
        self.write_index(state_probe.5, 5, Val::number(1.0))?;
        let outcome = self.iter_helper_return_inner(cell);
        let _ = self.write_index(state_probe.5, 5, Val::undef());
        outcome
    }
    fn iter_helper_return_inner(&mut self, cell: Gc<'gc, JsCell>) -> Result<Val<'gc>, Fail<'gc>> {
        let (iterator, _, _, _, kind, state) = self.iter_helper_state(cell)?;
        self.iter_mark_exhausted_cell(cell);
        if kind == 5 {
            // flatMap close ordering: the generator body is suspended inside
            // its inner-iteration loop, so the active mapper-result iterator
            // closes BEFORE the underlying one — exactly the nested
            // IteratorClose layering of the spec body (§27.1.4.3). An inner
            // close error does not skip the outer close.
            let inner = self.read_index(state, 3)?;
            if !self.is_undefined(inner) {
                self.write_index(state, 3, Val::undef())?;
                let inner_close = self.iter_close(inner);
                let outer_close = self.iter_close(iterator);
                inner_close?;
                outer_close?;
                return self.iter_result(Val::undef(), true);
            }
        }
        if kind == 8 {
            // concat forwards only to the iterator it has actively acquired —
            // before the first step there is no inner iterator at all, so
            // the close completes trivially without touching any input
            // (iterator-concat proposal: inputs open lazily as stepping
            // reaches them).
            let active = self.read_index(state, 0)?;
            if self.is_undefined(active) {
                return self.iter_result(Val::undef(), true);
            }
            self.write_index(state, 0, Val::undef())?;
            self.iter_close(active)?;
            return self.iter_result(Val::undef(), true);
        }
        if kind == 9 {
            // zip: return forwards as a reverse-order close of every
            // unexhausted input; closing continues past individual errors
            // and the first error propagates (iterator-zip proposal).
            let pairs = self.read_index(state, 3)?;
            let count = self.length_of(pairs)? as u32;
            let mask = self.read_index(state, 9)?;
            let mask_bits = self.as_number(mask).unwrap_or(0.0) as u64;
            self.zip_close_reverse(pairs, count, mask_bits)?;
            return self.iter_result(Val::undef(), true);
        }
        let ret = self.get_str(iterator, "return")?;
        if self.is_nullish(ret) {
            return self.iter_result(Val::undef(), true);
        }
        if !self.is_callable(ret)? {
            // A present-but-non-callable return is a TypeError — distinct
            // from an absent one, which simply skips forwarding.
            return Err(self.type_error("Iterator return is not a function"));
        }
        let inner = self.call_value(ret, iterator, &[], CallMode::Call)?;
        if !self.is_object(inner)? {
            return Err(self.type_error("Iterator return result is not an object"));
        }
        if kind == 8 {
            // concat's close still forwards to the active inner iterator,
            // but the helper result itself is always a fresh iterator result
            // — the inner object never escapes (iterator-concat proposal).
            return self.iter_result(Val::undef(), true);
        }
        // The helper forwards the inner result object itself — a fresh
        // object is never created around it.
        Ok(inner)
    }

    pub(crate) fn iter_helper_next(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Iterator helper next on incompatible receiver"));
        };
        // Spec: §27.1.3.2 — the helper next is a generator body reached through
        // GeneratorResume; a reentrant next while one is executing throws a
        // TypeError (GeneratorValidate step 6). Slot 5 of the state array is
        // the executing flag, reset on every exit path.
        let state_probe = self.iter_helper_state(cell)?;
        // GeneratorValidate checks the executing state before anything else —
        // even a helper already completed by its own in-progress close throws
        // on a reentrant step, because the generator is still executing.
        let executing = self.read_index(state_probe.5, 5)?;
        if !self.is_undefined(executing) {
            return Err(self.type_error("Iterator helper is already running"));
        }
        // A completed helper — exhausted normally or completed abruptly —
        // yields done without stepping the underlying iterator again, and
        // its return is no longer forwarded (§27.1.3.2: the closure is a
        // generator body, so completion is terminal).
        if self.iter_helper_completed(cell)? {
            return self.iter_result(Val::undef(), true);
        }
        self.write_index(state_probe.5, 5, Val::number(1.0))?;
        // Slot 6 records that the generator body has started at least once —
        // a helper closed from suspended-start never executes, so its close
        // performs no reentrancy validation at all.
        self.write_index(state_probe.5, 6, Val::number(1.0))?;
        let result = self.iter_helper_next_inner(cell);
        let _ = self.write_index(state_probe.5, 5, Val::undef());
        if result.is_err() {
            // An abrupt completion of the helper body completes the
            // generator: later steps complete trivially and later returns
            // are not forwarded.
            self.iter_mark_exhausted_cell(cell);
        }
        result
    }

    fn iter_helper_next_inner(&mut self, cell: Gc<'gc, JsCell>) -> Result<Val<'gc>, Fail<'gc>> {
        let (iterator, next, callback, state_len, kind, state) = self.iter_helper_state(cell)?;
        // Lazy `next` resolution: helper constructors never read the
        // underlying `next` — the first step does, caching it into the
        // state exactly as GetIteratorDirect captures it once (§27.1.4).
        // zip (kind 9) tracks per-input pairs instead of a single next.
        // Only the single-iterator helpers (map/filter/take/drop/flatMap/
        // chunks/windows — kinds 1 through 7) resolve lazily; concat (8) and
        // zip (9) manage their own iterator state.
        let next = if !(1..=7).contains(&kind) || !self.is_undefined(next) {
            next
        } else {
            let read = self.get_str(iterator, "next")?;
            if !self.is_callable(read)? {
                return Err(self.type_error("Iterator next is not a function"));
            }
            self.write_index(state, 1, read)?;
            read
        };
        match kind {
            9 => {
                // zip (iterator-zip proposal): pull one element from every
                // input per step, in input order, reading done then value per
                // input before advancing. shortest stops stepping at the
                // first exhaustion and closes the unexhausted inputs in
                // reverse order; longest substitutes positionally-drained
                // padding; strict requires simultaneous completion. Slot
                // 3 = pairs, 4 = mode, 9 = exhaustion bitmask, 10 = drained
                // padding values, 11 = keyed-mode keys.
                let pairs = self.read_index(state, 3)?;
                let mode_val = self.read_index(state, 4)?;
                let mode = self.string_of(mode_val)?;
                let count = self.length_of(pairs)? as u32;
                if count == 0 {
                    self.iter_mark_exhausted_cell(cell);
                    return self.iter_result(Val::undef(), true);
                }
                let mask = self.read_index(state, 9)?;
                let mut mask_bits = self.as_number(mask).unwrap_or(0.0) as u64;
                let mut values: Vec<Val<'gc>> = Vec::new();
                let mut dones = Vec::new();
                let mut stepped = 0u32;
                for index in 0..count {
                    if mask_bits & (1u64 << index) != 0 {
                        dones.push(true);
                        values.push(Val::undef());
                        continue;
                    }
                    let pair = self.get_index(pairs, index)?;
                    let iter = self.get_index(pair, 0)?;
                    let next = self.get_index(pair, 1)?;
                    stepped += 1;
                    let result = match self.call_value(next, iter, &[], CallMode::Call) {
                        Ok(result) => result,
                        Err(fail) => {
                            // Abrupt mid-round: the failing iterator leaves
                            // openIters FIRST — only the remaining unexhausted
                            // inputs close, in reverse, before the original
                            // error rethrows (IteratorZip step 3.a).
                            mask_bits |= 1u64 << index;
                            let _ = self.zip_close_reverse(pairs, count, mask_bits);
                            self.iter_mark_exhausted_cell(cell);
                            return Err(fail);
                        }
                    };
                    let (done, value) = match self.iterator_result_pair(result) {
                        Ok(pair) => pair,
                        Err(fail) => {
                            mask_bits |= 1u64 << index;
                            let _ = self.zip_close_reverse(pairs, count, mask_bits);
                            self.iter_mark_exhausted_cell(cell);
                            return Err(fail);
                        }
                    };
                    if done {
                        mask_bits |= 1u64 << index;
                        self.write_index(state, 9, Val::number(mask_bits as f64))?;
                    }
                    dones.push(done);
                    values.push(value);
                    if mode == "shortest" && done {
                        break;
                    }
                    if mode == "strict" && dones.len() > 1 && dones[0] != done {
                        // strict: the round ends at the first input whose
                        // completion disagrees with an earlier input — the
                        // length mismatch is a TypeError after closing.
                        break;
                    }
                }
                let _ = stepped;
                let any_done = dones.iter().any(|done| *done);
                let all_done = dones.iter().all(|done| *done) && dones.len() as u32 == count;
                if mode == "strict" {
                    if all_done {
                        self.iter_mark_exhausted_cell(cell);
                        return self.iter_result(Val::undef(), true);
                    }
                    if any_done {
                        let _ = self.zip_close_reverse(pairs, count, mask_bits);
                        self.iter_mark_exhausted_cell(cell);
                        return Err(
                            self.type_error("Iterator.zip strict mode requires equal lengths")
                        );
                    }
                } else if mode == "longest" {
                    if all_done {
                        self.iter_mark_exhausted_cell(cell);
                        return self.iter_result(Val::undef(), true);
                    }
                    if any_done {
                        // Positional substitution: padding values were drained
                        // into slot 10 at zip() time — position j takes the
                        // j-th drained value, undefined when padding ran short.
                        let pad_vals = self.read_index(state, 10)?;
                        if !self.is_undefined(pad_vals) {
                            let plen = self.length_of(pad_vals)? as u32;
                            for index in 0..count {
                                if !dones[index as usize] {
                                    continue;
                                }
                                if index < plen {
                                    let pv = self.get_index(pad_vals, index)?;
                                    values[index as usize] = pv;
                                }
                            }
                        }
                    }
                } else if any_done {
                    // shortest: the round ended at the first exhaustion —
                    // close every input not already exhausted, in reverse
                    // order, then complete.
                    let close_err = self.zip_close_reverse(pairs, count, mask_bits);
                    self.iter_mark_exhausted_cell(cell);
                    close_err?;
                    return self.iter_result(Val::undef(), true);
                }
                let keys_arr = self.read_index(state, 11)?;
                if self.is_undefined(keys_arr) {
                    let arr = self.new_array()?;
                    for value in values {
                        self.array_push_val(arr, value)?;
                    }
                    return self.iter_result(arr, false);
                }
                // zipKeyed result objects are null-prototype keyed records —
                // the properties appear in input key order (iterator-zip
                // proposal, CreateKeyedZipResultObject).
                let out_cell = self
                    .scope
                    .alloc_with(|_token| JsCell::blank(crate::cell::KIND_ORDINARY))
                    .map_err(fail_gc)?;
                let out = Val::from_cell(out_cell);
                for (index, value) in values.into_iter().enumerate() {
                    let key_val = self.get_index(keys_arr, index as u32)?;
                    let key = self.val_key(key_val)?;
                    self.create_data_property_or_throw(out, &key, value)?;
                }
                self.iter_result(out, false)
            }
            8 => {
                // concat: pull from the current iterator; on exhaustion
                // advance to the next item, acquiring its iterator lazily.
                let items = self.read_index(state, 3)?;
                let mut idx = state_len as u32;
                loop {
                    let mut cur_iter = self.read_index(state, 0)?;
                    let mut cur_next = self.read_index(state, 1)?;
                    if self.is_undefined(cur_next) {
                        let count = self.length_of(items)? as u32;
                        if idx >= count {
                            self.iter_mark_exhausted_cell(cell);
                            return self.iter_result(Val::undef(), true);
                        }
                        let pair = self.get_index(items, idx)?;
                        let item = self.get_index(pair, 0)?;
                        let method = self.get_index(pair, 1)?;
                        let iter = if self.is_callable(method)? {
                            let produced = self.call_value(method, item, &[], CallMode::Call)?;
                            if !self.is_object(produced)? {
                                return Err(
                                    self.type_error("concat iterator result is not an object")
                                );
                            }
                            produced
                        } else {
                            item
                        };
                        let inext = self.get_str(iter, "next")?;
                        if !self.is_callable(inext)? {
                            return Err(
                                self.type_error("concat item iterator next is not a function")
                            );
                        }
                        self.write_index(state, 0, iter)?;
                        self.write_index(state, 1, inext)?;
                        cur_iter = iter;
                        cur_next = inext;
                    }
                    let result = self.call_value(cur_next, cur_iter, &[], CallMode::Call)?;
                    let (done, value) = self.iterator_result_pair(result)?;
                    if done {
                        self.write_index(state, 0, Val::undef())?;
                        self.write_index(state, 1, Val::undef())?;
                        idx += 1;
                        self.iter_helper_write_len(cell, f64::from(idx))?;
                        continue;
                    }
                    return self.iter_result(value, false);
                }
            }
            6 => {
                // chunks: pull up to `size` elements per step into a fresh
                // array; the final partial chunk is yielded, empty never.
                let size = if state_len > 0.0 { state_len as u32 } else { 1 };
                let arr = self.new_array()?;
                for _ in 0..size {
                    let result = self.call_value(next, iterator, &[], CallMode::Call)?;
                    let (done, value) = self.iterator_result_pair(result)?;
                    if done {
                        self.iter_mark_exhausted_cell(cell);
                        if self.length_of(arr)? > 0.0 {
                            return self.iter_result(arr, false);
                        }
                        return self.iter_result(Val::undef(), true);
                    }
                    self.array_push_val(arr, value)?;
                }
                self.iter_result(arr, false)
            }
            7 => {
                // windows: sliding window of `size`, advancing one element
                // per step. Slot 3 is the persistent buffer, slot 4 the
                // allow-partial flag, slot 8 the completion flag.
                let size = if state_len > 0.0 { state_len as u32 } else { 1 };
                let buffer = self.read_index(state, 3)?;
                let completed = self.read_index(state, 8)?;
                if !self.is_undefined(completed) {
                    return self.iter_result(Val::undef(), true);
                }
                let partial_flag = self.read_index(state, 4)?;
                let partial = !self.is_undefined(partial_flag);
                loop {
                    let len = self.length_of(buffer)? as u32;
                    if len >= size {
                        // Full window: yield a copy, then slide one element
                        // off the front by rebuilding the buffer without its
                        // head — array length does not shrink on writes.
                        let out = self.new_array()?;
                        for index in 0..size {
                            let value = self.get_index(buffer, index)?;
                            self.array_push_val(out, value)?;
                        }
                        let shifted = self.new_array()?;
                        for index in 1..len {
                            let value = self.get_index(buffer, index)?;
                            self.array_push_val(shifted, value)?;
                        }
                        self.write_index(state, 3, shifted)?;
                        return self.iter_result(out, false);
                    }
                    let result = self.call_value(next, iterator, &[], CallMode::Call)?;
                    let (done, value) = self.iterator_result_pair(result)?;
                    if done {
                        let len = self.length_of(buffer)? as u32;
                        if partial && len > 0 && len < size {
                            // One final partial window of whatever remains,
                            // then completion on the following step.
                            let out = self.new_array()?;
                            for index in 0..len {
                                let item = self.get_index(buffer, index)?;
                                self.array_push_val(out, item)?;
                            }
                            self.write_index(state, 8, Val::number(1.0))?;
                            return self.iter_result(out, false);
                        }
                        self.iter_mark_exhausted_cell(cell);
                        return self.iter_result(Val::undef(), true);
                    }
                    self.array_push_val(buffer, value)?;
                }
            }
            1 => {
                // map (§27.1.4.1): pull, apply the mapper, count.
                let result = self.call_value(next, iterator, &[], CallMode::Call)?;
                let (done, value) = self.iterator_result_pair(result)?;
                if done {
                    self.iter_mark_exhausted_cell(cell);
                    return self.iter_result(Val::undef(), true);
                }
                let counter = self.num_val(state_len);
                let mapped = match self.call_value(
                    callback,
                    Val::undef(),
                    &[value, counter],
                    CallMode::Call,
                ) {
                    Ok(mapped) => mapped,
                    Err(fail) => {
                        let _ = self.iter_close(iterator);
                        return Err(fail);
                    }
                };
                self.iter_helper_write_len(cell, state_len + 1.0)?;
                self.iter_result(mapped, false)
            }
            2 => {
                // filter (§27.1.4.2): pull until the predicate accepts.
                let mut counter = state_len;
                loop {
                    let result = self.call_value(next, iterator, &[], CallMode::Call)?;
                    let (done, value) = self.iterator_result_pair(result)?;
                    if done {
                        self.iter_mark_exhausted_cell(cell);
                        return self.iter_result(Val::undef(), true);
                    }
                    let cval = self.num_val(counter);
                    let keep = match self.call_value(
                        callback,
                        Val::undef(),
                        &[value, cval],
                        CallMode::Call,
                    ) {
                        Ok(v) => self.to_boolean(v)?,
                        Err(fail) => {
                            let _ = self.iter_close(iterator);
                            return Err(fail);
                        }
                    };
                    counter += 1.0;
                    if keep {
                        self.iter_helper_write_len(cell, counter)?;
                        return self.iter_result(value, false);
                    }
                }
            }
            3 => {
                // take (§27.1.4.4): remaining reaches zero → close + done.
                if state_len <= 0.0 {
                    // Exhaustion is marked BEFORE the close: when the inner
                    // return method throws, the error propagates but the
                    // helper stays closed — subsequent next calls complete
                    // normally instead of re-closing (§27.1.4.4).
                    self.iter_mark_exhausted_cell(cell);
                    self.iter_close(iterator)?;
                    return self.iter_result(Val::undef(), true);
                }
                self.iter_helper_write_len(cell, state_len - 1.0)?;
                let result = self.call_value(next, iterator, &[], CallMode::Call)?;
                let (done, value) = self.iterator_result_pair(result)?;
                if done {
                    self.iter_mark_exhausted_cell(cell);
                    return self.iter_result(Val::undef(), true);
                }
                self.iter_result(value, false)
            }
            5 => {
                // flatMap (§27.1.4.3): the mapper result is itself flattened
                // one level — inner iterators persist across next calls in
                // state slots 3 (iterator) and 4 (next method).
                let mut counter = state_len;
                loop {
                    let inner = self.read_index(state, 3)?;
                    if !self.is_undefined(inner) {
                        let inner_next = self.read_index(state, 4)?;
                        let result = match self.call_value(inner_next, inner, &[], CallMode::Call) {
                            Ok(r) => r,
                            Err(fail) => {
                                let _ = self.iter_close(iterator);
                                return Err(fail);
                            }
                        };
                        let (done, value) = self.iterator_result_pair(result)?;
                        if !done {
                            return self.iter_result(value, false);
                        }
                        self.write_index(state, 3, Val::undef())?;
                    }
                    let result = self.call_value(next, iterator, &[], CallMode::Call)?;
                    let (done, value) = self.iterator_result_pair(result)?;
                    if done {
                        self.iter_mark_exhausted_cell(cell);
                        return self.iter_result(Val::undef(), true);
                    }
                    let cval = self.num_val(counter);
                    let mapped = match self.call_value(
                        callback,
                        Val::undef(),
                        &[value, cval],
                        CallMode::Call,
                    ) {
                        Ok(m) => m,
                        Err(fail) => {
                            let _ = self.iter_close(iterator);
                            return Err(fail);
                        }
                    };
                    counter += 1.0;
                    self.iter_helper_write_len(cell, counter)?;
                    // GetIteratorFlattenable: iterators pass through; other
                    // objects are acquired through @@iterator; anything else
                    // is a TypeError that closes the outer iterator.
                    let flattened = self.acquire_flattenable(mapped);
                    let (inner_iter, inner_next) = match flattened {
                        Ok(pair) => pair,
                        Err(fail) => {
                            let _ = self.iter_close(iterator);
                            return Err(fail);
                        }
                    };
                    self.write_index(state, 3, inner_iter)?;
                    self.write_index(state, 4, inner_next)?;
                }
            }
            4 => {
                // drop (§27.1.4.5): discard remaining, then forward.
                let mut remaining = state_len;
                while remaining > 0.0 {
                    let result = self.call_value(next, iterator, &[], CallMode::Call)?;
                    let (done, _) = self.iterator_result_pair(result)?;
                    if done {
                        self.iter_helper_write_len(cell, 0.0)?;
                        self.iter_mark_exhausted_cell(cell);
                        return self.iter_result(Val::undef(), true);
                    }
                    remaining -= 1.0;
                }
                self.iter_helper_write_len(cell, 0.0)?;
                let result = self.call_value(next, iterator, &[], CallMode::Call)?;
                let (done, value) = self.iterator_result_pair(result)?;
                if done {
                    self.iter_mark_exhausted_cell(cell);
                    return self.iter_result(Val::undef(), true);
                }
                self.iter_result(value, false)
            }
            _ => Err(self.type_error("unsupported iterator helper kind")),
        }
    }

    /// `%IteratorHelperPrototype%.return` — closes the underlying iterator
    /// and reports completion (§27.1.3.2).
    /// Iterator-consumer shared loop for `forEach`/`some`/`every`/`find` —
    /// pulls values, applies the callback with a counter, closes nothing on
    /// exhaustion (the iterator finished on its own).
    pub(crate) fn iter_consume(
        &mut self,
        this: Val<'gc>,
        callback: Val<'gc>,
        mode: u32,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if this.cell.is_none() {
            return Err(self.type_error("Iterator consumer on incompatible receiver"));
        }
        // The callback validates before `next` is ever read; validation
        // failure closes the underlying iterator (§27.1.4.x effect order).
        if !self.is_callable(callback)? {
            let _ = self.iter_close(this);
            return Err(self.type_error("Iterator consumer callback is not a function"));
        }
        let next = self.get_str(this, "next")?;
        if !self.is_callable(next)? {
            return Err(self.type_error("Iterator next is not a function"));
        }
        let mut counter = 0.0f64;
        loop {
            let result = self.call_value(next, this, &[], CallMode::Call)?;
            let (done, value) = self.iterator_result_pair(result)?;
            if done {
                return Ok(match mode {
                    1 => Val::undef(),     // forEach
                    2 => Val::bool(false), // some
                    3 => Val::bool(true),  // every
                    _ => Val::undef(),     // find
                });
            }
            let cval = self.num_val(counter);
            // Spec: §27.1.4.x — an abrupt callback completion closes the
            // iterator before propagating, and early exits close through
            // IteratorClose(NormalCompletion).
            let r = match self.call_value(callback, Val::undef(), &[value, cval], CallMode::Call) {
                Ok(r) => r,
                Err(fail) => {
                    let _ = self.iter_close(this);
                    return Err(fail);
                }
            };
            counter += 1.0;
            let early = match mode {
                2 if self.to_boolean(r)? => Some(Val::bool(true)),
                3 if !self.to_boolean(r)? => Some(Val::bool(false)),
                4 if self.to_boolean(r)? => Some(value),
                _ => None,
            };
            if let Some(out) = early {
                self.iter_close(this)?;
                return Ok(out);
            }
        }
    }

    /// `Iterator.prototype.includes` (ES2025 §27.1.4.x): SameValueZero scan
    /// with IteratorClose on hit.
    pub(crate) fn iter_includes(
        &mut self,
        this: Val<'gc>,
        search: Val<'gc>,
        skipped: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if this.cell.is_none() {
            return Err(self.type_error("Iterator includes on incompatible receiver"));
        }
        // The skipped count validates before iteration begins: a number
        // primitive with no coercion — TypeError for non-numbers and
        // non-integral values, RangeError for negative or infinite ones.
        // Validation failure closes the underlying iterator.
        let mut skip = 0u64;
        let mut skip_infinite = false;
        if !self.is_undefined(skipped) {
            let Some(n) = self.as_number(skipped) else {
                let _ = self.iter_close(this);
                return Err(self.type_error("includes skipped count must be a number"));
            };
            if n.floor() != n && !n.is_nan() && !n.is_infinite() {
                let _ = self.iter_close(this);
                return Err(self.type_error("includes skipped count must be integral"));
            }
            if n.is_nan() {
                let _ = self.iter_close(this);
                return Err(self.type_error("includes skipped count must be a number"));
            }
            if n < 0.0 || n == f64::NEG_INFINITY {
                let _ = self.iter_close(this);
                return Err(self.range_error("includes skipped count must be non-negative"));
            }
            if n == f64::INFINITY {
                skip_infinite = true;
            } else if n > 9007199254740991.0 {
                // Integral skips beyond the safe-integer range are a
                // RangeError — positive infinity itself remains valid as a
                // skip-everything count (iterator-includes proposal).
                let _ = self.iter_close(this);
                return Err(self.range_error("includes skipped count is too large"));
            } else {
                skip = n as u64;
            }
        }
        let next = self.get_str(this, "next")?;
        if !self.is_callable(next)? {
            return Err(self.type_error("Iterator next is not a function"));
        }
        if skip_infinite {
            // An infinite skip consumes the iterator to exhaustion; running
            // off the end is ordinary completion — no close — and the scan
            // trivially finds nothing.
            loop {
                let result = self.call_value(next, this, &[], CallMode::Call)?;
                let (done, _) = self.iterator_result_pair(result)?;
                if done {
                    return Ok(Val::bool(false));
                }
            }
        }
        // Skip phase: elements pulled while counting down are not scanned —
        // and per spec the skip does not close on completion of the skip.
        while skip > 0 {
            let result = self.call_value(next, this, &[], CallMode::Call)?;
            let (done, _) = self.iterator_result_pair(result)?;
            if done {
                return Ok(Val::bool(false));
            }
            skip -= 1;
        }
        loop {
            let result = self.call_value(next, this, &[], CallMode::Call)?;
            let (done, value) = self.iterator_result_pair(result)?;
            if done {
                return Ok(Val::bool(false));
            }
            if self.same_value_zero(value, search)? {
                self.iter_close(this)?;
                return Ok(Val::bool(true));
            }
        }
    }

    /// `Iterator.prototype.join` — string-join of elements with Array-join
    /// nullish semantics (empty string) and ToString conversion per element.
    pub(crate) fn iter_join(
        &mut self,
        this: Val<'gc>,
        separator: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if this.cell.is_none() {
            return Err(self.type_error("Iterator join on incompatible receiver"));
        }
        // The separator coerces before `next` is read; coercion failure
        // closes the underlying iterator (§27.1.4.x effect order).
        let sep = if self.is_undefined(separator) {
            ",".to_owned()
        } else {
            match self.to_string(separator) {
                Ok(text) => text,
                Err(fail) => {
                    let _ = self.iter_close(this);
                    return Err(fail);
                }
            }
        };
        let next = self.get_str(this, "next")?;
        if !self.is_callable(next)? {
            return Err(self.type_error("Iterator next is not a function"));
        }
        let mut out = String::new();
        let mut first = true;
        loop {
            let result = self.call_value(next, this, &[], CallMode::Call)?;
            let (done, value) = self.iterator_result_pair(result)?;
            if done {
                return self.new_string(&out);
            }
            let piece = if self.is_nullish(value) {
                String::new()
            } else {
                match self.to_string(value) {
                    Ok(text) => text,
                    Err(fail) => {
                        let _ = self.iter_close(this);
                        return Err(fail);
                    }
                }
            };
            if !first {
                out.push_str(&sep);
            }
            out.push_str(&piece);
            first = false;
        }
    }

    /// `chunks`/`windows` entries (iterator-chunking proposal): the size must
    /// be a number primitive — no coercion — integral and positive, else
    /// RangeError; non-numbers are TypeError. Validation failure closes the
    /// underlying iterator. `windows` takes an undersized mode string.
    pub(crate) fn iter_chunk_entry(
        &mut self,
        this: Val<'gc>,
        size: Val<'gc>,
        kind: u32,
        undersized: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if this.cell.is_none() {
            return Err(self.type_error("Iterator helper method on incompatible receiver"));
        }
        // The chunking proposal validates the size as a number primitive
        // with no coercion — objects throw TypeError without valueOf running.
        // Validation precedes reading the iterator's `next` (effect order).
        let Some(n) = self.as_number(size) else {
            let _ = self.iter_close(this);
            return Err(self.type_error("chunk size must be a number"));
        };
        // Non-integral numbers — NaN, infinities, fractions — are TypeError,
        // and only integral values outside the inclusive 1..2^32-1 interval
        // are RangeError; both validations close the iterator before the
        // error propagates (chunking proposal steps 5-6).
        if n.is_nan() || n.is_infinite() || n.floor() != n {
            let _ = self.iter_close(this);
            return Err(self.type_error("chunk size must be an integral number"));
        }
        if n < 1.0 || n >= 4294967296.0 {
            let _ = self.iter_close(this);
            return Err(self.range_error("chunk size must be a positive integer"));
        }
        // Windows validates the undersized mode before the iterator's `next`
        // is touched, and the validation failure is a TypeError closing the
        // iterator (chunking proposal steps 7-8). The `next` read itself is
        // eager — GetIteratorDirect captures it at call time — but its
        // callability only matters when the first step invokes it.
        let mode = if kind == 7 {
            let mode = if self.is_undefined(undersized) {
                "only-full".to_owned()
            } else {
                match self.to_string(undersized) {
                    Ok(text) => text,
                    Err(fail) => {
                        let _ = self.iter_close(this);
                        return Err(fail);
                    }
                }
            };
            if mode != "only-full" && mode != "allow-partial" {
                let _ = self.iter_close(this);
                return Err(self.type_error("undersized must be 'only-full' or 'allow-partial'"));
            }
            mode
        } else {
            String::new()
        };
        let next_method = self.get_str(this, "next")?;
        if kind == 7 {
            let helper = self.make_iter_helper(kind, this, next_method, Val::undef(), n)?;
            // State slots: 3 = buffer array, 4 = partial-mode flag.
            let Some(cell) = helper.cell else {
                return Err(self.type_error("helper is not an object"));
            };
            let (_, _, _, _, _, state) = self.iter_helper_state(cell)?;
            let buffer = self.new_array()?;
            self.write_index(state, 3, buffer)?;
            if mode == "allow-partial" {
                self.write_index(state, 4, Val::bool(true))?;
            }
            return Ok(helper);
        }
        self.make_iter_helper(kind, this, next_method, Val::undef(), n)
    }

    /// `Iterator.prototype.toArray` (§27.1.4.11).
    /// `%IteratorPrototype% [ @@dispose ] ( )` — the explicit-resource-
    /// management disposal point on the shared iterator root: forward to the
    /// iterator's own `return` method when one exists and finish undefined
    /// either way (ECMA-262 §27.1.3).
    /// `%IteratorPrototype%.constructor` accessor (ECMA-262 §27.1.3.1): the
    /// getter returns %Iterator% — resolved through the global binding so the
    /// same intrinsic the constructor install created is what user code sees.
    pub(crate) fn iter_ctor_get(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        let global = self.global_val();
        self.get_str(global, "Iterator")
    }
    /// The constructor setter applies SetterThatIgnoresPrototypeProperties
    /// with %IteratorPrototype% as home: non-object receivers and the home
    /// object itself throw, an own accessor or data property takes the
    /// ordinary [[Set]] path, and anything else creates an own data property
    /// shadowing the inherited accessor.
    pub(crate) fn iter_ctor_set(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.iter_home_set(this, value, PKey::Str("constructor".into()))
    }
    /// `%IteratorPrototype% [ @@toStringTag ]` getter — the constant tag
    /// string, independent of the receiver (ECMA-262 §27.1.3.14).
    pub(crate) fn iter_tag_get(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        self.new_string("Iterator")
    }
    /// The @@toStringTag setter shares the constructor setter's
    /// SetterThatIgnoresPrototypeProperties shape, keyed on the symbol.
    pub(crate) fn iter_tag_set(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.iter_home_set(this, value, PKey::Sym(crate::native::SYM_TO_STRING_TAG))
    }
    fn iter_home_set(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
        key: PKey,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !self.is_object(this)? {
            return Err(self.type_error("Iterator prototype setter requires an object receiver"));
        }
        let global = self.global_val();
        let ctor = self.get_str(global, "Iterator")?;
        let home = self.get_str(ctor, "prototype")?;
        let same_home = match (this.cell, home.cell) {
            (Some(a), Some(b)) => a == b,
            _ => false,
        };
        if same_home {
            return Err(self.type_error("Cannot assign to the Iterator prototype home accessor"));
        }
        if self.own_property(this, &key)?.is_some() {
            // An own property — data or accessor — takes the ordinary [[Set]]
            // path with the receiver as itself; the prototype chain is never
            // consulted, matching SetterThatIgnoresPrototypeProperties.
            self.set(this, key, value, this, true)?;
        } else {
            self.create_data_property_or_throw(this, &key, value)?;
        }
        Ok(Val::undef())
    }
    pub(crate) fn iter_dispose(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        if !self.is_object(this)? && !self.is_undefined(this) {
            return Err(self.type_error("Iterator dispose on incompatible receiver"));
        }
        let method = self.get_str(this, "return")?;
        if self.is_undefined(method) {
            return Ok(Val::undef());
        }
        if !self.is_callable(method)? {
            return Err(self.type_error("Iterator return is not callable"));
        }
        self.call_value(method, this, &[], CallMode::Call)?;
        Ok(Val::undef())
    }
    pub(crate) fn iter_to_array(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        if this.cell.is_none() {
            return Err(self.type_error("Iterator.prototype.toArray on incompatible receiver"));
        }
        let next = self.get_str(this, "next")?;
        if !self.is_callable(next)? {
            return Err(self.type_error("Iterator next is not a function"));
        }
        let arr = self.new_array()?;
        loop {
            let result = self.call_value(next, this, &[], CallMode::Call)?;
            let (done, value) = self.iterator_result_pair(result)?;
            if done {
                return Ok(arr);
            }
            self.array_push_val(arr, value)?;
        }
    }

    /// `Iterator.prototype.reduce` (§27.1.4.8).
    pub(crate) fn iter_reduce(
        &mut self,
        this: Val<'gc>,
        callback: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if this.cell.is_none() {
            return Err(self.type_error("Iterator.prototype.reduce on incompatible receiver"));
        }
        if !self.is_callable(callback)? {
            let _ = self.iter_close(this);
            return Err(self.type_error("Iterator reduce callback is not a function"));
        }
        let next = self.get_str(this, "next")?;
        if !self.is_callable(next)? {
            return Err(self.type_error("Iterator next is not a function"));
        }
        let mut counter = 0.0f64;
        let mut acc;
        if args.len() > 1 {
            acc = args[1];
        } else {
            let result = self.call_value(next, this, &[], CallMode::Call)?;
            let (done, value) = self.iterator_result_pair(result)?;
            if done {
                return Err(self.type_error("Reduce of empty iterator with no initial value"));
            }
            acc = value;
            counter = 1.0;
        }
        loop {
            let result = self.call_value(next, this, &[], CallMode::Call)?;
            let (done, value) = self.iterator_result_pair(result)?;
            if done {
                return Ok(acc);
            }
            let cval = self.num_val(counter);
            acc = match self.call_value(callback, Val::undef(), &[acc, value, cval], CallMode::Call)
            {
                Ok(v) => v,
                Err(fail) => {
                    let _ = self.iter_close(this);
                    return Err(fail);
                }
            };
            counter += 1.0;
        }
    }

    /// `Iterator.from` (§27.1.3.2): iterators pass through wrapped only when
    /// the object already yields a callable `next`; otherwise a fresh
    /// iterator is acquired through @@iterator.
    /// Resolves the genuine %IteratorPrototype% root — distinct from
    /// `self.iter_proto`, which is the array-iterator proto chaining to the
    /// root. The root is already a named GC root from bootstrap, so this is a
    /// lookup, not plumbing.
    fn iterator_root_proto(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self
            .scope
            .handle_from_named_root::<JsCell>("iterator.proto")
            .map_err(fail_gc)?;
        Ok(Val::from_cell(cell))
    }

    /// True when `value` is the realm's own Object constructor — the spec's
    /// "NewTarget is the active function" test for `new Object` dispatch.
    pub(crate) fn is_object_ctor(&mut self, value: Val<'gc>) -> Result<bool, Fail<'gc>> {
        let cell = self
            .scope
            .handle_from_named_root::<JsCell>("object.ctor")
            .map_err(fail_gc)?;
        Ok(value
            .cell
            .map(|target| target.compressed().raw() == cell.compressed().raw())
            .unwrap_or(false))
    }

    /// Lazily built per-kind iterator prototype (e.g. %MapIteratorPrototype%):
    /// an ordinary object chaining to the iterator root with only a
    /// @@toStringTag of its own, cached on the root so the identity is
    /// stable across every iterator of the kind.
    fn kinded_iter_proto(&mut self, cache_key: &str, tag: &str) -> Result<Val<'gc>, Fail<'gc>> {
        let root = self.iterator_root_proto()?;
        let existing = self.get_str(root, cache_key)?;
        if self.is_object(existing)? {
            return Ok(existing);
        }
        let proto = self.new_object()?;
        self.set_prototype(proto, root, true)?;
        // The kinded protos carry the same native `next` the unified array
        // iterator prototype does — dispatch is driven by the iterator cell,
        // not the prototype identity.
        let function_proto = self.function_proto;
        let next_fn = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_FUNCTION);
            cell.proto = token.field(function_proto);
            cell.native_id = crate::native::N_ITER_NEXT;
            "next".clone_into(&mut cell.name);
            cell
        })?;
        // The kinded next is a built-in function object in its own right —
        // own length and name properties exactly as the spec's function
        // construction would install them.
        let zero = self.num_val(0.0);
        let mut len_desc = PropertyDesc::data_value(zero);
        len_desc.writable = Some(false);
        len_desc.enumerable = Some(false);
        len_desc.configurable = Some(true);
        self.define_own_property(
            Val::from_cell(next_fn),
            &PKey::Str("length".into()),
            len_desc,
        )?;
        let name_val = self.new_string("next")?;
        let mut name_desc = PropertyDesc::data_value(name_val);
        name_desc.writable = Some(false);
        name_desc.enumerable = Some(false);
        name_desc.configurable = Some(true);
        self.define_own_property(
            Val::from_cell(next_fn),
            &PKey::Str("name".into()),
            name_desc,
        )?;
        // Built-in prototype methods are writable and configurable but never
        // enumerable — the ordinary-create-data path would mark it visible.
        let mut next_desc = PropertyDesc::data_value(Val::from_cell(next_fn));
        next_desc.writable = Some(true);
        next_desc.enumerable = Some(false);
        next_desc.configurable = Some(true);
        self.define_own_property(proto, &PKey::Str("next".into()), next_desc)?;
        let tag_val = self.new_string(tag)?;
        let mut desc = PropertyDesc::data_value(tag_val);
        desc.writable = Some(false);
        desc.enumerable = Some(false);
        desc.configurable = Some(true);
        self.define_own_property(proto, &PKey::Sym(crate::native::SYM_TO_STRING_TAG), desc)?;
        let mut cache = PropertyDesc::data_value(proto);
        cache.writable = Some(false);
        cache.enumerable = Some(false);
        cache.configurable = Some(false);
        self.define_own_property(root, &PKey::Str(cache_key.into()), cache)?;
        Ok(proto)
    }

    /// `%WrapForValidIteratorPrototype%` — created lazily and cached under a
    /// user-inaccessible key on %Iterator.prototype%, which keeps the object
    /// rooted without touching the realm-plumbing chain. The proto chains to
    /// %Iterator.prototype% and carries the forwarding `next`/`return`.
    fn wrap_iter_proto(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        const KEY: &str = "\u{200c}wrap-for-valid-iterator";
        let iter_proto = self.iterator_root_proto()?;
        let existing = self.get_str(iter_proto, KEY)?;
        if self.is_object(existing)? {
            return Ok(existing);
        }
        let proto = self.new_object()?;
        self.set_prototype(proto, iter_proto, true)?;
        let function_proto = self.function_proto;
        let mut make_forwarder = |name: &str, id: u32| -> Result<Val<'gc>, Fail<'gc>> {
            let f = self.alloc_with(|token| {
                let mut cell = JsCell::blank(KIND_FUNCTION);
                cell.proto = token.field(function_proto);
                cell.native_id = id;
                name.clone_into(&mut cell.name);
                cell
            })?;
            Ok(Val::from_cell(f))
        };
        let next_fn = make_forwarder("next", crate::native::N_ITER_WRAP_NEXT)?;
        let ret_fn = make_forwarder("return", crate::native::N_ITER_WRAP_RETURN)?;
        self.create_data_str(proto, "next", next_fn)?;
        self.create_data_str(proto, "return", ret_fn)?;
        self.define_own_property(
            iter_proto,
            &PKey::Str(KEY.into()),
            PropertyDesc {
                value: Some(proto),
                writable: Some(false),
                enumerable: Some(false),
                configurable: Some(false),
                getter: None,
                setter: None,
            },
        )?;
        Ok(proto)
    }

    /// `%WrapForValidIteratorPrototype%.next` — forwards to the captured
    /// `next` with the original iterator as the receiver (§27.1.2.x).
    pub(crate) fn iter_wrap_next(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("wrap next on incompatible receiver"));
        };
        let state_cell = self
            .scope
            .read_field(cell, |c| &c.target)
            .map_err(fail_gc)?
            .ok_or_else(|| self.type_error("Iterator wrapper receiver lacks its iterated state"))?;
        let state = Val::from_cell(state_cell);
        let iterator = self.read_index(state, 0)?;
        let next = self.read_index(state, 1)?;
        let result = self.call_value(next, iterator, &[], CallMode::Call)?;
        if !self.is_object(result)? {
            return Err(self.type_error("Iterator result is not an object"));
        }
        Ok(result)
    }

    /// `%WrapForValidIteratorPrototype%.return` — reads the underlying
    /// `return` fresh; absent methods complete trivially (§27.1.2.x).
    pub(crate) fn iter_wrap_return(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("wrap return on incompatible receiver"));
        };
        let state_cell = self
            .scope
            .read_field(cell, |c| &c.target)
            .map_err(fail_gc)?
            .ok_or_else(|| self.type_error("Iterator wrapper receiver lacks its iterated state"))?;
        let state = Val::from_cell(state_cell);
        let iterator = self.read_index(state, 0)?;
        let ret = self.get_str(iterator, "return")?;
        if self.is_nullish(ret) {
            return self.iter_result(Val::undef(), true);
        }
        if !self.is_callable(ret)? {
            return Err(self.type_error("Iterator return is not a function"));
        }
        let result = self.call_value(ret, iterator, &[], CallMode::Call)?;
        if !self.is_object(result)? {
            return Err(self.type_error("Iterator return result is not an object"));
        }
        Ok(result)
    }

    /// `Iterator.from` — GetIteratorFlattenable (§27.1.2.x): @@iterator wins
    /// when present and non-nullish; otherwise the object itself must carry a
    /// callable `next`, captured exactly once here. Iterators already
    /// inheriting %Iterator.prototype% pass through unwrapped; everything
    /// else is wrapped so the helper methods become reachable.
    pub(crate) fn iterator_from(&mut self, obj: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        if obj.cell.is_none() {
            return Err(self.type_error("Iterator.from requires an object"));
        }
        let iter_method = self.get(obj, PKey::Sym(SYM_ITERATOR), obj)?;
        let (iterator, next) = if self.is_nullish(iter_method) {
            // GetIteratorFlattenable reads `next` exactly once here but does
            // not require it to be callable — an object without @@iterator is
            // accepted as-is, and a missing or non-callable next only fails
            // when the wrapper is actually stepped.
            let next = self.get_str(obj, "next")?;
            (obj, next)
        } else {
            if !self.is_callable(iter_method)? {
                return Err(self.type_error("Iterator.from object is not iterable"));
            }
            let iter = self.call_value(iter_method, obj, &[], CallMode::Call)?;
            if !self.is_object(iter)? {
                return Err(self.type_error("Iterator result is not an object"));
            }
            let next = self.get_str(iter, "next")?;
            if !self.is_callable(next)? {
                return Err(self.type_error("Iterator next is not a function"));
            }
            (iter, next)
        };
        // OrdinaryHasInstance(%Iterator%): walk the chain for the shared root.
        let root = self.iterator_root_proto()?;
        let mut cursor = self.get_prototype(iterator)?;
        for _ in 0..64 {
            if cursor.cell.is_none() {
                break;
            }
            if self.same_value(cursor, root)? {
                return Ok(iterator);
            }
            cursor = self.get_prototype(cursor)?;
        }
        let proto = self.wrap_iter_proto()?;
        let state = self.new_array()?;
        self.array_push_val(state, iterator)?;
        self.array_push_val(state, next)?;
        let Some(state_cell) = state.cell else {
            return Err(self.type_error("wrap state is not an object"));
        };
        let Some(proto_cell) = proto.cell else {
            return Err(self.type_error("wrap proto is not an object"));
        };
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ORDINARY);
            cell.proto = token.field(proto_cell);
            cell.target = token.field(state_cell);
            cell
        })?;
        Ok(Val::from_cell(cell))
    }

    /// The abstract %Iterator% constructor: constructing with the constructor
    /// itself as new.target throws (§27.1.2.1).
    pub(crate) fn iterator_ctor(
        &mut self,
        new_target: Val<'gc>,
        callee: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let same = match (new_target.cell, callee.cell) {
            (Some(a), Some(b)) => a == b,
            _ => false,
        };
        if same {
            return Err(self.type_error("The Iterator constructor is abstract"));
        }
        let obj = self.new_object()?;
        let proto = self.get_str(new_target, "prototype")?;
        if self.is_object(proto)? {
            self.set_prototype(obj, proto, true)?;
        } else if let Some(realm_proto) = self.ctor_realm_proto_named(new_target, "Iterator")? {
            self.set_prototype(obj, Val::from_cell(realm_proto), true)?;
        }
        Ok(obj)
    }

    /// `GetAsyncIterator` (ECMA-262 §7.4.2): the `Symbol.asyncIterator`
    /// method wins when present; otherwise the synchronous iterator is used
    /// directly — the loop awaits each `next` result, which reproduces the
    /// async-from-sync wrapper's observable stepping order.
    pub(crate) fn get_async_iterator(&mut self, src: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let method = self.get(src, PKey::Sym(SYM_ASYNC_ITERATOR), src)?;
        if self.is_callable(method)? {
            let iter = self.call_value(method, src, &[], CallMode::Call)?;
            if !self.is_object(iter)? {
                return Err(self.type_error("Iterator is not an object"));
            }
            return Ok(iter);
        }
        // ECMA-262 §7.4.3 CreateAsyncFromSyncIterator: a sync iterable is
        // wrapped so each step's value passes through PromiseResolve and the
        // loop awaits that promise. Using the sync iterator directly skips
        // both the constructor lookup and the extra microtask.
        let sync_iter = self.get_iterator(src)?;
        self.async_from_sync_iterator(sync_iter)
    }

    pub(crate) fn iter_step_op(
        &mut self,
        dst: u32,
        iter: u32,
        next: u32,
        done_pc: u32,
    ) -> Result<(), Fail<'gc>> {
        let iter = self.read_reg(iter)?;
        // The method is the frozen capture from GetIterator — never re-read
        // here, so mutating the iterator mid-loop cannot redirect the loop
        // (ECMA-262 §7.4.2/§7.4.8).
        let next = self.read_reg(next)?;
        let result = self.call_value(next, iter, &[], CallMode::Call)?;
        if !self.is_object(result)? {
            return Err(self.type_error("Iterator result is not an object"));
        }
        let done_val = self.get_str(result, "done")?;
        if self.to_boolean(done_val)? {
            self.mark_closed(iter)?;
            return self.jump(done_pc);
        }
        let value = self.get_str(result, "value")?;
        self.write_reg(dst, value)
    }

    pub(crate) fn iter_close(&mut self, iter: Val<'gc>) -> Result<(), Fail<'gc>> {
        // ECMA-262 §7.4.9 IteratorClose invokes `return` on every call —
        // there is no close latch in the spec. Engine-internal exhaustion
        // state gates only implicit iteration, never explicit closes.
        // GetMethod semantics (ECMA-262 §7.4.6 with §7.3.9): a nullish
        // return member means no close method at all, while a non-callable
        // non-nullish one is a TypeError — never a silent skip.
        // A getter for return may run arbitrary JS and move the iterator.
        let (iter, ret) = self.with_native_roots(|vm| {
            let receiver = vm.root_native(iter);
            let ret = vm.get_str(iter, "return")?;
            Ok((receiver.get(vm), ret))
        })?;
        if self.is_nullish(ret) {
            return Ok(());
        }
        if !self.is_callable(ret)? {
            return Err(self.type_error("iterator return method is not callable"));
        }
        self.mark_closed(iter)?;
        let result = self.call_value(ret, iter, &[], CallMode::Call)?;
        if !self.is_object(result)? {
            return Err(self.type_error("Iterator close returned a non-object"));
        }
        Ok(())
    }

    /// ECMA-262 §7.4.4 GetDisposeMethod at `using` acquisition: nullish
    /// resources capture undefined and skip every later step; objects capture
    /// their @@dispose member — missing or non-callable members and
    /// non-object resources are acquisition-time TypeErrors.
    pub(crate) fn using_acquire(&mut self, value: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        if self.is_nullish(value) {
            return Ok(Val::undef());
        }
        if !self.is_object(value)? {
            return Err(self.type_error("using requires an object or nullish resource"));
        }
        let method = self.get(value, PKey::Sym(crate::native::SYM_DISPOSE), value)?;
        if self.is_nullish(method) {
            return Err(self.type_error("object is not disposable"));
        }
        if !self.is_callable(method)? {
            return Err(self.type_error("dispose member is not callable"));
        }
        Ok(method)
    }

    /// GetDisposeMethod with the async hint (ECMA-262 §7.4.4): @@asyncDispose
    /// wins when present, with @@dispose as the specified fallback.
    pub(crate) fn using_acquire_async(&mut self, value: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        if self.is_nullish(value) {
            return Ok(Val::undef());
        }
        if !self.is_object(value)? {
            return Err(self.type_error("await using requires an object or nullish resource"));
        }
        let method = self.get(value, PKey::Sym(crate::native::SYM_ASYNC_DISPOSE), value)?;
        let method = if self.is_nullish(method) {
            self.get(value, PKey::Sym(crate::native::SYM_DISPOSE), value)?
        } else {
            method
        };
        if self.is_nullish(method) {
            return Err(self.type_error("object is not disposable"));
        }
        if !self.is_callable(method)? {
            return Err(self.type_error("dispose member is not callable"));
        }
        Ok(method)
    }

    /// ECMA-262 §7.4.6 Dispose: call the captured method with the resource as
    /// its receiver; the undefined-method nullish case never reaches here.
    pub(crate) fn dispose_resource(
        &mut self,
        method: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        self.call_value(method, value, &[], CallMode::Call)?;
        Ok(())
    }

    pub(crate) fn make_iterator(&mut self, obj: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.make_iterator_mode(obj, 0)
    }

    /// Array iterator with an explicit cursor kind: `0` yields values,
    /// [`ITER_ARR_KEY`] yields indices, [`ITER_ARR_ENTRY`] yields pairs.
    /// `Array.prototype.keys/values/entries` (ECMA-262 §23.1.5).
    pub(crate) fn make_iterator_mode(
        &mut self,
        obj: Val<'gc>,
        mode: u32,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(target) = obj.cell else {
            return Err(self.type_error("Cannot iterate a primitive"));
        };
        let proto = if self.kind(target)? == KIND_STRING {
            let proto_val =
                self.kinded_iter_proto("\u{200c}string-iterator-proto", "String Iterator")?;
            proto_val
                .cell
                .ok_or_else(|| host("iterator proto is not an object"))?
        } else {
            self.iter_proto
        };
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ITER);
            cell.proto = token.field(proto);
            cell.target = token.field(target);
            cell.primitive_id = mode;
            cell
        })?;
        Ok(Val::from_cell(cell))
    }

    pub(crate) fn iterator_next(&mut self, iter: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = iter.cell else {
            return Err(self.type_error("Iterator is not an object"));
        };
        if self.kind(cell)? != KIND_ITER {
            return Err(self.type_error("Iterator is not an object"));
        }
        if self.scope.get(cell).map_err(fail_gc)?.iter_done {
            return self.iter_result(Val::undef(), true);
        }
        let mode = self.scope.get(cell).map_err(fail_gc)?.primitive_id;
        if mode == ITER_RE_MATCHALL {
            return self.regexp_iterator_step(cell);
        }
        if mode == ITER_TA_KEY || mode == ITER_TA_ENTRY || mode == ITER_TA_VALUE {
            return self.typed_array_iterator_step(cell, mode);
        }
        if mode != 0 && mode != ITER_ARR_KEY && mode != ITER_ARR_ENTRY {
            return self.map_iterator_step(cell, mode);
        }
        let index = self.scope.get(cell).map_err(fail_gc)?.iter_index;
        let Some(target) = self
            .scope
            .read_field(cell, |object| &object.target)
            .map_err(fail_gc)?
        else {
            self.finish_iter(cell)?;
            return self.iter_result(Val::undef(), true);
        };
        let target_val = Val::from_cell(target);
        if self.kind(target)? == KIND_STRING {
            let index = value::u32_as_usize(index);
            // String iteration yields code points, not code units: a lead
            // surrogate followed by a trail surrogate forms one iteration
            // value and consumes both units (ECMA-262 §22.1.5.1 — the same
            // stepping `%StringIteratorPrototype%.next` performs). The units
            // are read in place; copying the whole string per step would make
            // iteration quadratic.
            let stepped = self.with_string_units(target_val, |units| {
                let unit = *units.get(index)?;
                let trail = units.get(index + 1).copied();
                let width = if (0xD800..=0xDBFF).contains(&unit)
                    && trail.is_some_and(|value| (0xDC00..=0xDFFF).contains(&value))
                {
                    2
                } else {
                    1
                };
                Some((units[index..index + width].to_vec(), width))
            })?;
            let Some((units, width)) = stepped else {
                self.finish_iter(cell)?;
                return self.iter_result(Val::undef(), true);
            };
            for _ in 0..width {
                self.bump_iter(cell)?;
            }
            let value = self.new_string_units(&units)?;
            return self.iter_result(value, false);
        }
        let len = if self.kind(target)? == KIND_TYPED_ARRAY {
            // §23.2.5.1: iteration revalidates a typed-array view on every
            // step; a detached or out-of-bounds view throws rather than
            // reporting the accessor's lenient +0.
            value::to_uint32(self.strict_typed_length(target)?)
        } else {
            value::to_uint32(self.length_of(target_val)?)
        };
        if index >= len {
            self.finish_iter(cell)?;
            return self.iter_result(Val::undef(), true);
        }
        let next_index = index.saturating_add(1);
        let yielded = if mode == ITER_ARR_KEY {
            self.set_iter_index(cell, next_index)?;
            Val::number(f64::from(index))
        } else if mode == ITER_ARR_ENTRY {
            let value = self.get_index(target_val, index)?;
            let pair = self.new_array()?;
            self.create_data_index(pair, 0, Val::number(f64::from(index)))?;
            self.create_data_index(pair, 1, value)?;
            self.set_iter_index(cell, next_index)?;
            pair
        } else {
            let value = self.get_index(target_val, index)?;
            self.set_iter_index(cell, next_index)?;
            value
        };
        self.iter_result(yielded, false)
    }

    /// `%TypedArray%.prototype.keys` and `entries` (ECMA-262 §23.2.3.16, §23.2.3.7).
    /// A detached buffer throws. An out-of-bounds view has length zero.
    fn typed_array_iterator_step(
        &mut self,
        iter: Gc<'gc, JsCell>,
        mode: u32,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let index = self.scope.get(iter).map_err(fail_gc)?.iter_index;
        let Some(target) = self
            .scope
            .read_field(iter, |object| &object.target)
            .map_err(fail_gc)?
        else {
            self.finish_iter(iter)?;
            return self.iter_result(Val::undef(), true);
        };
        if self.kind(target)? != KIND_TYPED_ARRAY {
            self.finish_iter(iter)?;
            return self.iter_result(Val::undef(), true);
        }
        let target_val = Val::from_cell(target);
        // Spec: CreateTypedArrayIterator steps validate attachment on every
        // next — detaching the backing buffer mid-iteration is a TypeError.
        if self.typed_backing_detached(target)? {
            return Err(self.type_error("TypedArray iterator backing buffer is detached"));
        }
        // Out-of-bounds views fail the step the same way detachment does —
        // a fixed-length view whose backing shrunk under it can no longer
        // honor reads, while length-tracking views shrink their iteration
        // live through the lenient length read below
        // (ECMA-262 §23.2.6.1 step 6).
        if self.typed_view_oob(target)? {
            return Err(self.type_error("TypedArray iterator view is out of bounds"));
        }
        let len = value::to_uint32(self.length_of(target_val)?);
        if index >= len {
            self.finish_iter(iter)?;
            return self.iter_result(Val::undef(), true);
        }
        let key = Val::number(f64::from(index));
        let yielded = if mode == ITER_TA_KEY {
            key
        } else if mode == ITER_TA_VALUE {
            self.get_index(target_val, index)?
        } else {
            let value = self.get_index(target_val, index)?;
            let pair = self.new_array()?;
            self.create_data_index(pair, 0, key)?;
            self.create_data_index(pair, 1, value)?;
            pair
        };
        self.bump_iter(iter)?;
        self.iter_result(yielded, false)
    }

    /// `Map.prototype.set` (ECMA-262 §24.1.3.9). An existing key is updated in place.
    pub(crate) fn map_set(
        &mut self,
        this: Val<'gc>,
        key: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let key = self.canonicalize_keyed_key(key);
        let cell = self.require_map(this)?;
        if let Some(index) = self.map_find(cell, key)? {
            self.scope
                .mutate_cell_field(
                    cell,
                    |object| map_entry_edge(object, index, false),
                    |object, token| {
                        if let Some(extra) = &mut object.extra
                            && let Some(entry) = extra.entries.get_mut(index)
                        {
                            write_slot(token, &mut entry.value, value);
                        }
                    },
                )
                .map_err(fail_gc)?;
            return Ok(this);
        }
        self.map_push_entry(cell, key, value)?;
        Ok(this)
    }

    /// `Map.prototype.get` (ECMA-262 §24.1.3.6).
    pub(crate) fn map_get(&mut self, this: Val<'gc>, key: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_map(this)?;
        match self.map_find(cell, key)? {
            Some(index) => self.map_slot(cell, index, false),
            None => Ok(Val::undef()),
        }
    }

    /// `Map.prototype.getOrInsert` / `getOrInsertComputed` (ECMA-262 §24.1.4). The
    /// key canonicalizes before lookup; an existing entry returns its value without
    /// invoking the callback. For the computing form the callback runs with `key`
    /// as its sole argument. The computed value overwrites any reentrant insertion
    /// the callback performed, per the spec's post-call write.
    pub(crate) fn map_get_or_insert(
        &mut self,
        this: Val<'gc>,
        key: Val<'gc>,
        value_or_callback: Val<'gc>,
        computed: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_map(this)?;
        if computed && !self.is_callable(value_or_callback)? {
            return Err(self.type_error("getOrInsertComputed callback is not callable"));
        }
        let key = self.canonicalize_keyed_key(key);
        if let Some(index) = self.map_find(cell, key)? {
            return self.map_slot(cell, index, false);
        }
        let value = if computed {
            self.call_value(value_or_callback, Val::undef(), &[key], CallMode::Call)?
        } else {
            value_or_callback
        };
        // A reentrant insertion during the callback is overwritten: the computed
        // value always wins, per the spec's post-call write.
        if let Some(index) = self.map_find(cell, key)? {
            self.scope
                .mutate_cell_field(
                    cell,
                    |object| map_entry_edge(object, index, false),
                    |object, token| {
                        if let Some(extra) = &mut object.extra
                            && let Some(entry) = extra.entries.get_mut(index)
                        {
                            write_slot(token, &mut entry.value, value);
                        }
                    },
                )
                .map_err(fail_gc)?;
            return Ok(value);
        }
        self.map_push_entry(cell, key, value)?;
        Ok(value)
    }

    /// `Map.prototype.has` (ECMA-262 §24.1.3.7).
    pub(crate) fn map_has(&mut self, this: Val<'gc>, key: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_map(this)?;
        Ok(Val::bool(self.map_find(cell, key)?.is_some()))
    }

    /// `Map.prototype.delete` (ECMA-262 §24.1.3.3). The record stays empty so indexes hold.
    pub(crate) fn map_delete(
        &mut self,
        this: Val<'gc>,
        key: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_map(this)?;
        let Some(index) = self.map_find(cell, key)? else {
            return Ok(Val::bool(false));
        };
        let key_hash = self.map_key_hash(self.canonicalize_keyed_key(key))?;
        self.map_clear_entry(cell, index, key_hash)?;
        Ok(Val::bool(true))
    }

    /// `Map.prototype.clear` (ECMA-262 §24.1.3.2).
    pub(crate) fn map_clear(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_map(this)?;
        self.scope
            .mutate_cell(cell, |object, _| {
                if let Some(extra) = &mut object.extra {
                    extra.entries.clear();
                    extra.entry_index = None;
                }
            })
            .map_err(fail_gc)?;
        Ok(Val::undef())
    }

    /// `get Map.prototype.size` (ECMA-262 §24.1.3.10).
    pub(crate) fn map_size_value(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_map(this)?;
        Ok(Val::number(self.map_live_count(cell)?))
    }

    /// `Map.prototype.forEach` (ECMA-262 §24.1.3.5). Newly appended keys are visited.
    pub(crate) fn map_for_each(
        &mut self,
        this: Val<'gc>,
        callback: Val<'gc>,
        this_arg: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.require_map(this)?;
        if !self.is_callable(callback)? {
            return Err(self.type_error("Map.prototype.forEach callback is not a function"));
        }
        self.with_native_roots(|vm| {
            let this = vm.root_native(this);
            let callback = vm.root_native(callback);
            let this_arg = vm.root_native(this_arg);
            let mut index = 0usize;
            loop {
                vm.safepoint_poll()?;
                let cell = vm.require_map(this.get(vm))?;
                let len = vm.scope.get(cell).map_err(fail_gc)?.entries_slice().len();
                if index >= len {
                    break;
                }
                let empty = vm
                    .scope
                    .get(cell)
                    .map_err(fail_gc)?
                    .entries_slice()
                    .get(index)
                    .is_some_and(|entry| entry.empty);
                let current = index;
                index += 1;
                if empty {
                    continue;
                }
                let key = vm.map_slot(cell, current, true)?;
                let value = vm.map_slot(cell, current, false)?;
                let _called = vm.call_value(
                    callback.get(vm),
                    this_arg.get(vm),
                    &[value, key, this.get(vm)],
                    CallMode::Call,
                )?;
            }
            Ok(Val::undef())
        })
    }

    /// `Map.prototype.keys` / `values` / `entries` (ECMA-262 §24.1.3.8, §24.1.3.11, §24.1.3.4).
    pub(crate) fn make_map_iterator(
        &mut self,
        this: Val<'gc>,
        mode: u32,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let target = if mode == ITER_SET_VALUE || mode == ITER_SET_ENTRY {
            self.require_set(this)?
        } else {
            self.require_map(this)?
        };
        let proto = if mode == ITER_SET_VALUE || mode == ITER_SET_ENTRY {
            self.kinded_iter_proto("\u{200c}set-iterator-proto", "Set Iterator")?
        } else {
            self.kinded_iter_proto("\u{200c}map-iterator-proto", "Map Iterator")?
        };
        let proto = proto
            .cell
            .ok_or_else(|| host("iterator proto is not an object"))?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ITER);
            cell.proto = token.field(proto);
            cell.target = token.field(target);
            cell.primitive_id = mode;
            cell
        })?;
        Ok(Val::from_cell(cell))
    }

    /// `AddEntriesFromIterable` for `new Map(iterable)` (ECMA-262 §24.1.1.2).
    pub(crate) fn map_load_iterable(
        &mut self,
        map: Val<'gc>,
        iterable: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let map = vm.root_native(map);
            let iterable = vm.root_native(iterable);
            let adder = vm.get_str(map.get(vm), "set")?;
            if !vm.is_callable(adder)? {
                return Err(vm.type_error("Map set is not a function"));
            }
            let adder = vm.root_native(adder);
            let iter = vm.get_iterator(iterable.get(vm))?;
            let iter = vm.root_native(iter);
            let iter_next = vm.iter_next_method(iter.get(vm))?;
            let iter_next = vm.root_native(iter_next);
            loop {
                vm.safepoint_poll()?;
                let step = vm.iter_step_with(iter.get(vm), iter_next.get(vm));
                let next_item = match step {
                    Ok(None) => return Ok(map.get(vm)),
                    Ok(Some(value)) => value,
                    Err(fail) => return Err(vm.close_on_fail(iter.get(vm), fail)),
                };
                if !vm.is_object(next_item)? {
                    let fail = vm.type_error("Iterator value is not an entry object");
                    return Err(vm.close_on_fail(iter.get(vm), fail));
                }
                let pair_res = vm.with_native_roots(|vm| {
                    let next_item_root = vm.root_native(next_item);
                    let key = match vm.get_index(next_item_root.get(vm), 0) {
                        Ok(key) => key,
                        Err(fail) => return Err(vm.close_on_fail(iter.get(vm), fail)),
                    };
                    let key_root = vm.root_native(key);
                    let value = match vm.get_index(next_item_root.get(vm), 1) {
                        Ok(value) => value,
                        Err(fail) => return Err(vm.close_on_fail(iter.get(vm), fail)),
                    };
                    if let Err(fail) = vm.call_value(
                        adder.get(vm),
                        map.get(vm),
                        &[key_root.get(vm), value],
                        CallMode::Call,
                    ) {
                        return Err(vm.close_on_fail(iter.get(vm), fail));
                    }
                    Ok(())
                });
                pair_res?;
            }
        })
    }

    /// One iteration step with the next method already captured — the spec's
    /// iterator record reads `next` a single time at acquisition, so loops
    /// must not re-read it (and re-trigger its getter) on every step.
    pub(crate) fn iter_step_with(
        &mut self,
        iter: Val<'gc>,
        next: Val<'gc>,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let iter = vm.root_native(iter);
            let result = vm.call_value(next, iter.get(vm), &[], CallMode::Call)?;
            if !vm.is_object(result)? {
                return Err(vm.type_error("Iterator result is not an object"));
            }
            let result = vm.root_native(result);
            let done_val = vm.get_str(result.get(vm), "done")?;
            if vm.to_boolean(done_val)? {
                vm.mark_closed(iter.get(vm))?;
                return Ok(None);
            }
            Ok(Some(vm.get_str(result.get(vm), "value")?))
        })
    }
    /// Capture the iterator's next method once, as GetIteratorFromMethod does.
    /// ECMA-262 §7.4.2 step 5 stores whatever `next` member exists without
    /// validating it: a non-callable method only fails later when
    /// `IteratorNext` actually calls it (§7.4.3), so observables sequenced
    /// between acquisition and the first step (destructuring target
    /// evaluation, for instance) run first.
    pub(crate) fn iter_next_method(&mut self, iter: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.get_str(iter, "next")
    }

    fn close_on_fail(&mut self, iter: Val<'gc>, fail: Fail<'gc>) -> Fail<'gc> {
        // ECMA-262 §7.4.6 IteratorClose step 5: when the completion being
        // propagated is already a throw, it survives whatever the closing
        // sequence itself does — a missing or abrupt `return`, or a result
        // that is not an object, never masks the original error.
        let _ = self.iter_close(iter);
        fail
    }

    /// `MapIteratorPrototype.next` (ECMA-262 §24.1.5.2).
    fn map_iterator_step(
        &mut self,
        iter: Gc<'gc, JsCell>,
        mode: u32,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        loop {
            let index = self.scope.get(iter).map_err(fail_gc)?.iter_index;
            let Some(target) = self
                .scope
                .read_field(iter, |object| &object.target)
                .map_err(fail_gc)?
            else {
                self.finish_iter(iter)?;
                return self.iter_result(Val::undef(), true);
            };
            let kind = self.kind(target)?;
            let set_mode = mode == ITER_SET_VALUE || mode == ITER_SET_ENTRY;
            if (set_mode && kind != KIND_SET) || (!set_mode && kind != KIND_MAP) {
                self.finish_iter(iter)?;
                return self.iter_result(Val::undef(), true);
            }
            let len = self
                .scope
                .get(target)
                .map_err(fail_gc)?
                .entries_slice()
                .len();
            let pos = value::u32_as_usize(index);
            if pos >= len {
                self.finish_iter(iter)?;
                return self.iter_result(Val::undef(), true);
            }
            let empty = self
                .scope
                .get(target)
                .map_err(fail_gc)?
                .entries_slice()
                .get(pos)
                .is_some_and(|entry| entry.empty);
            self.bump_iter(iter)?;
            if empty {
                continue;
            }
            let key = self.map_slot(target, pos, true)?;
            let yielded = if mode == ITER_MAP_KEY || mode == ITER_SET_VALUE {
                key
            } else if mode == ITER_SET_ENTRY {
                let pair = self.new_array()?;
                self.create_data_index(pair, 0, key)?;
                self.create_data_index(pair, 1, key)?;
                pair
            } else if mode == ITER_MAP_VALUE {
                self.map_slot(target, pos, false)?
            } else {
                let value = self.map_slot(target, pos, false)?;
                let pair = self.new_array()?;
                self.create_data_index(pair, 0, key)?;
                self.create_data_index(pair, 1, value)?;
                pair
            };
            return self.iter_result(yielded, false);
        }
    }

    /// `Set.prototype.add` (ECMA-262 §24.2.3.1). An existing value stays in place.
    pub(crate) fn set_add(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let value = self.canonicalize_keyed_key(value);
        let cell = self.require_set(this)?;
        if self.map_find(cell, value)?.is_some() {
            return Ok(this);
        }
        self.map_push_entry(cell, value, value)?;
        Ok(this)
    }

    /// `Set.prototype.has` (ECMA-262 §24.2.3.7).
    pub(crate) fn set_has(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_set(this)?;
        Ok(Val::bool(self.map_find(cell, value)?.is_some()))
    }

    /// `Set.prototype.delete` (ECMA-262 §24.2.3.4). The record stays empty so indexes hold.
    pub(crate) fn set_delete(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_set(this)?;
        let Some(index) = self.map_find(cell, value)? else {
            return Ok(Val::bool(false));
        };
        let key_hash = self.map_key_hash(self.canonicalize_keyed_key(value))?;
        self.map_clear_entry(cell, index, key_hash)?;
        Ok(Val::bool(true))
    }

    /// `Set.prototype.clear` (ECMA-262 §24.2.3.2).
    pub(crate) fn set_clear(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_set(this)?;
        self.scope
            .mutate_cell(cell, |object, _| {
                if let Some(extra) = &mut object.extra {
                    extra.entries.clear();
                    extra.entry_index = None;
                }
            })
            .map_err(fail_gc)?;
        Ok(Val::undef())
    }

    /// `get Set.prototype.size` (ECMA-262 §24.2.3.9).
    pub(crate) fn set_size_value(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_set(this)?;
        Ok(Val::number(self.map_live_count(cell)?))
    }

    /// `GetSetRecord` (ECMA-262 §24.2.1.2): validate a set-like object's `size`,
    /// `has`, and `keys` surface before any element traffic. The size must be a
    /// number, is truncated with `ToIntegerOrInfinity`, and negatives are a `RangeError`.
    fn set_record(&mut self, other: Val<'gc>) -> Result<(f64, Val<'gc>, Val<'gc>), Fail<'gc>> {
        let size_val = self.get_str(other, "size")?;
        // ECMA-262 GetSetRecord: the size passes through ToNumber — so
        // valueOf-bearing objects coerce and BigInts throw — and only a NaN
        // outcome or a negative truncation is an error of the record's own.
        let raw = self.to_number(size_val)?;
        if raw.is_nan() {
            return Err(self.type_error("Set-like object size must be a number"));
        }
        let size = raw.trunc();
        if size < 0.0 {
            return Err(self.range_error("Set-like object size must not be negative"));
        }
        let has_fn = self.get_str(other, "has")?;
        if !self.is_callable(has_fn)? {
            return Err(self.type_error("Set-like object has is not callable"));
        }
        let keys_fn = self.get_str(other, "keys")?;
        if !self.is_callable(keys_fn)? {
            return Err(self.type_error("Set-like object keys is not callable"));
        }
        Ok((size, has_fn, keys_fn))
    }

    /// `GetIteratorFromMethod` over the set-like's `keys` (ECMA-262 §7.4.2).
    fn set_keys_iter(&mut self, other: Val<'gc>, keys_fn: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let iter = self.call_value(keys_fn, other, &[], CallMode::Call)?;
        if !self.is_object(iter)? {
            return Err(self.type_error("Set-like keys result is not an object"));
        }
        Ok(iter)
    }

    /// Copy the live elements of `cell` into the result set in insertion order.
    fn set_copy_live(
        &mut self,
        cell: Gc<'gc, JsCell>,
        result: Gc<'gc, JsCell>,
    ) -> Result<(), Fail<'gc>> {
        let len = self.scope.get(cell).map_err(fail_gc)?.entries_slice().len();
        for pos in 0..len {
            if self
                .scope
                .get(cell)
                .map_err(fail_gc)?
                .entries_slice()
                .get(pos)
                .is_none_or(|entry| entry.empty)
            {
                continue;
            }
            let key = self.map_slot(cell, pos, true)?;
            self.set_push_raw(result, key)?;
        }
        Ok(())
    }

    /// Read the live entry key at `pos`, or `None` when empty/missing. Centralizes
    /// the live-list index scan shared by the Set method receiver loops.
    fn set_live_key(
        &mut self,
        cell: Gc<'gc, JsCell>,
        pos: usize,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        if self
            .scope
            .get(cell)
            .map_err(fail_gc)?
            .entries_slice()
            .get(pos)
            .is_none_or(|entry| entry.empty)
        {
            return Ok(None);
        }
        Ok(Some(self.map_slot(cell, pos, true)?))
    }

    /// Append an already-canonicalized key without a membership check.
    fn set_push_raw(&mut self, result: Gc<'gc, JsCell>, key: Val<'gc>) -> Result<(), Fail<'gc>> {
        self.scope
            .mutate_cell(result, |object, token| {
                let mut entry = MapEntry {
                    key: Slot::undef(),
                    value: Slot::undef(),
                    empty: false,
                };
                write_slot(token, &mut entry.key, key);
                write_slot(token, &mut entry.value, key);
                object.extra_mut().entries.push(entry);
            })
            .map_err(fail_gc)?;
        Ok(())
    }

    /// Punch the hole delete used by difference and symmetricDifference.
    fn set_remove_key(&mut self, result: Gc<'gc, JsCell>, key: Val<'gc>) -> Result<(), Fail<'gc>> {
        if let Some(index) = self.map_find(result, key)? {
            self.scope
                .mutate_cell(result, |object, token| {
                    if let Some(extra) = &mut object.extra
                        && let Some(entry) = extra.entries.get_mut(index)
                    {
                        write_slot(token, &mut entry.key, Val::undef());
                        write_slot(token, &mut entry.value, Val::undef());
                        entry.empty = true;
                    }
                })
                .map_err(fail_gc)?;
        }
        Ok(())
    }

    /// `Set.prototype.union` / `intersection` / `difference` / `symmetricDifference`
    /// (ECMA-262 §24.2.4). All four share `GetSetRecord` validation, live-list
    /// iteration over the receiver (user `has` callbacks may mutate it mid-scan —
    /// entries only ever append, so index iteration re-reading the length matches
    /// the spec's live list), and canonicalized membership in the result.
    pub(crate) fn set_combine(
        &mut self,
        this: Val<'gc>,
        other: Val<'gc>,
        op: u8,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        use crate::native::{
            SET_OP_DIFFERENCE, SET_OP_INTERSECTION, SET_OP_SYM_DIFF, SET_OP_UNION,
        };
        let _ = self.require_set(this)?;
        self.with_native_roots(|vm| {
            let this_root = vm.root_native(this);
            let other_root = vm.root_native(other);
            let (other_size, has_fn, keys_fn) = vm.set_record(other_root.get(vm))?;
            let has_fn = vm.root_native(has_fn);
            let keys_fn = vm.root_native(keys_fn);
            let result_val = vm.new_set()?;
            let result_root = vm.root_native(result_val);
            let Some(result_cell) = result_val.cell else {
                return Err(vm.type_error("Set result allocation produced no object"));
            };
            let cell = vm.require_set(this_root.get(vm))?;
            let this_size = vm.map_live_count(cell)?;
            let iterate_this = this_size <= other_size;
            // union and symmetricDifference always start from a copy of the receiver;
            // difference copies only on its keys-consuming branch, intersection never.
            if op == SET_OP_SYM_DIFF
                || op == SET_OP_UNION
                || (op == SET_OP_DIFFERENCE && !iterate_this)
            {
                vm.set_copy_live(cell, result_cell)?;
            }
            if iterate_this && (op == SET_OP_INTERSECTION || op == SET_OP_DIFFERENCE) {
                // Branch iterating the receiver's own elements, consulting `has`.
                let mut pos = 0usize;
                loop {
                    vm.safepoint_poll()?;
                    let cell = vm.require_set(this_root.get(vm))?;
                    let len = vm.scope.get(cell).map_err(fail_gc)?.entries_slice().len();
                    if pos >= len {
                        break;
                    }
                    let Some(key) = vm.set_live_key(cell, pos)? else {
                        pos += 1;
                        continue;
                    };
                    pos += 1;
                    vm.with_native_roots(|vm| {
                        let key_root = vm.root_native(key);
                        let in_other_raw = vm.call_value(
                            has_fn.get(vm),
                            other_root.get(vm),
                            &[key_root.get(vm)],
                            CallMode::Call,
                        )?;
                        let in_other = vm.to_boolean(in_other_raw)?;
                        let keep = match op {
                            SET_OP_INTERSECTION => in_other,
                            SET_OP_DIFFERENCE => !in_other,
                            _ => false,
                        };
                        let result = vm.require_set(result_root.get(vm))?;
                        let key_val = key_root.get(vm);
                        if keep && vm.map_find(result, key_val)?.is_none() {
                            vm.set_push_raw(result, key_val)?;
                        }
                        Ok(())
                    })?;
                }
                return Ok(result_root.get(vm));
            }
            // Branch consuming the set-like's keys iterator.
            let iter = vm.set_keys_iter(other_root.get(vm), keys_fn.get(vm))?;
            let iter = vm.root_native(iter);
            let iter_next = vm.iter_next_method(iter.get(vm))?;
            let iter_next = vm.root_native(iter_next);
            loop {
                vm.safepoint_poll()?;
                let step = vm.iter_step_with(iter.get(vm), iter_next.get(vm));
                let next_value = match step {
                    Ok(None) => break,
                    Ok(Some(value)) => value,
                    Err(fail) => return Err(vm.close_on_fail(iter.get(vm), fail)),
                };
                let key = vm.canonicalize_keyed_key(next_value);
                let cell = vm.require_set(this_root.get(vm))?;
                let result = vm.require_set(result_root.get(vm))?;
                let step_result = match op {
                    SET_OP_INTERSECTION => {
                        if vm.map_find(cell, key)?.is_some() && vm.map_find(result, key)?.is_none()
                        {
                            vm.set_push_raw(result, key)
                        } else {
                            Ok(())
                        }
                    }
                    SET_OP_DIFFERENCE => vm.set_remove_key(result, key),
                    SET_OP_SYM_DIFF => {
                        // The membership test reads the LIVE receiver — mid-scan
                        // mutations redirect later keys — while the result edit
                        // tombstones present keys and appends only keys still
                        // absent from the result entirely (ECMA-262
                        // §24.2.4.8 symmetricDifference steps 7-9).
                        if vm.map_find(cell, key)?.is_some() {
                            vm.set_remove_key(result, key)
                        } else if vm.map_find(result, key)?.is_none() {
                            vm.set_push_raw(result, key)
                        } else {
                            Ok(())
                        }
                    }
                    // union
                    _ => {
                        if vm.map_find(result, key)?.is_none() {
                            vm.set_push_raw(result, key)
                        } else {
                            Ok(())
                        }
                    }
                };
                if let Err(fail) = step_result {
                    return Err(vm.close_on_fail(iter.get(vm), fail));
                }
            }
            Ok(result_root.get(vm))
        })
    }

    /// `Set.prototype.isSubsetOf` / `isSupersetOf` / `isDisjointFrom`
    /// (ECMA-262 §24.2.4). Same record validation and branch structure as the
    /// combining methods, short-circuiting on the size comparison first.
    pub(crate) fn set_compare(
        &mut self,
        this: Val<'gc>,
        other: Val<'gc>,
        op: u8,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        use crate::native::{SET_OP_IS_DISJOINT, SET_OP_IS_SUBSET};
        let _ = self.require_set(this)?;
        self.with_native_roots(|vm| {
            let this_root = vm.root_native(this);
            let other_root = vm.root_native(other);
            let (other_size, has_fn, keys_fn) = vm.set_record(other_root.get(vm))?;
            let has_fn = vm.root_native(has_fn);
            let keys_fn = vm.root_native(keys_fn);
            let cell = vm.require_set(this_root.get(vm))?;
            let this_size = vm.map_live_count(cell)?;
            let answer = |value: bool| Ok(Val::bool(value));
            if op == SET_OP_IS_SUBSET {
                if this_size > other_size {
                    return answer(false);
                }
                let mut pos = 0usize;
                loop {
                    vm.safepoint_poll()?;
                    let cell = vm.require_set(this_root.get(vm))?;
                    let len = vm.scope.get(cell).map_err(fail_gc)?.entries_slice().len();
                    if pos >= len {
                        break;
                    }
                    let Some(key) = vm.set_live_key(cell, pos)? else {
                        pos += 1;
                        continue;
                    };
                    pos += 1;
                    let present_raw =
                        vm.call_value(has_fn.get(vm), other_root.get(vm), &[key], CallMode::Call)?;
                    if !vm.to_boolean(present_raw)? {
                        return answer(false);
                    }
                }
                return answer(true);
            }
            let iterate_this = op == SET_OP_IS_DISJOINT && this_size <= other_size;
            if op != SET_OP_IS_DISJOINT {
                // isSupersetOf: small-superset fast path.
                if this_size < other_size {
                    return answer(false);
                }
            }
            if iterate_this {
                let mut pos = 0usize;
                loop {
                    vm.safepoint_poll()?;
                    let cell = vm.require_set(this_root.get(vm))?;
                    let len = vm.scope.get(cell).map_err(fail_gc)?.entries_slice().len();
                    if pos >= len {
                        break;
                    }
                    let Some(key) = vm.set_live_key(cell, pos)? else {
                        pos += 1;
                        continue;
                    };
                    pos += 1;
                    let overlap_raw =
                        vm.call_value(has_fn.get(vm), other_root.get(vm), &[key], CallMode::Call)?;
                    if vm.to_boolean(overlap_raw)? {
                        return answer(false);
                    }
                }
                return answer(true);
            }
            // Consume the keys iterator.
            let iter = vm.set_keys_iter(other_root.get(vm), keys_fn.get(vm))?;
            let iter = vm.root_native(iter);
            let iter_next = vm.iter_next_method(iter.get(vm))?;
            let iter_next = vm.root_native(iter_next);
            loop {
                vm.safepoint_poll()?;
                let step = vm.iter_step_with(iter.get(vm), iter_next.get(vm));
                let next_value = match step {
                    Ok(None) => break,
                    Ok(Some(value)) => value,
                    Err(fail) => return Err(vm.close_on_fail(iter.get(vm), fail)),
                };
                let key = vm.canonicalize_keyed_key(next_value);
                let cell = vm.require_set(this_root.get(vm))?;
                let present = match vm.map_find(cell, key) {
                    Ok(found) => found.is_some(),
                    Err(fail) => return Err(vm.close_on_fail(iter.get(vm), fail)),
                };
                // isDisjointFrom terminates on overlap; isSupersetOf terminates on a
                // missing key. Either way the iterator closes before answering false.
                let terminates = if op == SET_OP_IS_DISJOINT {
                    present
                } else {
                    !present
                };
                if terminates {
                    match vm.iter_close(iter.get(vm)) {
                        Ok(()) => return answer(false),
                        Err(close_fail) => return Err(close_fail),
                    }
                }
            }
            answer(true)
        })
    }

    /// `Set.prototype.forEach` (ECMA-262 §24.2.3.6). Both callback arguments are the value.
    pub(crate) fn set_for_each(
        &mut self,
        this: Val<'gc>,
        callback: Val<'gc>,
        this_arg: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.require_set(this)?;
        if !self.is_callable(callback)? {
            return Err(self.type_error("Set.prototype.forEach callback is not a function"));
        }
        self.with_native_roots(|vm| {
            let this = vm.root_native(this);
            let callback = vm.root_native(callback);
            let this_arg = vm.root_native(this_arg);
            let mut index = 0usize;
            loop {
                vm.safepoint_poll()?;
                let cell = vm.require_set(this.get(vm))?;
                let len = vm.scope.get(cell).map_err(fail_gc)?.entries_slice().len();
                if index >= len {
                    break;
                }
                let empty = vm
                    .scope
                    .get(cell)
                    .map_err(fail_gc)?
                    .entries_slice()
                    .get(index)
                    .is_some_and(|entry| entry.empty);
                let current = index;
                index += 1;
                if empty {
                    continue;
                }
                let value = vm.map_slot(cell, current, true)?;
                let _called = vm.call_value(
                    callback.get(vm),
                    this_arg.get(vm),
                    &[value, value, this.get(vm)],
                    CallMode::Call,
                )?;
            }
            Ok(Val::undef())
        })
    }

    /// `AddEntries` for `new Set(iterable)` (ECMA-262 §24.2.1.2).
    pub(crate) fn set_load_iterable(
        &mut self,
        set: Val<'gc>,
        iterable: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let set = vm.root_native(set);
            let iterable = vm.root_native(iterable);
            let adder = vm.get_str(set.get(vm), "add")?;
            if !vm.is_callable(adder)? {
                return Err(vm.type_error("Set add is not a function"));
            }
            let adder = vm.root_native(adder);
            let iter = vm.get_iterator(iterable.get(vm))?;
            let iter = vm.root_native(iter);
            let iter_next = vm.iter_next_method(iter.get(vm))?;
            let iter_next = vm.root_native(iter_next);
            loop {
                vm.safepoint_poll()?;
                let next = match vm.iter_step_with(iter.get(vm), iter_next.get(vm)) {
                    Ok(None) => return Ok(set.get(vm)),
                    Ok(Some(value)) => value,
                    Err(fail) => return Err(vm.close_on_fail(iter.get(vm), fail)),
                };
                if let Err(fail) =
                    vm.call_value(adder.get(vm), set.get(vm), &[next], CallMode::Call)
                {
                    return Err(vm.close_on_fail(iter.get(vm), fail));
                }
            }
        })
    }

    fn require_set(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Set method called on an incompatible receiver"));
        };
        if self.kind(cell)? != KIND_SET {
            return Err(self.type_error("Set method called on an incompatible receiver"));
        }
        Ok(cell)
    }

    fn require_map(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Map method called on an incompatible receiver"));
        };
        if self.kind(cell)? != KIND_MAP {
            return Err(self.type_error("Map method called on an incompatible receiver"));
        }
        Ok(cell)
    }

    fn require_weak_map(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("WeakMap method called on an incompatible receiver"));
        };
        if self.kind(cell)? != KIND_WEAKMAP {
            return Err(self.type_error("WeakMap method called on an incompatible receiver"));
        }
        Ok(cell)
    }

    fn weak_map_id(&mut self, cell: Gc<'gc, JsCell>) -> Result<EphemeronMapId, Fail<'gc>> {
        let id = self.scope.get(cell).map_err(fail_gc)?.primitive_id;
        Ok(EphemeronMapId(u64::from(id)))
    }

    /// Spec: ECMA-262 `CanBeHeldWeakly`. Objects and unregistered symbols only.
    /// `Symbol.for` keys are registered and cannot be held weakly.
    fn weak_key_cell(
        &mut self,
        key: Val<'gc>,
        create: bool,
    ) -> Result<Option<Gc<'gc, JsCell>>, Fail<'gc>> {
        if self.is_object(key)? {
            return Ok(key.cell);
        }
        let Some(id) = self.symbol_id(key) else {
            return Ok(None);
        };
        if self.symbol_key(id).is_some() {
            return Ok(None);
        }
        self.canonical_symbol_key(id, create)
    }

    /// Symbol values are immediates, so each unregistered symbol id has one ordinary
    /// cell kept by the realm for as long as that id can be presented again.
    fn canonical_symbol_key(
        &mut self,
        id: u32,
        create: bool,
    ) -> Result<Option<Gc<'gc, JsCell>>, Fail<'gc>> {
        let table = self
            .scope
            .handle_from_named_root::<JsCell>(WEAK_SYMBOL_KEYS)
            .map_err(fail_gc)?;
        let table = Val::from_cell(table);
        let existing = self.get_index(table, id)?;
        if existing.cell.is_some() {
            return Ok(existing.cell);
        }
        if !create {
            return Ok(None);
        }
        let created = self.alloc_with(|_token| JsCell::blank(KIND_ORDINARY))?;
        self.create_data_index(table, id, Val::from_cell(created))?;
        Ok(Some(created))
    }

    fn require_weak_key(&mut self, key: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let cell = self.weak_key_cell(key, true)?;
        cell.ok_or_else(|| {
            self.type_error("WeakMap key must be an object or an unregistered symbol")
        })
    }

    fn weak_store(
        &mut self,
        map: EphemeronMapId,
        key: Gc<'gc, JsCell>,
        value: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        let bits = value.bits;
        let child = value.cell;
        let box_cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_WEAK_BOX);
            let extra = cell.extra_mut();
            extra.captured_this_imm = bits;
            extra.captured_this = token.field_option(child);
            cell
        })?;
        self.scope.ephemeron_set(map, key.erase(), box_cell.erase());
        Ok(())
    }

    fn weak_lookup(
        &mut self,
        map: EphemeronMapId,
        key: Gc<'gc, JsCell>,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        let Some(erased) = self.scope.ephemeron_get(map, key.erase()) else {
            return Ok(None);
        };
        let box_cell = self.scope.cast::<JsCell>(erased).map_err(fail_gc)?;
        let imm = self
            .scope
            .get(box_cell)
            .map_err(fail_gc)?
            .captured_this_imm();
        let raw = self
            .scope
            .get(box_cell)
            .map_err(fail_gc)?
            .captured_this_field()
            .raw()
            .raw();
        Ok(Some(self.read_edge(
            box_cell,
            imm,
            raw,
            JsCell::captured_this_field,
        )?))
    }

    /// `WeakMap.prototype.set` (ECMA-262 §24.3.3.7).
    pub(crate) fn weak_map_set(
        &mut self,
        this: Val<'gc>,
        key: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_weak_map(this)?;
        let key_cell = self.require_weak_key(key)?;
        let map = self.weak_map_id(cell)?;
        self.weak_store(map, key_cell, value)?;
        Ok(this)
    }

    /// `WeakMap.prototype.get` (ECMA-262 §24.3.3.3).
    pub(crate) fn weak_map_get(
        &mut self,
        this: Val<'gc>,
        key: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_weak_map(this)?;
        let Some(key_cell) = self.weak_key_cell(key, false)? else {
            return Ok(Val::undef());
        };
        let map = self.weak_map_id(cell)?;
        match self.weak_lookup(map, key_cell)? {
            Some(value) => Ok(value),
            None => Ok(Val::undef()),
        }
    }

    /// `WeakMap.prototype.has` (ECMA-262 §24.3.3.6).
    pub(crate) fn weak_map_has(
        &mut self,
        this: Val<'gc>,
        key: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_weak_map(this)?;
        let Some(key_cell) = self.weak_key_cell(key, false)? else {
            return Ok(Val::bool(false));
        };
        let map = self.weak_map_id(cell)?;
        Ok(Val::bool(self.weak_lookup(map, key_cell)?.is_some()))
    }

    /// `WeakMap.prototype.delete` (ECMA-262 §24.3.3.2).
    pub(crate) fn weak_map_delete(
        &mut self,
        this: Val<'gc>,
        key: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_weak_map(this)?;
        let Some(key_cell) = self.weak_key_cell(key, false)? else {
            return Ok(Val::bool(false));
        };
        let map = self.weak_map_id(cell)?;
        Ok(Val::bool(
            self.scope.ephemeron_delete(map, key_cell.erase()),
        ))
    }

    /// `WeakMap.prototype.getOrInsert` (ECMA-262 §24.3.3.4). An existing value stays.
    pub(crate) fn weak_map_get_or_insert(
        &mut self,
        this: Val<'gc>,
        key: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_weak_map(this)?;
        let key_cell = self.require_weak_key(key)?;
        let map = self.weak_map_id(cell)?;
        if let Some(existing) = self.weak_lookup(map, key_cell)? {
            return Ok(existing);
        }
        self.weak_store(map, key_cell, value)?;
        Ok(value)
    }

    /// `WeakMap.prototype.getOrInsertComputed` (ECMA-262 §24.3.3.5).
    ///
    /// A present key returns the stored value and does not call `callback`.
    /// Otherwise the callback runs with `undefined` as `this`. If it already
    /// wrote this key, that write is replaced by the callback's return value.
    pub(crate) fn weak_map_get_or_insert_computed(
        &mut self,
        this: Val<'gc>,
        key: Val<'gc>,
        callback: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_weak_map(this)?;
        let key_cell = self.require_weak_key(key)?;
        if !self.is_callable(callback)? {
            return Err(self.type_error("WeakMap getOrInsertComputed callback is not a function"));
        }
        let map = self.weak_map_id(cell)?;
        if let Some(existing) = self.weak_lookup(map, key_cell)? {
            return Ok(existing);
        }
        let value = self.call_value(callback, Val::undef(), &[key], CallMode::Call)?;
        self.weak_store(map, key_cell, value)?;
        Ok(value)
    }

    fn require_weak_set(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("WeakSet method called on an incompatible receiver"));
        };
        if self.kind(cell)? != KIND_WEAKSET {
            return Err(self.type_error("WeakSet method called on an incompatible receiver"));
        }
        Ok(cell)
    }

    /// `WeakSet.prototype.add` (ECMA-262 §24.4.3.1).
    ///
    /// The ephemeron value is the member. A live member marks only itself, and a
    /// dead member is swept with its key.
    pub(crate) fn weak_set_add(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_weak_set(this)?;
        let member = self.weak_key_cell(value, true)?.ok_or_else(|| {
            self.type_error("WeakSet value must be an object or an unregistered symbol")
        })?;
        let map = self.weak_map_id(cell)?;
        let held = member.erase();
        self.scope.ephemeron_set(map, held, held);
        Ok(this)
    }

    /// `WeakSet.prototype.has` (ECMA-262 §24.4.3.3).
    pub(crate) fn weak_set_has(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_weak_set(this)?;
        let Some(member) = self.weak_key_cell(value, false)? else {
            return Ok(Val::bool(false));
        };
        let map = self.weak_map_id(cell)?;
        Ok(Val::bool(
            self.scope.ephemeron_get(map, member.erase()).is_some(),
        ))
    }

    /// `WeakSet.prototype.delete` (ECMA-262 §24.4.3.2).
    pub(crate) fn weak_set_delete(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.require_weak_set(this)?;
        let Some(member) = self.weak_key_cell(value, false)? else {
            return Ok(Val::bool(false));
        };
        let map = self.weak_map_id(cell)?;
        Ok(Val::bool(self.scope.ephemeron_delete(map, member.erase())))
    }

    fn map_live_count(&self, cell: Gc<'gc, JsCell>) -> Result<f64, Fail<'gc>> {
        let object = self.scope.get(cell).map_err(fail_gc)?;
        let mut count: u32 = 0;
        for entry in object.entries_slice() {
            if !entry.empty {
                count = count.saturating_add(1);
            }
        }
        Ok(f64::from(count))
    }

    /// `CanonicalizeKeyedCollectionKey`: `-0` is stored and looked up as `+0`.
    fn canonicalize_keyed_key(&self, key: Val<'gc>) -> Val<'gc> {
        match self.as_number(key) {
            Some(number) if number == 0.0 && number.is_sign_negative() => Val::number(0.0),
            _ => key,
        }
    }

    /// Computes a GC-stable value hash for primitive `Map`/`Set` keys, or the
    /// current compressed cell pointer for object keys.
    ///
    /// Spec: ECMA-262 §24.1.1.1 (`SameValueZero` / `CanonicalizeKeyedCollectionKey`).
    fn map_key_hash(&self, key: Val<'gc>) -> Result<MapKeyHash, Fail<'gc>> {
        const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
        const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
        let mix_u64 = |tag: u8, val: u64| -> u64 {
            let mut h = (FNV_OFFSET ^ u64::from(tag)).wrapping_mul(FNV_PRIME);
            for byte in val.to_le_bytes() {
                h = (h ^ u64::from(byte)).wrapping_mul(FNV_PRIME);
            }
            h
        };
        if let Some(number) = self.as_number(key) {
            let bits = if number.is_nan() {
                0x7ff8_0000_0000_0000
            } else if number == 0.0 {
                0
            } else {
                number.to_bits()
            };
            return Ok(MapKeyHash::Value(mix_u64(4, bits)));
        }
        if let Some(b) = self.as_bool(key) {
            return Ok(MapKeyHash::Value(mix_u64(3, u64::from(b))));
        }
        if self.is_undefined(key) {
            return Ok(MapKeyHash::Value(1));
        }
        if self.is_null(key) {
            return Ok(MapKeyHash::Value(2));
        }
        if let Some(id) = self.symbol_id(key) {
            return Ok(MapKeyHash::Value(mix_u64(5, u64::from(id))));
        }
        if let Some(bi) = self.as_bigint(key) {
            return Ok(MapKeyHash::Value(mix_u64(6, bi.fnv_hash())));
        }
        if let Some(cell) = key.cell {
            let obj = self.scope.get(cell).map_err(fail_gc)?;
            // Only unboxed `(KIND_STRING, false, false)` cells are primitive
            // strings; boxed `new String(...)` wrappers key by object identity
            // (ECMA-262 §7.2.11 SameValueZero).
            if matches!(
                (obj.kind, obj.derived, obj.extensible),
                (KIND_STRING, false, false)
            ) {
                let mut h = (FNV_OFFSET ^ 7).wrapping_mul(FNV_PRIME);
                let units = obj.code_units_slice();
                if !units.is_empty() {
                    for &u in units {
                        h = (h ^ u64::from(u & 0xff)).wrapping_mul(FNV_PRIME);
                        h = (h ^ u64::from(u >> 8)).wrapping_mul(FNV_PRIME);
                    }
                } else if obj.text.is_ascii() {
                    for &b in obj.text.as_bytes() {
                        h = (h ^ u64::from(b)).wrapping_mul(FNV_PRIME);
                        h = h.wrapping_mul(FNV_PRIME);
                    }
                } else {
                    for u in obj.text.encode_utf16() {
                        h = (h ^ u64::from(u & 0xff)).wrapping_mul(FNV_PRIME);
                        h = (h ^ u64::from(u >> 8)).wrapping_mul(FNV_PRIME);
                    }
                }
                return Ok(MapKeyHash::Value(h));
            }
            return Ok(MapKeyHash::Object(cell.compressed().raw()));
        }
        Ok(MapKeyHash::Value(0))
    }

    fn map_find(
        &mut self,
        cell: Gc<'gc, JsCell>,
        key: Val<'gc>,
    ) -> Result<Option<usize>, Fail<'gc>> {
        const HASH_THRESHOLD: usize = 16;
        let key = self.canonicalize_keyed_key(key);
        let len = self.scope.get(cell).map_err(fail_gc)?.entries_slice().len();
        if len < HASH_THRESHOLD {
            for index in 0..len {
                let empty = self
                    .scope
                    .get(cell)
                    .map_err(fail_gc)?
                    .entries_slice()
                    .get(index)
                    .is_some_and(|entry| entry.empty);
                if empty {
                    continue;
                }
                let found = self.map_slot(cell, index, true)?;
                if self.same_value_zero(found, key)? {
                    return Ok(Some(index));
                }
            }
            return Ok(None);
        }
        let (indexed_len, needs_reset) = {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            match object
                .extra
                .as_deref()
                .and_then(|e| e.entry_index.as_deref())
            {
                Some(idx) if idx.indexed_len <= len => (idx.indexed_len, false),
                Some(_) => (0, true),
                None => (0, false),
            }
        };
        let gc_epoch = self.gc_epoch;
        if indexed_len < len || needs_reset {
            let start = if needs_reset { 0 } else { indexed_len };
            let mut new_hashes = Vec::with_capacity(len.saturating_sub(start));
            for index in start..len {
                let empty = self
                    .scope
                    .get(cell)
                    .map_err(fail_gc)?
                    .entries_slice()
                    .get(index)
                    .is_some_and(|entry| entry.empty);
                if empty {
                    continue;
                }
                let slot_key = self.map_slot(cell, index, true)?;
                let hash = self.map_key_hash(slot_key)?;
                new_hashes.push((index, hash));
            }
            self.scope
                .mutate_cell_payload(cell, |object| {
                    let extra = object.extra_mut();
                    let idx = extra
                        .entry_index
                        .get_or_insert_with(|| Box::new(crate::cell::MapHashIndex::default()));
                    if needs_reset {
                        idx.value_buckets.clear();
                        idx.object_indices.clear();
                        idx.object_buckets.clear();
                        idx.object_epoch = gc_epoch;
                    } else if idx.object_indices.is_empty() {
                        idx.object_epoch = gc_epoch;
                    }
                    for (index, hash) in new_hashes {
                        match hash {
                            MapKeyHash::Value(h) => {
                                idx.value_buckets.entry(h).or_default().push(index);
                            }
                            MapKeyHash::Object(raw) => {
                                idx.object_indices.push(index);
                                if idx.object_epoch == gc_epoch {
                                    idx.object_buckets.insert(raw, index);
                                }
                            }
                        }
                    }
                    idx.indexed_len = len;
                })
                .map_err(fail_gc)?;
        }
        let key_hash = self.map_key_hash(key)?;
        match key_hash {
            MapKeyHash::Value(h) => {
                let candidates: Vec<usize> = {
                    let object = self.scope.get(cell).map_err(fail_gc)?;
                    object
                        .extra
                        .as_deref()
                        .and_then(|e| e.entry_index.as_deref())
                        .and_then(|idx| idx.value_buckets.get(&h))
                        .cloned()
                        .unwrap_or_default()
                };
                for index in candidates {
                    let empty = self
                        .scope
                        .get(cell)
                        .map_err(fail_gc)?
                        .entries_slice()
                        .get(index)
                        .is_none_or(|entry| entry.empty);
                    if empty {
                        continue;
                    }
                    let found = self.map_slot(cell, index, true)?;
                    if self.same_value_zero(found, key)? {
                        return Ok(Some(index));
                    }
                }
                Ok(None)
            }
            MapKeyHash::Object(raw) => {
                let needs_obj_rebuild = {
                    let object = self.scope.get(cell).map_err(fail_gc)?;
                    object
                        .extra
                        .as_deref()
                        .and_then(|e| e.entry_index.as_deref())
                        .is_some_and(|idx| {
                            !idx.object_indices.is_empty() && idx.object_epoch != gc_epoch
                        })
                };
                if needs_obj_rebuild {
                    self.scope
                        .mutate_cell_payload(cell, |object| {
                            if let Some(extra) = &mut object.extra
                                && let Some(idx) = extra.entry_index.as_mut()
                            {
                                idx.object_buckets.clear();
                                idx.object_indices.retain(|&entry_idx| {
                                    let Some(entry) = extra.entries.get(entry_idx) else {
                                        return false;
                                    };
                                    if entry.empty {
                                        return false;
                                    }
                                    let ptr_raw = entry.key.edge.raw().raw();
                                    if ptr_raw != 0 {
                                        idx.object_buckets.insert(ptr_raw, entry_idx);
                                    }
                                    true
                                });
                                idx.object_epoch = gc_epoch;
                            }
                        })
                        .map_err(fail_gc)?;
                }
                let candidate = {
                    let object = self.scope.get(cell).map_err(fail_gc)?;
                    object
                        .extra
                        .as_deref()
                        .and_then(|e| e.entry_index.as_deref())
                        .and_then(|idx| idx.object_buckets.get(&raw).copied())
                };
                if let Some(index) = candidate {
                    let empty = self
                        .scope
                        .get(cell)
                        .map_err(fail_gc)?
                        .entries_slice()
                        .get(index)
                        .is_none_or(|entry| entry.empty);
                    if !empty {
                        let found = self.map_slot(cell, index, true)?;
                        if self.same_value_zero(found, key)? {
                            return Ok(Some(index));
                        }
                    }
                }
                Ok(None)
            }
        }
    }

    /// Appends one `(key, value)` record to a `Map` or `Set` cell using O(1)
    /// per-field write barriers (`mutate_cell_field`) rather than O(size)
    /// whole-cell tracing (`mutate_cell`).
    fn map_push_entry(
        &mut self,
        cell: Gc<'gc, JsCell>,
        key: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        let index = self
            .scope
            .mutate_cell_payload(cell, |object| {
                let entries = &mut object.extra_mut().entries;
                let idx = entries.len();
                entries.push(MapEntry {
                    key: Slot::undef(),
                    value: Slot::undef(),
                    empty: false,
                });
                idx
            })
            .map_err(fail_gc)?;
        self.scope
            .mutate_cell_field(
                cell,
                |object| map_entry_edge(object, index, true),
                |object, token| {
                    if let Some(extra) = &mut object.extra
                        && let Some(entry) = extra.entries.get_mut(index)
                    {
                        write_slot(token, &mut entry.key, key);
                    }
                },
            )
            .map_err(fail_gc)?;
        self.scope
            .mutate_cell_field(
                cell,
                |object| map_entry_edge(object, index, false),
                |object, token| {
                    if let Some(extra) = &mut object.extra
                        && let Some(entry) = extra.entries.get_mut(index)
                    {
                        write_slot(token, &mut entry.value, value);
                    }
                },
            )
            .map_err(fail_gc)?;
        Ok(())
    }

    /// Tombstones one `Map` or `Set` record at `index` using O(1) per-field
    /// write barriers and updates the lazy hash index if present.
    fn map_clear_entry(
        &mut self,
        cell: Gc<'gc, JsCell>,
        index: usize,
        key_hash: MapKeyHash,
    ) -> Result<(), Fail<'gc>> {
        self.scope
            .mutate_cell_field(
                cell,
                |object| map_entry_edge(object, index, true),
                |object, token| {
                    if let Some(extra) = &mut object.extra
                        && let Some(entry) = extra.entries.get_mut(index)
                    {
                        write_slot(token, &mut entry.key, Val::undef());
                    }
                },
            )
            .map_err(fail_gc)?;
        self.scope
            .mutate_cell_field(
                cell,
                |object| map_entry_edge(object, index, false),
                |object, token| {
                    if let Some(extra) = &mut object.extra {
                        if let Some(entry) = extra.entries.get_mut(index) {
                            write_slot(token, &mut entry.value, Val::undef());
                            entry.empty = true;
                        }
                        if let Some(idx) = extra.entry_index.as_mut() {
                            remove_from_map_index(idx, index, key_hash);
                        }
                    }
                },
            )
            .map_err(fail_gc)?;
        Ok(())
    }

    pub(crate) fn map_slot(
        &mut self,
        cell: Gc<'gc, JsCell>,
        index: usize,
        key: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (imm, raw) = {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            let Some(entry) = object.entries_slice().get(index) else {
                return Ok(Val::undef());
            };
            let slot = if key { &entry.key } else { &entry.value };
            (slot.imm, slot.edge.raw().raw())
        };
        self.read_edge(cell, imm, raw, move |object| {
            match object.entries_slice().get(index) {
                Some(entry) if key => &entry.key.edge,
                Some(entry) => &entry.value.edge,
                None => &object.proto,
            }
        })
    }

    /// Legacy `RegExp.prototype.compile` (ECMA-262 §B.2.4.1): reinitializes
    /// the receiver in place — pattern and flags replace the stored source
    /// exactly as construction would, and lastIndex resets to zero.
    /// `IsRegExp` (ECMA-262 §22.2.2.3): the `Symbol.match` property decides
    /// when present — reading it runs user code — and only its absence falls
    /// back to the internal brand.
    pub(crate) fn is_regexp_spec(&mut self, val: Val<'gc>) -> Result<bool, Fail<'gc>> {
        if !self.is_object(val)? {
            return Ok(false);
        }
        let marker = self.get(val, PKey::Sym(crate::native::SYM_MATCH), val)?;
        if !self.is_undefined(marker) {
            return self.to_boolean(marker);
        }
        self.is_regexp(val)
    }

    /// Sets the `JSON.rawJSON` brand on the object cell.
    pub(crate) fn mutate_raw_json_brand(
        &mut self,
        val: Val<'gc>,
        on: bool,
    ) -> Result<(), Fail<'gc>> {
        let Some(cell) = val.cell else {
            return Ok(());
        };
        self.scope
            .mutate_cell_payload(cell, |object| object.raw_json = on)
            .map_err(fail_gc)
    }

    /// `JSON.isRawJSON`'s brand test.
    pub(crate) fn has_raw_json_brand(&mut self, val: Val<'gc>) -> Result<bool, Fail<'gc>> {
        let Some(cell) = val.cell else {
            return Ok(false);
        };
        let object = self.scope.get(cell).map_err(fail_gc)?;
        Ok(object.raw_json)
    }

    pub(crate) fn regexp_compile_method(
        &mut self,
        this: Val<'gc>,
        pattern: Val<'gc>,
        flags: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !self.is_regexp(this)? {
            return Err(self.type_error("RegExp.prototype.compile requires a RegExp receiver"));
        }
        // ECMA-262 §B.2.5.1: the receiver must be an instance created by this
        // realm's %RegExp% constructor. Subclasses and cross-realm instances
        // throw, using the compile function's own realm for the TypeError.
        if let Some(cell) = this.cell {
            let subclass = self.scope.get(cell).map_err(fail_gc)?.derived;
            let created = self
                .scope
                .read_field(cell, |object| &object.realm)
                .map_err(fail_gc)?
                .unwrap_or(self.global);
            let here = self.active_realm_global()?;
            if subclass || created != here {
                return Err(
                    self.type_error("RegExp.prototype.compile requires a RegExp from this realm")
                );
            }
        }
        let (source, flag_text, units) = if self.is_regexp(pattern)? {
            if !self.is_undefined(flags) {
                return Err(
                    self.type_error("Cannot supply flags when compiling a RegExp from another")
                );
            }
            let (source, flag_text) = self.regexp_source(pattern)?;
            let units = self.regexp_original_units(pattern)?;
            (source, flag_text, units)
        } else {
            let source = if self.is_undefined(pattern) {
                String::new()
            } else {
                self.to_string(pattern)?
            };
            let flag_text = if self.is_undefined(flags) {
                String::new()
            } else {
                self.to_string(flags)?
            };
            (source, flag_text, None)
        };
        self.regex_cache
            .get(&source, &flag_text)
            .map_err(|err| self.source_error(err.is_stack_exhausted(), &err.to_string()))?;
        let Some(cell) = this.cell else {
            return Err(host("regexp missing"));
        };
        let units = units.unwrap_or_default();
        self.scope
            .mutate_cell(cell, |object, _| {
                object.text.clone_from(&source);
                let extra = object.extra_mut();
                extra.flags.clone_from(&flag_text);
                extra.code_units.clone_from(&units);
            })
            .map_err(fail_gc)?;
        // The lastIndex reset is a strict `[[Set]]` (ECMA-262 §B.2.4.1) — a
        // non-writable own property throws *after* the source and flags have
        // already been replaced.
        self.set(
            this,
            PKey::Str("lastIndex".into()),
            Val::number(0.0),
            this,
            true,
        )?;
        Ok(this)
    }

    /// `RegExpBuiltinExec` (ECMA-262 §22.2.7.2), the builtin matcher behind
    /// `exec`, `test`, and `RegExpExec`.
    ///
    /// `lastIndex` is observable here: step 4 reads it through `Get` +
    /// `ToLength` even for a regexp that is neither global nor sticky, and
    /// every write is a strict `Set`, so a frozen `lastIndex` aborts the
    /// operation with a `TypeError` instead of being silently ignored.
    ///
    /// The subject arrives as exact UTF-16 code units: a String value may hold
    /// an unpaired surrogate, which no `&str` can represent (ECMA-262 §6.1.4).
    pub(crate) fn regexp_test(
        &mut self,
        re: Val<'gc>,
        units: &[u16],
    ) -> Result<Option<ReMatch>, Fail<'gc>> {
        let compiled = self.compiled_regexp(re)?;
        let flag = compiled.flags();
        let length = units.len();
        let last_index_val = self.get_str(re, "lastIndex")?;
        let mut last_index = self.to_length(last_index_val)?;
        let advancing = flag.global || flag.sticky;
        if !advancing {
            last_index = 0.0;
        }
        // Step 12.a: a cursor beyond the input fails without attempting a match.
        if last_index > length as f64 {
            if advancing {
                self.set_str(re, "lastIndex", Val::number(0.0), true)?;
            }
            return Ok(None);
        }
        let from = last_index as usize;
        match compiled
            .exec_units(units, from, false)
            .map_err(|err| self.match_error(&err))?
        {
            Some(item) => {
                let matched = to_rematch(&item, &compiled);
                if advancing {
                    let end = u32::try_from(item.end).unwrap_or(u32::MAX);
                    self.set_str(re, "lastIndex", Val::number(f64::from(end)), true)?;
                }
                self.note_match(&matched.groups, units, item.start, item.end)?;
                Ok(Some(matched))
            }
            None => {
                // Step 12.a.i resets the cursor once the scan runs past the end;
                // a sticky failure (step 12.c.i) resets it immediately. Both
                // end at zero, and a non-advancing regexp is never written.
                if advancing {
                    self.set_str(re, "lastIndex", Val::number(0.0), true)?;
                }
                Ok(None)
            }
        }
    }

    pub(crate) fn regexp_exec_at(
        &mut self,
        re: Val<'gc>,
        units: &[u16],
        from: usize,
        _force_sticky: bool,
    ) -> Result<Option<ReMatch>, Fail<'gc>> {
        let compiled = self.compiled_regexp(re)?;
        let found = compiled
            .exec_units(units, from, false)
            .map_err(|err| self.match_error(&err))?;
        Ok(found.as_ref().map(|item| to_rematch(item, &compiled)))
    }

    /// The compiled program for a RegExp receiver.
    ///
    /// `[[OriginalSource]]` and `[[OriginalFlags]]` only change through
    /// construction and `RegExp.prototype.compile`, which both compile
    /// eagerly; execution therefore reuses the cached automaton for the
    /// receiver's current text instead of rebuilding it per call.
    fn compiled_regexp(&mut self, re: Val<'gc>) -> Result<std::rc::Rc<RegExp>, Fail<'gc>> {
        if !self.is_regexp(re)? {
            return Err(self.type_error("Not a RegExp"));
        }
        let Some(cell) = re.cell else {
            return Err(host("regexp missing"));
        };
        let lookup = {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            self.regex_cache.get(&object.text, object.flags_str())
        };
        lookup.map_err(|err| self.source_error(err.is_stack_exhausted(), &err.to_string()))
    }

    pub(crate) fn regexp_source(&mut self, re: Val<'gc>) -> Result<(String, String), Fail<'gc>> {
        let (source, flags) = self.regexp_parts(re)?;
        Ok((source, flags))
    }

    pub(crate) fn regexp_flags(&mut self, re: Val<'gc>) -> Result<String, Fail<'gc>> {
        Ok(self.regexp_parts(re)?.1)
    }

    /// `RegExpCreate` as the string consumers use it (ECMA-262 §22.2.5.1
    /// steps 2-5 shape): a regexp argument is recompiled from its own source
    /// and flags; anything else stringifies into a fresh unflagged pattern.
    pub(crate) fn regexp_create_from(&mut self, pattern: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        if self.is_regexp(pattern)? {
            let (source, flags) = self.regexp_source(pattern)?;
            return match self.regexp_original_units(pattern)? {
                Some(units) => self.new_regexp_units(&source, &units, &flags),
                None => self.new_regexp(&source, &flags),
            };
        }
        let source = if self.is_undefined(pattern) {
            String::new()
        } else {
            self.to_string(pattern)?
        };
        self.new_regexp(&source, "")
    }

    /// `regexp_create_from` with an explicit flag override for the
    /// matchAll fallback path, which always constructs global patterns.
    pub(crate) fn regexp_create_from_with_flags(
        &mut self,
        pattern: Val<'gc>,
        flags: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if self.is_regexp(pattern)? {
            let (source, _) = self.regexp_source(pattern)?;
            return match self.regexp_original_units(pattern)? {
                Some(units) => self.new_regexp_units(&source, &units, flags),
                None => self.new_regexp(&source, flags),
            };
        }
        let source = if self.is_undefined(pattern) {
            String::new()
        } else {
            self.to_string(pattern)?
        };
        self.new_regexp(&source, flags)
    }

    /// The `JSON.stringify` gap conversion (ECMA-262 §25.5.2 steps 4-7):
    /// boxed numbers and strings unbox first, the numeric count clamps to
    /// the integer range 1-10 with everything below one empty, and a string
    /// gap truncates to ten code units.
    pub(crate) fn json_gap(&mut self, space: Val<'gc>) -> Result<String, Fail<'gc>> {
        let mut space = space;
        if let Some(cell) = space.cell {
            let kind = self.kind(cell)?;
            // The brand check reads the internal slot, but the conversion is
            // the ordinary ToNumber/ToString — an overridden valueOf decides.
            if self.flags(cell)?.0 {
                if kind == crate::cell::KIND_NUMBER {
                    let number = self.to_number(space)?;
                    space = Val::number(number);
                } else if kind == KIND_STRING {
                    let text = self.to_string(space)?;
                    space = self.new_string(&text)?;
                }
            }
        }
        if let Some(n) = self.as_number(space) {
            if !n.is_finite() || n < 1.0 {
                return Ok(String::new());
            }
            let count = n.floor().min(10.0) as usize;
            return Ok(" ".repeat(count));
        }
        if let Some(text) = self.primitive_string(space)? {
            return Ok(text.chars().take(10).collect());
        }
        Ok(String::new())
    }

    /// `InternalizeJSONProperty` (ECMA-262 §25.5.1.1): post-order reviver
    /// walk — children internalize before their holder's own reviver call,
    /// an undefined result deletes the property, anything else replaces it
    /// through an ordinary data definition.
    pub(crate) fn json_internalize(
        &mut self,
        holder: Val<'gc>,
        key: &str,
        reviver: Val<'gc>,
        spans: &std::collections::HashMap<(u32, String), (String, u64)>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.check_stack()?;
        let value = self.get_str(holder, key)?;
        if self.is_object(value)? {
            if self.is_array(value)? {
                let len = value::to_uint32(self.length_of(value)?);
                for index in 0..len {
                    let name = index.to_string();
                    let item = self.json_internalize(value, &name, reviver, spans)?;
                    // Elements write through their canonical index key — the
                    // string form would miss the array element storage.
                    if self.is_undefined(item) {
                        self.delete(value, PKey::Index(index), false)?;
                    } else {
                        self.create_data_property(value, &PKey::Index(index), item)?;
                    }
                }
            } else {
                let keys = self.own_keys(value, true)?;
                for name in keys {
                    let item = self.json_internalize(value, &name, reviver, spans)?;
                    if self.is_undefined(item) {
                        self.delete(value, PKey::Str(name.as_str().into()), false)?;
                    } else {
                        self.create_data_property(value, &PKey::Str(name.into()), item)?;
                    }
                }
            }
        }
        let key_val = self.new_string(key)?;
        // proposal-json-parse-with-source: the reviver's third argument is a
        // plain object carrying the verbatim `source` slice for primitive
        // values and no own properties at all for objects and arrays.
        let context = self.new_object()?;
        if !self.is_object(value)? {
            if let Some(cell) = holder.cell {
                // The source slice belongs to the value exactly as parsed —
                // a reviver that already replaced the slot with a different
                // primitive breaks the association, so the bit identity of the
                // current value must match the parse-time original.
                if let Some((source, original_bits)) =
                    spans.get(&(cell.compressed().raw(), key.to_owned()))
                {
                    if *original_bits == value.raw_bits() {
                        let source_val = self.new_string(source)?;
                        self.create_data_property_or_throw(
                            context,
                            &PKey::Str("source".into()),
                            source_val,
                        )?;
                    }
                }
            }
        }
        self.call_value(reviver, holder, &[key_val, value, context], CallMode::Call)
    }

    /// `RegExpExec` (ECMA-262 §22.2.7.1): the overridable dispatch point for
    /// every regexp consumer — a callable own or inherited `exec` decides,
    /// otherwise the builtin runs after the brand check.
    ///
    /// `text` is the subject in exact UTF-16 code units; the custom-`exec`
    /// argument is rebuilt from them so an unpaired surrogate survives the
    /// call (ECMA-262 §6.1.4).
    pub(crate) fn regexp_exec_abstract(
        &mut self,
        rx: Val<'gc>,
        text: &[u16],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let exec = self.get_str(rx, "exec")?;
        if self.is_callable(exec)? {
            let text_val = self.new_string_units(text)?;
            let result = self.call_value(exec, rx, &[text_val], CallMode::Call)?;
            // Step 5.c: anything but an Object or Null is a TypeError. A
            // primitive string is a cell but still not an Object.
            if !self.is_object(result)? && !self.is_null(result) {
                return Err(self.type_error("RegExp exec must return an object or null"));
            }
            return Ok(result);
        }
        let Some(cell) = rx.cell else {
            return Err(self.type_error("RegExpExec requires a RegExp receiver"));
        };
        if self.kind(cell)? != KIND_REGEXP {
            return Err(self.type_error("RegExpExec requires a RegExp receiver"));
        }
        let has_indices = self.regexp_parts(rx)?.1.contains('d');
        match self.regexp_test(rx, text)? {
            None => Ok(Val::null()),
            Some(found) => self.regexp_result_flagged(text, &found, has_indices),
        }
    }

    /// `RegExp.prototype [Symbol.match]` (ECMA-262 §22.2.6.8): non-global
    /// regexps answer a single exec result; global regexps iterate lastIndex,
    /// advancing past empty matches, and collect the matched substrings.
    ///
    /// The empty-match step advances through `AdvanceStringIndex` with
    /// `fullUnicode`, so a `u` (or `v`) pattern never restarts inside a
    /// surrogate pair.
    pub(crate) fn regexp_sym_match(
        &mut self,
        this: Val<'gc>,
        string: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !self.is_object(this)? {
            return Err(self.type_error("Symbol.match requires an object receiver"));
        }
        let units = self.string_units(string)?;
        let flags_val = self.get_str(this, "flags")?;
        let flags = self.to_string(flags_val)?;
        if !flags.contains('g') {
            return self.regexp_exec_abstract(this, &units);
        }
        // `v` implies the same code-point stepping as `u` even though the
        // `unicode` accessor reports false for it (§22.2.7.3 AdvanceStringIndex
        // is called with HasEitherUnicodeFlag).
        let unicode_val = self.get_str(this, "unicode")?;
        let unicode = self.to_boolean(unicode_val)? || flags.contains('v');
        let zero = Val::number(0.0);
        self.set_str(this, "lastIndex", zero, true)?;
        let result_array = self.new_array()?;
        let mut count = 0u32;
        let mut iterations = 0u64;
        loop {
            iterations += 1;
            if iterations > 1_000_000 {
                return Err(self.type_error("match iteration limit"));
            }
            let item = self.regexp_exec_abstract(this, &units)?;
            if item.cell.is_none() {
                return if count == 0 {
                    Ok(Val::null())
                } else {
                    Ok(result_array)
                };
            }
            let matched = self.get_str(item, "0")?;
            self.create_data_index(result_array, count, matched)?;
            if self.string_units(matched)?.is_empty() {
                let last = self.get_str(this, "lastIndex")?;
                let this_index = self.to_length(last)? as usize;
                let next = advance_string_index(&units, this_index, unicode);
                self.set_str(this, "lastIndex", Val::number(next as f64), true)?;
            }
            count += 1;
        }
    }

    /// `GetSubstitution` (ECMA-262 §22.1.3.13.1) for the string-replacement
    /// path: expands every `$` pattern — `$$`, `$&`, prefix/suffix, and
    /// numeric captures with the two-digit lookahead rule. Named-capture
    /// expansion is absent because the regex engine has no named groups yet.
    ///
    /// Subject, match, captures, and the replacement template all travel as
    /// exact UTF-16 code units and the result is assembled in the same units,
    /// so an unpaired surrogate is copied through instead of lossily replaced
    /// (ECMA-262 §6.1.4).
    pub(crate) fn get_substitution(
        &mut self,
        matched: &[u16],
        whole: &[u16],
        position: usize,
        groups: &[Option<Vec<u16>>],
        replace_string: &[u16],
        named: Option<Val<'gc>>,
    ) -> Result<Vec<u16>, Fail<'gc>> {
        let mut out: Vec<u16> = Vec::new();
        let mut index = 0;
        while index < replace_string.len() {
            let unit = replace_string[index];
            if unit != u16::from(b'$') {
                out.push(unit);
                index += 1;
                continue;
            }
            let next = replace_string.get(index + 1).copied();
            match next {
                Some(next) if next == u16::from(b'$') => {
                    out.push(u16::from(b'$'));
                    index += 2;
                }
                Some(next) if next == u16::from(b'&') => {
                    out.extend_from_slice(matched);
                    index += 2;
                }
                Some(next) if next == u16::from(b'`') => {
                    let head = position.min(whole.len());
                    out.extend_from_slice(&whole[..head]);
                    index += 2;
                }
                Some(next) if next == u16::from(b'\'') => {
                    let tail = position.saturating_add(matched.len()).min(whole.len());
                    out.extend_from_slice(&whole[tail..]);
                    index += 2;
                }
                Some(next) if next == u16::from(b'<') && named.is_some() => {
                    // `$<name>` — scan to the closing `>`; a missing close or
                    // an unknown capture name leaves the text literal per
                    // ECMA-262 §22.1.3.17 GetSubstitution step 11.
                    let mut close = index + 2;
                    while close < replace_string.len() && replace_string[close] != u16::from(b'>') {
                        close += 1;
                    }
                    if close < replace_string.len() {
                        let name = String::from_utf16_lossy(&replace_string[index + 2..close]);
                        let value = self.get_str(named.unwrap_or(Val::undef()), &name)?;
                        if !self.is_undefined(value) {
                            let text = self.string_units(value)?;
                            out.extend_from_slice(&text);
                        }
                        index = close + 1;
                    } else {
                        out.push(u16::from(b'$'));
                        index += 1;
                    }
                }
                Some(next) if (u16::from(b'0')..=u16::from(b'9')).contains(&next) => {
                    // ECMA-262 §22.1.3.17.1 GetSubstitution: the scan takes a
                    // second digit when present and the two-digit number —
                    // leading zero included — wins when it names a real
                    // capture (`$01` is capture 1). Otherwise the one-digit
                    // form applies, and when neither names a capture the
                    // scanned characters are literal output. Capture 0 never
                    // exists, which makes `$0` and `$00` literal.
                    let first = u32::from(next) - u32::from(b'0');
                    let second = replace_string
                        .get(index + 2)
                        .copied()
                        .filter(|digit| (u16::from(b'0')..=u16::from(b'9')).contains(digit));
                    let two = second.map(|digit| first * 10 + (u32::from(digit) - u32::from(b'0')));
                    let count = u32::try_from(groups.len()).unwrap_or(u32::MAX);
                    if let Some(nn) = two.filter(|nn| *nn >= 1 && *nn <= count) {
                        if let Some(Some(text)) =
                            usize::try_from(nn - 1).ok().and_then(|i| groups.get(i))
                        {
                            out.extend_from_slice(text);
                        }
                        index += 3;
                    } else if first >= 1 && first <= count {
                        if let Some(Some(text)) =
                            usize::try_from(first - 1).ok().and_then(|i| groups.get(i))
                        {
                            out.extend_from_slice(text);
                        }
                        index += 2;
                    } else {
                        out.push(u16::from(b'$'));
                        out.push(u16::from(b'0') + u16::try_from(first).unwrap_or(0));
                        if let Some(digit) = second {
                            out.push(digit);
                        }
                        index += if second.is_some() { 3 } else { 2 };
                    }
                }
                _ => {
                    out.push(u16::from(b'$'));
                    index += 1;
                }
            }
        }
        Ok(out)
    }

    /// `RegExp.prototype [Symbol.replace]` (ECMA-262 §22.2.6.10): collects
    /// every match through the overridable RegExpExec first — observing
    /// lastIndex advancement for empty global matches — then composes the
    /// output with function or substitution-string replacements, reading
    /// captures back off the result objects.
    pub(crate) fn regexp_sym_replace(
        &mut self,
        this: Val<'gc>,
        string: Val<'gc>,
        replace: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !self.is_object(this)? {
            return Err(self.type_error("Symbol.replace requires an object receiver"));
        }
        self.with_native_roots(|vm| {
            let this = vm.root_native(this);
            let string = vm.root_native(string);
            let replace = vm.root_native(replace);
            let units = vm.string_units(string.get(vm))?;
            let length_s = units.len();
            let functional = vm.is_callable(replace.get(vm))?;
            let replace_string = if functional {
                Vec::new()
            } else {
                vm.string_units(replace.get(vm))?
            };
            let flags_val = vm.get_str(this.get(vm), "flags")?;
            let flags = vm.to_string(flags_val)?;
            let global = flags.contains('g');
            let unicode_val = vm.get_str(this.get(vm), "unicode")?;
            let unicode = global && (vm.to_boolean(unicode_val)? || flags.contains('v'));
            if global {
                vm.set_str(this.get(vm), "lastIndex", Val::number(0.0), true)?;
            }
            // Match result objects and capture values live in native vectors
            // across allocation and user callbacks; publish each as a native
            // root rather than a bare Val that a moving collection can stale.
            let mut results: Vec<crate::exec::NativeRoot<'gc>> = Vec::new();
            let mut iterations = 0u64;
            loop {
                iterations += 1;
                if iterations > 1_000_000 {
                    return Err(vm.type_error("replace iteration limit"));
                }
                let item = vm.regexp_exec_abstract(this.get(vm), &units)?;
                if item.cell.is_none() {
                    break;
                }
                let item = vm.root_native(item);
                results.push(item);
                if !global {
                    break;
                }
                let matched = vm.get_str(item.get(vm), "0")?;
                if vm.string_units(matched)?.is_empty() {
                    let last = vm.get_str(this.get(vm), "lastIndex")?;
                    let this_index = vm.to_length(last)? as usize;
                    let next = advance_string_index(&units, this_index, unicode);
                    vm.set_str(this.get(vm), "lastIndex", Val::number(next as f64), true)?;
                }
            }
            let mut accumulated: Vec<u16> = Vec::new();
            let mut next_position = 0usize;
            for item in results {
                let item = item.get(vm);
                let len_val = vm.get_str(item, "length")?;
                let result_len = vm.to_number(len_val)?.max(1.0);
                let captures = result_len as usize - 1;
                let matched_val = vm.get_str(item, "0")?;
                let matched = vm.string_units(matched_val)?;
                let position_val = vm.get_str(item, "index")?;
                let position_raw = vm.to_number(position_val)?;
                let position = position_raw.max(0.0).min(length_s as f64) as usize;
                let mut capture_vals: Vec<crate::exec::NativeRoot<'gc>> = Vec::new();
                let mut capture_texts: Vec<Option<Vec<u16>>> = Vec::new();
                for index in 1..=captures {
                    let cap = vm.get_str(item, &index.to_string())?;
                    let cap = vm.root_native(cap);
                    let cap_value = cap.get(vm);
                    if vm.is_undefined(cap_value) {
                        capture_vals.push(cap);
                        capture_texts.push(None);
                    } else {
                        let text = vm.string_units(cap_value)?;
                        capture_texts.push(Some(text));
                        capture_vals.push(cap);
                    }
                }
                let groups = vm.get_str(item, "groups")?;
                let named_val = vm.root_native(groups);
                let named_value = named_val.get(vm);
                let has_named = !vm.is_undefined(named_value);
                let replacement = if functional {
                    let matched_arg_value = vm.new_string_units(&matched)?;
                    let matched_arg = vm.root_native(matched_arg_value);
                    let units_arg_value = vm.new_string_units(&units)?;
                    let units_arg = vm.root_native(units_arg_value);
                    let mut args = vec![matched_arg.get(vm)];
                    args.extend(capture_vals.iter().map(|root| root.get(vm)));
                    args.push(Val::number(position as f64));
                    args.push(units_arg.get(vm));
                    // ECMA-262 §22.2.6.10 step 16: when the match carries named
                    // captures the groups object is the replacer's final argument.
                    if has_named {
                        args.push(named_val.get(vm));
                    }
                    let called =
                        vm.call_value(replace.get(vm), Val::undef(), &args, CallMode::Call)?;
                    vm.string_units(called)?
                } else {
                    // Step 14.l.i: a substitution string coerces the named captures
                    // through `ToObject` before any `$<name>` expansion, so a
                    // `groups` value that cannot be boxed throws here.
                    let named = if has_named {
                        let object = vm.to_object(named_value)?;
                        Some(vm.root_native(object))
                    } else {
                        None
                    };
                    vm.get_substitution(
                        &matched,
                        &units,
                        position,
                        &capture_texts,
                        &replace_string,
                        named.map(|root| root.get(vm)),
                    )?
                };
                if position >= next_position {
                    let head = next_position.min(length_s);
                    accumulated.extend_from_slice(&units[head..position]);
                    accumulated.extend_from_slice(&replacement);
                    next_position = position.saturating_add(matched.len());
                }
            }
            if next_position < length_s {
                accumulated.extend_from_slice(&units[next_position..]);
            }
            vm.new_string_units(&accumulated)
        })
    }

    /// `RegExp.prototype [Symbol.split]` (ECMA-262 §22.2.6.11): splits through
    /// a species-constructed sticky clone so subclassing and lastIndex never
    /// leak, inserting captures after every emitted segment.
    pub(crate) fn regexp_sym_split(
        &mut self,
        this: Val<'gc>,
        string: Val<'gc>,
        limit: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !self.is_object(this)? {
            return Err(self.type_error("Symbol.split requires an object receiver"));
        }
        let units = self.string_units(string)?;
        let size = units.len();
        // `SpeciesConstructor` (ECMA-262 §22.2.4.2): constructor lookup,
        // @@species override, falling back to the intrinsic RegExp.
        let ctor_val = self.get_str(this, "constructor")?;
        let species = if self.is_undefined(ctor_val) {
            self.get_str(self.global_val(), "RegExp")?
        } else {
            if !self.is_object(ctor_val)? {
                return Err(self.type_error("RegExp constructor is not an object"));
            }
            let sym_key = PKey::Sym(crate::native::SYM_SPECIES);
            let sp = self.get(ctor_val, sym_key, ctor_val)?;
            if self.is_undefined(sp) || self.is_null(sp) {
                self.get_str(self.global_val(), "RegExp")?
            } else {
                sp
            }
        };
        let flags_val = self.get_str(this, "flags")?;
        let flags = self.to_string(flags_val)?;
        let new_flags = if flags.contains('y') {
            flags.clone()
        } else {
            format!("{flags}y")
        };
        let flags_arg = self.new_string(&new_flags)?;
        let splitter = self.construct(species, vec![this, flags_arg])?;
        let out = self.new_array()?;
        let cap = if self.is_undefined(limit) {
            u32::MAX
        } else {
            let num = self.to_number(limit)?;
            value::to_uint32(num)
        };
        if cap == 0 {
            return Ok(out);
        }
        let mut length_a = 0u32;
        if size == 0 {
            let z = self.regexp_exec_abstract(splitter, &units)?;
            if z.cell.is_none() {
                let whole = self.new_string_units(&units)?;
                self.create_data_index(out, 0, whole)?;
            }
            return Ok(out);
        }
        // Step 9: `u` (or the equivalent `v`) makes the scan advance by code
        // point, exactly as the empty-match loops do elsewhere.
        let unicode_matching = flags.contains('u') || flags.contains('v');
        let mut p = 0usize;
        let mut q = 0usize;
        let mut iterations = 0u64;
        while q < size {
            iterations += 1;
            if iterations > 4_000_000 {
                return Err(self.type_error("split iteration limit"));
            }
            self.set_str(splitter, "lastIndex", Val::number(q as f64), true)?;
            let z = self.regexp_exec_abstract(splitter, &units)?;
            if z.cell.is_none() {
                q = advance_string_index(&units, q, unicode_matching);
                continue;
            }
            let last = self.get_str(splitter, "lastIndex")?;
            let end = self.to_length(last)?.min(size as f64) as usize;
            if end == p {
                q = advance_string_index(&units, q, unicode_matching);
                continue;
            }
            let from = p.min(size);
            let to = q.clamp(from, size);
            let seg_val = self.new_string_units(&units[from..to])?;
            self.create_data_index(out, length_a, seg_val)?;
            length_a += 1;
            if length_a == cap {
                return Ok(out);
            }
            p = end;
            let len_val = self.get_str(z, "length")?;
            let capture_count = (self.to_number(len_val)?.max(1.0) as usize).saturating_sub(1);
            for index in 1..=capture_count {
                let cap_val = self.get_str(z, &index.to_string())?;
                self.create_data_index(out, length_a, cap_val)?;
                length_a += 1;
                if length_a == cap {
                    return Ok(out);
                }
            }
            q = p;
        }
        let tail_val = self.new_string_units(&units[p.min(size)..])?;
        self.create_data_index(out, length_a, tail_val)?;
        Ok(out)
    }

    /// `RegExp.prototype [Symbol.matchAll]` (ECMA-262 §22.2.6.12): clones the
    /// regexp through the species constructor preserving flags and lastIndex,
    /// then answers a live string iterator over the clone.
    pub(crate) fn regexp_sym_match_all(
        &mut self,
        this: Val<'gc>,
        string: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !self.is_object(this)? {
            return Err(self.type_error("Symbol.matchAll requires an object receiver"));
        }
        let text_units = self.string_units(string)?;
        let ctor_val = self.get_str(this, "constructor")?;
        let species = if self.is_undefined(ctor_val) {
            self.get_str(self.global_val(), "RegExp")?
        } else {
            if !self.is_object(ctor_val)? {
                return Err(self.type_error("RegExp constructor is not an object"));
            }
            let sym_key = PKey::Sym(crate::native::SYM_SPECIES);
            let sp = self.get(ctor_val, sym_key, ctor_val)?;
            if self.is_undefined(sp) || self.is_null(sp) {
                self.get_str(self.global_val(), "RegExp")?
            } else {
                sp
            }
        };
        let flags_val = self.get_str(this, "flags")?;
        let flags = self.to_string(flags_val)?;
        let flags_arg = self.new_string(&flags)?;
        let matcher = self.construct(species, vec![this, flags_arg])?;
        // Steps 4-5: the caller's cursor is copied through `ToLength`, and the
        // write to the clone is a strict set.
        let last = self.get_str(this, "lastIndex")?;
        let last_num = self.to_length(last)?;
        self.set_str(matcher, "lastIndex", Val::number(last_num), true)?;
        let global = flags.contains('g');
        let unicode_val = self.get_str(this, "unicode")?;
        let full_unicode = self.to_boolean(unicode_val)? || flags.contains('v');
        let proto = self
            .kinded_iter_proto(
                "\u{200c}regexp-string-iterator-proto",
                "RegExp String Iterator",
            )?
            .cell()
            .unwrap_or(self.iter_proto);
        let clone_cell = matcher
            .cell
            .ok_or_else(|| host("matchAll clone without a cell"))?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ITER);
            cell.proto = token.field(proto);
            cell.target = token.field(clone_cell);
            cell.primitive_id = ITER_RE_MATCHALL;
            cell.number = if global { 1.0 } else { 0.0 };
            // The cursor lives in the clone's `lastIndex`; `iter_index` carries
            // the `fullUnicode` flag the matched-empty step advances by.
            cell.iter_index = u32::from(full_unicode);
            // The subject rides in the cell's exact code units; `text` keeps
            // its lossy display copy (ECMA-262 §6.1.4).
            cell.text = String::from_utf16_lossy(&text_units);
            cell.extra_mut().code_units = text_units;
            cell
        })?;
        Ok(Val::from_cell(cell))
    }

    /// The `CreateRegExpStringIterator` step (ECMA-262 §22.2.9.2.1): each
    /// advance runs RegExpExec on the clone — global matches advance past
    /// empty hits through the clone's own lastIndex, and non-global regexps
    /// yield exactly one result before finishing.
    pub(crate) fn regexp_iterator_step(
        &mut self,
        cell: Gc<'gc, JsCell>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (text, global, unicode) = {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            let units = if object.code_units_slice().is_empty() {
                utf16_units(&object.text)
            } else {
                object.code_units_slice().to_vec()
            };
            (units, object.number == 1.0, object.iter_index != 0)
        };
        let target = self
            .scope
            .read_field(cell, |object| &object.target)
            .map_err(fail_gc)?;
        let Some(target) = target else {
            self.finish_iter(cell)?;
            return self.iter_result(Val::undef(), true);
        };
        let rx = Val::from_cell(target);
        let result = self.regexp_exec_abstract(rx, &text)?;
        if result.cell.is_none() {
            self.finish_iter(cell)?;
            return self.iter_result(Val::undef(), true);
        }
        if !global {
            self.finish_iter(cell)?;
            return self.iter_result(result, false);
        }
        let matched = self.get_str(result, "0")?;
        if self.string_units(matched)?.is_empty() {
            let last = self.get_str(rx, "lastIndex")?;
            let this_index = self.to_length(last)? as usize;
            let next = advance_string_index(&text, this_index, unicode);
            self.set_str(rx, "lastIndex", Val::number(next as f64), true)?;
        }
        self.iter_result(result, false)
    }

    /// `RegExp.prototype [Symbol.search]` (ECMA-262 §22.2.6.9): runs one exec
    /// from the start while restoring the caller-visible lastIndex. The
    /// property is read before and after exec, and only a value that actually
    /// changed is written back.
    pub(crate) fn regexp_sym_search(
        &mut self,
        this: Val<'gc>,
        string: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !self.is_object(this)? {
            return Err(self.type_error("Symbol.search requires an object receiver"));
        }
        let units = self.string_units(string)?;
        let previous = self.get_str(this, "lastIndex")?;
        let zero = Val::number(0.0);
        if !self.same_value(previous, zero)? {
            self.set_str(this, "lastIndex", zero, true)?;
        }
        let result = self.regexp_exec_abstract(this, &units)?;
        let current = self.get_str(this, "lastIndex")?;
        if !self.same_value(current, previous)? {
            self.set_str(this, "lastIndex", previous, true)?;
        }
        if result.cell.is_none() {
            return Ok(Val::number(-1.0));
        }
        self.get_str(result, "index")
    }

    /// `String.prototype.matchAll` (ECMA-262 §22.1.3.15): regexps must be
    /// global — the check observes the flags getter — then delegation runs
    /// through the well-known method like the other string consumers.
    pub(crate) fn string_proto_match_all(
        &mut self,
        this: Val<'gc>,
        regexp: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if self.is_nullish(this) {
            return Err(self.type_error("String.prototype.matchAll requires a coercible receiver"));
        }
        if self.is_object(regexp)? {
            if self.is_regexp(regexp)? {
                let flags_val = self.get_str(regexp, "flags")?;
                let flags = self.to_string(flags_val)?;
                if !flags.contains('g') {
                    return Err(self.type_error("matchAll requires a global RegExp"));
                }
            }
            let sym_key = PKey::Sym(crate::native::SYM_MATCH_ALL);
            let method = self.get(regexp, sym_key, regexp)?;
            if !self.is_undefined(method) && !self.is_null(method) {
                if !self.is_callable(method)? {
                    return Err(self.type_error("Symbol.matchAll is not a function"));
                }
                return self.call_value(method, regexp, &[this], CallMode::Call);
            }
        }
        let text = self.to_string(this)?;
        let pattern = self.regexp_create_from_with_flags(regexp, "g")?;
        let sym_key = PKey::Sym(crate::native::SYM_MATCH_ALL);
        let method = self.get(pattern, sym_key, pattern)?;
        let text_val = self.new_string(&text)?;
        self.call_value(method, pattern, &[text_val], CallMode::Call)
    }

    /// `String.prototype.match` (ECMA-262 §22.1.3.12): delegates to the
    /// regexp's `Symbol.match` method, constructing a RegExp from the pattern
    /// when the argument is a plain string.
    pub(crate) fn string_proto_match(
        &mut self,
        this: Val<'gc>,
        regexp: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if self.is_nullish(this) {
            return Err(self.type_error("String.prototype.match requires a coercible receiver"));
        }
        if self.is_object(regexp)? {
            let sym_key = PKey::Sym(crate::native::SYM_MATCH);
            let method = self.get(regexp, sym_key, regexp)?;
            if !self.is_undefined(method) && !self.is_null(method) {
                if !self.is_callable(method)? {
                    return Err(self.type_error("Symbol.match is not a function"));
                }
                return self.call_value(method, regexp, &[this], CallMode::Call);
            }
        }
        let text = self.to_string(this)?;
        let pattern = self.regexp_create_from(regexp)?;
        let sym_key = PKey::Sym(crate::native::SYM_MATCH);
        let method = self.get(pattern, sym_key, pattern)?;
        let text_val = self.new_string(&text)?;
        self.call_value(method, pattern, &[text_val], CallMode::Call)
    }

    /// `String.prototype.search` (ECMA-262 §22.1.3.17): same delegation shape
    /// through the regexp's `Symbol.search` method.
    pub(crate) fn string_proto_search(
        &mut self,
        this: Val<'gc>,
        regexp: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if self.is_nullish(this) {
            return Err(self.type_error("String.prototype.search requires a coercible receiver"));
        }
        if self.is_object(regexp)? {
            let sym_key = PKey::Sym(crate::native::SYM_SEARCH);
            let method = self.get(regexp, sym_key, regexp)?;
            if !self.is_undefined(method) && !self.is_null(method) {
                if !self.is_callable(method)? {
                    return Err(self.type_error("Symbol.search is not a function"));
                }
                return self.call_value(method, regexp, &[this], CallMode::Call);
            }
        }
        let text = self.to_string(this)?;
        let pattern = self.regexp_create_from(regexp)?;
        let sym_key = PKey::Sym(crate::native::SYM_SEARCH);
        let method = self.get(pattern, sym_key, pattern)?;
        let text_val = self.new_string(&text)?;
        self.call_value(method, pattern, &[text_val], CallMode::Call)
    }

    /// `RegExp.prototype.flags` (ECMA-262 §22.2.6.4): deliberately generic —
    /// reads the flag properties off the receiver in spec order so subclasses
    /// and proxies observe overrides. `unicodeSets` only joins the string when
    /// `unicode` is absent, matching the mutually-exclusive flag grammar.
    pub(crate) fn regexp_flags_getter(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        if !self.is_object(this)? {
            return Err(self.type_error("RegExp.prototype.flags requires an object receiver"));
        }
        let mut sorted = String::new();
        // Reads happen in exactly the result-string order (ECMA-262 §22.2.6.4
        // steps 3-11) so getters and proxies observe the spec sequence.
        let mut unicode = false;
        for (name, letter) in [
            ("hasIndices", 'd'),
            ("global", 'g'),
            ("ignoreCase", 'i'),
            ("multiline", 'm'),
            ("dotAll", 's'),
        ] {
            let flag_val = self.get_str(this, name)?;
            if self.to_boolean(flag_val)? {
                sorted.push(letter);
            }
        }
        let unicode_val = self.get_str(this, "unicode")?;
        if self.to_boolean(unicode_val)? {
            unicode = true;
            sorted.push('u');
        }
        let usets_val = self.get_str(this, "unicodeSets")?;
        if !unicode && self.to_boolean(usets_val)? {
            sorted.push('v');
        }
        let sticky_val = self.get_str(this, "sticky")?;
        if self.to_boolean(sticky_val)? {
            sorted.push('y');
        }
        self.new_string(&sorted)
    }

    /// `RegExp.prototype.source` (ECMA-262 §22.2.6.13): brand-checks the
    /// regexp internal slots, with the legacy `RegExp.prototype` itself
    /// reporting `(?:)`.
    pub(crate) fn regexp_source_getter(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("RegExp.prototype.source requires a RegExp receiver"));
        };
        if let Some(prototype) = self.regexp_prototype_brand(cell)? {
            // ECMA-262 §22.2.6.13 step 3: only the %RegExp.prototype% of the
            // accessor's own realm answers `(?:)`; every other realm's
            // prototype is a brand failure.
            return if prototype {
                Ok(self.new_string("(?:)")?)
            } else {
                Err(self.type_error("RegExp.prototype.source requires a RegExp receiver"))
            };
        }
        if self.kind(cell)? != KIND_REGEXP {
            return Err(self.type_error("RegExp.prototype.source requires a RegExp receiver"));
        }
        let (text, units) = {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            (object.text.clone(), object.code_units_slice().to_vec())
        };
        if !units.is_empty() {
            return self.new_string_units(&escape_regexp_pattern_units(&units));
        }
        let shown = if text.is_empty() {
            "(?:)".to_owned()
        } else {
            escape_regexp_pattern(&text)
        };
        self.new_string(&shown)
    }

    /// Cross-realm identity of `%RegExp.prototype%` (ECMA-262 §22.2.6.x): a
    /// realm's prototype carries its realm-global on the otherwise unused
    /// `target` edge (stamped at bootstrap). Returns `Some(true)` for the
    /// running accessor's own realm prototype, `Some(false)` for another
    /// realm's, and `None` when the receiver is not an intrinsic prototype.
    fn regexp_prototype_brand(&mut self, cell: Gc<'gc, JsCell>) -> Result<Option<bool>, Fail<'gc>> {
        let marker = self
            .scope
            .read_field(cell, |c| &c.target)
            .map_err(fail_gc)?;
        let Some(owner) = marker else {
            return Ok(None);
        };
        let realm = self.active_realm_global()?;
        Ok(Some(owner == realm))
    }

    /// Shared boolean flag accessors (ECMA-262 §22.2.6.5-12): each brand-checks
    /// the regexp internal slots and reports the letter's presence in the
    /// stored flags.
    pub(crate) fn regexp_flag_getter(
        &mut self,
        this: Val<'gc>,
        letter: char,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("RegExp flag accessor requires a RegExp receiver"));
        };
        // ECMA-262 §22.2.6.5 step 3: a receiver that *is* the calling
        // getter's %RegExp.prototype% reads as undefined rather than throwing
        // — every other brand failure, including the same prototype object of
        // a foreign realm, is a TypeError. The check precedes the
        // internal-slot test because the prototype object carries no matcher
        // slots in the spec object model.
        if let Some(prototype) = self.regexp_prototype_brand(cell)? {
            return if prototype {
                Ok(Val::undef())
            } else {
                Err(self.type_error("RegExp flag accessor requires a RegExp receiver"))
            };
        }
        if self.kind(cell)? != KIND_REGEXP {
            return Err(self.type_error("RegExp flag accessor requires a RegExp receiver"));
        }
        let flags = self.regexp_parts(this)?.1;
        Ok(Val::bool(flags.contains(letter)))
    }

    /// `regexp_result` with the `/d` indices shape: the result carries an
    /// `indices` array whose slots mirror the capture positions as
    /// two-element arrays — undefined for non-participating captures — plus a
    /// null-prototype `groups` lookup when the pattern declares names
    /// (ECMA-262 §22.2.7.1 step 36, §22.1.3.2).
    pub(crate) fn regexp_result_flagged(
        &mut self,
        units: &[u16],
        found: &ReMatch,
        has_indices: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let array = self.new_array()?;
        let from = found.start.min(units.len());
        let to = found.end.clamp(from, units.len());
        let full = self.new_string_units(&units[from..to])?;
        self.create_data_index(array, 0, full)?;
        for (offset, group) in found.groups.iter().enumerate() {
            let value = match group {
                Some(text) => self.new_string_units(text)?,
                None => Val::undef(),
            };
            let index = u32::try_from(offset.saturating_add(1)).unwrap_or(u32::MAX);
            self.create_data_index(array, index, value)?;
        }
        let start = u32::try_from(found.start).unwrap_or(u32::MAX);
        self.create_data_str(array, "index", Val::number(f64::from(start)))?;
        let input = self.new_string_units(units)?;
        self.create_data_str(array, "input", input)?;
        // ECMA-262 §22.2.7.1 step 33-35: the `groups` property is always a
        // data property of the result — undefined for nameless patterns, else
        // a null-prototype object mapping each capture name to its matched
        // text or undefined.
        let groups_val = if found.names.is_empty() {
            Val::undef()
        } else {
            let groups_obj = self.new_object()?;
            self.set_prototype(groups_obj, Val::null(), true)?;
            for name in named_group_order(&found.names) {
                let value = match resolved_named_capture(&found.names, name, |index| {
                    capture_text(&found.groups, index).is_some()
                })
                .and_then(|index| capture_text(&found.groups, index))
                {
                    Some(units) => self.new_string_units(units)?,
                    None => Val::undef(),
                };
                self.create_data_str(groups_obj, name, value)?;
            }
            groups_obj
        };
        self.create_data_str(array, "groups", groups_val)?;
        if has_indices {
            let indices = self.new_array()?;
            for (offset, span) in found.spans.iter().enumerate() {
                let slot = match span {
                    Some((start, end)) => {
                        let pair = self.new_array()?;
                        let s32 = u32::try_from(*start).unwrap_or(u32::MAX);
                        let e32 = u32::try_from(*end).unwrap_or(u32::MAX);
                        self.create_data_index(pair, 0, Val::number(f64::from(s32)))?;
                        self.create_data_index(pair, 1, Val::number(f64::from(e32)))?;
                        pair
                    }
                    None => Val::undef(),
                };
                let index = u32::try_from(offset).unwrap_or(u32::MAX);
                self.create_data_index(indices, index, slot)?;
            }
            let index_groups = if found.names.is_empty() {
                Val::undef()
            } else {
                let groups_obj = self.new_object()?;
                self.set_prototype(groups_obj, Val::null(), true)?;
                for name in named_group_order(&found.names) {
                    let value = match resolved_named_capture(&found.names, name, |index| {
                        capture_span(&found.spans, index).is_some()
                    })
                    .and_then(|index| capture_span(&found.spans, index))
                    {
                        Some((start, end)) => {
                            let pair = self.new_array()?;
                            let s32 = u32::try_from(start).unwrap_or(u32::MAX);
                            let e32 = u32::try_from(end).unwrap_or(u32::MAX);
                            self.create_data_index(pair, 0, Val::number(f64::from(s32)))?;
                            self.create_data_index(pair, 1, Val::number(f64::from(e32)))?;
                            pair
                        }
                        None => Val::undef(),
                    };
                    self.create_data_str(groups_obj, name, value)?;
                }
                groups_obj
            };
            self.create_data_str(indices, "groups", index_groups)?;
            self.create_data_str(array, "indices", indices)?;
        }
        Ok(array)
    }

    /// `JSON.stringify` with the replacer argument resolved
    /// (ECMA-262 §25.5.2): a callable replacer transforms each property value
    /// through the holder; an array replacer restricts object serialization
    /// to the listed keys after string conversion and deduplication. The
    /// top-level value serializes through a fresh wrapper object under the
    /// empty key so the replacer observes it exactly like nested properties.
    pub(crate) fn json_stringify_full(
        &mut self,
        value: Val<'gc>,
        gap: &str,
        replacer: Val<'gc>,
    ) -> Result<Option<String>, Fail<'gc>> {
        let func = if self.is_callable(replacer)? {
            Some(replacer)
        } else {
            None
        };
        let mut list: Option<Vec<String>> = None;
        if func.is_none() && self.is_array(replacer)? {
            let len = value::to_uint32(self.length_of(replacer)?);
            let mut keys: Vec<String> = Vec::new();
            for index in 0..len {
                let item = self.get_index(replacer, index)?;
                // String and number entries — primitive or boxed — contribute
                // their string conversion; everything else is skipped
                // (ECMA-262 §25.5.2 step 4.c).
                let convertible = self.is_primitive_string(item)?
                    || self.as_number(item).is_some()
                    || (self.is_object(item)?
                        && matches!(
                            self.kind(item.cell.ok_or_else(|| host("replacer entry missing"))?)?,
                            k if k == crate::cell::KIND_STRING || k == crate::cell::KIND_NUMBER
                        ));
                if !convertible {
                    continue;
                }
                let key = self.to_string(item)?;
                if !keys.contains(&key) {
                    keys.push(key);
                }
            }
            list = Some(keys);
        }
        let holder = self.new_object()?;
        self.create_data_property(holder, &PKey::Str(String::new().into()), value)?;
        let mut seen = Vec::new();
        // Both the value and the wrapper holder stay pinned, and are re-read
        // through their pins, for the whole walk.
        self.with_native_roots(|vm| {
            let holder = vm.root_native(holder);
            let value = vm.root_native(value);
            let mut walk = |vm: &mut Self, value, holder| {
                vm.json_str_inner(value, "", holder, func, list.as_deref(), gap, 0, &mut seen)
            };
            walk(vm, value.get(vm), holder)
        })
    }

    pub(crate) fn bind_function(
        &mut self,
        target: Val<'gc>,
        bound_this: Val<'gc>,
        partial: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !self.is_callable(target)? {
            return Err(self.type_error("Bind target is not callable"));
        }
        let snap = self.func_snap(target)?;
        let proto = self.function_proto;
        let count = u32::try_from(partial.len()).unwrap_or(u32::MAX);
        // ECMA-262 §20.2.3.2 steps 5-12: the length and name are observable
        // property reads on the target, not its creation-time internals —
        // the length passes through ToIntegerOrInfinity before the partial
        // count comes off, and a non-string name contributes nothing.
        let mut length = if self.own_has(target, &PKey::Str("length".into()))? {
            let raw = self.get_str(target, "length")?;
            // ECMA-262 §20.2.3.2 step 6: only a Number length participates at
            // all — every other type falls to the zero default without any
            // conversion attempt, so a Symbol length never throws.
            if let Some(number) = value::as_f64(raw.bits) {
                let converted = number.trunc();
                if converted == f64::INFINITY {
                    f64::INFINITY
                } else {
                    let reduced = converted - f64::from(count);
                    // spec max(·, 0) collapses negative zero to positive.
                    if reduced.is_nan() || reduced <= 0.0 {
                        0.0
                    } else {
                        reduced
                    }
                }
            } else {
                0.0
            }
        } else {
            0.0
        };
        if length.is_finite() && length < 0.0 {
            length = 0.0;
        }
        let name_val = self.get_str(target, "name")?;
        let name = if let Some(cell) = name_val.cell {
            if self.kind(cell)? == KIND_STRING {
                let text = self.scope.get(cell).map_err(fail_gc)?.text.clone();
                format!("bound {text}")
            } else {
                "bound ".to_owned()
            }
        } else {
            "bound ".to_owned()
        };
        let constructable = snap.constructable;
        let this_bits = bound_this.bits;
        let this_cell = bound_this.cell;
        let target_cell = target.cell.ok_or_else(|| host("callable without a cell"))?;
        // ECMA-262 §20.2.3.1 step 2 / §7.3.24: a bound function exotic
        // object's realm is the target function's realm, so the capture
        // transfers rather than re-reading the running one.
        let target_realm = match target.cell {
            Some(cell) => self
                .scope
                .read_field(cell, |object| &object.realm)
                .map_err(fail_gc)?,
            None => None,
        };
        let cell = self.alloc_with(move |token| {
            let mut cell = JsCell::blank(KIND_FUNCTION);
            cell.proto = token.field(proto);
            cell.native_id = N_BOUND;
            cell.constructable = constructable;
            cell.length = length;
            cell.name = name;
            cell.target = token.field(target_cell);
            let extra = cell.extra_mut();
            extra.captured_this_imm = this_bits;
            extra.captured_this = token.field_option(this_cell);
            cell.realm = token.field_option(target_realm);
            cell
        })?;
        let owned = copied(partial);
        self.scope
            .mutate_cell(cell, |object, token| {
                for (index, value) in owned.iter().enumerate() {
                    let Ok(index) = u32::try_from(index) else {
                        continue;
                    };
                    let element = object.elements_map_mut().get_or_insert_default(index);
                    write_slot(token, &mut element.slot, *value);
                }
            })
            .map_err(fail_gc)?;
        let function = Val::from_cell(cell);
        self.def_val(
            cell,
            &PKey::Str("length".into()),
            Val::number(length),
            false,
            false,
            true,
        )?;
        let label = self.scope.get(cell).map_err(fail_gc)?.name.clone();
        let name_val = self.new_string(&label)?;
        self.def_val(
            cell,
            &PKey::Str("name".into()),
            name_val,
            false,
            false,
            true,
        )?;
        Ok(function)
    }

    pub(crate) fn call_bound(
        &mut self,
        callee: Val<'gc>,
        args: &[Val<'gc>],
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = callee.cell else {
            return Err(host("bound function missing"));
        };
        let target = self
            .scope
            .read_field(cell, |object| &object.target)
            .map_err(fail_gc)?;
        let Some(target) = target else {
            return Err(host("bound target missing"));
        };
        if target.compressed().raw() == cell.compressed().raw() {
            return Err(host("bound function cycle"));
        }
        let this_imm = self.scope.get(cell).map_err(fail_gc)?.captured_this_imm();
        let this_raw = self
            .scope
            .get(cell)
            .map_err(fail_gc)?
            .captured_this_field()
            .raw()
            .raw();
        let bound_this = self.read_edge(cell, this_imm, this_raw, JsCell::captured_this_field)?;
        let mut full = self.read_partial(cell)?;
        full.extend_from_slice(args);
        let target_val = Val::from_cell(target);
        if construct {
            let nt = if same_val(new_target, callee) {
                target_val
            } else {
                new_target
            };
            self.invoke(target_val, Val::undef(), full, nt, true)
        } else {
            self.invoke(target_val, bound_this, full, Val::undef(), false)
        }
    }

    /// `SetFunctionName` for computed method keys: literal keys bake their
    /// names at compile time, but computed keys only exist at evaluation —
    /// strings name directly, described symbols bracket their description,
    /// anonymous symbols leave the empty name (ECMA-262 §9.2.11). Only an
    /// empty current name is replaced, so literal-key closures keep theirs.
    pub(crate) fn set_function_name_runtime(
        &mut self,
        func: Val<'gc>,
        key: &PKey,
        prefix: &str,
    ) -> Result<(), Fail<'gc>> {
        let Some(cell) = func.cell else {
            return Ok(());
        };
        if self.kind(cell)? != KIND_FUNCTION {
            return Ok(());
        }
        let current = self.scope.get(cell).map_err(fail_gc)?.name.clone();
        if !current.is_empty() {
            return Ok(());
        }
        let base = match key {
            PKey::Str(text) => format!("{prefix}{text}"),
            PKey::Index(index) => format!("{prefix}{index}"),
            PKey::Sym(id) => {
                let body = self
                    .symbol_description(*id)
                    .map(|desc| format!("[{desc}]"))
                    .unwrap_or_default();
                format!("{prefix}{body}")
            }
        };
        let name_val = self.new_string(&base)?;
        self.scope
            .mutate_cell_payload(cell, |object| object.name = base)
            .map_err(fail_gc)?;
        self.def_val(
            cell,
            &PKey::Str("name".into()),
            name_val,
            false,
            false,
            true,
        )
    }

    pub(crate) fn function_name(&self, func: Val<'gc>) -> Result<String, Fail<'gc>> {
        let Some(cell) = func.cell else {
            return Ok(String::new());
        };
        Ok(self.scope.get(cell).map_err(fail_gc)?.name.clone())
    }

    /// `[[SourceText]]` of a user-defined function (ECMA-262 §20.2.3.5).
    ///
    /// Only ordinary function objects created from parsed source carry it:
    /// built-ins (`native_id != 0`), bound functions, proxies, and the
    /// engine's synthetic function objects have none, so they fall through to
    /// the NativeFunction form.
    pub(crate) fn function_source(&self, func: Val<'gc>) -> Result<Option<String>, Fail<'gc>> {
        let Some(cell) = func.cell else {
            return Ok(None);
        };
        let object = self.scope.get(cell).map_err(fail_gc)?;
        if object.kind != KIND_FUNCTION || object.native_id != 0 {
            return Ok(None);
        }
        Ok(object.source_text.as_deref().cloned())
    }

    pub(crate) fn binary(
        &mut self,
        op: u8,
        left: Val<'gc>,
        right: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        match op {
            BIN_ADD => self.add(left, right),
            // Spec: ECMA-262 §13.15.3 (`ApplyStringOrNumericBinaryOperator`):
            // both sides go through `ToNumeric`, and mixing `BigInt` with
            // Number is a `TypeError`.
            BIN_SUB | BIN_MUL | BIN_DIV | BIN_REM | BIN_POW | BIN_SHL | BIN_SHR | BIN_USHR
            | BIN_BIT_AND | BIN_BIT_OR | BIN_BIT_XOR => self.numeric_binary(op, left, right),
            BIN_EQ => Ok(Val::bool(self.loose_eq(left, right)?)),
            BIN_NE => Ok(Val::bool(!self.loose_eq(left, right)?)),
            BIN_SEQ => Ok(Val::bool(self.strict_eq(left, right)?)),
            BIN_SNE => Ok(Val::bool(!self.strict_eq(left, right)?)),
            BIN_LT => Ok(Val::bool(self.compare(left, right)?.unwrap_or(false))),
            // `>` and `<=` compare the swapped pair, but ToPrimitive still
            // runs left to right (ECMA-262 §7.2.13, LeftFirst = false).
            BIN_GT => self.with_native_roots(|vm| {
                let left = vm.to_primitive(left, Hint::Number)?;
                let left = vm.root_native(left);
                let right = vm.to_primitive(right, Hint::Number)?;
                let right = vm.root_native(right);
                Ok(Val::bool(
                    vm.compare(right.get(vm), left.get(vm))?.unwrap_or(false),
                ))
            }),
            BIN_LTE => self.with_native_roots(|vm| {
                let left = vm.to_primitive(left, Hint::Number)?;
                let left = vm.root_native(left);
                let right = vm.to_primitive(right, Hint::Number)?;
                let right = vm.root_native(right);
                Ok(Val::bool(
                    !vm.compare(right.get(vm), left.get(vm))?.unwrap_or(true),
                ))
            }),
            BIN_GTE => Ok(Val::bool(!self.compare(left, right)?.unwrap_or(true))),
            BIN_IN => {
                if !self.is_object(right)? {
                    return Err(self.type_error("Right-hand side of 'in' is not an object"));
                }
                let key = self.val_key(left)?;
                Ok(Val::bool(self.has(right, &key)?))
            }
            BIN_INSTANCEOF => Ok(Val::bool(self.instance_of(left, right)?)),
            BIN_AND => Ok(if self.to_boolean(left)? { right } else { left }),
            BIN_OR => Ok(if self.to_boolean(left)? { left } else { right }),
            BIN_NULLISH => Ok(if self.is_nullish(left) { right } else { left }),
            _ => Err(host("bad binary operator")),
        }
    }

    /// `ToNumeric` (ECMA-262 §7.1.3): `ToPrimitive` with the number hint,
    /// then a `BigInt` stays a `BigInt` and everything else goes to Number.
    #[allow(clippy::wrong_self_convention)]
    fn to_numeric(&mut self, value: Val<'gc>) -> Result<Numeric, Fail<'gc>> {
        let prim = self.to_primitive(value, Hint::Number)?;
        if let Some(bigint) = self.as_bigint(prim) {
            return Ok(Numeric::BigInt(bigint));
        }
        Ok(Numeric::Number(self.to_number(prim)?))
    }

    fn numeric_binary(
        &mut self,
        op: u8,
        left: Val<'gc>,
        right: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let left = self.to_numeric(left)?;
        let right = self.to_numeric(right)?;
        match (left, right) {
            (Numeric::Number(a), Numeric::Number(b)) => {
                let amount = value::to_uint32(b) & 31;
                let result = match op {
                    BIN_SUB => a - b,
                    BIN_MUL => a * b,
                    BIN_DIV => a / b,
                    BIN_REM => a % b,
                    // Spec: ECMA-262 Number::exponentiate — JavaScript
                    // deviates from IEEE `pow` whenever the exponent is
                    // infinite: `abs(base) == 1` is NaN rather than 1, and
                    // the magnitude cases pick the inverse pole.
                    BIN_POW => number_exponentiate(a, b),
                    BIN_SHL => f64::from(value::to_int32(a).wrapping_shl(amount)),
                    BIN_SHR => f64::from(value::to_int32(a).wrapping_shr(amount)),
                    BIN_USHR => f64::from(value::to_uint32(a).wrapping_shr(amount)),
                    BIN_BIT_AND => f64::from(value::to_int32(a) & value::to_int32(b)),
                    BIN_BIT_OR => f64::from(value::to_int32(a) | value::to_int32(b)),
                    BIN_BIT_XOR => f64::from(value::to_int32(a) ^ value::to_int32(b)),
                    _ => return Err(host("bad numeric operator")),
                };
                Ok(Val::number(result))
            }
            (Numeric::BigInt(a), Numeric::BigInt(b)) => self.bigint_binary(op, &a, &b),
            _ => {
                Err(self.type_error("Cannot mix BigInt and other types, use explicit conversions"))
            }
        }
    }

    /// `BigInt` arithmetic dispatch (ECMA-262 §6.1.6.2, §13.15.3).
    fn bigint_binary(&mut self, op: u8, a: &BigInt, b: &BigInt) -> Result<Val<'gc>, Fail<'gc>> {
        let result = match op {
            BIN_ADD => a.add(b),
            BIN_SUB => a.sub(b),
            BIN_MUL => a.mul(b),
            BIN_DIV => a
                .divmod(b)
                .map(|(quotient, _)| quotient)
                .ok_or_else(|| self.range_error("Division by zero"))?,
            BIN_REM => a
                .divmod(b)
                .map(|(_, remainder)| remainder)
                .ok_or_else(|| self.range_error("Division by zero"))?,
            BIN_POW => match a.pow(b) {
                Ok(value) => value,
                Err(BigIntError::NegativeExponent) => {
                    return Err(self.range_error("Exponent must be positive"));
                }
                Err(BigIntError::TooLarge) => {
                    return Err(self.range_error("Maximum BigInt size exceeded"));
                }
            },
            BIN_SHL => match a.shl(b) {
                Ok(value) => value,
                Err(_) => return Err(self.range_error("Maximum BigInt size exceeded")),
            },
            BIN_SHR => match a.shr(b) {
                Ok(value) => value,
                Err(_) => return Err(self.range_error("Maximum BigInt size exceeded")),
            },
            // Spec: ECMA-262 §6.1.6.2.9 `unsignedRightShift` always throws.
            BIN_USHR => {
                return Err(self.type_error("BigInts have no unsigned right shift, use >> instead"));
            }
            BIN_BIT_AND => a.bit_and(b),
            BIN_BIT_OR => a.bit_or(b),
            BIN_BIT_XOR => a.bit_xor(b),
            _ => return Err(host("bad BigInt operator")),
        };
        Ok(self.new_bigint(result))
    }

    pub(crate) fn unary(&mut self, op: u8, value: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        match op {
            // Spec: ECMA-262 §13.5.4 unary `+` is `ToNumber`, which throws on
            // a `BigInt`; unary `-` and `~` go through `ToNumeric` (§13.5.5–6).
            // Template interpolation converts through string-hint `ToString`
            // (ECMA-262 §13.3.8.1) — not the default-hint concatenation path.
            UN_STR => {
                let text = self.to_string(value)?;
                self.new_string(&text)
            }
            UN_PLUS => Ok(Val::number(self.to_number(value)?)),
            UN_MINUS => match self.to_numeric(value)? {
                Numeric::BigInt(bigint) => Ok(self.new_bigint(bigint.neg())),
                Numeric::Number(number) => Ok(Val::number(-number)),
            },
            UN_NOT => Ok(Val::bool(!self.to_boolean(value)?)),
            UN_BITNOT => match self.to_numeric(value)? {
                Numeric::BigInt(bigint) => Ok(self.new_bigint(bigint.bit_not())),
                Numeric::Number(number) => Ok(Val::number(f64::from(!value::to_int32(number)))),
            },
            // Spec: ECMA-262 §13.4 (`++`/`--` step in the numeric type).
            UN_NUMERIC => match self.to_numeric(value)? {
                Numeric::BigInt(bigint) => Ok(self.new_bigint(bigint)),
                Numeric::Number(number) => Ok(Val::number(number)),
            },
            UN_INC => match self.to_numeric(value)? {
                Numeric::BigInt(bigint) => Ok(self.new_bigint(bigint.add(&BigInt::one()))),
                Numeric::Number(number) => Ok(Val::number(number + 1.0)),
            },
            UN_DEC => match self.to_numeric(value)? {
                Numeric::BigInt(bigint) => Ok(self.new_bigint(bigint.sub(&BigInt::one()))),
                Numeric::Number(number) => Ok(Val::number(number - 1.0)),
            },
            UN_TYPEOF => {
                let text = self.type_name(value)?;
                Ok(self.new_string(&text)?)
            }
            UN_VOID => Ok(Val::undef()),
            _ => Err(host("bad unary operator")),
        }
    }

    fn walk_get(
        &mut self,
        mut current: Option<Gc<'gc, JsCell>>,
        key: &PKey,
        receiver: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let global_raw = self.global.compressed().raw();
        let mut saw_global = false;
        let mut seen = ChainSeen::new();
        while let Some(cell) = current {
            let raw = cell.compressed().raw();
            if raw == global_raw {
                saw_global = true;
            }
            if seen.visit(raw) {
                return Ok(Val::undef());
            }
            if let Some(value) = self.own_get(cell, key, receiver)? {
                return Ok(value);
            }
            current = self.proto_of(cell)?;
        }
        // WHATWG HTML §7.3.3 (`WindowProperties` / `NamedPropertiesObject`):
        // live document `[id]` lookup sits below `Window` own properties and
        // prototype members on the global object.
        if saw_global
            && self.dom_host.is_some()
            && let PKey::Str(name) = key
            && let Some(found) = self.dom_window_named_element(name)?
        {
            return Ok(found);
        }
        Ok(Val::undef())
    }

    fn own_get(
        &mut self,
        cell: Gc<'gc, JsCell>,
        key: &PKey,
        receiver: Val<'gc>,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        let kind = self.kind(cell)?;
        // A namespace used as a prototype still answers with its exotic
        // [[Get]]. Missing exports are `undefined` and do not walk further.
        if kind == crate::cell::KIND_MODULE_NS
            && let Some(name) = module_runtime::namespace_name(key)
        {
            return Ok(Some(self.namespace_get(cell, name.as_ref())?));
        }
        if kind == KIND_PROXY && !private_keyed(key) {
            // A proxy never falls through to its own prototype chain — the
            // trap result, or the forwarded target lookup, is final.
            return Ok(Some(self.proxy_get(cell, key, receiver)?));
        }
        if kind == KIND_WEB_STORAGE
            && let Some(value) = self.storage_lookup(cell, key)?
        {
            return Ok(Some(value));
        }
        if kind == KIND_TYPED_ARRAY
            && let Some(index) = self.typed_numeric_index(key)
        {
            return Ok(Some(self.typed_array_get(cell, index)?));
        }
        if kind == KIND_ARRAY && is_length(key) {
            return Ok(Some(Val::number(
                self.scope.get(cell).map_err(fail_gc)?.length,
            )));
        }
        if kind == KIND_REGEXP {
            if is_named(key, "lastIndex") {
                let (imm, raw) = {
                    let object = self.scope.get(cell).map_err(fail_gc)?;
                    (
                        object.regexp_last_imm(),
                        object.regexp_last_field().raw().raw(),
                    )
                };
                let value = self.read_edge(cell, imm, raw, JsCell::regexp_last_field)?;
                return Ok(Some(value));
            }
        }
        if kind == KIND_STRING {
            if is_length(key) {
                let length = self.with_string_units(Val::from_cell(cell), <[u16]>::len)?;
                return Ok(Some(Val::number(length as f64)));
            }
            if let PKey::Index(index) = key
                && let Some(unit) = self.with_string_units(Val::from_cell(cell), |units| {
                    units.get(value::u32_as_usize(*index)).copied()
                })?
            {
                return Ok(Some(self.new_string_units(&[unit])?));
            }
        }
        // WHATWG Web IDL §3.9.1: a supported property index or name of a legacy
        // platform object answers through `[[GetOwnProperty]]` before the
        // prototype chain is consulted.
        if let Some(value) = self.dom_legacy_own_get(cell, key)? {
            return Ok(Some(value));
        }
        if let Some(view) = self.prop_at(cell, key)? {
            if view.accessor {
                let getter = self.read_edge(cell, value::undef(), view.getter, move |object| {
                    object
                        .props
                        .get(view.index)
                        .map(|prop| &prop.getter)
                        .unwrap_or(&object.proto)
                })?;
                if !self.is_callable(getter)? {
                    return Ok(Some(Val::undef()));
                }
                return Ok(Some(self.call_value(
                    getter,
                    receiver,
                    &[],
                    CallMode::Call,
                )?));
            }
        }
        if kind == KIND_ARRAY || kind == KIND_ARGUMENTS {
            if let PKey::Index(index) = key {
                if let Some(element) = self.element_at(cell, *index)? {
                    let value = self.read_edge(cell, element.imm, element.edge, move |object| {
                        object
                            .elements_map()
                            .and_then(|map| map.get(*index))
                            .map(|element| &element.slot.edge)
                            .unwrap_or(&object.proto)
                    })?;
                    return Ok(Some(value));
                }
            }
        }
        if let Some(view) = self.prop_at(cell, key)? {
            let value = self.read_edge(cell, view.imm, view.edge, move |object| {
                object
                    .props
                    .get(view.index)
                    .map(|prop| &prop.value.edge)
                    .unwrap_or(&object.proto)
            })?;
            return Ok(Some(value));
        }
        if kind == KIND_FUNCTION && is_named(key, "name") && !self.fn_name_deleted(cell)? {
            let name = self.scope.get(cell).map_err(fail_gc)?.name.clone();
            return Ok(Some(self.new_string(&name)?));
        }
        Ok(None)
    }

    /// Object-model `[[Set]]` for the current ordinary/exotic cells.
    /// The Boolean is the spec result; language-level strict mode decides
    /// whether `false` becomes a `TypeError`.
    fn walk_set(
        &mut self,
        start: Gc<'gc, JsCell>,
        key: &PKey,
        value: Val<'gc>,
        receiver: Val<'gc>,
    ) -> Result<bool, Fail<'gc>> {
        if receiver.cell == Some(start) && self.plain_set(start, key, value)? {
            return Ok(true);
        }
        // ECMA-262 §10.4.4.4 — arguments exotic `[[Set]]`: while the index is
        // linked and the receiver is the arguments object itself the write
        // reaches the formal binding first; the ordinary write below keeps
        // the backing property in step.
        if let Some(index) = Self::key_index(key) {
            let receiver_cell = receiver.cell;
            if receiver_cell == Some(start) {
                let obj = Val::from_cell(start);
                if let Some((env, pos)) = self.mapped_link(obj, index)? {
                    self.write_binding(env, pos, value, false)?;
                }
            }
        }
        // Web IDL §3.9.2 step 1: a legacy platform object with a named property
        // setter writes the property itself when it is the receiver.
        if self.dom_legacy_named_set(start, key, value, receiver)? {
            return Ok(true);
        }
        let mut current = Some(start);
        let mut seen = ChainSeen::new();
        while let Some(cell) = current {
            let raw = cell.compressed().raw();
            if seen.visit(raw) {
                return Ok(false);
            }
            let kind = self.kind(cell)?;
            // Web IDL §3.9.2 step 2: the `[[Set]]` own-descriptor lookup ignores
            // named properties (`ignoreNamedProps` is true), so a supported name
            // never blocks the ordinary receiver write; the write's
            // `[[DefineOwnProperty]]` decides whether it succeeds.
            if self.dom_legacy_named_ignored_for_set(cell, key)? {
                current = self.proto_of(cell)?;
                continue;
            }
            if kind == KIND_PROXY && !private_keyed(key) {
                return self.proxy_set(cell, key, value, receiver);
            }
            if kind == KIND_WEB_STORAGE
                && receiver.cell.is_some_and(|receiver_cell| {
                    receiver_cell.compressed().raw() == cell.compressed().raw()
                })
                && let Some(key_units) = Self::storage_units_key(key)
            {
                // Web IDL §3.9.2: the named setter intercepts every String
                // property key before ordinary receiver-property creation.
                let value = self.to_string(value)?;
                self.storage_set_units(cell, key_units, utf16_units(&value))?;
                return Ok(true);
            }
            if kind == KIND_TYPED_ARRAY
                && let Some(index) = self.typed_numeric_index(key)
            {
                // Immutable-arraybuffer proposal, `[[Set]]` step 1.a.ii: every
                // attempt to write a canonical numeric index on a view of an
                // immutable buffer reports failure without converting the
                // value — before own/inherited element validity matters.
                if self.typed_array_immutable(cell)? {
                    return Ok(false);
                }
                let same_receiver = receiver.cell.is_some_and(|receiver_cell| {
                    receiver_cell.compressed().raw() == cell.compressed().raw()
                });
                if same_receiver {
                    // `IntegerIndexedElementSet` performs numeric conversion even
                    // when the index is invalid, and the write then drops
                    // silently — the set succeeds vacuously rather than
                    // reporting rejection, so strict-mode code observes no
                    // TypeError for out-of-bounds stores
                    // (align-detached-buffer-semantics-with-web-reality).
                    self.typed_array_set(cell, index, value)?;
                    return Ok(true);
                }
                if !self.typed_array_has_index(cell, index)? {
                    // A canonical numeric index outside the typed array is not a
                    // candidate for ordinary receiver-property creation.
                    return Ok(true);
                }
            }
            if let Some(own) = self.own_property(Val::from_cell(cell), key)? {
                return self.set_with_own_descriptor(own, key, value, receiver);
            }
            current = self.proto_of(cell)?;
        }
        self.write_receiver(receiver, key, value)
    }

    /// Data/accessor portion of `OrdinarySetWithOwnDescriptor` (ECMA-262 §10.1.9.2).
    fn set_with_own_descriptor(
        &mut self,
        own: OwnProperty<'gc>,
        key: &PKey,
        value: Val<'gc>,
        receiver: Val<'gc>,
    ) -> Result<bool, Fail<'gc>> {
        if own.accessor {
            let Some(setter) = own.setter else {
                return Ok(false);
            };
            if !self.is_callable(setter)? {
                return Ok(false);
            }
            let _called = self.call_value(setter, receiver, &[value], CallMode::Call)?;
            return Ok(true);
        }
        if !own.writable {
            return Ok(false);
        }
        self.write_receiver(receiver, key, value)
    }

    /// Receiver portion of `OrdinarySetWithOwnDescriptor` (ECMA-262 §10.1.9.2).
    fn write_receiver(
        &mut self,
        receiver: Val<'gc>,
        key: &PKey,
        value: Val<'gc>,
    ) -> Result<bool, Fail<'gc>> {
        if !self.is_object(receiver)? {
            return Ok(false);
        }
        let Some(cell) = receiver.cell else {
            return Ok(false);
        };
        if let Some(existing) = self.own_property(receiver, key)? {
            if existing.accessor || !existing.writable {
                return Ok(false);
            }
            return self.define_own_property(receiver, key, PropertyDesc::data_value(value));
        }
        let mut desc = PropertyDesc::data_value(value);
        desc.writable = Some(true);
        desc.enumerable = Some(true);
        desc.configurable = Some(true);
        self.define_own_property(Val::from_cell(cell), key, desc)
    }

    pub(crate) fn has(&mut self, obj: Val<'gc>, key: &PKey) -> Result<bool, Fail<'gc>> {
        if self.is_nullish(obj) {
            return Err(self.type_error("Cannot convert undefined or null to object"));
        }
        if self.is_primitive_string(obj)? {
            if self.is_string_unit_key(obj, key)? {
                return Ok(true);
            }
            return self.walk_has(Some(self.string_proto), key);
        }
        if !self.is_object(obj)? {
            let boxed = self.to_object(obj)?;
            return self.has(boxed, key);
        }
        let Some(cell) = obj.cell else {
            return Ok(false);
        };
        // PrivateIn reads [[PrivateElements]] of this object only. It does
        // not call [[HasProperty]], so a deferred namespace is not evaluated.
        if private_keyed(key) {
            return self.cell_has(cell, key);
        }
        if self.kind(cell)? == crate::cell::KIND_MODULE_NS
            && let Some(name) = module_runtime::namespace_name(key)
        {
            return self.namespace_has(cell, name.as_ref());
        }
        self.walk_has(Some(cell), key)
    }

    fn walk_has(
        &mut self,
        mut current: Option<Gc<'gc, JsCell>>,
        key: &PKey,
    ) -> Result<bool, Fail<'gc>> {
        let global_raw = self.global.compressed().raw();
        let mut saw_global = false;
        let mut seen = ChainSeen::new();
        while let Some(cell) = current {
            let raw = cell.compressed().raw();
            if raw == global_raw {
                saw_global = true;
            }
            if seen.visit(raw) {
                return Ok(false);
            }
            if self.kind(cell)? == crate::cell::KIND_MODULE_NS
                && let Some(name) = module_runtime::namespace_name(key)
            {
                return self.namespace_has(cell, name.as_ref());
            }
            if self.kind(cell)? == KIND_PROXY && !private_keyed(key) {
                return self.proxy_has(cell, key);
            }
            if self.kind(cell)? == KIND_TYPED_ARRAY && self.typed_numeric_index(key).is_some() {
                return self.cell_has(cell, key);
            }
            if self.cell_has(cell, key)? {
                return Ok(true);
            }
            current = self.proto_of(cell)?;
        }
        if saw_global
            && self.dom_host.is_some()
            && let PKey::Str(name) = key
            && self.dom_window_named_element(name)?.is_some()
        {
            return Ok(true);
        }
        Ok(false)
    }

    pub(crate) fn own_has(&mut self, obj: Val<'gc>, key: &PKey) -> Result<bool, Fail<'gc>> {
        let Some(cell) = obj.cell else {
            return Ok(false);
        };
        if self.kind(cell)? == KIND_PROXY {
            // HasOwnProperty reads the object's full `[[GetOwnProperty]]`
            // (ECMA-262 §7.3.13) — for proxies the trap decides presence.
            return Ok(self.proxy_get_own_property(cell, key)?.is_some());
        }
        if self.kind(cell)? == crate::cell::KIND_MODULE_NS
            && let Some(name) = module_runtime::namespace_name(key)
        {
            // [[GetOwnProperty]] step 4 reads the export, so an uninitialized
            // binding throws before presence is answered.
            return Ok(self.namespace_own_str(cell, name.as_ref())?.is_some());
        }
        self.cell_has(cell, key)
    }

    pub(in crate::exec) fn cell_has(
        &mut self,
        cell: Gc<'gc, JsCell>,
        key: &PKey,
    ) -> Result<bool, Fail<'gc>> {
        let kind = self.kind(cell)?;
        if kind == KIND_TYPED_ARRAY
            && let Some(index) = self.typed_numeric_index(key)
        {
            return self.typed_array_has_index(cell, index);
        }
        if kind == KIND_ARRAY && is_length(key) {
            return Ok(true);
        }
        // WHATWG Web IDL §3.9.1: a supported property index or name of a legacy
        // platform object (`NodeList`/`HTMLCollection`, `NamedNodeMap`,
        // `DOMStringMap`) is an own property for `in` and `hasOwnProperty`.
        if let Some(has) = self.dom_legacy_own_has(cell, key)? {
            return Ok(has);
        }
        if kind == KIND_REGEXP && is_named(key, "lastIndex") {
            return Ok(true);
        }
        if kind == KIND_STRING && self.is_string_unit_key(Val::from_cell(cell), key)? {
            return Ok(true);
        }
        if self.prop_at(cell, key)?.is_some() {
            return Ok(true);
        }
        if kind == KIND_FUNCTION && is_named(key, "name") && !self.fn_name_deleted(cell)? {
            return Ok(true);
        }
        if let PKey::Index(index) = key {
            if (kind == KIND_ARRAY || kind == KIND_ARGUMENTS)
                && self.element_at(cell, *index)?.is_some()
            {
                return Ok(true);
            }
        }
        Ok(kind == KIND_WEB_STORAGE && self.storage_named_visible(cell, key)?)
    }

    pub(in crate::exec) fn prop_at(
        &self,
        cell: Gc<'gc, JsCell>,
        key: &PKey,
    ) -> Result<Option<PropView>, Fail<'gc>> {
        let object = self.scope.get(cell).map_err(fail_gc)?;
        let Some(index) = prop_pos_pkey(object, key) else {
            return Ok(None);
        };
        let Some(prop) = object.props.get(index) else {
            return Ok(None);
        };
        Ok(Some(PropView {
            index,
            accessor: prop.accessor,
            writable: prop.writable,
            enumerable: prop.enumerable,
            configurable: prop.configurable,
            imm: prop.value.imm,
            edge: prop.value.edge.raw().raw(),
            getter: prop.getter.raw().raw(),
            setter: prop.setter.raw().raw(),
        }))
    }

    /// Removes one own property regardless of its attributes or the object's
    /// exotic internal methods.
    ///
    /// Used for engine bookkeeping that the script-visible `[[Delete]]` must not
    /// be able to veto — the `NamedNodeMap` index refresh retires slots whose
    /// attribute no longer exists.
    pub(crate) fn remove_own_property(
        &mut self,
        cell: Gc<'gc, JsCell>,
        key: &PKey,
    ) -> Result<(), Fail<'gc>> {
        if let Some(view) = self.prop_at(cell, key)? {
            self.remove_prop(cell, view.index)?;
        }
        Ok(())
    }

    fn element_at(
        &self,
        cell: Gc<'gc, JsCell>,
        index: u32,
    ) -> Result<Option<ElementView>, Fail<'gc>> {
        let object = self.scope.get(cell).map_err(fail_gc)?;
        Ok(object
            .elements_map()
            .and_then(|map| map.get(index))
            .map(|element| ElementView {
                writable: element.writable,
                enumerable: element.enumerable,
                configurable: element.configurable,
                imm: element.slot.imm,
                edge: element.slot.edge.raw().raw(),
            }))
    }

    fn push_data(
        &mut self,
        obj: Gc<'gc, JsCell>,
        key: &PKey,
        value: Val<'gc>,
        writable: bool,
        enumerable: bool,
        configurable: bool,
    ) -> Result<(), Fail<'gc>> {
        let stored = stored_key(key);
        let slot_index = self.scope.get(obj).map_err(fail_gc)?.props.len();
        self.scope
            .mutate_cell_field(
                obj,
                |cell| prop_value_edge(cell, slot_index),
                |cell, token| {
                    let mut prop = Prop::data(stored, value::undef());
                    write_slot(token, &mut prop.value, value);
                    prop.writable = writable;
                    prop.enumerable = enumerable;
                    prop.configurable = configurable;
                    cell.push_prop(prop);
                },
            )
            .map_err(fail_gc)?;
        Ok(())
    }

    fn remove_prop(&mut self, obj: Gc<'gc, JsCell>, index: usize) -> Result<(), Fail<'gc>> {
        self.scope
            .mutate_cell(obj, |cell, _| {
                if index < cell.props.len() {
                    let _ = cell.remove_prop(index);
                }
            })
            .map_err(fail_gc)?;
        Ok(())
    }

    fn set_array_length_min(&mut self, cell: Gc<'gc, JsCell>, min: u32) -> Result<(), Fail<'gc>> {
        self.scope
            .mutate_cell_payload(cell, |object| {
                if object.length < f64::from(min) {
                    object.length = f64::from(min);
                }
            })
            .map_err(fail_gc)?;
        Ok(())
    }

    fn string_keys(
        &mut self,
        cell: Gc<'gc, JsCell>,
        enumerable_only: bool,
    ) -> Result<Vec<Name>, Fail<'gc>> {
        let kind = self.kind(cell)?;
        let mut keys = UniqueNames::default();
        // RegExp `lastIndex` is an own data property created at construction,
        // so it heads the chronological string-key order even though the
        // value rides the cell's number slot (ECMA-262 §22.2.3.1).
        if kind == KIND_REGEXP {
            keys.insert("lastIndex".into());
        }
        if kind == KIND_TYPED_ARRAY {
            let count = self.typed_array_key_count(cell)?;
            for index in 0..count {
                keys.insert(index.to_string().into());
            }
        }
        if kind == KIND_STRING {
            let text = self.scope.get(cell).map_err(fail_gc)?.text.clone();
            let units = utf16_units(&text);
            for index in 0..units.len() {
                let Ok(index) = u32::try_from(index) else {
                    break;
                };
                keys.insert(index.to_string().into());
            }
            if !enumerable_only {
                keys.insert("length".into());
            }
        }
        if kind == KIND_ARRAY || kind == KIND_ARGUMENTS {
            let indexes: Vec<u32> = self
                .scope
                .get(cell)
                .map_err(fail_gc)?
                .elements_map()
                .map(crate::cell::ElementTable::keys_vec)
                .unwrap_or_default();
            for index in indexes {
                keys.insert(index.to_string().into());
            }
            if !enumerable_only {
                keys.insert("length".into());
            }
        }
        if kind == KIND_WEB_STORAGE {
            // Web IDL §3.9.6: visible supported names precede ordinary own
            // string properties in OwnPropertyKeys.
            for text in self.storage_keys(cell)? {
                keys.insert(text.into());
            }
        }
        let props: Vec<(Name, bool)> = {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            let mut found = Vec::new();
            for prop in &object.props {
                if let Key::Str(text) = &prop.key {
                    found.push((text.clone(), prop.enumerable));
                }
            }
            found
        };
        for (text, enumerable) in props {
            if enumerable_only && !enumerable {
                continue;
            }
            keys.insert(text);
        }
        Ok(keys.into_names())
    }

    fn fn_name_deleted(&mut self, cell: Gc<'gc, JsCell>) -> Result<bool, Fail<'gc>> {
        Ok(self.scope.get(cell).map_err(fail_gc)?.fn_name_deleted)
    }

    fn reject_delete(&mut self, strict: bool) -> Result<bool, Fail<'gc>> {
        if strict {
            Err(self.type_error("Cannot delete property"))
        } else {
            Ok(false)
        }
    }

    fn proto_cycle(
        &self,
        cell: Gc<'gc, JsCell>,
        start: Gc<'gc, JsCell>,
    ) -> Result<bool, Fail<'gc>> {
        let target = cell.compressed().raw();
        let mut current = Some(start);
        let mut seen = ChainSeen::new();
        while let Some(item) = current {
            let raw = item.compressed().raw();
            if raw == target {
                return Ok(true);
            }
            if seen.visit(raw) {
                return Ok(false);
            }
            current = self.proto_of(item)?;
        }
        Ok(false)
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

    /// `CreateDynamicFunction` for `%Function%` and `%AsyncFunction%`
    /// (ECMA-262 §20.2.1.1.1). Formal parameters and body are parsed as
    /// independent source texts, the resulting function closes over this realm's
    /// global environment rather than the caller's local environment, and the
    /// prototype is selected from the effective `new.target` before user-controlled
    /// `ToString` conversion runs.
    pub(crate) fn create_dynamic_function(
        &mut self,
        args: &[Val<'gc>],
        is_async: bool,
        is_generator: bool,
        callee: Val<'gc>,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let effective_target = if construct && self.is_object(new_target)? {
            new_target
        } else {
            callee
        };
        let custom_proto = if self.is_object(effective_target)? {
            let proto = self.get_str(effective_target, "prototype")?;
            if self.is_object(proto)? {
                Some(proto)
            } else {
                None
            }
        } else {
            None
        };

        let mut texts = Vec::with_capacity(args.len());
        for value in args {
            texts.push(self.to_string(*value)?);
        }
        let body_source = texts.pop().unwrap_or_default();
        let parameters = texts.join(",");
        let script = parse_dynamic_function(&parameters, &body_source, is_async, is_generator)
            .map_err(|err| self.source_error(err.is_stack_exhausted(), &err.to_string()))?;
        let compiled = compile_script_with_super(&script, false, false, false, false)
            .map_err(|err| self.source_error(err.is_stack_exhausted(), &err.to_string()))?;
        let main = link(std::rc::Rc::make_mut(&mut self.program), compiled)
            .map_err(|err| host(err.to_string()))?;

        // The synthetic script exists only to instantiate the already-parsed
        // function expression. Running it with the realm global environment at
        // the top of the environment stack gives the function the spec-required
        // global closure rather than capturing the constructor caller's locals.
        // A builtin executes in its own realm (ECMA-262 §9.3.1), so a
        // constructor from another realm instantiates the function with that
        // realm's intrinsics installed.
        let instantiate = |vm: &mut Self| -> Result<Val<'gc>, Fail<'gc>> {
            let depth = vm.frames.len();
            vm.push_frame(
                main,
                vm.global_val(),
                false,
                Val::undef(),
                Vec::new(),
                None,
                false,
                NO_DST,
                Val::undef(),
            )?;
            vm.envs.push(vm.lexical);
            if let Some(frame) = vm.frames.last_mut() {
                frame.first_env_done = true;
                frame.var_env = VariableEnv::Global;
                frame.in_function = false;
            }
            vm.run_until(depth)?;
            let function = vm.returned.take().unwrap_or_else(Val::undef);
            if !vm.is_object(function)? {
                return Err(host(
                    "dynamic function compilation did not produce an object",
                ));
            }
            // CreateDynamicFunction step 18: GetPrototypeFromConstructor. An
            // object `new.target.prototype` wins; otherwise the fallback
            // intrinsic is the twin of the freshly allocated prototype in
            // `new.target`'s realm (ECMA-262 §10.1.10, §20.2.1.1 step 18).
            let mut proto_applied = false;
            if let Some(proto) = custom_proto {
                vm.set_prototype(function, proto, true)?;
                proto_applied = true;
            }
            if !proto_applied
                && let Some(fn_cell) = function.cell
                && let Some(current) = vm.proto_of(fn_cell)?
                && let Some(twin) = vm.realm_twin_proto(current, new_target)?
            {
                vm.set_prototype(function, Val::from_cell(twin), true)?;
            }
            // GetFunctionRealm propagation (ECMA-262 §20.2.1.1): the dynamic
            // function belongs to the constructor's realm — the realm the swap
            // installed — rather than the caller's.
            if let Some(fn_cell) = function.cell {
                let realm = vm.global;
                vm.scope
                    .mutate_cell(fn_cell, |cell, token| {
                        cell.realm = token.field(realm);
                    })
                    .map_err(fail_gc)?;
            }
            Ok(function)
        };
        let realm_slots = match callee.cell {
            Some(cell) => self.realm_slots_of(cell)?,
            None => None,
        };
        match realm_slots {
            Some(slots) => self.with_realm_slots(slots, instantiate),
            None => instantiate(self),
        }
    }

    /// `get Error.prototype.stack` (error stack accessor proposal): the
    /// inherited getter throws on non-object receivers, answers undefined
    /// for receivers without error data — including every prototype in the
    /// error hierarchy — and synthesizes the implementation-defined trace
    /// string for branded error instances.
    pub(crate) fn error_stack_get(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        if !self.is_object(this)? {
            return Err(self.type_error("Error stack getter requires an object receiver"));
        }
        let Some(cell) = this.cell else {
            return Ok(Val::undef());
        };
        let (kind, branded) = {
            let guard = self.scope.get(cell).map_err(fail_gc)?;
            (guard.kind, guard.iter_done)
        };
        if kind != KIND_ERROR || !branded {
            return Ok(Val::undef());
        }
        let name_val = self.get_str(this, "name")?;
        let name = if self.is_undefined(name_val) {
            "Error".to_owned()
        } else {
            self.to_string(name_val)?
        };
        let message_val = self.get_str(this, "message")?;
        let message = if self.is_undefined(message_val) {
            String::new()
        } else {
            self.to_string(message_val)?
        };
        let header = if message.is_empty() {
            name
        } else {
            format!("{name}: {message}")
        };
        self.new_string(&format!("{header}\n    at <anonymous>"))
    }

    /// `set Error.prototype.stack` (error stack accessor proposal): the value
    /// must already be a primitive string — no coercion — and shadows the
    /// inherited accessor with an own data property on the receiver.
    pub(crate) fn error_stack_set(
        &mut self,
        callee: Val<'gc>,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !self.is_object(this)? {
            return Err(self.type_error("Error stack setter requires an object receiver"));
        }
        if !self.is_primitive_string(value)? {
            return Err(self.type_error("Error stack value must be a string"));
        }
        // The setter applies [[Set]] semantics against the receiver's *own*
        // descriptor only: an own accessor's setter receives the value, an
        // own data property updates in place keeping its attributes, and
        // with no own property a fresh data property shadows the inherited
        // accessor. The prototype chain is never consulted — otherwise the
        // inherited setter would invoke itself without terminating.
        let key = PKey::Str("stack".into());
        if let Some(own) = self.own_property(this, &key)? {
            if own.accessor {
                // SetterThatIgnoresPrototypeProperties step 5: an own accessor
                // takes the [[Set]] path — for a proxy receiver that is the
                // proxy's own `set` trap; for an ordinary receiver the own
                // setter function. On %Error.prototype% itself the own
                // accessor is this very setter, so the recursive [[Set]] is
                // specified to surface as a TypeError instead.
                if own.setter.is_none() {
                    return Err(self.type_error("Cannot set stack with a getter-only accessor"));
                }
                // The recursion guard applies only to ordinary receivers: a
                // proxy's [[Set]] is its handler trap rather than the accessor
                // invocation, so only an ordinary object whose own setter is
                // this native — %Error.prototype% in any realm — re-enters
                // without terminating.
                let is_proxy = this
                    .cell
                    .map(|cell| self.kind(cell).map(|kind| kind == KIND_PROXY))
                    .transpose()?
                    .unwrap_or(false);
                // Step 5 is `Set(this, "stack", value, true)`: an own accessor
                // runs its setter. The only non-terminating shape is the
                // accessor being this very function object (a prototype's own
                // "stack" accessor), which the spec surfaces as a TypeError in
                // that setter's realm. A distinct setter — including the twin
                // installed on another realm's %Error.prototype% — runs in its
                // own realm, so a cross-realm setter brands its TypeError with
                // that realm.
                if !is_proxy
                    && let Some(setter) = own.setter
                    && setter.cell.is_some()
                    && setter.cell == callee.cell
                {
                    return Err(self.type_error("Cannot set stack on the prototype itself"));
                }
                if !is_proxy && let Some(setter) = own.setter {
                    let slots = setter
                        .cell
                        .map(|cell| self.realm_slots_of(cell))
                        .transpose()?
                        .flatten();
                    return match slots {
                        Some(slots) => self
                            .with_realm_slots(slots, |vm| {
                                vm.call_value(setter, this, &[value], CallMode::Call)
                            })
                            .map(|_| Val::undef()),
                        None => self
                            .call_value(setter, this, &[value], CallMode::Call)
                            .map(|_| Val::undef()),
                    };
                }
                self.set(this, key.clone(), value, this, true)?;
                return Ok(Val::undef());
            }
            if !own.writable {
                return Err(self.type_error("Cannot assign to non-writable stack"));
            }
            self.set_str(this, "stack", value, true)?;
            return Ok(Val::undef());
        }
        self.create_data_str(this, "stack", value)?;
        Ok(Val::undef())
    }

    /// `$262.createRealm` (test262 host contract): bootstraps a fresh,
    /// independent intrinsic set inside the shared heap. The slots array
    /// holding every intrinsic in canonical order lives in the realm object's
    /// hidden `target` field, keeping the whole graph alive exactly as long
    /// as the realm object — no named roots or side tables involved.
    pub(crate) fn realm_create(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        let boot =
            crate::native::bootstrap(&mut self.scope).map_err(|err| host(err.to_string()))?;
        // The canonical intrinsic table is built during bootstrap and hangs
        // off the realm-global's `target` edge; the realm record shares that
        // very table, so realm eval and native realm lookups agree on slots.
        let global_handle = self
            .scope
            .handle_from_root::<JsCell>(&boot.global)
            .map_err(fail_gc)?;
        let slots_cell = self
            .scope
            .read_field(global_handle, |cell| &cell.target)
            .map_err(fail_gc)?
            .ok_or_else(|| host("realm global lacks its intrinsic table"))?;
        let global_val = Val::from_cell(global_handle);
        // The realm record and its eval entry point belong to the child realm:
        // its intrinsics, not the creating realm's, chain them.
        let object_proto = self
            .realm_intrinsic(global_handle, 2)?
            .unwrap_or(self.object_proto);
        let realm_cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ORDINARY);
            cell.proto = token.field(object_proto);
            cell.target = token.field(slots_cell);
            cell
        })?;
        let realm_obj = Val::from_cell(realm_cell);
        self.create_data_str(realm_obj, "global", global_val)?;
        let function_proto = self
            .realm_intrinsic(global_handle, 3)?
            .unwrap_or(self.function_proto);
        let eval_fn = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_FUNCTION);
            cell.proto = token.field(function_proto);
            cell.realm = token.field(global_handle);
            cell.native_id = crate::native::N_262_REALM_EVAL;
            cell.length = 1.0;
            cell
        })?;
        self.define_own_property(
            Val::from_cell(eval_fn),
            &PKey::Str("length".into()),
            PropertyDesc {
                value: Some(Val::number(1.0)),
                writable: Some(false),
                enumerable: Some(false),
                configurable: Some(true),
                getter: None,
                setter: None,
            },
        )?;
        self.create_data_str(realm_obj, "eval", Val::from_cell(eval_fn))?;
        // test262 host contract: the realm record's script-evaluation entry
        // point is spelled `evalScript` — same child-realm indirect eval.
        self.create_data_str(realm_obj, "evalScript", Val::from_cell(eval_fn))?;
        Ok(realm_obj)
    }

    /// `$262.createRealm().eval` (test262 host contract): evaluates source in
    /// the child realm by swapping the interpreter's intrinsic fields to the
    /// child set for the duration of an indirect eval. Objects cross freely
    /// because both realms share the heap; intrinsics resolve per-realm
    /// because every prototype lookup reads the swapped fields.
    pub(crate) fn realm_eval(
        &mut self,
        this: Val<'gc>,
        input: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(this_cell) = this.cell else {
            return Err(self.type_error("realm eval requires a realm object receiver"));
        };
        let slots = self
            .scope
            .read_field(this_cell, |c| &c.target)
            .map_err(fail_gc)?
            .ok_or_else(|| self.type_error("realm eval requires a realm object receiver"))?;
        self.with_realm_slots(slots, |vm| vm.perform_eval(input, false, false))
    }

    /// Runs `body` with the intrinsic set of the realm whose canonical
    /// intrinsic table is `slots`, restoring the caller's set on every exit
    /// path. A builtin executes in its own realm (ECMA-262 §9.3.1), so both
    /// the host `$262.createRealm` eval entry and cross-realm constructor
    /// intrinsics (CreateDynamicFunction) run through this swap.
    fn with_realm_slots<T>(
        &mut self,
        slots: Gc<'gc, JsCell>,
        body: impl FnOnce(&mut Self) -> Result<T, Fail<'gc>>,
    ) -> Result<T, Fail<'gc>> {
        let slots_val = Val::from_cell(slots);
        let mut loaded: Vec<Gc<'gc, JsCell>> = Vec::new();
        for index in 0..crate::native::REALM_INTRINSIC_SLOTS {
            let value = self.get_str(slots_val, &index.to_string())?;
            let Some(cell) = value.cell else {
                return Err(host("child realm slots array is incomplete"));
            };
            loaded.push(cell);
        }
        // Save the outer intrinsic set, then install the table's realm. The
        // slot order matches `native::intrinsic_slot_handles`.
        let saved = (
            self.global,
            self.lexical,
            self.object_proto,
            self.function_proto,
            self.async_function_proto,
            self.generator_proto,
            self.iterator_helper_proto,
            self.generator_function_proto,
            self.async_generator_proto,
            self.async_generator_function_proto,
            self.array_proto,
            self.string_proto,
            self.number_proto,
            self.boolean_proto,
            self.symbol_proto,
            self.bigint_proto,
            self.error_proto,
            self.type_error_proto,
            self.reference_error_proto,
            self.syntax_error_proto,
            self.range_error_proto,
            self.eval_error_proto,
            self.uri_error_proto,
            self.regexp_proto,
            self.iter_proto,
            self.map_proto,
            self.set_proto,
            self.weak_map_proto,
            self.weak_set_proto,
            self.array_buffer_proto,
            self.data_view_proto,
            self.promise_proto,
            self.date_proto,
            self.promise_ctor,
            self.aggregate_error_proto,
            self.typed_protos,
        );
        self.global = loaded[0];
        self.lexical = loaded[1];
        self.object_proto = loaded[2];
        self.function_proto = loaded[3];
        self.async_function_proto = loaded[4];
        self.generator_proto = loaded[5];
        self.iterator_helper_proto = loaded[6];
        self.generator_function_proto = loaded[7];
        self.async_generator_proto = loaded[10];
        self.async_generator_function_proto = loaded[11];
        self.array_proto = loaded[14];
        self.string_proto = loaded[15];
        self.number_proto = loaded[16];
        self.boolean_proto = loaded[17];
        self.symbol_proto = loaded[18];
        self.bigint_proto = loaded[19];
        self.error_proto = loaded[20];
        self.type_error_proto = loaded[21];
        self.reference_error_proto = loaded[22];
        self.syntax_error_proto = loaded[23];
        self.range_error_proto = loaded[24];
        self.eval_error_proto = loaded[25];
        self.uri_error_proto = loaded[26];
        self.regexp_proto = loaded[27];
        self.iter_proto = loaded[28];
        self.map_proto = loaded[29];
        self.set_proto = loaded[30];
        self.weak_map_proto = loaded[31];
        self.weak_set_proto = loaded[32];
        self.array_buffer_proto = loaded[33];
        self.data_view_proto = loaded[34];
        self.promise_proto = loaded[35];
        self.date_proto = loaded[36];
        self.promise_ctor = loaded[37];
        self.aggregate_error_proto = loaded[38];
        for (index, typed) in loaded[40..crate::native::REALM_ARRAY_VALUES_SLOT as usize]
            .iter()
            .enumerate()
        {
            if let Some(slot) = self.typed_protos.get_mut(index) {
                *slot = *typed;
            }
        }
        let result = body(self);
        self.global = saved.0;
        self.lexical = saved.1;
        self.object_proto = saved.2;
        self.function_proto = saved.3;
        self.async_function_proto = saved.4;
        self.generator_proto = saved.5;
        self.iterator_helper_proto = saved.6;
        self.generator_function_proto = saved.7;
        self.async_generator_proto = saved.8;
        self.async_generator_function_proto = saved.9;
        self.array_proto = saved.10;
        self.string_proto = saved.11;
        self.number_proto = saved.12;
        self.boolean_proto = saved.13;
        self.symbol_proto = saved.14;
        self.bigint_proto = saved.15;
        self.error_proto = saved.16;
        self.type_error_proto = saved.17;
        self.reference_error_proto = saved.18;
        self.syntax_error_proto = saved.19;
        self.range_error_proto = saved.20;
        self.eval_error_proto = saved.21;
        self.uri_error_proto = saved.22;
        self.regexp_proto = saved.23;
        self.iter_proto = saved.24;
        self.map_proto = saved.25;
        self.set_proto = saved.26;
        self.weak_map_proto = saved.27;
        self.weak_set_proto = saved.28;
        self.array_buffer_proto = saved.29;
        self.data_view_proto = saved.30;
        self.promise_proto = saved.31;
        self.date_proto = saved.32;
        self.promise_ctor = saved.33;
        self.aggregate_error_proto = saved.34;
        self.typed_protos = saved.35;
        result
    }

    /// `PerformEval` (ECMA-262 §19.2.1.1).
    ///
    /// Implemented semantics: non-string input is returned unchanged; indirect eval
    /// runs in this realm's global environment; direct eval uses a fresh declarative
    /// environment whose outer environment is the caller's lexical environment;
    /// non-strict direct eval instantiates `var`/function bindings in the caller's
    /// variable environment; strict eval confines those bindings to the eval
    /// environment; and the script completion value (or abrupt completion) is the
    /// result. `%eval%` identity and syntactic directness are established by the
    /// caller before `direct` is set here.
    /// `%eval%` entry. Same-realm syntactic `eval(...)` is direct. A call to
    /// another realm's eval function is an indirect eval in that realm.
    pub(crate) fn call_eval(
        &mut self,
        callee: Val<'gc>,
        input: Val<'gc>,
        direct_syntax: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (home_global, home_lexical) = if let Some(cell) = callee.cell {
            let global = self
                .scope
                .read_field(cell, |object| &object.realm)
                .ok()
                .flatten();
            let lexical = self
                .scope
                .read_field(cell, |object| &object.env)
                .ok()
                .flatten();
            (global, lexical)
        } else {
            (None, None)
        };
        let foreign = home_global
            .is_some_and(|global| global.compressed().raw() != self.global.compressed().raw());
        if !foreign {
            let strict_caller = direct_syntax && self.frame_strict();
            return self.perform_eval(input, direct_syntax, strict_caller);
        }
        // Eval code executes in the realm of the eval function (ECMA-262
        // §19.2.1.1 steps 2-3 through the running execution context), so the
        // whole intrinsic set is installed, not just the global and lexical
        // roots — a `function*` created by this eval must chain through the
        // callee realm's %GeneratorFunction.prototype%.
        if let Some(cell) = callee.cell
            && let Some(slots) = self.realm_slots_of(cell)?
        {
            return self.with_realm_slots(slots, |vm| vm.perform_eval(input, false, false));
        }
        let saved_global = self.global;
        let saved_lexical = self.lexical;
        if let Some(global) = home_global {
            self.global = global;
        }
        if let Some(lexical) = home_lexical {
            self.lexical = lexical;
        }
        let result = self.perform_eval(input, false, false);
        self.global = saved_global;
        self.lexical = saved_lexical;
        result
    }

    pub(crate) fn perform_eval(
        &mut self,
        input: Val<'gc>,
        direct: bool,
        strict_caller: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        // Spec: ECMA-262 §19.2.1.1 step 2. Objects, including String wrapper
        // objects, are not source text and are returned unchanged. The exact
        // UTF-16 units are retained: a lone surrogate in the source is real
        // text, not a replacement character.
        let Some(source) = self.primitive_string_units(input)? else {
            return Ok(input);
        };
        let caller_index = self
            .frames
            .len()
            .checked_sub(1)
            .ok_or_else(|| host("eval without a calling frame"))?;
        let (
            caller_var_env,
            caller_this_owner,
            caller_in_function,
            caller_super_property,
            caller_super_call,
        ) = {
            let frame = self
                .frames
                .get(caller_index)
                .ok_or_else(|| host("eval without a calling frame"))?;
            (
                frame.var_env,
                frame.this_owner.unwrap_or(caller_index),
                self.meta(frame.func).is_ok_and(|meta| meta.new_target),
                frame.super_property,
                frame.super_call,
            )
        };
        let inherited_strict = direct && strict_caller;
        let script = parse_script_units(&source, inherited_strict)
            .map_err(|err| self.source_error(err.is_stack_exhausted(), &err.to_string()))?;
        let strict_eval = script.strict;
        if !strict_eval {
            let declared_in = if direct {
                caller_var_env
            } else {
                VariableEnv::Global
            };
            self.precheck_declarations(&script.body, script.strict, declared_in)?;
        }
        let in_function = direct && caller_in_function;
        // Spec: ECMA-262 §19.2.1.1 step 11.5. `new.target` is valid in eval
        // code only when the direct caller's own code can evaluate it — an
        // ordinary function body, or an arrow inheriting one. The scan does
        // not enter ordinary nested functions, which have their own binding.
        if !in_function && ast_contains_new_target(&script.body) {
            return Err(self.syntax_error("new.target is not valid in this eval code"));
        }
        let allow_super_property = direct && caller_super_property;
        let allow_super_call = direct && caller_super_call;
        // ECMA-262 §15.7.1 — direct eval inside a class field initializer or
        // static block inherits the arguments-less lexical context, so its
        // source text is scanned before any compilation or execution.
        let caller_no_arguments = direct
            && self
                .frames
                .get(caller_index)
                .is_some_and(|frame| self.meta(frame.func).is_ok_and(|meta| meta.no_arguments));
        if caller_no_arguments && ae_js_bytecode::script_contains_arguments(&script.body) {
            return Err(self
                .syntax_error("'arguments' is not allowed in class field initializer eval code"));
        }
        // Spec: ECMA-262 §19.2.1.1 step 10 — a direct eval runs with the
        // running execution context's PrivateEnvironment, so the caller
        // function's captured private-name chain is visible inside the eval
        // source. Indirect eval receives the empty private environment.
        let caller_private: Vec<(String, String)> = if direct {
            self.frames
                .get(caller_index)
                .and_then(|frame| self.program.functions.get(value::u32_as_usize(frame.func)))
                .map(|func| func.private_names.clone())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let compiled = ae_js_bytecode::compile_script_eval(
            &script,
            allow_super_property,
            allow_super_call,
            caller_no_arguments,
            in_function,
            &caller_private,
        )
        .map_err(|err| self.source_error(err.is_stack_exhausted(), &err.to_string()))?;
        let main = link(std::rc::Rc::make_mut(&mut self.program), compiled)
            .map_err(|err| host(err.to_string()))?;

        // Spec: ECMA-262 §19.2.1.1 steps 16–18. Both direct and indirect eval
        // receive a fresh lexical environment. Only non-strict direct eval uses
        // the caller's VariableEnvironment for `var` bindings; strict eval uses
        // the fresh lexical environment as its VariableEnvironment.
        let parent = if direct {
            self.envs.last().copied().or(Some(self.lexical))
        } else {
            Some(self.lexical)
        };
        let lex_env = self.alloc_env(parent, false, false, None)?;
        let mut var_env = if direct {
            caller_var_env
        } else {
            VariableEnv::Global
        };
        if strict_eval {
            var_env = VariableEnv::Declarative(lex_env);
        } else if direct
            && let VariableEnv::Declarative(target) = var_env
            && self
                .frames
                .get(caller_index)
                .is_some_and(|frame| frame.param_phase)
        {
            // ECMA-262 §19.2.1.4 step 3.b: a var name may not hoist over a
            // binding in any declarative environment between the eval's own
            // environment and its variable environment. With parameter
            // expressions the parameter environment (and the arguments
            // object bound there, §10.2.11 step 22) sits exactly there:
            // `function f(p = eval("var arguments")) { function arguments() {} }`
            // is a SyntaxError. The engine's parameter prologue shares one
            // environment with the variable environment, so while the
            // prologue runs that environment itself is the intervening scope.
            for name in ae_js_bytecode::eval_var_declared_names(&script.body, script.strict) {
                let mut current = Some(lex_env);
                while let Some(env) = current {
                    if self.find_binding(env, &name)?.is_some() {
                        return Err(
                            self.syntax_error(&format!("redeclaration of '{name}' in eval code"))
                        );
                    }
                    if env == target {
                        break;
                    }
                    current = self.env_snap(env)?.parent;
                }
            }
        }

        let (
            this,
            this_uninit,
            new_target,
            callee,
            captured_env,
            this_owner,
            super_property,
            super_call,
        ) = if direct {
            let owner = self
                .frames
                .get(caller_this_owner)
                .ok_or_else(|| host("missing eval this owner"))?;
            let caller = self
                .frames
                .get(caller_index)
                .ok_or_else(|| host("eval without a calling frame"))?;
            (
                Val {
                    bits: owner.this_bits,
                    cell: owner.this_cell,
                },
                owner.this_uninit,
                owner.new_target,
                caller.callee,
                caller.captured_env,
                Some(caller_this_owner),
                caller_super_property,
                caller_super_call,
            )
        } else {
            (
                self.global_val(),
                false,
                Val::undef(),
                Val::undef(),
                None,
                None,
                false,
                false,
            )
        };
        let depth = self.frames.len();
        self.push_frame(
            main,
            this,
            this_uninit,
            new_target,
            Vec::new(),
            captured_env,
            false,
            NO_DST,
            callee,
        )?;
        self.envs.push(lex_env);
        {
            let frame = self
                .frames
                .last_mut()
                .ok_or_else(|| host("no eval frame"))?;
            frame.first_env_done = true;
            frame.var_env = var_env;
            frame.eval_frame = true;
            frame.this_owner = this_owner;
            frame.in_function = in_function;
            frame.super_property = super_property;
            frame.super_call = super_call;
            frame.strict = strict_eval;
        }
        self.run_until(depth)?;
        Ok(self.returned.take().unwrap_or_else(Val::undef))
    }

    fn eval_script_impl(
        &mut self,
        input: Val<'gc>,
        direct: bool,
        strict_caller: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        // Spec: ECMA-262 §19.2.1.1 step 2. Objects, including String wrapper
        // objects, are not source text and are returned unchanged. The exact
        // UTF-16 units are retained: a lone surrogate in the source is real
        // text, not a replacement character.
        let Some(source) = self.primitive_string_units(input)? else {
            return Ok(input);
        };
        let caller_index = self
            .frames
            .len()
            .checked_sub(1)
            .ok_or_else(|| host("eval without a calling frame"))?;
        let (
            caller_var_env,
            caller_this_owner,
            caller_in_function,
            caller_super_property,
            caller_super_call,
        ) = {
            let frame = self
                .frames
                .get(caller_index)
                .ok_or_else(|| host("eval without a calling frame"))?;
            (
                frame.var_env,
                frame.this_owner.unwrap_or(caller_index),
                self.meta(frame.func).is_ok_and(|meta| meta.new_target),
                frame.super_property,
                frame.super_call,
            )
        };
        let inherited_strict = direct && strict_caller;
        let script = parse_script_units(&source, inherited_strict)
            .map_err(|err| self.source_error(err.is_stack_exhausted(), &err.to_string()))?;
        let strict_eval = script.strict;
        // `$262.evalScript` evaluates a classic script, so global declaration
        // instantiation validates every name before creating any binding.
        self.precheck_declarations(&script.body, script.strict, VariableEnv::Global)?;
        let in_function = direct && caller_in_function;
        // Spec: ECMA-262 §19.2.1.1 step 11.5. `new.target` is valid in eval
        // code only when the direct caller's own code can evaluate it — an
        // ordinary function body, or an arrow inheriting one. The scan does
        // not enter ordinary nested functions, which have their own binding.
        if !in_function && ast_contains_new_target(&script.body) {
            return Err(self.syntax_error("new.target is not valid in this eval code"));
        }
        let allow_super_property = direct && caller_super_property;
        let allow_super_call = direct && caller_super_call;
        // ECMA-262 §15.7.1 — direct eval inside a class field initializer or
        // static block inherits the arguments-less lexical context, so its
        // source text is scanned before any compilation or execution.
        let caller_no_arguments = direct
            && self
                .frames
                .get(caller_index)
                .is_some_and(|frame| self.meta(frame.func).is_ok_and(|meta| meta.no_arguments));
        if caller_no_arguments && ae_js_bytecode::script_contains_arguments(&script.body) {
            return Err(self
                .syntax_error("'arguments' is not allowed in class field initializer eval code"));
        }
        let compiled = compile_script_with_super(
            &script,
            allow_super_property,
            allow_super_call,
            caller_no_arguments,
            in_function,
        )
        .map_err(|err| self.source_error(err.is_stack_exhausted(), &err.to_string()))?;
        let main = link(std::rc::Rc::make_mut(&mut self.program), compiled)
            .map_err(|err| host(err.to_string()))?;

        // Spec: ECMA-262 §19.2.1.1 steps 16–18. Both direct and indirect eval
        // receive a fresh lexical environment. Only non-strict direct eval uses
        // the caller's VariableEnvironment for `var` bindings; strict eval uses
        // the fresh lexical environment as its VariableEnvironment.
        let parent = if direct {
            self.envs.last().copied().or(Some(self.lexical))
        } else {
            Some(self.lexical)
        };
        let _ = parent;
        // evalScript evaluates as a classic script — lexical declarations
        // instantiate in the shared global lexical environment, not a
        // per-eval one, and `var` always reaches the global object.
        let lex_env = self.lexical;
        let var_env = if direct {
            caller_var_env
        } else {
            VariableEnv::Global
        };
        let _ = strict_eval;

        let (
            this,
            this_uninit,
            new_target,
            callee,
            captured_env,
            this_owner,
            super_property,
            super_call,
        ) = if direct {
            let owner = self
                .frames
                .get(caller_this_owner)
                .ok_or_else(|| host("missing eval this owner"))?;
            let caller = self
                .frames
                .get(caller_index)
                .ok_or_else(|| host("eval without a calling frame"))?;
            (
                Val {
                    bits: owner.this_bits,
                    cell: owner.this_cell,
                },
                owner.this_uninit,
                owner.new_target,
                caller.callee,
                caller.captured_env,
                Some(caller_this_owner),
                caller_super_property,
                caller_super_call,
            )
        } else {
            (
                self.global_val(),
                false,
                Val::undef(),
                Val::undef(),
                None,
                None,
                false,
                false,
            )
        };
        let depth = self.frames.len();
        self.push_frame(
            main,
            this,
            this_uninit,
            new_target,
            Vec::new(),
            captured_env,
            false,
            NO_DST,
            callee,
        )?;
        self.envs.push(lex_env);
        {
            let frame = self
                .frames
                .last_mut()
                .ok_or_else(|| host("no eval frame"))?;
            frame.first_env_done = true;
            frame.var_env = var_env;
            frame.eval_frame = true;
            frame.classic_script = true;
            frame.this_owner = this_owner;
            frame.in_function = in_function;
            frame.super_property = super_property;
            frame.super_call = super_call;
            frame.strict = strict_eval;
        }
        self.run_until(depth)?;
        Ok(self.returned.take().unwrap_or_else(Val::undef))
    }

    /// test262 `$262.evalScript`: classic-script evaluation in the current
    /// realm — global-object var instantiation plus shared-lexical-env
    /// lexical declarations, exactly like a concatenated `<script>`.
    pub(crate) fn eval_script(&mut self, input: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.eval_script_impl(input, false, false)
    }

    /// Validates every declaration an eval or classic script introduces before
    /// any binding is created, so a rejected program leaves the global object
    /// and the enclosing environment untouched (ECMA-262 §16.1.7 steps 9-10,
    /// §19.2.1.1 steps 9-13).
    fn precheck_declarations(
        &mut self,
        body: &[Stmt],
        strict: bool,
        var_env: VariableEnv<'gc>,
    ) -> Result<(), Fail<'gc>> {
        let var_names = ae_js_bytecode::eval_var_declared_names(body, strict);
        let mut fn_names: Vec<String> = Vec::new();
        for stmt in body {
            if let Stmt::Function { func, .. } = stmt
                && let Some(name) = &func.name
                && !fn_names.iter().any(|seen| seen == name)
            {
                fn_names.push(name.clone());
            }
        }
        if let VariableEnv::Declarative(target) = var_env {
            // A var name may not hoist over a lexical binding in any block
            // between the eval and its variable environment.
            for name in &var_names {
                let mut current = self.envs.last().copied();
                let mut seen = Vec::new();
                while let Some(env) = current {
                    if env.compressed().raw() == target.compressed().raw() {
                        break;
                    }
                    let raw = env.compressed().raw();
                    if seen.contains(&raw) {
                        break;
                    }
                    seen.push(raw);
                    if let Some(index) = self.find_binding(env, name)? {
                        let kind = self
                            .scope
                            .get(env)
                            .map_err(fail_gc)?
                            .bindings_slice()
                            .get(index)
                            .map(|binding| binding.kind)
                            .unwrap_or(BIND_VAR);
                        if kind != BIND_VAR {
                            return Err(self.syntax_error(&format!(
                                "Identifier '{name}' has already been declared"
                            )));
                        }
                    }
                    current = self.env_snap(env)?.parent;
                }
            }
            return Ok(());
        }
        let global = self.global;
        for name in var_names.iter().chain(fn_names.iter()) {
            if self.find_binding(self.lexical, name)?.is_some() {
                return Err(
                    self.syntax_error(&format!("Identifier '{name}' has already been declared"))
                );
            }
        }
        let extensible = self.extensible(self.global_val())?;
        for name in &var_names {
            let key = PKey::Str(name.as_str().into());
            if self.prop_at(global, &key)?.is_none() && !extensible {
                return Err(self.type_error(&format!("cannot declare global variable '{name}'")));
            }
        }
        for name in &fn_names {
            let key = PKey::Str(name.as_str().into());
            match self.prop_at(global, &key)? {
                None => {
                    if !extensible {
                        return Err(
                            self.type_error(&format!("cannot declare global function '{name}'"))
                        );
                    }
                }
                Some(view) => {
                    if !view.configurable && (view.accessor || !view.writable || !view.enumerable) {
                        return Err(
                            self.type_error(&format!("cannot declare global function '{name}'"))
                        );
                    }
                }
            }
        }
        Ok(())
    }

    fn alloc_env(
        &mut self,
        parent: Option<Gc<'gc, JsCell>>,
        derived: bool,
        with_obj: bool,
        target: Option<Gc<'gc, JsCell>>,
    ) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ENV);
            cell.derived = derived;
            cell.with_obj = with_obj;
            cell.parent = token.field_option(parent);
            cell.target = token.field_option(target);
            cell
        })
    }

    fn env_snap(&self, env: Gc<'gc, JsCell>) -> Result<EnvSnap<'gc>, Fail<'gc>> {
        // One owner verification for the whole record; the parent and target
        // edges are validated individually by `resolve_field`.
        let object = self.scope.get(env).map_err(fail_gc)?;
        Ok(EnvSnap {
            derived: object.derived,
            parent: self.scope.resolve_field(&object.parent).map_err(fail_gc)?,
        })
    }

    fn env_parent_null(&self, env: Gc<'gc, JsCell>) -> Result<bool, Fail<'gc>> {
        Ok(self.scope.get(env).map_err(fail_gc)?.parent.is_null())
    }

    fn var_env(&self) -> Result<Option<Gc<'gc, JsCell>>, Fail<'gc>> {
        let mut current = self.envs.last().copied();
        let mut seen = ChainSeen::new();
        while let Some(env) = current {
            let raw = env.compressed().raw();
            if seen.visit(raw) {
                break;
            }
            let snap = self.env_snap(env)?;
            if self.kind(env)? == KIND_ENV && snap.derived {
                return Ok(Some(env));
            }
            current = snap.parent;
        }
        Ok(None)
    }

    fn lookup(&mut self, name: &str) -> Result<Option<Found<'gc>>, Fail<'gc>> {
        let mut current = self.envs.last().copied();
        let mut seen = ChainSeen::new();
        // Only an object environment consults a property key, so the key is
        // built on first use instead of on every identifier read.
        let mut object_key: Option<PKey> = None;
        while let Some(env) = current {
            let raw = env.compressed().raw();
            if seen.visit(raw) {
                break;
            }
            // One verified read supplies the environment's flags, its parent
            // edge, and its binding table. Snapshotting the cell and then
            // reading it again for the binding index would validate the same
            // environment twice per level, and an identifier read walks this
            // loop once per enclosing scope.
            let (with_obj, binding, mut parent, target) = {
                let object = self.scope.get(env).map_err(fail_gc)?;
                let binding = object.binding_pos(name);
                let parent = self.scope.resolve_field(&object.parent).map_err(fail_gc)?;
                // The target edge backs a `with` object environment only;
                // resolving it elsewhere would validate a null edge per level.
                let target = if object.with_obj {
                    self.scope.resolve_field(&object.target).map_err(fail_gc)?
                } else {
                    None
                };
                (object.with_obj, binding, parent, target)
            };
            let mut env = env;
            if with_obj && let Some(target) = target {
                let key = match object_key.take() {
                    Some(key) => key,
                    None => parse_key(name),
                };
                // Object-environment HasBinding order (ECMA-262 §8.1.1.2.1):
                // the property-existence check runs first and a miss ends
                // the lookup without ever reading `Symbol.unscopables` —
                // only a present binding consults the exclusion list.
                // Root `env` and `target` across `has` / `unscopable` because a
                // Proxy `has` trap or `@@unscopables` getter can run arbitrary JS
                // and trigger moving/compacting GC, relocating `env`, `target`,
                // and `parent`.
                let (found_obj, updated_env, updated_parent) = self.with_native_roots(|vm| {
                    let env_root = vm.root_cell(env);
                    let target_root = vm.root_native(Val::from_cell(target));
                    let found = vm.has(target_root.get(vm), &key)?
                        && !vm.unscopable(target_root.get(vm), name)?;
                    if found {
                        return Ok((Some(target_root.get(vm)), env_root.get(vm), None));
                    }
                    let cur_env = env_root.get(vm);
                    let cur_parent = {
                        let object = vm.scope.get(cur_env).map_err(fail_gc)?;
                        vm.scope.resolve_field(&object.parent).map_err(fail_gc)?
                    };
                    Ok((None, cur_env, cur_parent))
                })?;
                object_key = Some(key);
                if let Some(target_val) = found_obj {
                    return Ok(Some(Found::Object(target_val)));
                }
                env = updated_env;
                parent = updated_parent;
            }
            if let Some(index) = binding {
                return Ok(Some(Found::Binding { env, index }));
            }
            current = parent;
        }
        Ok(None)
    }

    fn unscopable(&mut self, obj: Val<'gc>, name: &str) -> Result<bool, Fail<'gc>> {
        let mark = self.get(obj, PKey::Sym(SYM_UNSCOPABLES), obj)?;
        if !self.is_object(mark)? {
            return Ok(false);
        }
        let bit = self.get_str(mark, name)?;
        self.to_boolean(bit)
    }

    fn find_binding(&self, env: Gc<'gc, JsCell>, name: &str) -> Result<Option<usize>, Fail<'gc>> {
        let object = self.scope.get(env).map_err(fail_gc)?;
        Ok(object.binding_pos(name))
    }

    fn add_binding(
        &mut self,
        env: Gc<'gc, JsCell>,
        name: &str,
        kind: u8,
        mutable: bool,
        initialized: bool,
        deletable: bool,
    ) -> Result<(), Fail<'gc>> {
        self.scope
            .mutate_cell_payload(env, |cell| {
                cell.push_binding(Binding {
                    name: name.into(),
                    kind,
                    mutable,
                    initialized,
                    deletable,
                    slot: crate::cell::Slot::undef(),
                    alias_env: ae_gc::GcField::null(),
                    alias_index: 0,
                });
            })
            .map_err(fail_gc)?;
        Ok(())
    }

    fn import_target(
        &self,
        env: Gc<'gc, JsCell>,
        index: usize,
    ) -> Result<(Gc<'gc, JsCell>, usize), Fail<'gc>> {
        let alias = self
            .scope
            .read_field(env, |cell| &cell.bindings_slice()[index].alias_env)
            .map_err(fail_gc)?;
        let alias_index = self
            .scope
            .get(env)
            .map_err(fail_gc)?
            .bindings_slice()
            .get(index)
            .map(|binding| binding.alias_index)
            .unwrap_or(0);
        let Some(target) = alias else {
            return Err(host("import binding has no target"));
        };
        Ok((target, usize::try_from(alias_index).unwrap_or(usize::MAX)))
    }

    fn binding_view(&self, env: Gc<'gc, JsCell>, index: usize) -> Result<BindingView, Fail<'gc>> {
        let object = self.scope.get(env).map_err(fail_gc)?;
        let Some(binding) = object.bindings_slice().get(index) else {
            return Err(host("bad binding"));
        };
        Ok(BindingView {
            index,
            kind: binding.kind,
            mutable: binding.mutable,
            initialized: binding.initialized,
            imm: binding.slot.imm,
            edge: binding.slot.edge.raw().raw(),
        })
    }

    fn read_binding(
        &mut self,
        env: Gc<'gc, JsCell>,
        index: usize,
        check_tdz: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let view = self.binding_view(env, index)?;
        if view.kind == crate::cell::BIND_IMPORT {
            let (target_env, target_index) = self.import_target(env, index)?;
            return self.read_binding(target_env, target_index, true);
        }
        if check_tdz && !view.initialized {
            // ECMA-262 §13.3.1 — reading an uninitialized lexical binding is a
            // catchable ReferenceError, never a host condition.
            return Err(self.reference_error("cannot access binding before initialization"));
        }
        self.read_edge(env, view.imm, view.edge, move |object| {
            object
                .bindings_slice()
                .get(view.index)
                .map(|binding| &binding.slot.edge)
                .unwrap_or(&object.proto)
        })
    }

    fn write_binding(
        &mut self,
        env: Gc<'gc, JsCell>,
        index: usize,
        value: Val<'gc>,
        init: bool,
    ) -> Result<(), Fail<'gc>> {
        let ok = self
            .scope
            .mutate_cell_field(
                env,
                |cell| binding_edge(cell, index),
                |cell, token| {
                    let Some(binding) = cell.bindings_slice_mut().get_mut(index) else {
                        return false;
                    };
                    write_slot(token, &mut binding.slot, value);
                    if init {
                        binding.initialized = true;
                    }
                    true
                },
            )
            .map_err(fail_gc)?;
        if ok { Ok(()) } else { Err(host("bad binding")) }
    }

    fn global_val(&self) -> Val<'gc> {
        Val::from_cell(self.global)
    }

    fn take_args(&mut self) -> Result<Vec<Val<'gc>>, Fail<'gc>> {
        let Some(mark) = self.marks.pop() else {
            return Err(host("missing ArgMark"));
        };
        if mark > self.arg_stack.len() {
            return Err(host("bad argument mark"));
        }
        let mut args = self.slot_pool.take();
        args.extend(self.arg_stack.drain(mark..));
        Ok(args)
    }

    fn launch(
        &mut self,
        callee: Val<'gc>,
        this: Val<'gc>,
        args: Vec<Val<'gc>>,
        new_target: Val<'gc>,
        construct: bool,
        dst: u32,
        direct_eval: bool,
    ) -> Result<Invoke<'gc>, Fail<'gc>> {
        if let Some(cell) = callee.cell
            && self.kind(cell)? == KIND_PROXY
        {
            let receiver = if construct { new_target } else { this };
            let result = self.proxy_call(cell, receiver, args, construct)?;
            self.store_result(dst, result)?;
            return Ok(Invoke::Done(result));
        }
        // test262 host: calling the [[IsHTMLDDA]] object returns null. GetMethod
        // therefore invokes it (the match/replace/iterator tests) rather than
        // treating the value as a missing method.
        if let Some(cell) = callee.cell
            && self.kind(cell)? == KIND_HTMLDDA
        {
            if construct {
                return Err(self.type_error("Value is not a constructor"));
            }
            let result = Val::null();
            self.store_result(dst, result)?;
            return Ok(Invoke::Done(result));
        }
        if !self.is_callable(callee)? {
            return Err(self.type_error("Value is not a function"));
        }
        let snap = self.func_snap(callee)?;
        if construct && !snap.constructable {
            return Err(self.type_error("Value is not a constructor"));
        }
        if snap.native_id != 0 {
            let receiver = if construct {
                Val::undef()
            } else {
                self.coerce_this(this, true)?
            };
            let nt = if construct { new_target } else { Val::undef() };
            // Natives execute in their own realm but run frameless here, so
            // the callee is tracked explicitly for the duration of the call —
            // error branding reads the innermost active builtin's capture.
            if let Some(cell) = callee.cell {
                self.native_callees.push(cell);
            }
            let called = native::call(
                self,
                snap.native_id,
                callee,
                receiver,
                &args,
                nt,
                construct,
                direct_eval,
            );
            if callee.cell.is_some() {
                self.native_callees.pop();
            }
            let result = called?;
            self.store_result(dst, result)?;
            return Ok(Invoke::Done(result));
        }
        if construct {
            if snap.arrow || !snap.constructable {
                return Err(self.type_error("Value is not a constructor"));
            }
            return self.launch_construct(callee, snap, args, new_target, dst);
        }
        if snap.derived || snap.class_ctor {
            // ECMA-262 §10.2.1 step 2: the throw happens in the class's own
            // realm, so its `TypeError` brands that realm even when the caller
            // is elsewhere.
            return Err(self.type_error_for_callee(
                callee,
                "Class constructor cannot be invoked without 'new'",
            ));
        }
        let (receiver, nt, uninit) = if snap.arrow {
            let uninit = match snap.this_val.cell {
                Some(cell) => self.kind(cell)? == KIND_ENV,
                None => value::tag_of(snap.this_val.bits) == Some(TAG_UNINIT),
            };
            (snap.this_val, snap.target_val, uninit)
        } else {
            (
                self.coerce_this_for_callee(callee, this, snap.strict)?,
                Val::undef(),
                false,
            )
        };
        self.push_frame(
            snap.func_id,
            receiver,
            uninit,
            nt,
            args,
            snap.env,
            false,
            dst,
            callee,
        )?;
        if snap.arrow
            && let Some(cell) = callee.cell
        {
            let ctor = self
                .scope
                .read_field(cell, JsCell::captured_ctor_field)
                .map_err(fail_gc)?;
            if let Some(ctor) = ctor {
                let derived = self.scope.get(ctor).map_err(fail_gc)?.derived;
                if let Some(frame) = self.frames.last_mut() {
                    frame.super_call = derived;
                }
            }
        }
        Ok(Invoke::Pushed)
    }

    fn launch_construct(
        &mut self,
        callee: Val<'gc>,
        snap: FuncSnap<'gc>,
        args: Vec<Val<'gc>>,
        new_target: Val<'gc>,
        dst: u32,
    ) -> Result<Invoke<'gc>, Fail<'gc>> {
        if snap.derived {
            self.push_frame(
                snap.func_id,
                Val::undef(),
                true,
                new_target,
                args,
                snap.env,
                true,
                dst,
                callee,
            )?;
            return Ok(Invoke::Pushed);
        }
        self.with_native_roots(|vm| {
            let callee_root = vm.root_native(callee);
            let new_target_root = vm.root_native(new_target);
            let env_root = snap.env.map(|e| vm.root_cell(e));
            let arg_roots: Vec<_> = args.iter().map(|&a| vm.root_native(a)).collect();
            let instance = vm.make_instance(new_target_root.get(vm))?;
            let instance_root = vm.root_native(instance);
            let inits = vm.byte_func(snap.func_id)?.field_inits.clone();
            if !inits.is_empty() {
                vm.run_inits(
                    &inits,
                    instance_root.get(vm),
                    env_root.map(|r| r.get(vm)),
                    callee_root.get(vm),
                )?;
            }
            let restored_args: Vec<_> = arg_roots.into_iter().map(|r| r.get(vm)).collect();
            vm.push_frame(
                snap.func_id,
                instance_root.get(vm),
                false,
                new_target_root.get(vm),
                restored_args,
                env_root.map(|r| r.get(vm)),
                true,
                dst,
                callee_root.get(vm),
            )?;
            Ok(Invoke::Pushed)
        })
    }

    pub(crate) fn construct(
        &mut self,
        callee: Val<'gc>,
        args: Vec<Val<'gc>>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.construct_with_new_target(callee, args, callee)
    }

    /// `Construct` with an explicit `newTarget` (ECMA-262 §7.3.13).
    pub(crate) fn construct_with_new_target(
        &mut self,
        callee: Val<'gc>,
        args: Vec<Val<'gc>>,
        new_target: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.invoke(callee, Val::undef(), args, new_target, true)
    }

    /// `IsConstructor` (ECMA-262 §7.2.4) for ordinary, built-in, and bound functions.
    pub(crate) fn is_constructor(&mut self, value: Val<'gc>) -> Result<bool, Fail<'gc>> {
        if !self.is_callable(value)? {
            return Ok(false);
        }
        Ok(self.func_snap(value)?.constructable)
    }

    /// Computed static class element keys may not be the string
    /// `prototype` (ECMA-262 §15.7.14 — the runtime half of the ban, since
    /// computed keys are unknowable at parse time).
    pub(crate) fn check_static_key(&mut self, key: Val<'gc>) -> Result<(), Fail<'gc>> {
        if let Some(text) = self.primitive_string(key)? {
            if text == "prototype" {
                return Err(self.type_error("static class elements may not be named 'prototype'"));
            }
        }
        Ok(())
    }

    /// Class heritage validation (ECMA-262 §15.7.14 steps 5-8): the
    /// non-null extends value must be a constructor, and the value of its
    /// `prototype` property must be an object or null. Returns the
    /// prototype parent.
    pub(crate) fn class_heritage_proto(
        &mut self,
        super_val: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !self.is_constructor(super_val)? {
            return Err(self.type_error("class heritage is not a constructor"));
        }
        let proto = self.get_str(super_val, "prototype")?;
        let is_object = self.is_object(proto)?;
        if !is_object && !self.is_null(proto) {
            return Err(self.type_error("class heritage prototype is not an object or null"));
        }
        Ok(proto)
    }

    pub(crate) fn invoke(
        &mut self,
        callee: Val<'gc>,
        this: Val<'gc>,
        args: Vec<Val<'gc>>,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.check_stack()?;
        let depth = self.frames.len();
        match self.launch(callee, this, args, new_target, construct, NO_DST, false)? {
            Invoke::Done(value) => Ok(value),
            Invoke::Pushed => {
                self.run_until(depth)?;
                Ok(self.returned.take().unwrap_or_else(Val::undef))
            }
        }
    }

    /// `OrdinaryCallBindThis` (ECMA-262 §9.2.1.2) for a function whose realm
    /// may differ from the caller's: a non-strict call binds the callee
    /// realm's global for a nullish `this` (step 6.a.i) and boxes primitives
    /// with the callee realm's wrapper prototypes (step 7's ToObject).
    fn coerce_this_for_callee(
        &mut self,
        callee: Val<'gc>,
        this: Val<'gc>,
        strict: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if strict || self.is_object(this)? {
            return Ok(this);
        }
        let Some(cell) = callee.cell else {
            return self.coerce_this(this, strict);
        };
        let Some(global) = self.realm_global_of(cell)? else {
            return self.coerce_this(this, strict);
        };
        if global == self.global {
            return self.coerce_this(this, strict);
        }
        if self.is_nullish(this) {
            return Ok(Val::from_cell(global));
        }
        match self.realm_slots_of(cell)? {
            Some(slots) => self.with_realm_slots(slots, |vm| vm.to_object(this)),
            None => self.coerce_this(this, strict),
        }
    }

    fn coerce_this(&mut self, this: Val<'gc>, strict: bool) -> Result<Val<'gc>, Fail<'gc>> {
        if strict || self.is_object(this)? {
            return Ok(this);
        }
        if self.is_nullish(this) {
            return Ok(self.global_val());
        }
        self.to_object(this)
    }

    /// GetPrototypeFromConstructor's realm fallback (ECMA-262 §10.1.10 step
    /// 3): when the constructor's own `prototype` is not an object, the
    /// intrinsic comes from the constructor's function realm — captured as
    /// the realm-global on the function cell at creation. The intrinsic is
    /// named after the constructor property of the object's current
    /// prototype, resolved as a global property of that realm. `None` means
    /// the same-realm fast path, where the allocation default already holds.
    pub(crate) fn ctor_realm_proto(
        &mut self,
        obj: Val<'gc>,
        new_target: Val<'gc>,
    ) -> Result<Option<Gc<'gc, JsCell>>, Fail<'gc>> {
        let Some(target_cell) = new_target.cell else {
            return Ok(None);
        };
        let Some(global) = self.get_function_realm(target_cell)? else {
            return Ok(None);
        };
        if global == self.global {
            return Ok(None);
        }
        let Some(obj_cell) = obj.cell else {
            return Ok(None);
        };
        let Some(cur_proto) = self
            .scope
            .read_field(obj_cell, |c| &c.proto)
            .map_err(fail_gc)?
        else {
            return Ok(None);
        };
        let ctor = self.get(
            Val::from_cell(cur_proto),
            PKey::Str("constructor".into()),
            obj,
        )?;
        if !self.is_object(ctor)? {
            return Ok(None);
        }
        let name_val = self.get_str(ctor, "name")?;
        let Some(name) = self.primitive_string(name_val)? else {
            return Ok(None);
        };
        if name.is_empty() {
            return Ok(None);
        }
        self.ctor_realm_proto_named(new_target, &name)
    }
    /// Spec: ECMA-262 §7.3.22, GetFunctionRealm. Follow bound and proxy
    /// targets before using the realm. Any proxy on the path can be revoked.
    fn get_function_realm(
        &mut self,
        mut cell: Gc<'gc, JsCell>,
    ) -> Result<Option<Gc<'gc, JsCell>>, Fail<'gc>> {
        loop {
            self.charge_step()?;
            let target = match self.kind(cell)? {
                KIND_PROXY => self.proxy_parts(cell)?.0.cell,
                KIND_FUNCTION if self.scope.get(cell).map_err(fail_gc)?.native_id == N_BOUND => {
                    self.scope
                        .read_field(cell, |object| &object.target)
                        .map_err(fail_gc)?
                }
                _ => return self.realm_global_of(cell),
            };
            cell = target.ok_or_else(|| host("missing function target"))?;
        }
    }

    /// The name-resolved core of [`Interp::ctor_realm_proto`]: the intrinsic
    /// constructor is the named property of the constructor's realm-global
    /// and its `prototype` property is the cross-realm default.
    pub(crate) fn ctor_realm_proto_named(
        &mut self,
        new_target: Val<'gc>,
        name: &str,
    ) -> Result<Option<Gc<'gc, JsCell>>, Fail<'gc>> {
        let Some(target_cell) = new_target.cell else {
            return Ok(None);
        };
        let Some(global) = self.get_function_realm(target_cell)? else {
            return Ok(None);
        };
        if global == self.global {
            return Ok(None);
        }
        let intrinsic = self.get_str(Val::from_cell(global), name)?;
        if !self.is_object(intrinsic)? {
            return Ok(None);
        }
        let proto = self.get_str(intrinsic, "prototype")?;
        Ok(proto.cell)
    }
    fn make_instance(&mut self, new_target: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let proto_val = self.get_str(new_target, "prototype")?;
        let proto = if self.is_object(proto_val)? {
            proto_val.cell.unwrap_or(self.object_proto)
        } else if let Some(realm_proto) = self.ctor_realm_proto_named(new_target, "Object")? {
            realm_proto
        } else {
            self.object_proto
        };
        self.alloc_ordinary(proto)
    }

    /// Spec: proposal-decorators `addInitializer` timing. Every entry of `arr`
    /// runs with `this` and no arguments, in ascending index order. Return
    /// values are discarded; the first throw aborts the sequence.
    pub(crate) fn run_initializer_list(
        &mut self,
        arr: Val<'gc>,
        this: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let arr_root = vm.root_native(arr);
            let this_root = vm.root_native(this);
            let len_val = vm.get_str(arr_root.get(vm), "length")?;
            let len = vm.to_length(len_val)?;
            let mut index: u64 = 0;
            while (index as f64) < len {
                let func = vm.get_index64(arr_root.get(vm), index)?;
                if !vm.is_callable(func)? {
                    return Err(vm.type_error("decorator initializer must be callable"));
                }
                vm.call_value(func, this_root.get(vm), &[], CallMode::Call)?;
                index += 1;
            }
            Ok(())
        })
    }

    fn run_inits(
        &mut self,
        ids: &[u32],
        this: Val<'gc>,
        env: Option<Gc<'gc, JsCell>>,
        ctor: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        if ids.is_empty() {
            return Ok(());
        }
        // ECMA-262 §15.7.14: field initializers are function objects whose
        // [[HomeObject]] is the class prototype, so `super` references inside
        // initializers resolve against the superclass. Root `this`, `env`, and
        // `home` across every initializer evaluation so GC cannot sweep them.
        self.with_native_roots(|vm| {
            let this_root = vm.root_native(this);
            let env_root = env.map(|e| vm.root_cell(e));
            let home_root = if ctor.cell.is_some() {
                vm.get_str(ctor, "prototype")
                    .ok()
                    .map(|h| vm.root_native(h))
            } else {
                None
            };
            for id in ids {
                let depth = vm.frames.len();
                let callee = vm.make_closure(*id)?;
                let callee_root = vm.root_native(callee);
                if let Some(home_r) = home_root {
                    vm.set_home(callee_root.get(vm), home_r.get(vm))?;
                }
                vm.push_frame(
                    *id,
                    this_root.get(vm),
                    false,
                    Val::undef(),
                    Vec::new(),
                    env_root.map(|r| r.get(vm)),
                    false,
                    NO_DST,
                    callee_root.get(vm),
                )?;
                vm.run_until(depth)?;
            }
            Ok(())
        })
    }

    pub(crate) fn push_frame(
        &mut self,
        func: u32,
        this: Val<'gc>,
        this_uninit: bool,
        new_target: Val<'gc>,
        args: Vec<Val<'gc>>,
        captured: Option<Gc<'gc, JsCell>>,
        constructing: bool,
        dst: u32,
        callee: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        self.check_frames()?;
        let slots_below = self.live_slots();
        let meta = self.meta(func)?;
        let env_base = self.envs.len();
        let super_property = callee
            .cell
            .map(|cell| {
                self.scope
                    .read_field(cell, |object| &object.home)
                    .map(|home| home.is_some())
                    .unwrap_or(false)
            })
            .unwrap_or(false);
        let super_call = meta.derived;
        let in_function = !meta.script;
        let arg_base = self.arg_stack.len();
        let mark_base = self.marks.len();
        // Async generators are not async functions: their calls produce the
        // generator object through the GeneratorStart boundary, and results
        // settle through the request queue — an async result promise here
        // would shadow the generator back-reference in every frame capture
        // (ECMA-262 §27.6.3.1 vs §27.7.5.1).
        let async_promise = if meta.is_async && !meta.is_generator {
            Some(self.new_async_promise()?)
        } else {
            None
        };
        let regs = crate::frame::Registers::pooled(
            value::u32_as_usize(meta.registers),
            &mut self.slot_pool,
        );
        self.frames.push(Frame {
            func,
            pc: 0,
            regs,
            env_base,
            entry_envs: env_base,
            this_bits: this.bits,
            this_cell: this.cell,
            this_uninit,
            new_target,
            callee,
            captured_env: captured,
            first_env_done: false,
            return_dst: dst,
            tries: Vec::new(),
            pending: Pending::None,
            completion: Val::undef(),
            strict: meta.strict,
            derived: meta.derived,
            constructing,
            args,
            var_env: VariableEnv::Global,
            param_phase: meta.non_simple_params,
            eval_frame: false,
            classic_script: false,
            this_owner: None,
            in_function,
            super_property,
            super_call,
            async_promise,
            generator: None,
            async_suspended: false,
            arg_base,
            mark_base,
            native_depth: self.native_callees.len(),
            slots_below,
        });
        Ok(())
    }

    fn func_snap(&self, callee: Val<'gc>) -> Result<FuncSnap<'gc>, Fail<'gc>> {
        let Some(cell) = callee.cell else {
            return Err(host("callable without a cell"));
        };
        let (
            native_id,
            func_id,
            strict,
            arrow,
            constructable,
            derived,
            class_ctor,
            this_imm,
            this_raw,
            target_imm,
            target_raw,
        ) = {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            (
                object.native_id,
                object.func_id,
                object.strict,
                object.arrow,
                object.constructable,
                object.derived,
                object.class_ctor,
                object.captured_this_imm(),
                object.captured_this_field().raw().raw(),
                object.captured_target_imm(),
                object.captured_target_field().raw().raw(),
            )
        };
        let env = self
            .scope
            .read_field(cell, |object| &object.env)
            .map_err(fail_gc)?;
        let this_val = self.read_edge(cell, this_imm, this_raw, JsCell::captured_this_field)?;
        let target_val =
            self.read_edge(cell, target_imm, target_raw, JsCell::captured_target_field)?;
        Ok(FuncSnap {
            native_id,
            func_id,
            strict,
            arrow,
            constructable,
            derived,
            class_ctor,
            env,
            this_val,
            target_val,
        })
    }

    fn set_frame_this(&mut self, value: Val<'gc>) -> Result<(), Fail<'gc>> {
        let caller_index = self
            .frames
            .len()
            .checked_sub(1)
            .ok_or_else(|| host("no frame"))?;
        let owner_index = self.this_owner_index(caller_index);
        let frame = self
            .frames
            .get_mut(owner_index)
            .ok_or_else(|| host("missing this owner frame"))?;
        if frame.this_uninit
            && let Some(record) = frame.this_cell
        {
            self.scope
                .mutate_cell_field(record, JsCell::captured_this_field, |cell, token| {
                    cell.extra_mut().captured_this = token.field_option(value.cell);
                })
                .map_err(fail_gc)?;
        }
        frame.this_bits = value.bits;
        frame.this_cell = value.cell;
        frame.this_uninit = false;
        Ok(())
    }

    pub(crate) fn store_result(&mut self, dst: u32, value: Val<'gc>) -> Result<(), Fail<'gc>> {
        if dst == NO_DST || self.frames.is_empty() {
            self.returned = Some(value);
            return Ok(());
        }
        self.write_reg(dst, value)
    }

    fn finish_return(&mut self, value: Val<'gc>) -> Result<(), Fail<'gc>> {
        let (
            constructing,
            derived,
            this,
            entry,
            dst,
            async_promise,
            async_suspended,
            generator_owner,
        ) = {
            let frame = self.frames.last().ok_or_else(|| host("no frame"))?;
            (
                frame.constructing,
                frame.derived,
                self.bound_this(self.frames.len() - 1)?,
                frame.entry_envs,
                frame.return_dst,
                frame.async_promise,
                frame.async_suspended,
                frame.generator,
            )
        };
        // ECMA-262 §9.2.2 step 13: constructor-completion validation happens
        // in the [[Construct]] trampoline after the function body has fully
        // unwound, so neither error is catchable by the constructor's own
        // try/catch. The failure is deferred past the frame pop below.
        let mut ctor_error: Option<&'static str> = None;
        let mut ctor_reference = false;
        let result = if constructing {
            if self.is_object(value)? {
                value
            } else if derived {
                if !self.is_undefined(value) {
                    ctor_error = Some("derived constructors may only return object or undefined");
                } else if this.is_none() {
                    ctor_reference = true;
                }
                this.unwrap_or_else(Val::undef)
            } else {
                this.ok_or_else(|| host("base constructor has no receiver"))?
            }
        } else {
            value
        };
        if let Some(generator) = generator_owner {
            // `GeneratorComplete`: a return crossing the generator boundary
            // completes the machine and deposits the value for the resumer
            // instead of writing a caller register (ECMA-262 §27.3.3.3).
            let async_gen = self.is_async_generator(generator)?;
            self.scope
                .mutate_cell(generator, |cell, token| {
                    write_slot(token, &mut cell.extra_mut().promise_result, result);
                    cell.iter_index = 2;
                })
                .map_err(fail_gc)?;
            self.envs.truncate(entry);
            self.frames.pop();
            if async_gen {
                // ECMA-262 §27.6.3.5/§27.6.3.2: the body completion settles
                // the head-of-queue request directly with `done: true`. The
                // awaits an async generator performs happen elsewhere and
                // exactly once each: explicit return expressions await at the
                // statement (§13.10.1), and return resumptions await in
                // AsyncGeneratorAwaitReturn / AsyncGeneratorYield.
                self.agen_settle(generator, Ok((result, true)))?;
            }
            return Ok(());
        }
        if let Some(promise) = async_promise {
            // `AsyncFunctionComplete` resolves the already-returned result
            // promise; resolution assimilates thenables through the ordinary
            // promise resolving procedure (ECMA-262 §27.7.5.2).
            self.async_resolve_result(promise, result)?;
            self.envs.truncate(entry);
            self.frames.pop();
            if !async_suspended {
                self.store_result(dst, Val::from_cell(promise))?;
            }
            return Ok(());
        }
        self.envs.truncate(entry);
        if let Some(frame) = self.frames.pop() {
            self.slot_pool.give(frame.regs.into_slots());
            self.slot_pool.give(frame.args);
        }
        if ctor_reference {
            return Err(self
                .reference_error("Must call super constructor in derived class before returning"));
        }
        if let Some(message) = ctor_error {
            return Err(self.type_error(message));
        }
        self.store_result(dst, result)
    }

    fn super_base(&mut self) -> Result<(Gc<'gc, JsCell>, Val<'gc>), Fail<'gc>> {
        // The this-binding resolution is part of superbase construction and
        // must run — and fail — before any key conversion user code: an
        // uninitialized binding is a ReferenceError here, not whatever the
        // conversion would have produced (ECMA-262 §13.3.7.1 steps 1-2).
        let receiver = self.current_this()?;
        let callee = {
            let frame = self.frames.last().ok_or_else(|| host("no frame"))?;
            frame.callee
        };
        let Some(cell) = callee.cell else {
            return Err(self.type_error("super is not available"));
        };
        let home = self
            .scope
            .read_field(cell, |object| &object.home)
            .map_err(fail_gc)?;
        let Some(home) = home else {
            return Err(self.type_error("super is not available"));
        };
        let proto = self
            .proto_of(home)?
            .ok_or_else(|| self.type_error("super prototype is null"))?;
        Ok((proto, receiver))
    }

    fn try_len(&self) -> Result<usize, Fail<'gc>> {
        Ok(self
            .frames
            .last()
            .ok_or_else(|| host("no frame"))?
            .tries
            .len())
    }

    pub(crate) fn pop_try(&mut self) -> Result<(), Fail<'gc>> {
        let frame = self.frames.last_mut().ok_or_else(|| host("no frame"))?;
        if frame.tries.pop().is_none() {
            return Err(host("pop empty try"));
        }
        Ok(())
    }

    fn take_pending(&mut self) -> Result<Pending<'gc>, Fail<'gc>> {
        let frame = self.frames.last_mut().ok_or_else(|| host("no frame"))?;
        Ok(std::mem::replace(&mut frame.pending, Pending::None))
    }

    fn open_finally(&self) -> Result<Option<usize>, Fail<'gc>> {
        let len = self.try_len()?;
        for index in (0..len).rev() {
            let info = self.try_info(index)?;
            if info.finally_pc != ABSENT && info.phase != Phase::InFinally {
                return Ok(Some(index));
            }
        }
        Ok(None)
    }

    fn finally_outside(&self, target: usize, pc: u32) -> Result<Option<usize>, Fail<'gc>> {
        let len = self.try_len()?;
        for index in (0..len).rev() {
            let info = self.try_info(index)?;
            if info.finally_pc != ABSENT
                && info.phase != Phase::InFinally
                && unwind_exits_try(info.start_pc, info.env_len, info.end_pc, target, pc)
            {
                return Ok(Some(index));
            }
        }
        Ok(None)
    }

    fn collect_for_in(&mut self, obj: Val<'gc>) -> Result<Vec<Name>, Fail<'gc>> {
        let mut keys = Vec::new();
        let mut seen = ChainSeen::new();
        let mut seen_names = UniqueNames::default();
        let start = if self.is_object(obj)? {
            obj
        } else {
            self.to_object(obj)?
        };
        let mut current = Some(start);
        while let Some(cursor) = current {
            let Some(cell) = cursor.cell else {
                break;
            };
            let raw = cell.compressed().raw();
            if seen.visit(raw) {
                break;
            }
            // EnumerateObjectProperties (ECMA-262 §14.7.5.11) reads each
            // chain object's full `[[OwnPropertyKeys]]` and tests enumerability
            // through `[[GetOwnProperty]]` — both of which fire traps for
            // proxies — rather than walking raw cell fields.
            for key in self.own_property_keys(cursor)? {
                // Symbols never enumerate in for-in; canonical numeric index
                // keys enumerate under their string spellings (ECMA-262
                // §7.1.17 canonical numeric strings).
                let text = match &key {
                    PKey::Str(text) => text.clone(),
                    PKey::Index(index) => index.to_string().into(),
                    PKey::Sym(_) => continue,
                };
                // Shadowing is settled at collection time by first
                // appearance down the chain — a non-enumerable own property
                // still hides an enumerable prototype member, so the dedup
                // set tracks every seen name rather than only the
                // enumerable survivors (ECMA-262 §14.7.5.11 step 4.c).
                if !seen_names.insert(text.clone()) {
                    continue;
                }
                let enumerable = match self.own_property(cursor, &key)? {
                    Some(own) => own.enumerable,
                    None => false,
                };
                if enumerable {
                    keys.push(text);
                }
            }
            let parent = self.get_prototype(cursor)?;
            current = if parent.cell.is_some() {
                Some(parent)
            } else {
                None
            };
        }
        Ok(keys)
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

    /// `(done, value)` pair extraction for iterator result objects
    /// (ECMA-262 §7.4.8 IteratorComplete/IteratorValue ordering).
    pub(crate) fn iterator_result_pair(
        &mut self,
        result: Val<'gc>,
    ) -> Result<(bool, Val<'gc>), Fail<'gc>> {
        if result.cell.is_none() {
            return Err(self.type_error("Iterator result is not an object"));
        }
        let done_raw = self.get_str(result, "done")?;
        let done = self.to_boolean(done_raw)?;
        // ECMA-262 §7.4.6-8 IteratorStep/IteratorValue: a completed result
        // never has its value read — the getter may throw, and observing
        // the throw is a conformance failure in every consumer.
        if done {
            return Ok((true, Val::undef()));
        }
        let value = self.get_str(result, "value")?;
        Ok((done, value))
    }

    pub(crate) fn num_val(&self, n: f64) -> Val<'gc> {
        Val::number(n)
    }

    pub(crate) fn iter_result(
        &mut self,
        value: Val<'gc>,
        done: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let obj = self.new_object()?;
        self.create_data_str(obj, "value", value)?;
        self.create_data_str(obj, "done", Val::bool(done))?;
        Ok(obj)
    }

    /// Write the iteration index outright — the spec assignment is the
    /// locally captured index plus one, never an increment of the live slot,
    /// so reentrant steps taken while the length was read cannot double
    /// count (ECMA-262 §23.1.5.1 step 11).
    fn set_iter_index(&mut self, cell: Gc<'gc, JsCell>, index: u32) -> Result<(), Fail<'gc>> {
        self.scope
            .mutate_cell_payload(cell, |object| object.iter_index = index)
            .map_err(fail_gc)?;
        Ok(())
    }
    fn bump_iter(&mut self, cell: Gc<'gc, JsCell>) -> Result<(), Fail<'gc>> {
        self.scope
            .mutate_cell_payload(cell, |object| {
                object.iter_index = object.iter_index.saturating_add(1)
            })
            .map_err(fail_gc)?;
        Ok(())
    }

    fn finish_iter(&mut self, cell: Gc<'gc, JsCell>) -> Result<(), Fail<'gc>> {
        let raw = cell.compressed().raw();
        if !self.closed_iters.contains(&raw) {
            self.closed_iters.push(raw);
        }
        self.scope
            .mutate_cell_payload(cell, |object| {
                if object.kind == KIND_ITER {
                    object.iter_done = true;
                }
            })
            .map_err(fail_gc)?;
        Ok(())
    }

    fn mark_closed(&mut self, iter: Val<'gc>) -> Result<(), Fail<'gc>> {
        let Some(cell) = iter.cell else { return Ok(()) };
        self.finish_iter(cell)
    }

    fn regexp_parts(&mut self, re: Val<'gc>) -> Result<(String, String), Fail<'gc>> {
        if !self.is_regexp(re)? {
            return Err(self.type_error("Not a RegExp"));
        }
        let Some(cell) = re.cell else {
            return Err(host("regexp missing"));
        };
        let object = self.scope.get(cell).map_err(fail_gc)?;
        Ok((object.text.clone(), object.flags_str().to_owned()))
    }

    /// Exact `[[OriginalSource]]` code units of a RegExp receiver whose literal
    /// contained an unpaired surrogate; `None` when `text` is already exact.
    fn regexp_original_units(&self, re: Val<'gc>) -> Result<Option<Vec<u16>>, Fail<'gc>> {
        let Some(cell) = re.cell else {
            return Ok(None);
        };
        let object = self.scope.get(cell).map_err(fail_gc)?;
        if object.kind == KIND_REGEXP && !object.code_units_slice().is_empty() {
            return Ok(Some(object.code_units_slice().to_vec()));
        }
        Ok(None)
    }

    /// `regexp_statics` slots 0-8 are the `$1`-`$9` capture texts; slots
    /// 9-13 carry the legacy statics derived from the last match — input,
    /// lastMatch, lastParen, leftContext, rightContext (ECMA-262 §B.2.4).
    /// Positions arrive in the input's own code units.
    /// The statics store display text, so an unpaired surrogate inside a
    /// capture is spelled lossily here — the observable match results built by
    /// `regexp_result_flagged` keep the exact units.
    fn note_match(
        &mut self,
        groups: &[Option<Vec<u16>>],
        units: &[u16],
        start: usize,
        end: usize,
    ) -> Result<(), Fail<'gc>> {
        for index in 0..9 {
            let text = groups
                .get(index)
                .and_then(|group| group.as_deref())
                .map(String::from_utf16_lossy)
                .unwrap_or_default();
            self.regexp_statics[index].clone_from(&text);
        }
        let slice = |from: usize, to: usize| slice_units(units, from, to);
        String::from_utf16_lossy(units).clone_into(&mut self.regexp_statics[9]);
        self.regexp_statics[10] = slice(start, end);
        let last_paren = groups
            .iter()
            .rev()
            .find_map(|group| {
                group
                    .as_deref()
                    .filter(|text| !text.is_empty())
                    .map(String::from_utf16_lossy)
            })
            .unwrap_or_default();
        self.regexp_statics[11] = last_paren;
        self.regexp_statics[12] = slice(0, start);
        self.regexp_statics[13] = slice(end, units.len());
        Ok(())
    }

    /// §B.2.4 legacy statics accessor pair: both directions brand-check the
    /// receiver against the realm's own `%RegExp%` constructor; the getter
    /// answers the stored static text while the setter discards its value.
    pub(crate) fn regexp_static_getter(
        &mut self,
        this: Val<'gc>,
        slot: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let global = self.global_val();
        let ctor = self.get_str(global, "RegExp")?;
        if !self.same_value_zero(this, ctor)? {
            return Err(
                self.type_error("Receiver of RegExp static getter must be the RegExp constructor")
            );
        }
        let text = self.regexp_statics.get(slot).cloned().unwrap_or_default();
        self.new_string(&text)
    }

    pub(crate) fn regexp_static_setter(
        &mut self,
        this: Val<'gc>,
        slot: usize,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let global = self.global_val();
        let ctor = self.get_str(global, "RegExp")?;
        if !self.same_value_zero(this, ctor)? {
            return Err(
                self.type_error("Receiver of RegExp static setter must be the RegExp constructor")
            );
        }
        let text = self.to_string(value)?;
        if let Some(slot) = self.regexp_statics.get_mut(slot) {
            *slot = text;
        }
        Ok(Val::undef())
    }

    fn read_partial(&self, cell: Gc<'gc, JsCell>) -> Result<Vec<Val<'gc>>, Fail<'gc>> {
        let slots: Vec<(u32, u64, u32)> = {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            let mut list = Vec::new();
            if let Some(map) = object.elements_map() {
                map.for_each_in_order(|index, element| {
                    list.push((index, element.slot.imm, element.slot.edge.raw().raw()));
                });
            }
            list
        };
        let mut out = Vec::new();
        for (index, imm, raw) in slots {
            let value = self.read_edge(cell, imm, raw, move |object| {
                object
                    .elements_map()
                    .and_then(|map| map.get(index))
                    .map(|element| &element.slot.edge)
                    .unwrap_or(&object.proto)
            })?;
            out.push(value);
        }
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    fn json_str_inner(
        &mut self,
        value: Val<'gc>,
        key: &str,
        holder: crate::exec::NativeRoot<'gc>,
        replacer: Option<Val<'gc>>,
        filter: Option<&[String]>,
        gap: &str,
        depth: usize,
        seen: &mut Vec<u32>,
    ) -> Result<Option<String>, Fail<'gc>> {
        self.check_stack()?;
        // The value is a raw pointer into a moving heap and every branch below
        // allocates, so the walk reads it back through a pin instead of reusing
        // the address (ECMA-262 §25.5.2 walks live values).
        self.with_native_roots(|vm| {
            let pinned = vm.root_native(value);
            vm.json_str_body(pinned, key, holder, replacer, filter, gap, depth, seen)
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn json_str_body(
        &mut self,
        mut value: crate::exec::NativeRoot<'gc>,
        key: &str,
        holder: crate::exec::NativeRoot<'gc>,
        replacer: Option<Val<'gc>>,
        filter: Option<&[String]>,
        gap: &str,
        depth: usize,
        seen: &mut Vec<u32>,
    ) -> Result<Option<String>, Fail<'gc>> {
        // Spec: ECMA-262 §25.5.2.2 (SerializeJSONProperty).
        if self.is_object(value.get(self))? || self.bigint_id(value.get(self)).is_some() {
            let to_json = self.get_str(value.get(self), "toJSON")?;
            if self.is_callable(to_json)? {
                let key = self.new_string(key)?;
                let called = self.call_value(to_json, value.get(self), &[key], CallMode::Call)?;
                value = self.root_native(called);
            }
        }
        if let Some(func) = replacer {
            let key_val = self.new_string(key)?;
            let called = self.call_value(
                func,
                holder.get(self),
                &[key_val, value.get(self)],
                CallMode::Call,
            )?;
            value = self.root_native(called);
        }
        // Raw-JSON objects serialize as their verbatim text, before any of the
        // ordinary object handling below (proposal-json-parse-with-source).
        if self.has_raw_json_brand(value.get(self))? {
            let raw = self.get_str(value.get(self), "rawJSON")?;
            if let Some(cell) = raw.cell {
                if self.kind(cell)? == KIND_STRING {
                    return Ok(Some(self.string_text(raw)?));
                }
            }
        }
        if let Some(cell) = value.get(self).cell {
            let kind = self.kind(cell)?;
            let derived = self.flags(cell)?.0;
            if kind == KIND_STRING && derived {
                // SerializeJSONProperty step 4: the boxed primitive converts
                // through the observable ToString — an overridden valueOf or
                // toString decides the result, not the internal slot.
                let text = self.to_string(value.get(self))?;
                let converted = self.new_string(&text)?;
                return self
                    .json_str_inner(converted, key, holder, replacer, filter, gap, depth, seen);
            }
            if kind == crate::cell::KIND_NUMBER && derived {
                let converted = Val::number(self.to_number(value.get(self))?);
                return self
                    .json_str_inner(converted, key, holder, replacer, filter, gap, depth, seen);
            }
            if kind == crate::cell::KIND_BIGINT {
                return Err(self.type_error("Do not know how to serialize a BigInt"));
            }
            if kind == crate::cell::KIND_BOOL && derived {
                let bit = self.bool_of(value.get(self))?;
                return self.json_str_inner(
                    Val::bool(bit),
                    key,
                    holder,
                    replacer,
                    filter,
                    gap,
                    depth,
                    seen,
                );
            }
        }
        if self.is_callable(value.get(self))?
            || self.is_undefined(value.get(self))
            || self.symbol_id(value.get(self)).is_some()
        {
            return Ok(None);
        }
        // Spec: ECMA-262 §25.5.2 (`SerializeJSONProperty` throws on `BigInt`).
        if self.bigint_id(value.get(self)).is_some() {
            return Err(self.type_error("Do not know how to serialize a BigInt"));
        }
        if self.is_null(value.get(self)) {
            return Ok(Some("null".to_owned()));
        }
        if let Some(number) = self.as_number(value.get(self)) {
            if !number.is_finite() {
                return Ok(Some("null".to_owned()));
            }
            return Ok(Some(self.to_string(value.get(self))?));
        }
        if self.is_primitive_string(value.get(self))? {
            let units = self.string_units(value.get(self))?;
            return Ok(Some(json_escape_units(&units)));
        }
        if let Some(bit) = self.as_bool(value.get(self)) {
            return Ok(Some(if bit {
                "true".to_owned()
            } else {
                "false".to_owned()
            }));
        }
        if !self.is_object(value.get(self))? {
            return Ok(Some("null".to_owned()));
        }
        let Some(cell) = value.get(self).cell else {
            return Ok(Some("null".to_owned()));
        };
        let raw = cell.compressed().raw();
        if seen.contains(&raw) {
            return Err(self.type_error("Converting circular structure to JSON"));
        }
        seen.push(raw);
        // `value` is a raw cell pointer, and the walk below allocates key lists,
        // escaped text and child strings, so a scavenge can run while the
        // container is otherwise unreachable from the interpreter's slots. A pin
        // keeps it alive, but a moving collection also relocates it, so every
        // read goes back through the pin instead of reusing the old address
        // (ECMA-262 §25.5.2 walks a live object graph, not a snapshot).
        // `value` is already pinned by `json_str_inner`.
        let result = if self.is_array(value.get(self))? {
            self.json_array(value, replacer, filter, gap, depth, seen)
        } else {
            self.json_object(value, replacer, filter, gap, depth, seen)
        };
        seen.pop();
        result.map(Some)
    }

    fn json_array(
        &mut self,
        value: crate::exec::NativeRoot<'gc>,
        replacer: Option<Val<'gc>>,
        filter: Option<&[String]>,
        gap: &str,
        depth: usize,
        seen: &mut Vec<u32>,
    ) -> Result<String, Fail<'gc>> {
        let len = value::to_uint32(self.length_of(value.get(self))?);
        if len == 0 {
            return Ok("[]".to_owned());
        }
        let mut parts = Vec::new();
        for index in 0..len {
            let item = self.get_index(value.get(self), index)?;
            let text = self
                .json_str_inner(
                    item,
                    &index.to_string(),
                    value,
                    replacer,
                    filter,
                    gap,
                    depth + 1,
                    seen,
                )?
                .unwrap_or_else(|| "null".to_owned());
            parts.push(text);
        }
        Ok(join_json('[', ']', gap, depth, &parts, false))
    }

    fn json_object(
        &mut self,
        value: crate::exec::NativeRoot<'gc>,
        replacer: Option<Val<'gc>>,
        filter: Option<&[String]>,
        gap: &str,
        depth: usize,
        seen: &mut Vec<u32>,
    ) -> Result<String, Fail<'gc>> {
        // An array replacer restricts serialization to its own key list in
        // list order (ECMA-262 §25.5.2 step 4.b.ii); otherwise every
        // enumerable own string key serializes in the object's own order.
        let keys = match filter {
            Some(list) => list.to_vec(),
            None => self.own_keys(value.get(self), true)?,
        };
        let mut parts = Vec::new();
        for key in keys {
            let item = self.get_str(value.get(self), &key)?;
            let Some(text) =
                self.json_str_inner(item, &key, value, replacer, filter, gap, depth + 1, seen)?
            else {
                continue;
            };
            parts.push(format!(
                "{}:{}{text}",
                json_escape(&key),
                if gap.is_empty() { "" } else { " " }
            ));
        }
        if parts.is_empty() {
            return Ok("{}".to_owned());
        }
        Ok(join_json('{', '}', gap, depth, &parts, true))
    }

    /// The text of a primitive string whose code units it stands for exactly.
    fn exact_text(&self, val: Val<'gc>) -> Result<Option<&str>, Fail<'gc>> {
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
    fn concat_text(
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
                let text = object.map_err(fail_gc)?.text.as_str();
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
                joined.push_str(&object.map_err(fail_gc)?.text);
                joined
            }
            _ => return Ok(None),
        };
        self.new_string_owned(joined).map(Some)
    }

    fn add(&mut self, left: Val<'gc>, right: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        if let (Some(left), Some(right)) = (self.as_number(left), self.as_number(right)) {
            return Ok(Val::number(left + right));
        }
        if let Some(joined) = self.concat_text(left, right)? {
            return Ok(joined);
        }
        // Spec: ECMA-262 §13.15.3. A String on either side concatenates
        // (a `BigInt` stringifies); otherwise both sides are `ToNumeric` and
        // a `BigInt`/Number mix is a `TypeError`.
        //
        // `ToPrimitive` runs page script, so the first converted operand is a
        // native root across the second conversion and both are reread
        // through the pin afterwards (SPEC.md §9). Without it a `valueOf`
        // that scavenges the nursery leaves the concatenation holding a
        // moved string cell.
        self.with_native_roots(|vm| {
            let left = vm.root_native(left);
            let right = vm.root_native(right);
            let left = vm.to_primitive(left.get(vm), Hint::Default)?;
            let left = vm.root_native(left);
            let right = vm.to_primitive(right.get(vm), Hint::Default)?;
            let right = vm.root_native(right);
            if vm.is_primitive_string(left.get(vm))? || vm.is_primitive_string(right.get(vm))? {
                // String concatenation is defined over UTF-16 code units; going
                // through the lossy display text would replace lone surrogates.
                let mut units = vm.string_units(left.get(vm))?;
                units.extend(vm.string_units(right.get(vm))?);
                return vm.new_string_units(&units);
            }
            let left_value = left.get(vm);
            let right_value = right.get(vm);
            if let (Some(a), Some(b)) = (vm.as_bigint(left_value), vm.as_bigint(right_value)) {
                return Ok(vm.new_bigint(a.add(&b)));
            }
            if vm.bigint_id(left_value).is_some() || vm.bigint_id(right_value).is_some() {
                return Err(
                    vm.type_error("Cannot mix BigInt and other types, use explicit conversions")
                );
            }
            Ok(Val::number(
                vm.to_number(left_value)? + vm.to_number(right_value)?,
            ))
        })
    }

    fn compare(&mut self, left: Val<'gc>, right: Val<'gc>) -> Result<Option<bool>, Fail<'gc>> {
        if let (Some(left), Some(right)) = (self.as_number(left), self.as_number(right)) {
            return Ok(left.partial_cmp(&right).map(core::cmp::Ordering::is_lt));
        }
        // The bytes of ASCII text sort as its code units do.
        if let (Some(left), Some(right)) = (self.exact_text(left)?, self.exact_text(right)?)
            && left.is_ascii()
            && right.is_ascii()
        {
            return Ok(Some(left < right));
        }
        // Spec: ECMA-262 §7.2.13 (`Abstract Relational Comparison`). `None`
        // is the spec's *undefined* (NaN, or an unparseable String against a
        // `BigInt`).
        // `ToPrimitive` runs page script; the first converted operand is a
        // native root across the second conversion (SPEC.md §9).
        self.with_native_roots(|vm| {
            let left = vm.root_native(left);
            let right = vm.root_native(right);
            let left = vm.to_primitive(left.get(vm), Hint::Number)?;
            let left = vm.root_native(left);
            let right = vm.to_primitive(right.get(vm), Hint::Number)?;
            let right = vm.root_native(right);
            // Abstract Relational Comparison compares Strings by UTF-16 code
            // units, not by Unicode scalar values, so an astral character sorts
            // below every BMP code point at or above U+D800 (ECMA-262 §7.2.13).
            let left_is_string = vm.is_primitive_string(left.get(vm))?;
            let right_is_string = vm.is_primitive_string(right.get(vm))?;
            if left_is_string && right_is_string {
                let l = vm.string_units(left.get(vm))?;
                let r = vm.string_units(right.get(vm))?;
                return Ok(Some(l < r));
            }
            if let Some(bigint) = vm.as_bigint(left.get(vm)) {
                if let Some(text) = vm.primitive_string(right.get(vm))? {
                    return Ok(BigInt::parse_string(&text)
                        .map(|parsed| bigint.cmp(&parsed) == core::cmp::Ordering::Less));
                }
                if let Some(other) = vm.as_bigint(right.get(vm)) {
                    return Ok(Some(bigint.cmp(&other) == core::cmp::Ordering::Less));
                }
                let number = vm.to_number(right.get(vm))?;
                return Ok(bigint
                    .cmp_f64(number)
                    .map(|order| order == core::cmp::Ordering::Less));
            }
            if let Some(bigint) = vm.as_bigint(right.get(vm)) {
                if let Some(text) = vm.primitive_string(left.get(vm))? {
                    return Ok(BigInt::parse_string(&text)
                        .map(|parsed| parsed.cmp(&bigint) == core::cmp::Ordering::Less));
                }
                let number = vm.to_number(left.get(vm))?;
                return Ok(bigint
                    .cmp_f64(number)
                    .map(|order| order == core::cmp::Ordering::Greater));
            }
            let left = vm.to_number(left.get(vm))?;
            let right = vm.to_number(right.get(vm))?;
            if left.is_nan() || right.is_nan() {
                return Ok(None);
            }
            Ok(Some(left < right))
        })
    }

    fn instance_of(&mut self, value: Val<'gc>, ctor: Val<'gc>) -> Result<bool, Fail<'gc>> {
        // ECMA-262 §13.10.2 InstanceofOperator ordering: the operand must be
        // an object, then the well-known `Symbol.hasInstance` method decides
        // when present — the callable requirement applies only to the ordinary
        // prototype-walk fallback, so a plain object carrying a custom
        // hasInstance method is a legal right operand.
        if !self.is_object(ctor)? {
            return Err(self.type_error("Right-hand side of 'instanceof' is not an object"));
        }
        // The `@@hasInstance` getter and the method itself run page script, so
        // both operands are native roots reread after each call (SPEC.md §9).
        self.with_native_roots(|vm| {
            let value = vm.root_native(value);
            let ctor = vm.root_native(ctor);
            let sym_key = PKey::Sym(crate::native::SYM_HAS_INSTANCE);
            let method = vm.get(ctor.get(vm), sym_key, ctor.get(vm))?;
            if !vm.is_undefined(method) {
                if !vm.is_callable(method)? {
                    return Err(vm.type_error("Symbol.hasInstance is not a function"));
                }
                let result =
                    vm.call_value(method, ctor.get(vm), &[value.get(vm)], CallMode::Call)?;
                return vm.to_boolean(result);
            }
            if !vm.is_callable(ctor.get(vm))? {
                return Err(vm.type_error("Right-hand side of 'instanceof' is not callable"));
            }
            vm.ordinary_has_instance(ctor.get(vm), value.get(vm))
        })
    }
    /// `OrdinaryHasInstance` (ECMA-262 §20.3.3.2): bound constructors recurse
    /// through InstanceofOperator on their target — so the target's own
    /// @@hasInstance decides — and ordinary constructors walk the operand's
    /// full [[GetPrototypeOf]] chain against their `prototype`.
    pub(crate) fn ordinary_has_instance(
        &mut self,
        ctor: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<bool, Fail<'gc>> {
        if !self.is_callable(ctor)? {
            return Ok(false);
        }
        if let Some(cell) = ctor.cell
            && self.scope.get(cell).map_err(fail_gc)?.native_id == crate::native::N_BOUND
        {
            let target = self
                .scope
                .read_field(cell, |object| &object.target)
                .map_err(fail_gc)?;
            if let Some(target) = target {
                return self.instance_of(value, Val::from_cell(target));
            }
        }
        if !self.is_object(value)? {
            return Ok(false);
        }
        let proto = self.get_str(ctor, "prototype")?;
        if !self.is_object(proto)? {
            return Err(self.type_error("'instanceof' prototype is not an object"));
        }
        let Some(proto_cell) = proto.cell else {
            return Ok(false);
        };
        let proto_raw = proto_cell.compressed().raw();
        let mut current = value.cell;
        let mut seen = ChainSeen::new();
        while let Some(cell) = current {
            let raw = cell.compressed().raw();
            if seen.visit(raw) {
                return Ok(false);
            }
            // OrdinaryHasInstance reads the full `[[GetPrototypeOf]]` chain
            // (ECMA-262 §20.3.3.2 step 5) — for proxies in the chain the trap
            // decides the reported parent rather than the stored field.
            let parent_val = self.get_prototype(Val::from_cell(cell))?;
            let Some(parent) = parent_val.cell else {
                return Ok(false);
            };
            if parent.compressed().raw() == proto_raw {
                return Ok(true);
            }
            current = Some(parent);
        }
        Ok(false)
    }
}

/// Spec: ECMA-262 Number::exponentiate. IEEE `pow` answers 1 for
/// `pow(±1, ±∞)`; JavaScript answers NaN, and the infinite-exponent
/// magnitude cases are spelled out rather than inherited.
fn number_exponentiate(base: f64, exponent: f64) -> f64 {
    if exponent.is_infinite() {
        let magnitude = base.abs();
        if magnitude == 1.0 {
            return f64::NAN;
        }
        if exponent.is_sign_positive() {
            if magnitude < 1.0 {
                return 0.0;
            }
        } else if magnitude > 1.0 {
            return 0.0;
        }
    }
    base.powf(exponent)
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

fn is_length(key: &PKey) -> bool {
    matches!(key, PKey::Str(text) if text == "length")
}

fn is_named(key: &PKey, name: &str) -> bool {
    matches!(key, PKey::Str(text) if text == name)
}

fn same_opt(left: Option<Gc<'_, JsCell>>, right: Option<Gc<'_, JsCell>>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => left.compressed().raw() == right.compressed().raw(),
        _ => false,
    }
}

fn same_val(left: Val<'_>, right: Val<'_>) -> bool {
    match (left.cell, right.cell) {
        (Some(left), Some(right)) => left.compressed().raw() == right.compressed().raw(),
        (None, None) => left.bits == right.bits,
        _ => false,
    }
}

fn copied<'gc>(args: &[Val<'gc>]) -> Vec<Val<'gc>> {
    let mut out = Vec::with_capacity(args.len());
    out.extend_from_slice(args);
    out
}

/// `EscapeRegExpPattern` (ECMA-262 §22.2.6.13.1): the pattern text rendered so
/// that `"/" + source + "/" + flags` parses back to an equivalent literal.
/// Only `/` and the line terminators need escaping, and a `/` that the pattern
/// already escaped keeps its single backslash.
fn escape_regexp_pattern(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut escaped = false;
    for ch in source.chars() {
        match ch {
            '/' if !escaped => out.push_str("\\/"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            _ => out.push(ch),
        }
        escaped = ch == '\\' && !escaped;
    }
    out
}

/// `EscapeRegExpPattern` (ECMA-262 §22.2.6.13.1) over exact UTF-16 pattern
/// units: the same escaping as [`escape_regexp_pattern`], but an unpaired
/// surrogate stays a code unit instead of becoming U+FFFD.
fn escape_regexp_pattern_units(source: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(source.len());
    let mut escaped = false;
    for &unit in source {
        match unit {
            0x2F if !escaped => out.extend([u16::from(b'\\'), u16::from(b'/')]),
            0x0A => out.extend([u16::from(b'\\'), u16::from(b'n')]),
            0x0D => out.extend([u16::from(b'\\'), u16::from(b'r')]),
            0x2028 => out.extend("\\u2028".encode_utf16()),
            0x2029 => out.extend("\\u2029".encode_utf16()),
            _ => out.push(unit),
        }
        escaped = unit == u16::from(b'\\') && !escaped;
    }
    out
}

/// ECMA-262 §12.2 `WhiteSpace` plus `LineTerminator`: the code points
/// `EncodeForRegExpEscape` must render as an escape rather than literally.
fn is_ecma_whitespace(cp: u32) -> bool {
    matches!(
        cp,
        0x09 | 0x0A
            | 0x0B
            | 0x0C
            | 0x0D
            | 0x20
            | 0xA0
            | 0x1680
            | 0x2028
            | 0x2029
            | 0x202F
            | 0x205F
            | 0x3000
            | 0xFEFF
    ) || (0x2000..=0x200A).contains(&cp)
}

/// Distinct capture names in first-occurrence (RegExp source) order. This is
/// the property order of the result's `groups` object even when a name is
/// shared by duplicate groups (ECMA-262 §22.2.7.1 step 33-35).
fn named_group_order(names: &[(u16, String)]) -> Vec<&str> {
    let mut order: Vec<&str> = Vec::new();
    for (_, name) in names {
        if !order.contains(&name.as_str()) {
            order.push(name);
        }
    }
    order
}

/// Resolves a capture name to the capture that participates in the match.
///
/// Duplicate names are legal in disjoint alternatives (ECMA-262 §22.2.1.1
/// Note 2), so a name maps to the last participating capture in capture order;
/// `None` when no capture with that name matched.
fn resolved_named_capture(
    names: &[(u16, String)],
    name: &str,
    participated: impl Fn(u16) -> bool,
) -> Option<u16> {
    names
        .iter()
        .rev()
        .find(|(index, candidate)| candidate == name && participated(*index))
        .map(|(index, _)| *index)
}

/// Capture text units for a 1-based group index.
fn capture_text(groups: &[Option<Vec<u16>>], index: u16) -> Option<&Vec<u16>> {
    let slot = usize::from(index).checked_sub(1)?;
    groups.get(slot).and_then(Option::as_ref)
}

/// Capture span for a group index, where slot 0 is the full match.
fn capture_span(spans: &[Option<(usize, usize)>], index: u16) -> Option<(usize, usize)> {
    spans.get(usize::from(index)).copied().flatten()
}

fn to_rematch(item: &ae_regex::Match, compiled: &RegExp) -> ReMatch {
    let groups = item.groups.iter().skip(1).cloned().collect();
    let names = compiled
        .named_groups()
        .iter()
        .map(|capture| (capture.index, capture.name.clone()))
        .collect();
    ReMatch {
        start: item.start,
        end: item.end,
        groups,
        names,
        spans: item.group_spans.clone(),
    }
}

fn join_json(
    open: char,
    close: char,
    gap: &str,
    depth: usize,
    parts: &[String],
    _object: bool,
) -> String {
    if gap.is_empty() {
        let mut out = String::new();
        out.push(open);
        for (index, part) in parts.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            out.push_str(part);
        }
        out.push(close);
        return out;
    }
    let indent = gap.repeat(depth + 1);
    let end = gap.repeat(depth);
    let mut out = String::new();
    out.push(open);
    for (index, part) in parts.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push('\n');
        out.push_str(&indent);
        out.push_str(part);
    }
    out.push('\n');
    out.push_str(&end);
    out.push(close);
    out
}

// Static `new.target` scan for ECMA-262 §19.2.1.1 step 11.5. Ordinary
// functions are a boundary because they receive their own `new.target`;
// arrows are transparent because they inherit it.
fn ast_contains_new_target(stmts: &[ae_js_syntax::Stmt]) -> bool {
    stmts.iter().any(ast_new_target_stmt)
}

fn ast_new_target_stmts(stmts: &[ae_js_syntax::Stmt]) -> bool {
    stmts.iter().any(ast_new_target_stmt)
}

fn ast_new_target_stmt(stmt: &ae_js_syntax::Stmt) -> bool {
    use ae_js_syntax::{ForInit, ForLeft, Stmt};
    match stmt {
        Stmt::Empty
        | Stmt::Debugger
        | Stmt::Break(_)
        | Stmt::Continue(_)
        | Stmt::Function { .. } => false,
        Stmt::Block(body) => ast_new_target_stmts(body),
        Stmt::Expr(expr) | Stmt::Throw(expr) | Stmt::Return(Some(expr)) => {
            ast_new_target_expr(expr)
        }
        Stmt::Return(None) => false,
        Stmt::Var { decls, .. } => decls.iter().any(|decl| {
            decl.init
                .as_ref()
                .is_some_and(|init| ast_new_target_expr(init))
                || ast_new_target_binding(&decl.binding)
        }),
        Stmt::If {
            test,
            consequent,
            alternate,
        } => {
            ast_new_target_expr(test)
                || ast_new_target_stmt(consequent)
                || alternate.as_deref().is_some_and(ast_new_target_stmt)
        }
        Stmt::While { test, body } | Stmt::Do { body, test } => {
            ast_new_target_expr(test) || ast_new_target_stmt(body)
        }
        Stmt::For {
            init,
            test,
            update,
            body,
        } => {
            init.as_ref().is_some_and(|init| match init {
                ForInit::Expr(expr) => ast_new_target_expr(expr),
                ForInit::Decl { decls, .. } => decls.iter().any(|decl| {
                    decl.init
                        .as_ref()
                        .is_some_and(|init| ast_new_target_expr(init))
                        || ast_new_target_binding(&decl.binding)
                }),
            }) || test.as_ref().is_some_and(|expr| ast_new_target_expr(expr))
                || update
                    .as_ref()
                    .is_some_and(|expr| ast_new_target_expr(expr))
                || ast_new_target_stmt(body)
        }
        Stmt::ForIn { left, right, body }
        | Stmt::ForOf {
            left, right, body, ..
        } => {
            (match left {
                ForLeft::Expr(expr) => ast_new_target_expr(expr),
                ForLeft::Decl { binding, .. } => ast_new_target_binding(binding),
            }) || ast_new_target_expr(right)
                || ast_new_target_stmt(body)
        }
        Stmt::Try {
            block,
            handler,
            finalizer,
        } => {
            ast_new_target_stmts(block)
                || handler.as_ref().is_some_and(|catch| {
                    catch.param.as_ref().is_some_and(ast_new_target_binding)
                        || ast_new_target_stmts(&catch.body)
                })
                || finalizer.as_deref().is_some_and(ast_new_target_stmts)
        }
        Stmt::Class(class) => ast_new_target_class(class),
        Stmt::Switch {
            discriminant,
            cases,
        } => {
            ast_new_target_expr(discriminant)
                || cases.iter().any(|case| {
                    case.test
                        .as_ref()
                        .is_some_and(|test| ast_new_target_expr(test))
                        || ast_new_target_stmts(&case.body)
                })
        }
        Stmt::Label { body, .. } => ast_new_target_stmt(body),
        Stmt::With { object, body } => ast_new_target_expr(object) || ast_new_target_stmt(body),
        Stmt::Module(item) => ast_new_target_module(item),
    }
}

fn ast_new_target_module(item: &ae_js_syntax::ModuleItem) -> bool {
    use ae_js_syntax::ModuleItem;
    match item {
        ModuleItem::Import { .. }
        | ModuleItem::ExportNames { .. }
        | ModuleItem::ExportAll { .. } => false,
        ModuleItem::ExportDecl(stmt) => ast_new_target_stmt(stmt),
        ModuleItem::ExportDefault { decl, expr } => {
            decl.as_deref().is_some_and(ast_new_target_stmt)
                || expr.as_ref().is_some_and(ast_new_target_expr)
        }
    }
}

fn ast_new_target_binding(binding: &ae_js_syntax::Binding) -> bool {
    use ae_js_syntax::Binding;
    match binding {
        Binding::Ident(_) => false,
        Binding::Array { elements, rest } => {
            elements.iter().flatten().any(|element| {
                element.default.as_ref().is_some_and(|expr| ast_new_target_expr(expr))
                    || ast_new_target_binding(&element.binding)
            }) || rest.as_deref().is_some_and(ast_new_target_binding)
        }
        Binding::Object { props, rest } => {
            props.iter().any(|prop| {
                prop.default.as_ref().is_some_and(|expr| ast_new_target_expr(expr))
                    || ast_new_target_binding(&prop.binding)
                    || matches!(&prop.key, ae_js_syntax::PropKey::Computed(expr) if ast_new_target_expr(expr))
            }) || rest.as_deref().is_some_and(ast_new_target_binding)
        }
    }
}

fn ast_new_target_class(class: &ae_js_syntax::Class) -> bool {
    class
        .super_class
        .as_deref()
        .is_some_and(ast_new_target_expr)
        || class.elements.iter().any(|element| match element {
            ae_js_syntax::ClassElement::Method { key, .. } => {
                matches!(key, ae_js_syntax::PropKey::Computed(expr) if ast_new_target_expr(expr))
            }
            ae_js_syntax::ClassElement::Field { key, init, .. } => {
                matches!(key, ae_js_syntax::PropKey::Computed(expr) if ast_new_target_expr(expr))
                    || init.as_ref().is_some_and(|expr| ast_new_target_expr(expr))
            }
            ae_js_syntax::ClassElement::StaticBlock { .. } => false,
        })
}

fn ast_new_target_expr(expr: &ae_js_syntax::Expr) -> bool {
    use ae_js_syntax::{Arg, Expr, ObjProp, PropKey, TemplatePart};
    match expr {
        Expr::NewTarget => true,
        Expr::ImportMeta => false,
        Expr::Ident(_)
        | Expr::This
        | Expr::Super
        | Expr::Null
        | Expr::Bool(_)
        | Expr::Number { .. }
        | Expr::BigInt(_)
        | Expr::String { .. }
        | Expr::Regex { .. }
        | Expr::PrivateName(_)
        | Expr::Function(_) => false,
        Expr::Array { elements, .. } => elements.iter().flatten().any(ast_new_target_expr),
        Expr::Yield { value, .. } => value.as_deref().is_some_and(ast_new_target_expr),
        Expr::Object { props, .. } => props.iter().any(|prop| match prop {
            ObjProp::Value { key, value, .. } => {
                matches!(key, PropKey::Computed(expr) if ast_new_target_expr(expr))
                    || ast_new_target_expr(value)
            }
            ObjProp::Method { key, .. } => {
                matches!(key, PropKey::Computed(expr) if ast_new_target_expr(expr))
            }
            ObjProp::Spread(expr) => ast_new_target_expr(expr),
        }),
        Expr::Await(inner) | Expr::Paren(inner) | Expr::Spread(inner) => ast_new_target_expr(inner),
        Expr::ImportCall {
            specifier, options, ..
        } => ast_new_target_expr(specifier) || options.as_deref().is_some_and(ast_new_target_expr),
        Expr::Arrow(func) => {
            ast_new_target_stmts(&func.body)
                || func.expression.as_deref().is_some_and(ast_new_target_expr)
        }
        Expr::Class(class) => ast_new_target_class(class),
        Expr::Unary { argument, .. } | Expr::Update { argument, .. } => {
            ast_new_target_expr(argument)
        }
        Expr::Binary { left, right, .. } | Expr::Assign { left, right, .. } => {
            ast_new_target_expr(left) || ast_new_target_expr(right)
        }
        Expr::Conditional {
            test,
            consequent,
            alternate,
        } => {
            ast_new_target_expr(test)
                || ast_new_target_expr(consequent)
                || ast_new_target_expr(alternate)
        }
        Expr::Call {
            callee, arguments, ..
        }
        | Expr::New { callee, arguments } => {
            ast_new_target_expr(callee)
                || arguments.iter().any(|arg| match arg {
                    Arg::Expr(expr) | Arg::Spread(expr) => ast_new_target_expr(expr),
                })
        }
        Expr::Member {
            object, property, ..
        } => ast_new_target_expr(object) || ast_new_target_expr(property),
        Expr::Sequence(items) => items.iter().any(ast_new_target_expr),
        Expr::Template(parts) => parts.iter().any(|part| match part {
            TemplatePart::Text { .. } => false,
            TemplatePart::Expr(expr) => ast_new_target_expr(expr),
        }),
        Expr::TaggedTemplate { tag, parts } => {
            ast_new_target_expr(tag)
                || parts.iter().any(|part| match part {
                    TemplatePart::Text { .. } => false,
                    TemplatePart::Expr(expr) => ast_new_target_expr(expr),
                })
        }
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

fn map_entry_edge(object: &JsCell, index: usize, is_key: bool) -> &ae_gc::GcField<JsCell> {
    static ABSENT_ENTRY: ae_gc::GcField<JsCell> = ae_gc::GcField::null();
    match object.entries_slice().get(index) {
        Some(entry) if is_key => &entry.key.edge,
        Some(entry) => &entry.value.edge,
        None => &ABSENT_ENTRY,
    }
}

#[derive(Clone, Copy)]
enum MapKeyHash {
    Value(u64),
    Object(u32),
}

fn remove_from_map_index(
    idx: &mut crate::cell::MapHashIndex,
    entry_index: usize,
    hash: MapKeyHash,
) {
    match hash {
        MapKeyHash::Value(h) => {
            if let Some(bucket) = idx.value_buckets.get_mut(&h) {
                bucket.retain(|&i| i != entry_index);
                if bucket.is_empty() {
                    idx.value_buckets.remove(&h);
                }
            }
        }
        MapKeyHash::Object(raw) => {
            if idx.object_buckets.get(&raw).copied() == Some(entry_index) {
                idx.object_buckets.remove(&raw);
            }
            if let Some(pos) = idx.object_indices.iter().position(|&i| i == entry_index) {
                idx.object_indices.swap_remove(pos);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{Realm, VmError, test_config};

    fn realm() -> Result<Realm, VmError> {
        Realm::with_config(test_config())
    }

    fn eval(realm: &mut Realm, source: &str) -> Result<String, VmError> {
        Ok(realm.eval(source)?.value)
    }

    #[test]
    fn proxy_observable_dense_moves_consume_fuel() -> Result<(), VmError> {
        let mut realm = realm()?;
        realm.set_instruction_fuel(500);
        let outcome = eval(
            &mut realm,
            "Array.prototype.shift.call(new Proxy({length: 10000}, {}))",
        );
        assert!(
            matches!(outcome, Err(error) if error.to_string().contains("instruction fuel exhausted"))
        );
        Ok(())
    }

    #[test]
    fn proxy_observable_bound_constructor_realm() -> Result<(), VmError> {
        let result = eval(
            &mut realm()?,
            r"
            const rev = Proxy.revocable(function(){}, {});
            const bound = rev.proxy.bind(null);
            rev.revoke();
            try { Reflect.construct(function(){}, [], bound); }
            catch (e) { e.name; }
        ",
        )?;
        assert_eq!(result, "TypeError");
        Ok(())
    }

    #[test]
    fn reverse_swaps_sparse_writable_properties_without_deleting_them() -> Result<(), VmError> {
        let result = eval(
            &mut realm()?,
            r#"
            const obj = {length: 65537, 65536: 2};
            Object.defineProperty(obj, 0, {value: 1, writable: true});
            Array.prototype.reverse.call(obj);
            [obj[0], obj[65536]].join(",");
        "#,
        )?;
        assert_eq!(result, "2,1");
        Ok(())
    }

    #[test]
    fn proxy_observable_descriptor_defaults() -> Result<(), VmError> {
        let result = eval(
            &mut realm()?,
            r#"
            const proxy = new Proxy({x: 42}, {
                getOwnPropertyDescriptor() { return {configurable: true}; }
            });
            const d = Object.getOwnPropertyDescriptor(proxy, "x");
            [String(d.value), d.writable, d.enumerable, d.configurable].join(",");
        "#,
        )?;
        assert_eq!(result, "undefined,false,false,true");
        Ok(())
    }

    #[test]
    fn proxy_observable_own_keys_order() -> Result<(), VmError> {
        let result = eval(
            &mut realm()?,
            r#"
            const log = [];
            const inner = new Proxy({}, {
                isExtensible() { log.push("extensible"); return true; },
                ownKeys() { log.push("keys"); return []; }
            });
            Reflect.ownKeys(new Proxy(inner, {ownKeys() { return []; }}));
            const keys = {0: "x", 1: "x", get 2() { log.push("read"); return "z"; }, length: 3};
            try { Reflect.ownKeys(new Proxy({}, {ownKeys() { return keys; }})); }
            catch (e) { log.push(e.name); }
            log.join(",");
        "#,
        )?;
        assert_eq!(result, "extensible,keys,read,TypeError");
        Ok(())
    }

    #[test]
    fn proxy_observable_array_operations() -> Result<(), VmError> {
        let result = eval(
            &mut realm()?,
            r#"
            const log = [];
            const proxy = new Proxy([1,,3,4], {
                has(t, k) { log.push("has" + k); return k in t; },
                deleteProperty(t, k) { log.push("del" + k); return delete t[k]; }
            });
            log.push(proxy.join("-"));
            proxy.shift();
            proxy.splice(0, 2);
            log.push(proxy.join("-"));
            log.join(",");
        "#,
        )?;
        assert_eq!(
            result,
            "1--3-4,has1,del0,has2,has3,del3,has0,has1,has2,del2,del1,4"
        );
        Ok(())
    }

    #[test]
    fn proxy_observable_splice_length_and_coercion() -> Result<(), VmError> {
        let result = eval(
            &mut realm()?,
            r#"
            let calls = 0;
            const count = {valueOf() { calls++; return 1; }};
            [1, 2].splice(0, count);
            const obj = new Proxy({length: 4294967297, 4294967296: 7}, {});
            const out = Array.prototype.splice.call(obj, 4294967296, 1);
            [calls, out[0], obj.length].join(",");
        "#,
        )?;
        assert_eq!(result, "1,7,4294967296");
        Ok(())
    }

    #[test]
    fn proxy_observable_array_copy_and_search() -> Result<(), VmError> {
        let result = eval(
            &mut realm()?,
            r#"
            let reads = 0;
            const obj = new Proxy({
                __proto__: {4294967296: 7},
                get length() { reads++; return 4294967297; }
            }, {});
            const slice = Array.prototype.slice.call(obj, -1);
            const copy = Array.prototype.toSpliced.call(obj, 0, 4294967295);
            const found = Array.prototype.includes.call(obj, 7, -1);
            const hole = Array.prototype.includes.call({length: 4294967297, 4294967296: 7}, undefined, -1);
            [reads, slice[0], 0 in copy, copy[1], found, hole].join(",");
        "#,
        )?;
        assert_eq!(result, "3,7,true,7,true,false");
        Ok(())
    }

    /// Longest-mode padding is an iterator drained once per input. An infinite
    /// generator's yield backedge scavenges; the drained values and the later
    /// steps must still be the moved objects.
    #[test]
    fn iterator_zip_longest_infinite_padding_survives_minor_gc() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = eval(
            &mut realm,
            r#"
            var numbers = {
              *[Symbol.iterator]() {
                var i = 0;
                while (true) yield 100 + i++;
              }
            };
            var it = Iterator.zip([[1, 2, 3, 4], [5], [6, 7]], {
              mode: "longest",
              padding: numbers
            });
            var steps = [];
            var step;
            do {
              step = it.next();
              steps.push(step.done ? "done" : step.value.join(","));
            } while (!step.done);
            steps.join("|");
            "#,
        )?;
        assert_eq!(value, "1,5,6|2,101,7|3,101,102|4,101,102|done");
        Ok(())
    }

    /// `Object.groupBy` keys through `ToPropertyKey` and closes the source
    /// iterator only for abrupt callback or key-coercion completions
    /// (ECMA-262 §7.3.35).
    #[test]
    fn object_group_by_keeps_symbol_keys_and_closes_on_abrupt_key() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = eval(
            &mut realm,
            r#"
            var s = Symbol("k");
            var grouped = Object.groupBy([10, 20, 30], function (value) {
              return value === 30 ? "30" : s;
            });
            var symbolGroup = grouped[s].join(",");
            var stringGroup = grouped["30"].join(",");
            var own = Reflect.ownKeys(grouped);
            var symbolKey = own.length === 2 && (own[0] === s || own[1] === s);
            var nullProto = Object.getPrototypeOf(grouped) === null;
            var primitive = Object.groupBy([3], function () {
              return { [Symbol.toPrimitive]() { return s; } };
            });
            var primitiveHit = primitive[s][0] === 3;
            var numeric = Object.groupBy([1, 2], function (value, index) {
              return index === 0 ? 7 : "7";
            });
            var numericSame = numeric[7].join(",") === "1,2";
            var mapHit = Map.groupBy([1], function () { return s; }).get(s)[0] === 1;
            function source(flag) {
              return {
                [Symbol.iterator]() {
                  var n = 0;
                  return {
                    next() {
                      if (flag === "next") throw new TypeError("next");
                      n += 1;
                      return { value: n, done: n > 1 };
                    },
                    return() {
                      if (flag === "throw") closedOnThrow = true;
                      if (flag === "key") closedOnKey = true;
                      if (flag === "done") closedOnDone = true;
                      if (flag === "next") closedOnNext = true;
                      return { done: true };
                    }
                  };
                }
              };
            }
            var closedOnThrow = false, threw = false;
            try { Object.groupBy(source("throw"), function () { throw new TypeError("cb"); }); }
            catch (e) { threw = e instanceof TypeError; }
            var closedOnKey = false, keyThrew = false;
            try {
              Object.groupBy(source("key"), function () {
                return { toString() { throw new TypeError("key"); }, valueOf() { throw new TypeError("key"); } };
              });
            } catch (e) { keyThrew = e instanceof TypeError; }
            var closedOnDone = false;
            Object.groupBy(source("done"), function () { return "a"; });
            var closedOnNext = false, nextThrew = false;
            try { Object.groupBy(source("next"), function () { return "a"; }); }
            catch (e) { nextThrew = e instanceof TypeError; }
            [
              symbolGroup, stringGroup, symbolKey, nullProto, primitiveHit,
              numericSame, mapHit, closedOnThrow, threw, closedOnKey, keyThrew,
              closedOnDone, closedOnNext, nextThrew
            ].join("|")
            "#,
        )?;
        assert_eq!(
            value,
            "10,20|30|true|true|true|true|true|true|true|true|true|false|false|true"
        );
        Ok(())
    }
}
