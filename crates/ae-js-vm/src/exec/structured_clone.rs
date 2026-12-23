//! `structuredClone(value[, options])` (WHATWG HTML §2.7.11).
//!
//! Spec: WHATWG HTML §2.7.4 (`StructuredSerializeInternal`), §2.7.5
//! (`StructuredSerialize`), §2.7.7 (`StructuredDeserialize`), and
//! §2.7.8–§2.7.9 (transfer lists). The clone is materialized directly as live
//! objects of the running realm, so the serialization and deserialization
//! memory maps collapse into one map keyed by source identity. That map both
//! closes cycles and keeps repeated references the same object in the result.
//!
//! A solo agent has no cross-origin-isolated settings object, so
//! `SharedArrayBuffer` — including every view over one — is a `DataCloneError`
//! exactly as HTML §2.7.4 requires when the relevant settings object is not
//! cross-origin isolated.

use std::collections::{HashMap, HashSet};

use ae_gc::{ExternalHandle, ExternalTypeTag, Gc};

use super::exec_run::{fail_gc, parse_key, write_slot};
use super::{CallMode, Fail, Interp, PKey, Val};
use crate::buffer::{element_size, is_auto_length};
use crate::cell::{
    JsCell, KIND_ARGUMENTS, KIND_ARRAY, KIND_ARRAY_BUFFER, KIND_BIGINT, KIND_BOOL, KIND_DATA_VIEW,
    KIND_DATE, KIND_ERROR, KIND_MAP, KIND_NUMBER, KIND_ORDINARY, KIND_REGEXP, KIND_SET,
    KIND_SHARED_ARRAY_BUFFER, KIND_STRING, KIND_TYPED_ARRAY,
};

/// State for one `structuredClone` invocation.
struct CloneState<'gc> {
    /// Source object identity (compressed address) → its clone.
    memory: HashMap<u32, Val<'gc>>,
    /// Transfer-listed source buffers, in list order.
    transfers: Vec<Gc<'gc, JsCell>>,
    /// Transfer-listed source buffers, for membership tests.
    transfer_set: HashSet<u32>,
}

impl<'gc> Interp<'gc> {
    /// The `structuredClone` global function.
    pub(crate) fn structured_clone(
        &mut self,
        value: Val<'gc>,
        options: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let mut state = CloneState {
            memory: HashMap::new(),
            transfers: Vec::new(),
            transfer_set: HashSet::new(),
        };
        self.read_transfer_list(options, &mut state)?;
        let cloned = self.clone_value(value, &mut state)?;
        // Transferring is irreversible and happens only after the whole value
        // graph has been rendered, so a serialization throw leaves the sources
        // attached (HTML §2.7.8 step 3).
        for source in std::mem::take(&mut state.transfers) {
            if self.is_detached(source)? {
                return Err(self.data_clone_error("ArrayBuffer is detached"));
            }
            self.detach_transferred(source)?;
        }
        Ok(cloned)
    }

    fn data_clone_error(&mut self, message: &str) -> Fail<'gc> {
        self.dom_exception("DataCloneError", message)
    }

    /// `options.transfer` as a `sequence<object>` (Web IDL §3.2.25) filtered to
    /// transferable `ArrayBuffer`s (HTML §2.7.8 step 1).
    fn read_transfer_list(
        &mut self,
        options: Val<'gc>,
        state: &mut CloneState<'gc>,
    ) -> Result<(), Fail<'gc>> {
        if self.is_undefined(options) {
            return Ok(());
        }
        if !self.is_object(options)? {
            return Err(self.type_error("structuredClone options is not an object"));
        }
        let transfer = self.get_str(options, "transfer")?;
        if self.is_undefined(transfer) {
            return Ok(());
        }
        if !self.is_object(transfer)? {
            return Err(self.type_error("transfer is not an object"));
        }
        let iter = self.get_iterator(transfer)?;
        let next = self.get_str(iter, "next")?;
        if !self.is_callable(next)? {
            let _ = self.iter_close(iter);
            return Err(self.type_error("iterator next is not callable"));
        }
        loop {
            let stepped = self
                .call_value(next, iter, &[], CallMode::Call)
                .and_then(|result| self.iterator_result_pair(result));
            let (done, item) = match stepped {
                Ok(pair) => pair,
                Err(fail) => {
                    let _ = self.iter_close(iter);
                    return Err(fail);
                }
            };
            if done {
                return Ok(());
            }
            let Some(cell) = item.cell else {
                let _ = self.iter_close(iter);
                return Err(self.type_error("transfer item is not an object"));
            };
            let kind = match self.kind(cell) {
                Ok(kind) => kind,
                Err(fail) => {
                    let _ = self.iter_close(iter);
                    return Err(fail);
                }
            };
            // HTML §2.7.8 step 1.1–1.2: only objects holding
            // [[ArrayBufferData]] qualify, and a shared buffer never does.
            if kind != KIND_ARRAY_BUFFER {
                let _ = self.iter_close(iter);
                return Err(self.data_clone_error("Value is not transferable"));
            }
            if !state.transfer_set.insert(cell.compressed().raw()) {
                let _ = self.iter_close(iter);
                return Err(self.data_clone_error("ArrayBuffer is already in the transfer list"));
            }
            state.transfers.push(cell);
        }
    }

    /// `StructuredSerializeInternal` + `StructuredDeserialize` fused.
    fn clone_value(
        &mut self,
        value: Val<'gc>,
        state: &mut CloneState<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.check_stack()?;
        let Some(cell) = value.cell else {
            // HTML §2.7.4 steps 5–6: primitives pass through unchanged, and a
            // Symbol primitive is a DataCloneError.
            if self.symbol_id(value).is_some() {
                return Err(self.data_clone_error("A Symbol is not serializable"));
            }
            return Ok(value);
        };
        let raw = cell.compressed().raw();
        if let Some(cloned) = state.memory.get(&raw) {
            return Ok(*cloned);
        }
        // Primitive strings are heap cells here (String wrapper objects are
        // tagged `derived`), so they pass through with the other primitives.
        if self.is_string(value)? {
            return Ok(value);
        }
        match self.kind(cell)? {
            KIND_ORDINARY | KIND_ARGUMENTS => self.clone_object(cell, raw, None, state),
            KIND_ARRAY => {
                let len = self.scope.get(cell).map_err(fail_gc)?.length();
                self.clone_object(cell, raw, Some(len), state)
            }
            KIND_DATE => self.clone_date(cell, raw, state),
            KIND_REGEXP => self.clone_regexp(cell, raw, state),
            KIND_MAP => self.clone_map(cell, raw, state),
            KIND_SET => self.clone_set(cell, raw, state),
            KIND_ERROR => self.clone_error(cell, raw, state),
            KIND_ARRAY_BUFFER => self.clone_array_buffer(cell, raw, state),
            KIND_SHARED_ARRAY_BUFFER => Err(self.data_clone_error(
                "SharedArrayBuffer is not serializable without cross-origin isolation",
            )),
            KIND_TYPED_ARRAY | KIND_DATA_VIEW => self.clone_buffer_view(cell, raw, state),
            KIND_STRING => {
                let (units, text) = {
                    let object = self.scope.get(cell).map_err(fail_gc)?;
                    (object.code_units_slice().to_vec(), object.text().to_owned())
                };
                let out = if units.is_empty() {
                    self.new_string_box(&text)?
                } else {
                    self.new_string_box_units(&units)?
                };
                state.memory.insert(raw, out);
                Ok(out)
            }
            KIND_NUMBER => {
                let number = self.scope.get(cell).map_err(fail_gc)?.number();
                let out = self.new_number_box(number)?;
                state.memory.insert(raw, out);
                Ok(out)
            }
            KIND_BOOL => {
                let bit = self.scope.get(cell).map_err(fail_gc)?.number() != 0.0;
                let out = self.new_bool_box(bit)?;
                state.memory.insert(raw, out);
                Ok(out)
            }
            KIND_BIGINT => {
                let id = self.scope.get(cell).map_err(fail_gc)?.primitive_id();
                let proto = self.bigint_proto;
                let out = self.alloc_with(|token| {
                    let mut fresh = JsCell::blank(KIND_BIGINT);
                    fresh.set_proto(token.field(proto));
                    fresh.set_primitive_id(id);
                    fresh
                })?;
                let out = Val::from_cell(out);
                state.memory.insert(raw, out);
                Ok(out)
            }
            // Every remaining kind carries an internal slot the algorithm
            // does not serialize: functions, proxies, promises, weak
            // collections, generators, iterators, DOM/platform objects,
            // Temporal, Intl, module namespaces, and boxed Symbols
            // (HTML §2.7.4 steps 14–19).
            _ => Err(self.data_clone_error("Object is not serializable")),
        }
    }

    /// Ordinary and Array exotic objects: clone the realm's own ordinary object
    /// (or an array with the source length) and copy the enumerable own string
    /// keys, reading each value through `[[Get]]` so accessors run.
    fn clone_object(
        &mut self,
        cell: Gc<'gc, JsCell>,
        raw: u32,
        array_len: Option<f64>,
        state: &mut CloneState<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let out = match array_len {
            Some(len) => {
                let out = self.new_array()?;
                self.set_length(out, len)?;
                out
            }
            None => self.new_object()?,
        };
        state.memory.insert(raw, out);
        self.clone_properties(cell, out, state)?;
        Ok(out)
    }

    /// The `deep` property copy of HTML §2.7.4: `EnumerableOwnProperties(value,
    /// key)`, a re-checked `HasOwnProperty`, then `[[Get]]` and a recursive
    /// sub-serialization, each written as a plain data property.
    fn clone_properties(
        &mut self,
        source: Gc<'gc, JsCell>,
        out: Val<'gc>,
        state: &mut CloneState<'gc>,
    ) -> Result<(), Fail<'gc>> {
        let source = Val::from_cell(source);
        for key in self.own_keys(source, true)? {
            let key = parse_key(&key);
            // A getter on an earlier key may have removed this one.
            if self.own_property(source, &key)?.is_none() {
                continue;
            }
            let value = self.get(source, key.clone(), source)?;
            let value = self.clone_value(value, state)?;
            self.create_data_property_or_throw(out, &key, value)?;
        }
        Ok(())
    }

    fn clone_date(
        &mut self,
        cell: Gc<'gc, JsCell>,
        raw: u32,
        state: &mut CloneState<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let time = self.scope.get(cell).map_err(fail_gc)?.number();
        let proto = self.date_proto;
        let out = self.alloc_with(|token| {
            let mut fresh = JsCell::blank(KIND_DATE);
            fresh.set_proto(token.field(proto));
            fresh.set_number(time);
            fresh
        })?;
        let out = Val::from_cell(out);
        state.memory.insert(raw, out);
        Ok(out)
    }

    fn clone_regexp(
        &mut self,
        cell: Gc<'gc, JsCell>,
        raw: u32,
        state: &mut CloneState<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (pattern, units, flags, last_imm, last_raw) = {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            (
                object.text().to_owned(),
                object.code_units_slice().to_vec(),
                object.flags_str().to_owned(),
                object.regexp_last_imm(),
                object.regexp_last_field().raw().raw(),
            )
        };
        let out = if units.is_empty() {
            self.new_regexp(&pattern, &flags)?
        } else {
            self.new_regexp_units(&pattern, &units, &flags)?
        };
        state.memory.insert(raw, out);
        let last = if last_raw == 0 {
            Val::bits(last_imm)
        } else {
            let edge = self
                .scope
                .read_field(cell, JsCell::regexp_last_field)
                .map_err(fail_gc)?;
            edge.map_or_else(|| Val::bits(last_imm), Val::from_cell)
        };
        if let Some(out_cell) = out.cell {
            self.scope
                .mutate_cell(out_cell, |object, token| {
                    write_slot(token, object.extra_mut().regexp_last_mut(), last);
                })
                .map_err(fail_gc)?;
        }
        Ok(out)
    }

    fn clone_map(
        &mut self,
        cell: Gc<'gc, JsCell>,
        raw: u32,
        state: &mut CloneState<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let out = self.new_map()?;
        state.memory.insert(raw, out);
        let Some(out_cell) = out.cell else {
            return Ok(out);
        };
        // HTML §2.7.4 snapshots the entry list before serializing any entry.
        // Read each recorded entry lazily so a key getter that reenters the
        // source map cannot leave a stale entry index behind.
        let count = self.scope.get(cell).map_err(fail_gc)?.entries_slice().len();
        for index in 0..count {
            if self.scope.get(cell).map_err(fail_gc)?.entries_slice()[index].empty {
                continue;
            }
            let key = self.map_slot(cell, index, true)?;
            let key = self.clone_value(key, state)?;
            let value = self.map_slot(cell, index, false)?;
            let value = self.clone_value(value, state)?;
            self.scope
                .mutate_cell(out_cell, |object, token| {
                    let mut entry = crate::cell::MapEntry {
                        key: crate::cell::Slot::undef(),
                        value: crate::cell::Slot::undef(),
                        empty: false,
                    };
                    write_slot(token, &mut entry.key, key);
                    write_slot(token, &mut entry.value, value);
                    object.extra_mut().entries_mut().push(entry);
                })
                .map_err(fail_gc)?;
        }
        Ok(out)
    }

    fn clone_set(
        &mut self,
        cell: Gc<'gc, JsCell>,
        raw: u32,
        state: &mut CloneState<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let out = self.new_set()?;
        state.memory.insert(raw, out);
        let Some(out_cell) = out.cell else {
            return Ok(out);
        };
        let count = self.scope.get(cell).map_err(fail_gc)?.entries_slice().len();
        for index in 0..count {
            if self.scope.get(cell).map_err(fail_gc)?.entries_slice()[index].empty {
                continue;
            }
            let member = self.map_slot(cell, index, true)?;
            let member = self.clone_value(member, state)?;
            self.scope
                .mutate_cell(out_cell, |object, token| {
                    let mut entry = crate::cell::MapEntry {
                        key: crate::cell::Slot::undef(),
                        value: crate::cell::Slot::undef(),
                        empty: false,
                    };
                    write_slot(token, &mut entry.key, member);
                    object.extra_mut().entries_mut().push(entry);
                })
                .map_err(fail_gc)?;
        }
        Ok(out)
    }

    /// Errors keep their standard name (HTML §2.7.4 fixes the set of names),
    /// their own data `message`, and every enumerable own property.
    fn clone_error(
        &mut self,
        cell: Gc<'gc, JsCell>,
        raw: u32,
        state: &mut CloneState<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let source = Val::from_cell(cell);
        let name = self.get_str(source, "name")?;
        let name = if self.is_undefined(name) {
            "Error".to_owned()
        } else {
            self.to_string(name)?
        };
        let (name, proto) = match name.as_str() {
            "EvalError" => ("EvalError", self.eval_error_proto),
            "RangeError" => ("RangeError", self.range_error_proto),
            "ReferenceError" => ("ReferenceError", self.reference_error_proto),
            "SyntaxError" => ("SyntaxError", self.syntax_error_proto),
            "TypeError" => ("TypeError", self.type_error_proto),
            "URIError" => ("URIError", self.uri_error_proto),
            _ => ("Error", self.error_proto),
        };
        let out_cell = self.alloc_with(|token| {
            let mut fresh = JsCell::blank(KIND_ERROR);
            fresh.set_proto(token.field(proto));
            // Only constructed errors carry the error-data brand.
            fresh.set_iter_done(true);
            fresh.assign_name(name);
            fresh
        })?;
        let out = Val::from_cell(out_cell);
        state.memory.insert(raw, out);
        let message = self.own_property(source, &PKey::Str("message".into()))?;
        if let Some(message) = message
            && !message.accessor
        {
            let text = self.to_string(message.value)?;
            let text = self.new_string(&text)?;
            self.def_val(
                out_cell,
                &PKey::Str("message".into()),
                text,
                true,
                false,
                true,
            )?;
        }
        self.clone_properties(cell, out, state)?;
        Ok(out)
    }

    /// `ArrayBuffer` and `ResizableArrayBuffer` (HTML §2.7.4). A buffer named
    /// in the transfer list is handed to the clone instead of copied, but the
    /// copy itself is taken while the source is still attached — detaching is
    /// deferred to the end of the whole clone.
    fn clone_array_buffer(
        &mut self,
        cell: Gc<'gc, JsCell>,
        raw: u32,
        state: &mut CloneState<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if self.is_detached(cell)? {
            return Err(self.data_clone_error("ArrayBuffer is detached"));
        }
        let (handle_raw, len, resizable, max) = self.buffer_metadata(cell)?;
        let bytes = self.buffer_bytes(handle_raw, len)?;
        let max = resizable.then_some(max);
        let out = self.alloc_buffer(len, max, Some(bytes))?;
        let out = Val::from_cell(out);
        state.memory.insert(raw, out);
        Ok(out)
    }

    /// `ArrayBufferView`: a `DataView` or typed array over the cloned (or
    /// transferred) buffer, with the same offset and length.
    fn clone_buffer_view(
        &mut self,
        cell: Gc<'gc, JsCell>,
        raw: u32,
        state: &mut CloneState<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let kind = self.kind(cell)?;
        let (view_kind, offset, stored) = {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            (object.primitive_id(), object.number(), object.length())
        };
        let buffer = self
            .scope
            .read_field(cell, |object| object.target())
            .map_err(fail_gc)?;
        let Some(buffer) = buffer else {
            return Err(self.data_clone_error("ArrayBufferView has no buffer"));
        };
        if self.is_detached(buffer)? {
            return Err(self.data_clone_error("ArrayBuffer is detached"));
        }
        let view_kind = if kind == KIND_DATA_VIEW {
            None
        } else {
            Some(view_kind)
        };
        let byte_len = self.buffer_metadata(buffer)?.1;
        let width = u64::try_from(view_kind.map_or(1, |kind| element_size(kind))).unwrap_or(1);
        let offset = f64_to_u64(offset);
        let in_bounds = if is_auto_length(stored) {
            offset <= byte_len
        } else {
            let count = f64_to_u64(stored);
            offset
                .checked_add(count.saturating_mul(width))
                .is_some_and(|end| end <= byte_len)
        };
        if !in_bounds {
            return Err(self.data_clone_error("ArrayBufferView is out of bounds"));
        }
        let cloned_buffer = self.clone_value(Val::from_cell(buffer), state)?;
        let Some(cloned_buffer) = cloned_buffer.cell else {
            return Err(self.data_clone_error("ArrayBuffer clone is not an object"));
        };
        let out = if let Some(kind) = view_kind {
            self.make_typed(kind, cloned_buffer, offset, stored, Val::undef())?
        } else {
            let proto = self.data_view_proto;
            let out = self.alloc_with(|token| {
                let mut fresh = JsCell::blank(KIND_DATA_VIEW);
                fresh.set_proto(token.field(proto));
                fresh.set_number(offset as f64);
                fresh.set_length(stored);
                fresh.set_target(token.field(cloned_buffer));
                fresh
            })?;
            Val::from_cell(out)
        };
        state.memory.insert(raw, out);
        Ok(out)
    }

    /// `[[ArrayBufferByteLength]]`, the resizable maximum, and the backing
    /// store handle for an attached `ArrayBuffer`.
    fn buffer_metadata(
        &mut self,
        cell: Gc<'gc, JsCell>,
    ) -> Result<(u32, u64, bool, u64), Fail<'gc>> {
        let (handle, resizable, max) = {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            (object.primitive_id(), object.strict(), object.number())
        };
        if handle == 0 {
            return Err(self.type_error("ArrayBuffer is detached"));
        }
        let len = self
            .scope
            .external::<crate::buffer::DataBlock>(
                ExternalHandle::from_raw(handle),
                ExternalTypeTag::BACKING_STORE,
            )
            .map_err(fail_gc)?
            .len();
        Ok((
            handle,
            u64::try_from(len).unwrap_or(u64::MAX),
            resizable,
            f64_to_u64(max),
        ))
    }

    fn buffer_bytes(&mut self, handle: u32, len: u64) -> Result<Vec<u8>, Fail<'gc>> {
        let store = self
            .scope
            .external::<crate::buffer::DataBlock>(
                ExternalHandle::from_raw(handle),
                ExternalTypeTag::BACKING_STORE,
            )
            .map_err(fail_gc)?;
        Ok(store.with_bytes(|slice| {
            let len = usize::try_from(len).unwrap_or(slice.len()).min(slice.len());
            slice.get(..len).unwrap_or(&[]).to_vec()
        }))
    }

    /// `DetachArrayBuffer` for a transferred source: the backing store is freed
    /// and the cell keeps only the detached brand.
    fn detach_transferred(&mut self, cell: Gc<'gc, JsCell>) -> Result<(), Fail<'gc>> {
        let handle = self.scope.get(cell).map_err(fail_gc)?.primitive_id();
        if handle == 0 {
            return Ok(());
        }
        let handle = ExternalHandle::from_raw(handle);
        self.scope
            .finalization_unregister(self.buffer_registry, u64::from(handle.raw()));
        let _ = self
            .scope
            .remove_external::<crate::buffer::DataBlock>(handle, ExternalTypeTag::BACKING_STORE);
        self.scope
            .mutate_cell(cell, |object, _| {
                object.set_primitive_id(0);
                object.set_length(0.0);
            })
            .map_err(fail_gc)
    }
}

/// `u64` from a non-negative integral `f64`; anything else clamps to zero.
fn f64_to_u64(value: f64) -> u64 {
    if value.is_nan() || value <= 0.0 {
        0
    } else {
        value as u64
    }
}

#[cfg(test)]
mod tests {
    use crate::{Realm, VmError};

    fn realm() -> Result<Realm, VmError> {
        Realm::with_config(ae_gc::GcConfig {
            reserved_bytes: 32 * ae_gc::cage::CAGE_CHUNK_SIZE,
            nursery_semi_space_bytes: 2 * ae_gc::cage::CAGE_CHUNK_SIZE,
            tenure_age: 2,
        })
    }

    fn eval(realm: &mut Realm, source: &str) -> Result<String, VmError> {
        Ok(realm.eval(source)?.value)
    }

    fn assert_throws(realm: &mut Realm, source: &str, expected: &str) -> Result<(), VmError> {
        match realm.eval(source) {
            Err(VmError::Exception { name, .. }) if name == expected => Ok(()),
            other => Err(VmError::Host(format!(
                "expected {expected} from {source:?}, got {other:?}"
            ))),
        }
    }

    #[test]
    fn primitives_pass_through_and_objects_deep_copy() -> Result<(), VmError> {
        let mut realm = realm()?;
        assert_eq!(eval(&mut realm, "structuredClone(7)")?, "7");
        assert_eq!(eval(&mut realm, "structuredClone('text')")?, "text");
        assert_eq!(eval(&mut realm, "structuredClone(null)")?, "null");
        assert_eq!(eval(&mut realm, "structuredClone(undefined)")?, "undefined");
        assert_eq!(
            eval(
                &mut realm,
                "var a = { x: 1, nested: { y: [1, 2] } };
                 var c = structuredClone(a);
                 c.x === 1 && c !== a && c.nested !== a.nested
                   && c.nested.y[1] === 2 && c.nested.y !== a.nested.y"
            )?,
            "true"
        );
        Ok(())
    }

    #[test]
    fn cycles_and_repeated_references_keep_identity() -> Result<(), VmError> {
        let mut realm = realm()?;
        assert_eq!(
            eval(
                &mut realm,
                "var root = { name: 'root' }; root.self = root;
                 var c = structuredClone(root);
                 c !== root && c.self === c && c.name === 'root'"
            )?,
            "true"
        );
        // HTML §2.7.4's memory map makes a repeated reference one object.
        assert_eq!(
            eval(
                &mut realm,
                "var d = new Date(5); var c = structuredClone([d, d]);
                 c[0] === c[1] && c[0] !== d && c[0].getTime() === 5"
            )?,
            "true"
        );
        Ok(())
    }

    #[test]
    fn functions_symbols_and_platform_objects_are_data_clone_errors() -> Result<(), VmError> {
        let mut realm = realm()?;
        assert_throws(
            &mut realm,
            "structuredClone(function () {})",
            "DataCloneError",
        )?;
        assert_throws(&mut realm, "structuredClone(Symbol('s'))", "DataCloneError")?;
        assert_throws(
            &mut realm,
            "structuredClone(Object(Symbol('s')))",
            "DataCloneError",
        )?;
        assert_throws(
            &mut realm,
            "structuredClone({ a: { b: function () {} } })",
            "DataCloneError",
        )?;
        assert_throws(
            &mut realm,
            "structuredClone(new Proxy({}, {}))",
            "DataCloneError",
        )?;
        assert_throws(
            &mut realm,
            "structuredClone(new WeakMap())",
            "DataCloneError",
        )?;
        assert_throws(
            &mut realm,
            "structuredClone(Promise.resolve(1))",
            "DataCloneError",
        )?;
        // A solo agent is not cross-origin isolated.
        assert_throws(
            &mut realm,
            "structuredClone(new SharedArrayBuffer(4))",
            "DataCloneError",
        )?;
        assert_eq!(
            eval(
                &mut realm,
                "var e = null; try { structuredClone(function () {}); }
                 catch (err) { e = err; }
                 e !== null && e.name === 'DataCloneError' && e instanceof Error"
            )?,
            "true"
        );
        Ok(())
    }

    #[test]
    fn map_set_date_and_regexp_clone() -> Result<(), VmError> {
        let mut realm = realm()?;
        assert_eq!(
            eval(
                &mut realm,
                "var k = { id: 1 };
                 var m = new Map([[k, { v: 2 }]]); m.set('s', 3);
                 var cm = structuredClone(m);
                 var d = new Date(1234567890);
                 var r = /ab+/gi; r.lastIndex = 3;
                 var cr = structuredClone(r);
                 var s = new Set([1, 'two', { three: 3 }]);
                 var cs = structuredClone(s);
                 cm !== m && cm.size === 2 && cm.get('s') === 3
                   && cm.get([...cm.keys()][0]).v === 2
                   && structuredClone(d).getTime() === 1234567890
                   && cr.source === 'ab+' && cr.flags === 'gi' && cr.lastIndex === 3
                   && cs.size === 3 && cs.has(1) && cs.has('two')
                   && [...cs].every(function (v) { return v !== undefined; })"
            )?,
            "true"
        );
        Ok(())
    }

    #[test]
    fn array_buffer_and_views_share_the_cloned_buffers() -> Result<(), VmError> {
        let mut realm = realm()?;
        assert_eq!(
            eval(
                &mut realm,
                "var ab = new ArrayBuffer(8);
                 var u8 = new Uint8Array(ab);
                 u8.set([1, 2, 3, 4, 5, 6, 7, 8]);
                 var dv = new DataView(ab, 2, 4);
                 var c = structuredClone([ab, u8, dv]);
                 var ca = c[0], cu = c[1], cd = c[2];
                 var shared = ca !== ab && cu.buffer === ca && cd.buffer === ca;
                 cu[0] = 99;
                 shared && cu[2] === 3 && cd.getUint8(0) === 3
                   && ca.byteLength === 8 && u8[0] === 1"
            )?,
            "true"
        );
        Ok(())
    }

    #[test]
    fn transfer_moves_the_store_and_detaches_the_source() -> Result<(), VmError> {
        let mut realm = realm()?;
        assert_eq!(
            eval(
                &mut realm,
                "var ab = new ArrayBuffer(4);
                 var u8 = new Uint8Array(ab);
                 u8[0] = 7;
                 var c = structuredClone(u8, { transfer: [ab] });
                 ab.byteLength === 0 && u8.length === 0
                   && c.length === 4 && c[0] === 7"
            )?,
            "true"
        );
        // A transferred buffer that the value never mentions is still detached.
        assert_eq!(
            eval(
                &mut realm,
                "var ab = new ArrayBuffer(4);
                 structuredClone({}, { transfer: [ab] });
                 ab.byteLength === 0"
            )?,
            "true"
        );
        Ok(())
    }

    #[test]
    fn transfer_list_rejects_duplicates_non_buffers_and_detached_buffers() -> Result<(), VmError> {
        let mut realm = realm()?;
        assert_eq!(
            eval(
                &mut realm,
                "var ab = new ArrayBuffer(4);
                 var names = [];
                 try { structuredClone(0, { transfer: [ab, ab] }); }
                 catch (e) { names.push(e.name); }
                 try { structuredClone(0, { transfer: [{}] }); }
                 catch (e) { names.push(e.name); }
                 structuredClone(0, { transfer: [ab] });
                 try { structuredClone(0, { transfer: [ab] }); }
                 catch (e) { names.push(e.name); }
                 names.join(',')"
            )?,
            "DataCloneError,DataCloneError,DataCloneError"
        );
        assert_throws(&mut realm, "structuredClone(0, 1)", "TypeError")?;
        assert_throws(
            &mut realm,
            "structuredClone(0, { transfer: 1 })",
            "TypeError",
        )?;
        Ok(())
    }

    #[test]
    fn errors_keep_their_name_message_and_enumerable_properties() -> Result<(), VmError> {
        let mut realm = realm()?;
        assert_eq!(
            eval(
                &mut realm,
                "var e = new TypeError('boom'); e.extra = 1;
                 var c = structuredClone(e);
                 c !== e && c instanceof TypeError && c.name === 'TypeError'
                   && c.message === 'boom' && c.extra === 1
                   && Object.keys(c).join(',') === 'extra'
                   && structuredClone(new RangeError('r')).name === 'RangeError'"
            )?,
            "true"
        );
        Ok(())
    }

    #[test]
    fn arrays_keep_length_holes_and_extra_properties() -> Result<(), VmError> {
        let mut realm = realm()?;
        assert_eq!(
            eval(
                &mut realm,
                "var a = [1, , 3]; a.foo = 'bar';
                 var c = structuredClone(a);
                 c.length === 3 && !(1 in c) && c[0] === 1 && c[2] === 3
                   && c.foo === 'bar' && c !== a"
            )?,
            "true"
        );
        Ok(())
    }

    #[test]
    fn boxed_primitives_clone_without_their_expando_properties() -> Result<(), VmError> {
        let mut realm = realm()?;
        assert_eq!(
            eval(
                &mut realm,
                "var n = Object(5); n.tag = 'x';
                 var c = structuredClone(n);
                 c !== n && typeof c === 'object' && c.valueOf() === 5
                   && c.tag === undefined
                   && structuredClone(Object('s')).valueOf() === 's'
                   && structuredClone(Object(true)).valueOf() === true
                   && structuredClone(Object(9n)).valueOf() === 9n"
            )?,
            "true"
        );
        Ok(())
    }

    #[test]
    fn enumerable_getters_run_and_symbol_keys_drop() -> Result<(), VmError> {
        let mut realm = realm()?;
        assert_eq!(
            eval(
                &mut realm,
                "var count = 0;
                 var o = { get g() { count++; return 5; } };
                 var c = structuredClone(o);
                 var s = Symbol('k');
                 var withSymbol = {}; withSymbol[s] = 1; withSymbol.a = 2;
                 var cs = structuredClone(withSymbol);
                 count === 1 && c.g === 5
                   && Object.getOwnPropertyDescriptor(c, 'g').get === undefined
                   && Object.getOwnPropertySymbols(cs).length === 0 && cs.a === 2"
            )?,
            "true"
        );
        Ok(())
    }

    #[test]
    fn structured_clone_global_shape() -> Result<(), VmError> {
        let mut realm = realm()?;
        assert_eq!(
            eval(
                &mut realm,
                "typeof structuredClone === 'function'
                   && structuredClone.length === 1
                   && structuredClone.name === 'structuredClone'"
            )?,
            "true"
        );
        Ok(())
    }
}
