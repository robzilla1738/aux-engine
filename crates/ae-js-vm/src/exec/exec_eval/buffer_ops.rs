//! `ArrayBuffer`, `DataView`, and typed arrays.
//!
//! Spec: ECMA-262 §6.2.9 (Data Blocks), §7.1.23 (`CanonicalNumericIndexString`),
//! §23.2 (typed arrays), §25.1 (`ArrayBuffer`), and §25.3 (`DataView`).
//! `@@species` is absent. `map`, `filter`, `slice`, and `subarray` use the
//! receiver's constructor, which is what `SpeciesConstructor` returns when
//! `@@species` is undefined. `SharedArrayBuffer` and `Atomics` are absent.

use std::cmp::Ordering;

use ae_gc::{ExternalHandle, ExternalTypeTag, Gc};

use crate::bigint::BigInt;
use crate::buffer::{
    self, EL_BIGINT64, EL_FLOAT32, EL_FLOAT64, EL_INT32, EL_UINT8, EL_UINT8_CLAMPED,
    element_is_bigint, element_name, element_size, is_auto_length,
};
use crate::cell::{
    ITER_TA_ENTRY, ITER_TA_KEY, ITER_TA_VALUE, JsCell, KIND_ARRAY_BUFFER, KIND_DATA_VIEW,
    KIND_ITER, KIND_SHARED_ARRAY_BUFFER, KIND_TYPED_ARRAY,
};
use crate::native::{self, SYM_ITERATOR};

use super::super::exec_run::{canonical_numeric_index, fail_gc};
use super::super::{CallMode, Fail, Interp, NativeCell, NativeRoot, PKey, Val};

const MAX_INDEX: f64 = 9_007_199_254_740_991.0;

struct Buf<'gc> {
    cell: Gc<'gc, JsCell>,
    handle: ExternalHandle,
    len: u64,
    resizable: bool,
    max: u64,
}

struct View<'gc> {
    buffer: Gc<'gc, JsCell>,
    kind: u32,
    offset: u64,
    stored: f64,
}

struct ViewSlots<'gc> {
    buffer: Option<Gc<'gc, JsCell>>,
    offset: u64,
    stored: f64,
    kind: u32,
}

/// `accessMode` of the immutable-arraybuffer revision: `~read~` tolerates an
/// immutable backing, while `~write~` rejects one with a TypeError from the
/// shared validation steps (`ValidateTypedArray`, `ValidateUint8Array`,
/// `TypedArrayCreateFromConstructor`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    Read,
    Write,
}

/// Read-modify-write operations of the `Atomics` namespace.
enum AtomicOp {
    Add,
    Sub,
    And,
    Or,
    Xor,
    Exchange,
}

/// Low-bits mask for a byte width, avoiding the 64-bit shift overflow.
fn mask_for_width(width: usize) -> u64 {
    if width >= 8 {
        u64::MAX
    } else {
        (1u64 << (width * 8)) - 1
    }
}

/// Truncate a BigInt to its low 64 bits, the BigInt64/BigUint64 storage shape.
fn bigint_u64_bits(bigint: &BigInt) -> u64 {
    bigint
        .as_uint_n(64)
        .ok()
        .and_then(|wrapped| wrapped.to_u64())
        .unwrap_or(0)
}

enum Raw {
    Number(f64),
    Big(BigInt),
}

impl<'gc> Interp<'gc> {
    pub(crate) fn buffer_native(
        &mut self,
        id: u32,
        callee: Val<'gc>,
        this: Val<'gc>,
        args: &[Val<'gc>],
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let arg = |index: usize| args.get(index).copied().unwrap_or_else(Val::undef);
        match id {
            native::N_ARRAY_BUFFER => {
                self.array_buffer_ctor(arg(0), arg(1), args.len() >= 2, new_target, construct)
            }
            native::N_ARRAY_BUFFER_IS_VIEW => Ok(Val::bool(self.is_buffer_view(arg(0))?)),
            native::N_SAB_CTOR => {
                self.shared_buffer_ctor(arg(0), arg(1), args.len() >= 2, new_target, construct)
            }
            native::N_SAB_BYTE_LENGTH => self.sab_byte_length(this),
            native::N_SAB_MAX_BYTE_LENGTH => self.sab_max_byte_length(this),
            native::N_SAB_GROWABLE => self.sab_growable(this),
            native::N_SAB_SLICE => self.sab_slice(this, arg(0), arg(1), args.len() >= 2),
            native::N_SAB_GROW => self.sab_grow(this, arg(0)),
            native::N_ATOMICS_PAUSE => self.atomics_pause(),
            native::N_ATOMICS_LOAD => self.atomics_load(arg(0), arg(1)),
            native::N_ATOMICS_STORE => self.atomics_store(arg(0), arg(1), arg(2)),
            native::N_ATOMICS_ADD => self.atomics_rmw(arg(0), arg(1), arg(2), AtomicOp::Add),
            native::N_ATOMICS_SUB => self.atomics_rmw(arg(0), arg(1), arg(2), AtomicOp::Sub),
            native::N_ATOMICS_AND => self.atomics_rmw(arg(0), arg(1), arg(2), AtomicOp::And),
            native::N_ATOMICS_OR => self.atomics_rmw(arg(0), arg(1), arg(2), AtomicOp::Or),
            native::N_ATOMICS_XOR => self.atomics_rmw(arg(0), arg(1), arg(2), AtomicOp::Xor),
            native::N_ATOMICS_EXCHANGE => {
                self.atomics_rmw(arg(0), arg(1), arg(2), AtomicOp::Exchange)
            }
            native::N_ATOMICS_COMPARE_EXCHANGE => {
                self.atomics_compare_exchange(arg(0), arg(1), arg(2), arg(3))
            }
            native::N_ATOMICS_IS_LOCK_FREE => self.atomics_is_lock_free(arg(0)),
            native::N_ATOMICS_WAIT => {
                self.atomics_wait(arg(0), arg(1), arg(2), arg(3), args.len() >= 4)
            }
            native::N_ATOMICS_NOTIFY => {
                self.atomics_notify(arg(0), arg(1), arg(2), args.len() >= 3)
            }
            native::N_ATOMICS_WAIT_ASYNC => {
                self.atomics_wait_async(arg(0), arg(1), arg(2), arg(3), args.len() >= 4)
            }
            native::N_AB_BYTE_LENGTH => self.ab_byte_length(this),
            native::N_AB_MAX_BYTE_LENGTH => self.ab_max_byte_length(this),
            native::N_AB_RESIZABLE => self.ab_resizable(this),
            native::N_AB_DETACHED => self.ab_detached(this),
            native::N_AB_IMMUTABLE => self.ab_immutable(this),
            native::N_AB_SLICE_IMMUTABLE => {
                self.ab_slice_immutable(this, arg(0), arg(1), args.len() >= 2)
            }
            native::N_TA_TAG_GET => self.ta_tag_get(this),
            native::N_AB_SLICE => self.ab_slice(this, arg(0), arg(1), args.len() >= 2),
            native::N_AB_RESIZE => self.ab_resize(this, arg(0)),
            native::N_AB_TRANSFER => self.ab_transfer(this, arg(0), !args.is_empty(), false),
            native::N_AB_TRANSFER_FIXED => self.ab_transfer(this, arg(0), !args.is_empty(), true),
            native::N_AB_TRANSFER_IMMUTABLE => {
                self.ab_transfer_immutable(this, arg(0), !args.is_empty())
            }
            native::N_TYPED_ARRAY => self.typed_ctor(callee, args, new_target, construct),
            native::N_TA_BUFFER => self.ta_buffer(this),
            native::N_TA_BYTE_LENGTH => self.ta_byte_length(this),
            native::N_TA_BYTE_OFFSET => self.ta_byte_offset(this),
            native::N_TA_LENGTH => self.ta_length(this),
            native::N_TA_AT => self.ta_at(this, arg(0)),
            native::N_TA_SET => self.ta_set(this, arg(0), arg(1)),
            native::N_TA_SUBARRAY => self.ta_subarray(this, arg(0), arg(1), args.len() >= 2),
            native::N_TA_SLICE => self.ta_slice(this, arg(0), arg(1), args.len() >= 2),
            native::N_TA_FILL => self.ta_fill(this, arg(0), arg(1), arg(2), args.len() >= 3),
            native::N_TA_JOIN => self.ta_join(this, arg(0)),
            native::N_TA_LOCALE_STR => self.ta_locale_string(this, arg(0), arg(1)),
            native::N_TA_REVERSE => self.ta_reverse(this),
            native::N_TA_INDEX_OF => self.ta_search(this, arg(0), arg(1), false),
            native::N_TA_INCLUDES => self.ta_search(this, arg(0), arg(1), true),
            native::N_TA_FOR_EACH => self.ta_for_each(this, arg(0), arg(1)),
            native::N_TA_VALUES => self.ta_values(this),
            native::N_TA_KEYS => self.typed_iterator(this, ITER_TA_KEY),
            native::N_TA_ENTRIES => self.typed_iterator(this, ITER_TA_ENTRY),
            native::N_TA_MAP => self.ta_map(this, arg(0), arg(1)),
            native::N_TA_FILTER => self.ta_filter(this, arg(0), arg(1)),
            native::N_TA_REDUCE => self.ta_reduce(this, arg(0), arg(1), args.len() >= 2, false),
            native::N_TA_REDUCE_RIGHT => {
                self.ta_reduce(this, arg(0), arg(1), args.len() >= 2, true)
            }
            native::N_TA_SORT => self.ta_sort(this, arg(0), !args.is_empty()),
            native::N_TA_FIND => self.ta_find(this, arg(0), arg(1), false, false),
            native::N_TA_FIND_INDEX => self.ta_find(this, arg(0), arg(1), true, false),
            native::N_TA_FIND_LAST => self.ta_find(this, arg(0), arg(1), false, true),
            native::N_TA_FIND_LAST_INDEX => self.ta_find(this, arg(0), arg(1), true, true),
            native::N_TA_LAST_INDEX_OF => {
                self.ta_last_index_of(this, arg(0), arg(1), args.len() >= 2)
            }
            native::N_TA_COPY_WITHIN => {
                self.ta_copy_within(this, arg(0), arg(1), arg(2), args.len() >= 3)
            }
            native::N_TA_TO_REVERSED => self.ta_to_reversed(this),
            native::N_TA_TO_SORTED => self.ta_to_sorted(this, arg(0), !args.is_empty()),
            native::N_TA_WITH => self.ta_with(this, arg(0), arg(1)),
            native::N_TA_SOME => self.ta_predicate(this, arg(0), arg(1), false),
            native::N_TA_EVERY => self.ta_predicate(this, arg(0), arg(1), true),
            native::N_TA_ABSTRACT => Err(self.type_error("The TypedArray constructor is abstract")),
            native::N_262_DETACH => self.host_detach_array_buffer(arg(0)),
            native::N_TA_FROM => self.ta_from(this, arg(0), arg(1), arg(2), args.len() >= 2),
            native::N_TA_OF => self.ta_of(this, args),
            native::N_DATA_VIEW => {
                self.data_view_ctor(arg(0), arg(1), arg(2), args.len(), new_target, construct)
            }
            native::N_DV_BUFFER => self.dv_buffer(this),
            native::N_DV_BYTE_LENGTH => self.dv_byte_length(this),
            native::N_DV_BYTE_OFFSET => self.dv_byte_offset(this),
            native::N_DV_GET => self.data_view_op(callee, this, arg(0), None, arg(1)),
            native::N_DV_SET => self.data_view_op(callee, this, arg(0), Some(arg(1)), arg(2)),
            _ => Err(super::super::host(format!("unknown buffer native {id}"))),
        }
    }

    pub(super) fn typed_numeric_index(&self, key: &PKey) -> Option<f64> {
        match key {
            PKey::Index(index) => Some(f64::from(*index)),
            PKey::Str(text) => canonical_numeric_index(text),
            PKey::Sym(_) => None,
        }
    }

    pub(crate) fn typed_array_get(
        &mut self,
        cell: Gc<'gc, JsCell>,
        index: f64,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        // Spec: §23.2.4.1 IntegerIndexedElementGet — detached and
        // out-of-bounds reads produce undefined rather than throwing.
        let view = self.typed_view(cell)?;
        if self.is_detached(view.buffer)? {
            return Ok(Val::undef());
        }
        let exposed = self.exposed_count(&view)?;
        let Some(index) = finite_index(index) else {
            return Ok(Val::undef());
        };
        if index >= exposed {
            return Ok(Val::undef());
        }
        self.load_value(&view, index)
    }

    /// Fast path for `IntegerIndexedElementGet` with a pre-validated `u32`
    /// numeric index (ECMA-262 §10.4.5.8 & §23.2.4.1). Reads the backing store
    /// into a stack buffer with zero heap allocations.
    pub(crate) fn typed_array_get_u32(
        &mut self,
        cell: Gc<'gc, JsCell>,
        index: u32,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let view = self.typed_view(cell)?;
        let buf_id = self.scope.get(view.buffer).map_err(fail_gc)?.primitive_id();
        if buf_id == 0 {
            return Ok(Val::undef());
        }
        let handle = ExternalHandle::from_raw(buf_id);
        let width = element_size(view.kind);
        let idx = u64::from(index);
        let mut fixed = [0u8; 8];
        let loaded = {
            let store = self
                .scope
                .external::<crate::buffer::DataBlock>(handle, ExternalTypeTag::BACKING_STORE)
                .map_err(fail_gc)?;
            store.with_bytes(|bytes| {
                let buf_len = u64::try_from(bytes.len()).unwrap_or(0);
                if idx >= exposed_elements(&view, buf_len) {
                    return None;
                }
                let at = usize::try_from(view.offset + idx * width as u64).unwrap_or(usize::MAX);
                if matches!(view.kind, EL_UINT8 | EL_UINT8_CLAMPED) {
                    return Some(bytes.get(at).map(|&b| Val::number(f64::from(b))));
                }
                let end = at.saturating_add(width);
                if end <= bytes.len() {
                    fixed[..width].copy_from_slice(&bytes[at..end]);
                    Some(Some(Val::undef()))
                } else {
                    Some(None)
                }
            })
        };
        let Some(entry) = loaded else {
            return Ok(Val::undef());
        };
        let Some(marker) = entry else {
            return Ok(Val::undef());
        };
        if !matches!(view.kind, EL_UINT8 | EL_UINT8_CLAMPED) {
            let _ = marker;
        } else {
            return Ok(marker);
        }
        let bits = buffer::unpack_uint(&fixed[..width], true);
        if element_is_bigint(view.kind) {
            let bigint = if view.kind == EL_BIGINT64 {
                BigInt::from_i64(bits as i64)
            } else {
                BigInt::from_u64(bits)
            };
            Ok(self.new_bigint(bigint))
        } else {
            Ok(Val::number(buffer::number_from_bits(view.kind, bits)))
        }
    }

    /// Fast path for `IntegerIndexedElementSet` with a pre-validated `u32`
    /// numeric index (ECMA-262 §10.4.5.9). Runs value conversion before
    /// detached/bounds checks per spec, rooting `cell` across any
    /// conversion that can trigger GC, and writes directly into the backing store.
    pub(crate) fn typed_array_set_u32(
        &mut self,
        cell: Gc<'gc, JsCell>,
        index: u32,
        value: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        let kind = self.cell_u32(cell)?;
        if !element_is_bigint(kind)
            && let Some(number) = crate::value::as_f64(value.bits)
        {
            return self.typed_array_store_u32(cell, index, &Raw::Number(number));
        }
        self.with_native_roots(|vm| {
            let rooted = vm.root_native(Val::from_cell(cell));
            let raw = vm.convert_raw(kind, value)?;
            let Some(cell) = rooted.get(vm).cell else {
                return Ok(());
            };
            vm.typed_array_store_u32(cell, index, &raw)
        })
    }

    fn typed_array_store_u32(
        &mut self,
        cell: Gc<'gc, JsCell>,
        index: u32,
        raw: &Raw,
    ) -> Result<(), Fail<'gc>> {
        let view = self.typed_view(cell)?;
        let (buf_id, immutable) = {
            let buf = self.scope.get(view.buffer).map_err(fail_gc)?;
            (buf.primitive_id(), buf.immutable())
        };
        if buf_id == 0 {
            return Ok(());
        }
        let handle = ExternalHandle::from_raw(buf_id);
        let width = element_size(view.kind);
        let idx = u64::from(index);
        let packed = pack_raw(view.kind, raw, true);
        let out_of_bounds = {
            let store = self
                .scope
                .external::<crate::buffer::DataBlock>(handle, ExternalTypeTag::BACKING_STORE)
                .map_err(fail_gc)?;
            let buf_len = u64::try_from(store.len()).unwrap_or(0);
            idx >= exposed_elements(&view, buf_len)
        };
        if out_of_bounds {
            return Ok(());
        }
        if immutable {
            return Err(self.type_error("Cannot write to an immutable ArrayBuffer"));
        }
        let at = view.offset + idx * width as u64;
        self.write_span(handle, at, &packed[..width])
    }

    pub(crate) fn typed_array_set(
        &mut self,
        cell: Gc<'gc, JsCell>,
        index: f64,
        value: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        let kind = self.cell_u32(cell)?;
        // Conversion happens before index validation (ECMA-262
        // `IntegerIndexedElementSet`); root `cell` across conversion because
        // `valueOf` / `toString` may trigger a moving minor GC.
        self.with_native_roots(|vm| {
            let rooted = vm.root_native(Val::from_cell(cell));
            let raw = vm.convert_raw(kind, value)?;
            let Some(cell) = rooted.get(vm).cell else {
                return Ok(());
            };
            let view = vm.typed_view(cell)?;
            if vm.is_detached(view.buffer)? {
                return Ok(());
            }
            let exposed = vm.exposed_count(&view)?;
            let Some(index) = finite_index(index) else {
                return Ok(());
            };
            if index >= exposed {
                return Ok(());
            }
            vm.store_raw(&view, index, &raw)
        })
    }

    pub(crate) fn typed_array_has_index(
        &mut self,
        cell: Gc<'gc, JsCell>,
        index: f64,
    ) -> Result<bool, Fail<'gc>> {
        let view = self.typed_view(cell)?;
        if self.is_detached(view.buffer)? {
            return Ok(false);
        }
        let exposed = self.exposed_count(&view)?;
        Ok(finite_index(index).is_some_and(|index| index < exposed))
    }

    pub(crate) fn typed_array_length_value(
        &mut self,
        cell: Gc<'gc, JsCell>,
    ) -> Result<f64, Fail<'gc>> {
        // Spec: §23.2.4 TypedArrayLength — out-of-bounds views (including
        // detached buffers) report length +0 rather than throwing.
        self.lenient_typed_length(cell)
    }
    /// The lenient primitive behind the length accessors: detached and
    /// out-of-bounds views report +0 without throwing, matching the spec's
    /// accessor leniency exactly.
    pub(crate) fn lenient_typed_length(&mut self, cell: Gc<'gc, JsCell>) -> Result<f64, Fail<'gc>> {
        let view = self.typed_view(cell)?;
        if self.is_detached(view.buffer)? {
            return Ok(0.0);
        }
        Ok(self.exposed_count(&view)? as f64)
    }
    /// ValidateTypedArray's length step: method bodies reject out-of-bounds
    /// views outright rather than reading the clamped zero the accessors
    /// report, because the view's backing no longer covers its extent
    /// (ECMA-262 §23.2.5.1 step 3).
    pub(crate) fn strict_typed_length(&mut self, cell: Gc<'gc, JsCell>) -> Result<f64, Fail<'gc>> {
        let view = self.typed_view(cell)?;
        if self.is_detached(view.buffer)? {
            return Err(self.type_error("TypedArray backing buffer is detached"));
        }
        if self.view_oob(&view)? {
            return Err(self.type_error("TypedArray is out of bounds"));
        }
        Ok(self.exposed_count(&view)? as f64)
    }

    /// `IsImmutableBuffer(O.[[ViewedArrayBuffer]])` for a typed array
    /// (immutable-arraybuffer proposal, `[[Set]]`/`[[GetOwnProperty]]`/
    /// `[[DefineOwnProperty]]` all consult it).
    pub(crate) fn typed_array_immutable(
        &mut self,
        cell: Gc<'gc, JsCell>,
    ) -> Result<bool, Fail<'gc>> {
        let view = self.typed_view(cell)?;
        Ok(self.scope.get(view.buffer).map_err(fail_gc)?.immutable())
    }

    /// Index count for `[[OwnPropertyKeys]]`. Detached and out-of-bounds views contribute none.
    pub(crate) fn typed_array_key_count(
        &mut self,
        cell: Gc<'gc, JsCell>,
    ) -> Result<u64, Fail<'gc>> {
        let view = self.typed_view(cell)?;
        if self.is_detached(view.buffer)? {
            return Ok(0);
        }
        self.exposed_count(&view)
    }

    /// `IntegerIndexedDefineOwnProperty` (ECMA-262 §10.4.5.4).
    pub(crate) fn define_typed_index(
        &mut self,
        cell: Gc<'gc, JsCell>,
        key: &PKey,
        index: f64,
        desc: crate::exec::PropertyDesc<'gc>,
    ) -> Result<bool, Fail<'gc>> {
        if !self.typed_array_has_index(cell, index)? {
            return Ok(false);
        }
        if self.typed_array_immutable(cell)? {
            // Immutable-arraybuffer proposal: an in-bounds element is a
            // value-preserving data property that is both non-writable and
            // non-configurable, so a redefinition succeeds exactly when
            // `ValidateAndApplyPropertyDescriptor` accepts it (the current
            // descriptor is never replaced).
            let current = self.own_property(Val::from_cell(cell), key)?;
            return self.validate_apply_property_descriptor(cell, key, false, desc, current);
        }
        if desc.configurable == Some(false)
            || desc.enumerable == Some(false)
            || desc.is_accessor()
            || desc.writable == Some(false)
        {
            return Ok(false);
        }
        if let Some(value) = desc.value {
            self.typed_array_set(cell, index, value)?;
        }
        Ok(true)
    }

    fn array_buffer_ctor(
        &mut self,
        length: Val<'gc>,
        options: Val<'gc>,
        has_options: bool,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("ArrayBuffer must be called with new"));
        }
        // `ToIndex(length)`, the options getter and the NewTarget `prototype`
        // getter all run page script, so the arguments are native roots that
        // each later step resolves through its pin (SPEC.md §9).
        self.with_native_roots(|vm| {
            let options = vm.root_native(options);
            let new_target = vm.root_native(new_target);
            let byte_len = if vm.is_undefined(length) {
                0
            } else {
                vm.to_index(length)?
            };
            let mut max = None;
            // Non-object options carry no maxByteLength at all — the spec
            // treats them as empty rather than rejecting them
            // (GetArrayBufferMaxByteLengthOption step 1).
            if has_options && !vm.is_undefined(options.get(vm)) && vm.is_object(options.get(vm))? {
                let raw = vm.get_str(options.get(vm), "maxByteLength")?;
                if !vm.is_undefined(raw) {
                    let limit = vm.to_index(raw)?;
                    if limit < byte_len {
                        return Err(vm.range_error("maxByteLength is less than byteLength"));
                    }
                    vm.validate_reservation(limit)?;
                    max = Some(limit);
                }
            }
            // AllocateArrayBuffer resolves the constructor prototype before the
            // byte-data block exists — the prototype getter is user code that
            // must observe its throw ahead of any allocation-limit RangeError
            // (ECMA-262 §25.1.1.1 steps 2-5).
            if vm.is_object(new_target.get(vm))? {
                // Forcing the getter now is the observable half of the
                // resolution; the result applies after allocation below.
                let _ = vm.get_str(new_target.get(vm), "prototype")?;
            }
            let cell = vm.alloc_buffer(byte_len, max, None)?;
            native::apply_new_target(vm, Val::from_cell(cell), new_target.get(vm))
        })
    }

    fn typed_ctor(
        &mut self,
        callee: Val<'gc>,
        args: &[Val<'gc>],
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let kind = self.callee_kind(callee)?;
        if !construct {
            let message = format!("{} must be called with new", element_name(kind));
            return Err(self.type_error(&message));
        }
        let first = args.first().copied().unwrap_or_else(Val::undef);
        if args.is_empty() || self.is_undefined(first) {
            return self.alloc_typed_len(kind, 0, new_target);
        }
        if self.is_object(first)? {
            if self.cell_kind(first)? == Some(KIND_TYPED_ARRAY) {
                return self.typed_from_typed(kind, first, new_target);
            }
            if matches!(
                self.cell_kind(first)?,
                Some(KIND_ARRAY_BUFFER | KIND_SHARED_ARRAY_BUFFER)
            ) {
                return self.typed_from_buffer(kind, first, args, new_target);
            }
            let method = self.get(first, PKey::Sym(SYM_ITERATOR), first)?;
            // GetMethod collapses `null` and `undefined`, so a nullish
            // `@@iterator` makes the argument an array-like object rather
            // than an iterable one (ECMA-262 §7.3.10, §23.2.4 TypedArray).
            if !self.is_nullish(method) {
                return self.typed_from_iter(kind, first, new_target);
            }
            return self.typed_from_list(kind, first, new_target);
        }
        let len = self.to_index(first)?;
        self.alloc_typed_len(kind, len, new_target)
    }

    fn data_view_ctor(
        &mut self,
        buffer: Val<'gc>,
        offset: Val<'gc>,
        length: Val<'gc>,
        argc: usize,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("DataView must be called with new"));
        }
        let buf = match self.kind_cell(buffer, KIND_ARRAY_BUFFER)? {
            Some(buf) => Some(buf),
            None => self.kind_cell(buffer, KIND_SHARED_ARRAY_BUFFER)?,
        };
        let Some(buf) = buf else {
            return Err(self.type_error("DataView expects an ArrayBuffer"));
        };
        let byte_offset = if argc >= 2 && !self.is_undefined(offset) {
            self.to_index(offset)?
        } else {
            0
        };
        let explicit = if argc >= 3 && !self.is_undefined(length) {
            Some(self.to_index(length)?)
        } else {
            None
        };
        let info = self.buf_of(buf)?;
        // The offset validates against the buffer's current length even when
        // the buffer may later grow — the resize headroom of a resizable
        // backing never relaxes construction (ECMA-262 §25.3.2.1 step 6).
        if byte_offset > info.len {
            return Err(self.range_error("DataView offset is out of range"));
        }
        let stored = match explicit {
            Some(len) => {
                let end = byte_offset
                    .checked_add(len)
                    .ok_or_else(|| self.range_error("DataView length is out of range"))?;
                if end > info.len {
                    return Err(self.range_error("DataView length is out of range"));
                }
                len as f64
            }
            None if info.resizable => f64::NAN,
            None => {
                if byte_offset > info.len {
                    return Err(self.range_error("DataView offset is out of range"));
                }
                (info.len - byte_offset) as f64
            }
        };
        let proto = self.data_view_proto;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DATA_VIEW);
            cell.set_proto(token.field(proto));
            cell.set_number(byte_offset as f64);
            cell.set_length(stored);
            cell.set_target(token.field(buf));
            cell
        })?;
        // Resolving the prototype from the constructor's newTarget runs user
        // code, and that code may detach or resize the backing buffer — the
        // validations above were taken against a pre-getter snapshot, so the
        // constructor re-validates the final state before returning the
        // instance (ECMA-262 §25.3.2.1).
        let out = native::apply_new_target(self, Val::from_cell(cell), new_target)?;
        if self.is_detached(buf)? {
            return Err(self.type_error("ArrayBuffer is detached"));
        }
        let post = self.buf_of(buf)?;
        if byte_offset > post.len {
            return Err(self.range_error("DataView offset is out of range"));
        }
        if let Some(len) = explicit {
            if byte_offset
                .checked_add(len)
                .is_none_or(|end| end > post.len)
            {
                return Err(self.range_error("DataView length is out of range"));
            }
        }
        Ok(out)
    }

    fn alloc_typed_len(
        &mut self,
        kind: u32,
        len: u64,
        new_target: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let bytes = len
            .checked_mul(element_size(kind) as u64)
            .ok_or_else(|| self.range_error("Invalid typed array length"))?;
        let buffer = self.alloc_buffer(bytes, None, None)?;
        let stored = self.exact_len(len)?;
        self.make_typed(kind, buffer, 0, stored, new_target)
    }

    fn typed_from_typed(
        &mut self,
        kind: u32,
        source: Val<'gc>,
        new_target: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let src = source
            .cell
            .ok_or_else(|| self.type_error("TypedArray source is invalid"))?;
        let src_kind = self.cell_u32(src)?;
        if element_is_bigint(kind) != element_is_bigint(src_kind) {
            return Err(
                self.type_error("Source and target typed arrays must have the same content type")
            );
        }
        let src_view = self.typed_view(src)?;
        // InitializeTypedArrayFromTypedArray validates with the strict
        // TypedArrayLength: a detached backing is a TypeError, and so is a
        // view whose extent the current buffer length no longer covers
        // (ECMA-262 §23.2.5.1 step 3, §10.4.5.9).
        let len = self.element_count(src)?;
        let dest = self.alloc_typed_len(kind, len, new_target)?;
        let Some(dest_cell) = dest.cell else {
            return Ok(dest);
        };
        if kind == src_kind {
            let dest_view = self.typed_view(dest_cell)?;
            self.copy_bytes(&src_view, &dest_view, len)?;
        } else {
            for index in 0..len {
                let value = self.load_value(&src_view, index)?;
                self.typed_array_set(dest_cell, index as f64, value)?;
            }
        }
        Ok(dest)
    }

    fn typed_from_buffer(
        &mut self,
        kind: u32,
        buffer: Val<'gc>,
        args: &[Val<'gc>],
        new_target: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(buf) = buffer.cell else {
            return Err(self.type_error("TypedArray expects an ArrayBuffer"));
        };
        let offset = if args.len() >= 2 && !self.is_undefined(args[1]) {
            self.to_index(args[1])?
        } else {
            0
        };
        let explicit = if args.len() >= 3 && !self.is_undefined(args[2]) {
            Some(self.to_index(args[2])?)
        } else {
            None
        };
        let info = self.buf_of(buf)?;
        let size = element_size(kind) as u64;
        if size == 0 || offset % size != 0 {
            return Err(self.range_error("TypedArray offset is not aligned"));
        }
        // Construction validates against the backing's current length even
        // when it is resizable — the maximum is the growth ceiling, not the
        // extent a new view may cover (ECMA-262 §23.2.4.5 steps 10-13).
        if offset > info.len {
            return Err(self.range_error("TypedArray offset is out of range"));
        }
        let stored = match explicit {
            Some(len) => {
                let bytes = len
                    .checked_mul(size)
                    .and_then(|bytes| offset.checked_add(bytes))
                    .ok_or_else(|| self.range_error("TypedArray length is out of range"))?;
                if bytes > info.len {
                    return Err(self.range_error("TypedArray length is out of range"));
                }
                self.exact_len(len)?
            }
            None if info.resizable => f64::NAN,
            None => {
                if offset > info.len || (info.len - offset) % size != 0 {
                    return Err(self.range_error("TypedArray length is not aligned"));
                }
                self.exact_len((info.len - offset) / size)?
            }
        };
        self.make_typed(kind, buf, offset, stored, new_target)
    }

    fn typed_from_iter(
        &mut self,
        kind: u32,
        source: Val<'gc>,
        new_target: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let values = self.collect_iter(source)?;
        let len = u64::try_from(values.len())
            .map_err(|_| self.range_error("Invalid typed array length"))?;
        let dest = self.alloc_typed_len(kind, len, new_target)?;
        let Some(cell) = dest.cell else {
            return Ok(dest);
        };
        for (index, value) in values.into_iter().enumerate() {
            let Ok(index) = u64::try_from(index) else {
                break;
            };
            self.typed_array_set(cell, index as f64, value)?;
        }
        Ok(dest)
    }

    fn typed_from_list(
        &mut self,
        kind: u32,
        source: Val<'gc>,
        new_target: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        // The length read and every element read are getters, and the
        // destination allocation runs the species constructor: the source and
        // destination are native locals across them (SPEC.md §9).
        self.with_native_roots(|vm| {
            let source = vm.root_native(source);
            let length = vm.get_str(source.get(vm), "length")?;
            let integer = vm.to_integer(length)?;
            let len = vm.list_len(integer)?;
            let dest = vm.alloc_typed_len(kind, len, new_target)?;
            let Some(cell) = dest.cell else {
                return Ok(dest);
            };
            let dest = vm.root_native(dest);
            let cell = vm.root_cell(cell);
            for index in 0..len {
                let value = vm.value_at(source.get(vm), index)?;
                vm.typed_array_set(cell.get(vm), index as f64, value)?;
            }
            Ok(dest.get(vm))
        })
    }

    fn collect_iter(&mut self, source: Val<'gc>) -> Result<Vec<Val<'gc>>, Fail<'gc>> {
        let iter = self.get_iterator(source)?;
        self.drain_iterator(iter)
    }

    fn drain_iterator(&mut self, iter: Val<'gc>) -> Result<Vec<Val<'gc>>, Fail<'gc>> {
        // Every `next()` call runs page script, so the iterator, the captured
        // `next` method, the current result object and the values collected
        // so far are native locals that must be reread through their pins.
        // The collected values are resolved once more on the exit paths,
        // after the last collection, so the caller receives live handles
        // (SPEC.md §9).
        self.with_native_roots(|vm| {
            let iter = vm.root_native(iter);
            // The `next` method is captured once for the whole traversal
            // (`GetIterator` step 5): a getter on the iterator object is read a
            // single time no matter how many steps the loop runs.
            let next = match vm.get_str(iter.get(vm), "next") {
                Ok(next) => next,
                Err(fail) => {
                    let _ = vm.iter_close(iter.get(vm));
                    return Err(fail);
                }
            };
            let next = vm.root_native(next);
            let mut values: Vec<NativeRoot<'gc>> = Vec::new();
            loop {
                let result = match vm.call_value(next.get(vm), iter.get(vm), &[], CallMode::Call) {
                    Ok(result) => result,
                    Err(fail) => {
                        let _ = vm.iter_close(iter.get(vm));
                        return Err(fail);
                    }
                };
                if !vm.is_object(result)? {
                    let _ = vm.iter_close(iter.get(vm));
                    return Err(vm.type_error("Iterator result is not an object"));
                }
                let result = vm.root_native(result);
                let done = match vm.get_str(result.get(vm), "done") {
                    Ok(done) => done,
                    Err(fail) => {
                        let _ = vm.iter_close(iter.get(vm));
                        return Err(fail);
                    }
                };
                if vm.to_boolean(done)? {
                    return Ok(values.iter().map(|value| value.get(vm)).collect());
                }
                match vm.get_str(result.get(vm), "value") {
                    Ok(value) => values.push(vm.root_native(value)),
                    Err(fail) => {
                        let _ = vm.iter_close(iter.get(vm));
                        return Err(fail);
                    }
                }
            }
        })
    }

    pub(crate) fn make_typed(
        &mut self,
        kind: u32,
        buffer: Gc<'gc, JsCell>,
        offset: u64,
        stored: f64,
        new_target: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let proto = self
            .typed_protos
            .get(usize::try_from(kind).unwrap_or(usize::MAX))
            .copied()
            .ok_or_else(|| self.type_error("bad typed array kind"))?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_TYPED_ARRAY);
            cell.set_proto(token.field(proto));
            cell.set_primitive_id(kind);
            cell.set_number(offset as f64);
            cell.set_length(stored);
            cell.set_target(token.field(buffer));
            cell
        })?;
        native::apply_new_target(self, Val::from_cell(cell), new_target)
    }

    /// Decode options for the base64 proposal: alphabet selects the digit
    /// table, lastChunkHandling controls trailing-padding strictness.
    fn u8_decode_options(
        &mut self,
        options: Val<'gc>,
        base64: bool,
    ) -> Result<(bool, String), Fail<'gc>> {
        if self.is_undefined(options) {
            return Ok((false, "loose".to_owned()));
        }
        if !self.is_object(options)? {
            return Err(self.type_error("options must be an object"));
        }
        // Both option reads are getters, so the bag is a native root that the
        // second read resolves through its pin (SPEC.md §9).
        self.with_native_roots(|vm| {
            let options = vm.root_native(options);
            let mut url = false;
            let mut chunk = "loose".to_owned();
            if base64 {
                let alpha = vm.get_str(options.get(vm), "alphabet")?;
                if !vm.is_undefined(alpha) {
                    // Option values are string primitives only — objects are
                    // never coerced (proposal-uint8array-base64 §GetOptionsObject
                    // validation reads the primitive without ToString).
                    let Some(text) = vm.primitive_string(alpha)? else {
                        return Err(vm.type_error("alphabet must be a string"));
                    };
                    if text == "base64url" {
                        url = true;
                    } else if text != "base64" {
                        return Err(vm.type_error("alphabet must be base64 or base64url"));
                    }
                }
            }
            let handling = vm.get_str(options.get(vm), "lastChunkHandling")?;
            if !vm.is_undefined(handling) {
                let Some(text) = vm.primitive_string(handling)? else {
                    return Err(vm.type_error("lastChunkHandling must be a string"));
                };
                if text == "strict" || text == "stop-before-partial" {
                    chunk = text;
                } else if text != "loose" {
                    return Err(vm.type_error("invalid lastChunkHandling"));
                }
            }
            Ok((url, chunk))
        })
    }

    /// Base64 decode per the uint8array-base64 proposal: ASCII whitespace
    /// skips, digits map through the selected alphabet, padding validates
    /// per the chunk handling mode.
    /// Spec-exact FromBase64 (proposal-uint8array-base64 §10.3): input is
    /// scanned linearly with ASCII whitespace skipped between significant
    /// characters. `read` advances only when a complete unpadded quantum
    /// finishes; end-of-input and padding-terminated decodes report the full
    /// input length. Returns (bytes, read, error) — the caller writes bytes
    /// before throwing so valid chunks ahead of an error stay committed.
    pub(in crate::exec) fn base64_decode(
        &mut self,
        text: &str,
        url: bool,
        chunk_mode: &str,
        max_length: usize,
    ) -> (Vec<u8>, usize, bool) {
        if max_length == 0 {
            return (Vec::new(), 0, false);
        }
        let chars: Vec<char> = text.chars().collect();
        let length = chars.len();
        let whitespace = |c: char| matches!(c, '\u{9}' | '\u{a}' | '\u{c}' | '\u{d}' | '\u{20}');
        let skip_ws = |mut index: usize| -> usize {
            while index < length && whitespace(chars[index]) {
                index += 1;
            }
            index
        };
        let digit_of = |c: char| -> Option<u32> {
            match c {
                'A'..='Z' => Some(c as u32 - 'A' as u32),
                'a'..='z' => Some(c as u32 - 'a' as u32 + 26),
                '0'..='9' => Some(c as u32 - '0' as u32 + 52),
                '+' | '/' if !url => Some(if c == '+' { 62 } else { 63 }),
                '-' | '_' if url => Some(if c == '-' { 62 } else { 63 }),
                _ => None,
            }
        };
        // DecodeBase64Chunk: 2/3/4 significant digits → 1/2/3 bytes. In strict
        // mode the unused trailing bits of the final quantum must be zero.
        let decode_chunk = |group: &[u32], throw_on_extra_bits: bool| -> Result<Vec<u8>, ()> {
            let mut padded: Vec<u32> = group.to_vec();
            let original = padded.len();
            while padded.len() < 4 {
                padded.push(0);
            }
            let n = (padded[0] << 18) | (padded[1] << 12) | (padded[2] << 6) | padded[3];
            let full = [
                ((n >> 16) & 0xff) as u8,
                ((n >> 8) & 0xff) as u8,
                (n & 0xff) as u8,
            ];
            match original {
                2 => {
                    if throw_on_extra_bits && full[1] != 0 {
                        return Err(());
                    }
                    Ok(vec![full[0]])
                }
                3 => {
                    if throw_on_extra_bits && full[2] != 0 {
                        return Err(());
                    }
                    Ok(vec![full[0], full[1]])
                }
                _ => Ok(full.to_vec()),
            }
        };
        let mut read = 0usize;
        let mut bytes: Vec<u8> = Vec::new();
        let mut group: Vec<u32> = Vec::new();
        let mut index = 0usize;
        loop {
            index = skip_ws(index);
            if index == length {
                // End of input with a partial chunk outstanding.
                if !group.is_empty() {
                    if chunk_mode == "stop-before-partial" {
                        return (bytes, read, false);
                    }
                    if chunk_mode == "loose" {
                        if group.len() == 1 {
                            return (bytes, read, true);
                        }
                        if let Ok(more) = decode_chunk(&group, false) {
                            bytes.extend(more);
                        }
                    } else {
                        return (bytes, read, true);
                    }
                }
                return (bytes, length, false);
            }
            let ch = chars[index];
            index += 1;
            if ch == '=' {
                if group.len() < 2 {
                    return (bytes, read, true);
                }
                index = skip_ws(index);
                if group.len() == 2 {
                    if index == length {
                        if chunk_mode == "stop-before-partial" {
                            return (bytes, read, false);
                        }
                        return (bytes, read, true);
                    }
                    if chars[index] != '=' {
                        return (bytes, read, true);
                    }
                    index = skip_ws(index + 1);
                    if index < length {
                        return (bytes, read, true);
                    }
                } else {
                    // 3-significant chunk takes exactly one padding char.
                    if index < length {
                        return (bytes, read, true);
                    }
                }
                let strict_bits = chunk_mode == "strict";
                match decode_chunk(&group, strict_bits) {
                    Ok(more) => {
                        bytes.extend(more);
                        return (bytes, length, false);
                    }
                    Err(()) => return (bytes, read, true),
                }
            }
            // Significant character: validate against the alphabet first.
            if digit_of(ch).is_none() {
                return (bytes, read, true);
            }
            let remaining = max_length - bytes.len();
            if (remaining == 1 && group.len() == 2) || (remaining == 2 && group.len() == 3) {
                return (bytes, read, false);
            }
            group.push(digit_of(ch).unwrap_or(0));
            if group.len() == 4 {
                if let Ok(more) = decode_chunk(&group, false) {
                    bytes.extend(more);
                }
                group.clear();
                read = index;
                if bytes.len() == max_length {
                    return (bytes, read, false);
                }
            }
        }
    }

    pub(in crate::exec) fn base64_encode(&mut self, bytes: &[u8], url: bool) -> String {
        let digits: &[u8] = if url {
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_"
        } else {
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
        };
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let a = u32::from(chunk[0]);
            let b = u32::from(*chunk.get(1).unwrap_or(&0));
            let c = u32::from(*chunk.get(2).unwrap_or(&0));
            let n = (a << 16) | (b << 8) | c;
            out.push(digits[(n >> 18) as usize & 63] as char);
            out.push(digits[(n >> 12) as usize & 63] as char);
            if chunk.len() > 1 {
                out.push(digits[(n >> 6) as usize & 63] as char);
            } else {
                out.push('=');
            }
            if chunk.len() > 2 {
                out.push(digits[n as usize & 63] as char);
            } else {
                out.push('=');
            }
        }
        out
    }

    /// Spec-exact FromHex (§10.4): strict pairwise decode with no whitespace
    /// skipping. Odd-length input errors before anything is read; invalid
    /// hexits error with prior bytes committed. The capacity gate is per
    /// byte — decoding stops cleanly when maxLength bytes have been written.
    fn hex_decode(&mut self, text: &str, max_length: usize) -> (Vec<u8>, usize, bool) {
        let chars: Vec<char> = text.chars().collect();
        let length = chars.len();
        if !length.is_multiple_of(2) {
            return (Vec::new(), 0, true);
        }
        let mut bytes = Vec::new();
        let mut read = 0usize;
        while read < length && bytes.len() < max_length {
            let pair = [chars[read], chars[read + 1]];
            let digit = |c: char| -> Option<u8> {
                match c {
                    '0'..='9' => Some(c as u8 - b'0'),
                    'a'..='f' => Some(c as u8 - b'a' + 10),
                    'A'..='F' => Some(c as u8 - b'A' + 10),
                    _ => None,
                }
            };
            let (Some(hi), Some(lo)) = (digit(pair[0]), digit(pair[1])) else {
                return (bytes, read, true);
            };
            read += 2;
            bytes.push((hi << 4) | lo);
        }
        (bytes, read, false)
    }

    /// `CreateBytesModule`: an immutable `ArrayBuffer` over `bytes`, viewed as
    /// a `Uint8Array` from offset zero. The intrinsics are used directly so no
    /// user-modifiable prototype participates in a synthetic module record.
    pub(crate) fn immutable_uint8_array(&mut self, bytes: Vec<u8>) -> Result<Val<'gc>, Fail<'gc>> {
        let len = bytes.len() as u64;
        let buffer = self.alloc_buffer(len, None, Some(bytes))?;
        self.scope
            .mutate_cell(buffer, |cell, _| cell.set_immutable(true))
            .map_err(fail_gc)?;
        self.uint8_view_over(buffer, len)
    }

    fn uint8_view_over(
        &mut self,
        buffer: Gc<'gc, JsCell>,
        len: u64,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let kind = crate::buffer::EL_UINT8;
        let proto = self
            .typed_protos
            .get(usize::try_from(kind).unwrap_or(usize::MAX))
            .copied()
            .ok_or_else(|| self.type_error("bad typed array kind"))?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_TYPED_ARRAY);
            cell.set_proto(token.field(proto));
            cell.set_primitive_id(kind);
            cell.set_number(0.0);
            cell.set_length(len as f64);
            cell.set_target(token.field(buffer));
            cell
        })?;
        Ok(Val::from_cell(cell))
    }

    /// Read the raw bytes of a Uint8Array receiver.
    /// ValidateUint8Array (§7): the receiver must carry the Uint8Array
    /// typed-array kind — no detachment or bounds check here, since option
    /// getters may still legitimately detach before the byte snapshot.
    fn u8_validate_receiver(&mut self, this: Val<'gc>) -> Result<(), Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("not a typed array"));
        };
        if self.cell_kind(this)? != Some(KIND_TYPED_ARRAY)
            || self.cell_u32(cell)? != crate::buffer::EL_UINT8
        {
            return Err(self.type_error("receiver must be a Uint8Array"));
        }
        Ok(())
    }

    fn u8_bytes_of(
        &mut self,
        this: Val<'gc>,
        access: Access,
    ) -> Result<(Vec<u8>, View<'gc>), Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("not a typed array"));
        };
        if self.cell_kind(this)? != Some(KIND_TYPED_ARRAY)
            || self.cell_u32(cell)? != crate::buffer::EL_UINT8
        {
            return Err(self.type_error("receiver must be a Uint8Array"));
        }
        let view = self.typed_view(cell)?;
        // `ValidateUint8Array(into, ~write~)` rejects an immutable backing
        // ahead of the detachment and bounds checks, so `setFromHex` and
        // `setFromBase64` throw before decoding any input
        // (immutable-arraybuffer proposal, `sec-validateuint8array`).
        if access == Access::Write && self.scope.get(view.buffer).map_err(fail_gc)?.immutable() {
            return Err(self.type_error("Uint8Array backing is immutable"));
        }
        self.require_attached(view.buffer)?;
        let info = self.buf_of(view.buffer)?;
        let count = self.element_count(cell)?;
        let bytes = self.read_span(info.handle, view.offset, count)?;
        Ok((bytes, view))
    }

    /// `toBase64` / `toHex` instance encoders.
    pub(crate) fn u8_to_encoded(
        &mut self,
        this: Val<'gc>,
        options: Val<'gc>,
        base64: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        // ValidateUint8Array precedes everything (spec step 2): incompatible
        // receivers throw before any option property is touched. The byte
        // snapshot itself happens after option processing so getter side
        // effects on the receiver are reflected in the output — which means
        // both the receiver and the options bag are native roots across the
        // getters (SPEC.md §9).
        self.u8_validate_receiver(this)?;
        self.with_native_roots(|vm| {
            let this = vm.root_native(this);
            let options = vm.root_native(options);
            let out = if base64 {
                let mut url = false;
                let mut omit_padding = false;
                if !vm.is_undefined(options.get(vm)) {
                    if !vm.is_object(options.get(vm))? {
                        return Err(vm.type_error("options must be an object"));
                    }
                    let alpha = vm.get_str(options.get(vm), "alphabet")?;
                    if !vm.is_undefined(alpha) {
                        // The alphabet comparison is string equality — objects
                        // fail both comparisons without any coercion.
                        let Some(text) = vm.primitive_string(alpha)? else {
                            return Err(vm.type_error("alphabet must be base64 or base64url"));
                        };
                        if text == "base64url" {
                            url = true;
                        } else if text != "base64" {
                            return Err(vm.type_error("alphabet must be base64 or base64url"));
                        }
                    }
                    let omit = vm.get_str(options.get(vm), "omitPadding")?;
                    omit_padding = vm.to_boolean(omit)?;
                }
                let (bytes, _) = vm.u8_bytes_of(this.get(vm), Access::Read)?;
                let encoded = vm.base64_encode(&bytes, url);
                if omit_padding {
                    encoded.trim_end_matches('=').to_owned()
                } else {
                    encoded
                }
            } else {
                let (bytes, _) = vm.u8_bytes_of(this.get(vm), Access::Read)?;
                {
                    use std::fmt::Write as _;
                    bytes.iter().fold(String::new(), |mut acc, b| {
                        let _ = write!(acc, "{b:02x}");
                        acc
                    })
                }
            };
            vm.new_string(&out)
        })
    }

    /// `setFromBase64` / `setFromHex`: decode into the existing view,
    /// returning `{read, written}` counts per the proposal.
    pub(crate) fn u8_set_from_encoded(
        &mut self,
        this: Val<'gc>,
        input: Val<'gc>,
        options: Val<'gc>,
        base64: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (bytes_len, view) = self.u8_bytes_of(this, Access::Write)?;
        // The input must be a string primitive — objects are never coerced
        // (spec step 3: "If string is not a String, throw a TypeError").
        let Some(text) = self.primitive_string(input)? else {
            return Err(self.type_error("input must be a string"));
        };
        let capacity = bytes_len.len();
        let (decoded, read, error) = if base64 {
            let (url, chunk) = self.u8_decode_options(options, true)?;
            self.base64_decode(&text, url, &chunk, capacity)
        } else {
            self.hex_decode(&text, capacity)
        };
        // Writes commit before any error throws (spec step order:
        // SetUint8ArrayBytes precedes the error re-throw), so valid chunks
        // ahead of invalid input remain observable in the target.
        let written_len = decoded.len();
        let info = self.buf_of(view.buffer)?;
        self.write_span(info.handle, view.offset, &decoded)?;
        if error {
            return Err(self.syntax_error("Invalid encoded input"));
        }
        let result = self.new_object()?;
        let read_val = self.num_val(read as f64);
        let written_val = self.num_val(written_len as f64);
        self.create_data_property_or_throw(result, &PKey::Str("read".into()), read_val)?;
        self.create_data_property_or_throw(result, &PKey::Str("written".into()), written_val)?;
        Ok(result)
    }

    pub(crate) fn u8_from_encoded(
        &mut self,
        input: Val<'gc>,
        options: Val<'gc>,
        base64: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        // Input validation matches the prototype methods: string primitives
        // only, never coerced (spec step 1 of both from-methods).
        let Some(text) = self.primitive_string(input)? else {
            return Err(self.type_error("input must be a string"));
        };
        let bytes = if base64 {
            let (url, chunk) = self.u8_decode_options(options, true)?;
            let (bytes, _read, error) = self.base64_decode(&text, url, &chunk, usize::MAX);
            if error {
                return Err(self.syntax_error("Invalid base64 input"));
            }
            bytes
        } else {
            let (bytes, _read, error) = self.hex_decode(&text, usize::MAX);
            if error {
                return Err(self.syntax_error("Invalid hex input"));
            }
            bytes
        };
        let len = bytes.len() as u64;
        let buffer = self.alloc_buffer(len, None, Some(bytes))?;
        self.uint8_view_over(buffer, len)
    }

    pub(crate) fn alloc_buffer(
        &mut self,
        len: u64,
        max: Option<u64>,
        bytes: Option<Vec<u8>>,
    ) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let bytes = match bytes {
            Some(bytes) => bytes,
            None => {
                let size = usize::try_from(len)
                    .map_err(|_| self.range_error("Invalid array buffer length"))?;
                let mut bytes = Vec::new();
                bytes
                    .try_reserve_exact(size)
                    .map_err(|_| self.range_error("Array buffer allocation failed"))?;
                bytes.resize(size, 0);
                bytes
            }
        };
        let handle = self.insert_data_block(crate::buffer::DataBlock::owned(bytes))?;
        let proto = self.array_buffer_proto;
        let resizable = max.is_some();
        let max_n = max.unwrap_or(0) as f64;
        let len_n = len as f64;
        let cell = match self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ARRAY_BUFFER);
            cell.set_proto(token.field(proto));
            cell.set_primitive_id(handle.raw());
            cell.set_strict(resizable);
            cell.set_number(max_n);
            cell.set_length(len_n);
            cell
        }) {
            Ok(cell) => cell,
            Err(fail) => {
                let _ = self.scope.remove_external::<crate::buffer::DataBlock>(
                    handle,
                    ExternalTypeTag::BACKING_STORE,
                );
                return Err(fail);
            }
        };
        self.scope.finalization_register(
            self.buffer_registry,
            cell.erase(),
            u64::from(handle.raw()),
            None,
            Some(u64::from(handle.raw())),
        );
        Ok(cell)
    }

    fn ab_byte_length(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        // Spec: §25.1.5.1 — the accessor returns +0 for detached buffers
        // rather than throwing, but the brand check still comes first: any
        // receiver without the ArrayBuffer internal slots is a TypeError.
        let cell = self.buffer_cell(this)?;
        if self.is_detached(cell)? {
            return Ok(Val::number(0.0));
        }
        let info = self.buffer_receiver(this)?;
        Ok(Val::number(info.len as f64))
    }

    fn ab_max_byte_length(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        // Spec: §25.1.5.3 — detached buffers report +0, but only receivers
        // carrying the ArrayBuffer brand get that far.
        let cell = self.buffer_cell(this)?;
        if self.is_detached(cell)? {
            return Ok(Val::number(0.0));
        }
        let info = self.buffer_receiver(this)?;
        Ok(Val::number(
            if info.resizable { info.max } else { info.len } as f64,
        ))
    }

    fn ab_resizable(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        // The resizable bit is static metadata — even a detached buffer
        // answers it, because the accessor never touches the backing store
        // (ECMA-262 §25.1.5.2).
        let cell = self.buffer_cell(this)?;
        Ok(Val::bool(self.scope.get(cell).map_err(fail_gc)?.strict()))
    }

    /// `get ArrayBuffer.prototype.immutable` — the brand bit installed by
    /// `transferToImmutable`, with the ordinary receiver brand validation
    /// ahead of it (immutable-arraybuffer proposal).
    fn ab_immutable(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        // Shared buffers are a TypeError here even though the bit itself is
        // plain metadata — the accessor brands them out explicitly
        // (immutable-arraybuffer proposal, getter step 3).
        if self.kind_cell(this, KIND_SHARED_ARRAY_BUFFER)?.is_some() {
            return Err(self.type_error("immutable called on a SharedArrayBuffer"));
        }
        let cell = self.buffer_cell(this)?;
        Ok(Val::bool(
            self.scope.get(cell).map_err(fail_gc)?.immutable(),
        ))
    }
    fn ab_detached(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.buffer_cell(this)?;
        Ok(Val::bool(self.is_detached(cell)?))
    }

    fn ab_resize(&mut self, this: Val<'gc>, length: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        // Brand and resizability are metadata checks that never touch the
        // backing; the length conversion then runs its user code before the
        // detached validation, because the spec orders ToIndex ahead of the
        // attachment check (resizable-arraybuffer proposal, resize steps 2-5).
        let cell = self.buffer_cell(this)?;
        let resizable = self.scope.get(cell).map_err(fail_gc)?.strict();
        if !resizable {
            return Err(self.type_error("ArrayBuffer is not resizable"));
        }
        let new_len = self.to_index(length)?;
        if self.is_detached(cell)? {
            return Err(self.type_error("ArrayBuffer is detached"));
        }
        let info = self.buffer_receiver(this)?;
        if new_len > info.max {
            return Err(self.range_error("ArrayBuffer resize exceeds maxByteLength"));
        }
        self.resize_store(info.handle, new_len)?;
        self.scope
            .mutate_cell(info.cell, |cell, _| cell.set_length(new_len as f64))
            .map_err(fail_gc)?;
        Ok(Val::undef())
    }

    fn ab_slice(
        &mut self,
        this: Val<'gc>,
        start: Val<'gc>,
        end: Val<'gc>,
        has_end: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        // Every step here can run page script: the bound coercions, the
        // `constructor`/`@@species` reads, and the species construction. The
        // receiver, the unconverted end bound and the source handle are
        // native locals, so they are published as roots before the first
        // conversion and reread through the pin (SPEC.md §9).
        self.with_native_roots(|vm| {
            let this = vm.root_native(this);
            let end = vm.root_native(end);
            let info = vm.buffer_receiver(this.get(vm))?;
            let source = vm.root_cell(info.cell);
            let from = clamp_byte(info.len, vm.to_integer(start)?);
            // An explicit undefined end is the same as no end at all — the
            // argument-presence distinction does not reach the default
            // (ECMA-262 §25.1.5.4 ResolveBounds).
            let to = if has_end && !vm.is_undefined(end.get(vm)) {
                clamp_byte(info.len, vm.to_integer(end.get(vm))?)
            } else {
                info.len
            };
            let to = to.max(from);
            let len = to - from;
            // SpeciesConstructor: the receiver's constructor @@species decides
            // the result allocation, defaulting to %ArrayBuffer% when either
            // read is missing, and a non-constructor species is a TypeError
            // (ECMA-262 §25.1.5.4 step 18, §7.3.23).
            let ctor_val = vm.get_str(this.get(vm), "constructor")?;
            let species = if vm.is_undefined(ctor_val) {
                Val::undef()
            } else {
                if !vm.is_object(ctor_val)? {
                    return Err(vm.type_error("ArrayBuffer constructor is not an object"));
                }
                vm.get(ctor_val, PKey::Sym(crate::native::SYM_SPECIES), ctor_val)?
            };
            let produced = if vm.is_nullish(species) {
                vm.alloc_buffer(len, None, None)?
            } else {
                if !vm.is_callable(species)? {
                    return Err(vm.type_error("ArrayBuffer species is not a constructor"));
                }
                let out = vm.construct(species, vec![Val::number(len as f64)])?;
                let Some(out_cell) = vm.kind_cell(out, KIND_ARRAY_BUFFER)? else {
                    return Err(vm.type_error("slice species result is not an ArrayBuffer"));
                };
                // The species result cannot be the receiver itself, cannot be
                // smaller than the slice, and cannot be immutable or shared —
                // each ordering matters because the validations observe user
                // state (ECMA-262 §25.1.5.4 steps 20-24).
                if out_cell == source.get(vm) {
                    return Err(vm.type_error("slice species result is the same ArrayBuffer"));
                }
                let out_info = vm.buf_of(out_cell)?;
                if vm.scope.get(out_cell).map_err(fail_gc)?.immutable() {
                    return Err(vm.type_error("slice species result is immutable"));
                }
                if out_info.len < len {
                    return Err(vm.type_error("slice species result is smaller than the slice"));
                }
                out_cell
            };
            // The species construction ran user code — the source may have
            // been detached underneath the operation, and the copy
            // re-validates before any bytes move.
            vm.require_attached(source.get(vm))?;
            let bytes = vm.read_span(info.handle, from, len)?;
            let dest = vm.buf_of(produced)?;
            vm.write_span(dest.handle, 0, &bytes)?;
            Ok(Val::from_cell(produced))
        })
    }

    /// `ArrayBuffer.prototype.sliceToImmutable` — the slice bounds machinery
    /// without any species negotiation: the result is always a fresh
    /// immutable copy, and a resize that shrinks the source under the
    /// computed end is a RangeError caught after the coercions
    /// (immutable-arraybuffer proposal).
    fn ab_slice_immutable(
        &mut self,
        this: Val<'gc>,
        start: Val<'gc>,
        end: Val<'gc>,
        has_end: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        // Both bound coercions run page script and the second runs after the
        // first, so the receiver, the unconverted end and the source handle
        // are published as native roots before the first conversion
        // (SPEC.md §9).
        self.with_native_roots(|vm| {
            let this = vm.root_native(this);
            let end = vm.root_native(end);
            let info = vm.buffer_receiver(this.get(vm))?;
            let source = vm.root_cell(info.cell);
            let from = clamp_byte(info.len, vm.to_integer(start)?);
            let to = if has_end && !vm.is_undefined(end.get(vm)) {
                clamp_byte(info.len, vm.to_integer(end.get(vm))?)
            } else {
                info.len
            };
            let to = to.max(from);
            let len = to - from;
            // The coercions ran user code — the backing may have shrunk under
            // the computed end, and unlike slice there is no species
            // construction to recheck detachment against.
            let current = vm.buf_of(source.get(vm))?.len;
            if current < to {
                return Err(vm.range_error("ArrayBuffer shrunk below the slice end"));
            }
            let bytes = vm.read_span(info.handle, from, len)?;
            let cell = vm.alloc_buffer(len, None, Some(bytes))?;
            vm.scope
                .mutate_cell(cell, |c, _| c.set_immutable(true))
                .map_err(fail_gc)?;
            Ok(Val::from_cell(cell))
        })
    }
    /// test262 host hook `$262.detachArrayBuffer` (test262 INTERPRETING.md):
    /// detach the buffer and return null. Not part of ECMA-262 — it exists so
    /// host-detach conformance tests can exercise the detached-state machine.
    fn host_detach_array_buffer(&mut self, buffer: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        // The harness detaches freely — including buffers a transfer already
        // detached — so the hook validates the brand but tolerates the
        // detached state instead of throwing the receiver error.
        let cell = self.buffer_cell(buffer)?;
        if self.is_detached(cell)? {
            return Ok(Val::null());
        }
        let info = self.buffer_receiver(buffer)?;
        let token = u64::from(info.handle.raw());
        self.scope
            .finalization_unregister(self.buffer_registry, token);
        self.scope
            .mutate_cell(info.cell, |cell, _| cell.set_primitive_id(0))
            .map_err(fail_gc)?;
        Ok(Val::null())
    }

    /// `ArrayBuffer.prototype.transferToImmutable` — the transfer semantics of
    /// `transferToFixedLength` with the immutable brand on the new backing
    /// store, so every later write through a view gates on IsImmutableBuffer.
    fn ab_transfer_immutable(
        &mut self,
        this: Val<'gc>,
        length: Val<'gc>,
        has_length: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let out = self.ab_transfer(this, length, has_length, true)?;
        if let Some(cell) = out.cell() {
            self.scope
                .mutate_cell(cell, |c, _| c.set_immutable(true))
                .map_err(fail_gc)?;
        }
        Ok(out)
    }
    fn ab_transfer(
        &mut self,
        this: Val<'gc>,
        length: Val<'gc>,
        has_length: bool,
        fixed: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        // ArrayBufferCopyAndDetach ordering: the length conversion runs
        // user code BEFORE the detached and immutable validations, so a
        // detached or immutable receiver still observes its valueOf —
        // and that conversion may itself detach the buffer
        // (ECMA-262 §25.1.2.10 steps 4-6). The receiver is a native root
        // across the conversion and is reread through the pin (SPEC.md §9).
        self.with_native_roots(|vm| {
            let cell = vm.buffer_cell(this)?;
            let receiver = vm.root_cell(cell);
            let new_len = if has_length && !vm.is_undefined(length) {
                Some(vm.to_index(length)?)
            } else {
                None
            };
            let cell = receiver.get(vm);
            if vm.is_detached(cell)? {
                return Err(vm.type_error("ArrayBuffer is detached"));
            }
            if vm.scope.get(cell).map_err(fail_gc)?.immutable() {
                return Err(vm.type_error("ArrayBuffer is immutable"));
            }
            let info = vm.buf_of(cell)?;
            let new_len = new_len.unwrap_or(info.len);
            let keep_resizable = info.resizable && !fixed;
            if keep_resizable && new_len > info.max {
                return Err(vm.range_error("ArrayBuffer transfer exceeds maxByteLength"));
            }
            vm.resize_store(info.handle, new_len)?;
            let token = u64::from(info.handle.raw());
            vm.scope.finalization_unregister(vm.buffer_registry, token);
            vm.scope
                .mutate_cell(info.cell, |cell, _| cell.set_primitive_id(0))
                .map_err(fail_gc)?;
            let proto = vm.array_buffer_proto;
            let max_n = if keep_resizable { info.max as f64 } else { 0.0 };
            let cell = match vm.alloc_with(|token| {
                let mut cell = JsCell::blank(KIND_ARRAY_BUFFER);
                cell.set_proto(token.field(proto));
                cell.set_primitive_id(info.handle.raw());
                cell.set_strict(keep_resizable);
                cell.set_number(max_n);
                cell.set_length(new_len as f64);
                cell
            }) {
                Ok(cell) => cell,
                Err(fail) => {
                    let _ = vm.scope.mutate_cell(info.cell, |cell, _| {
                        cell.set_primitive_id(info.handle.raw());
                        cell.set_length(new_len as f64);
                    });
                    vm.scope.finalization_register(
                        vm.buffer_registry,
                        info.cell.erase(),
                        token,
                        None,
                        Some(token),
                    );
                    return Err(fail);
                }
            };
            vm.scope.finalization_register(
                vm.buffer_registry,
                cell.erase(),
                token,
                None,
                Some(token),
            );
            Ok(Val::from_cell(cell))
        })
    }

    /// `get %TypedArray%.prototype[@@toStringTag]` — the receiver's element
    /// kind decides the tag; anything that is not a typed array reads back
    /// undefined rather than throwing (ECMA-262 §23.2.3.31).
    fn ta_tag_get(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = self.kind_cell(this, KIND_TYPED_ARRAY)? else {
            return Ok(Val::undef());
        };
        let kind = self.cell_u32(cell)?;
        self.new_string(element_name(kind))
    }
    fn ta_buffer(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        // The buffer accessor reports the backing object even after
        // detachment — the brand check is the only validation, because the
        // internal slot itself never disappears (ECMA-262 §23.2.4.1).
        let view = self.typed_receiver(this)?;
        Ok(Val::from_cell(view.buffer))
    }

    fn ta_length(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.typed_cell(this)?;
        Ok(Val::number(self.typed_array_length_value(cell)?))
    }

    fn ta_byte_length(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        // Spec: §23.2.4.2 — detached views are out of bounds and report +0.
        let view = self.typed_receiver(this)?;
        if self.is_detached(view.buffer)? {
            return Ok(Val::number(0.0));
        }
        if self.view_oob(&view)? {
            return Ok(Val::number(0.0));
        }
        Ok(Val::number(
            (self.exposed_count(&view)? * element_size(view.kind) as u64) as f64,
        ))
    }

    fn ta_byte_offset(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        // Spec: §23.2.4.3 — detached views are out of bounds and report +0.
        let view = self.typed_receiver(this)?;
        if self.is_detached(view.buffer)? {
            return Ok(Val::number(0.0));
        }
        if self.view_oob(&view)? {
            return Ok(Val::number(0.0));
        }
        Ok(Val::number(view.offset as f64))
    }

    fn ta_values(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.typed_iterator(this, ITER_TA_VALUE)
    }

    /// Spec: ECMA-262 §23.2.3.16 and §23.2.3.7. Validate before creating the cursor.
    fn typed_iterator(&mut self, this: Val<'gc>, mode: u32) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.typed_cell(this)?;
        let view = self.typed_view(cell)?;
        self.require_attached(view.buffer)?;
        // Creation validates the view like every other method — a
        // fixed-length array whose backing shrunk out of bounds rejects
        // here, while length-tracking views iterate their live extent
        // (ECMA-262 §23.2.6.1 step 2, ValidateTypedArray).
        if self.view_oob(&view)? {
            return Err(self.type_error("TypedArray is out of bounds"));
        }
        let proto = self.iter_proto;
        let iter = self.alloc_with(|token| {
            let mut cursor = JsCell::blank(KIND_ITER);
            cursor.set_proto(token.field(proto));
            cursor.set_target(token.field(cell));
            cursor.set_primitive_id(mode);
            cursor
        })?;
        Ok(Val::from_cell(iter))
    }

    fn ta_at(&mut self, this: Val<'gc>, index: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        // `ToIntegerOrInfinity(index)` runs page script; the receiver handle
        // is a native root across it (SPEC.md §9).
        self.with_native_roots(|vm| {
            let cell = vm.typed_cell(this)?;
            let cell = vm.root_cell(cell);
            let len = vm.strict_typed_length(cell.get(vm))?;
            let mut k = vm.to_integer(index)?;
            if k.is_finite() && k < 0.0 {
                k += len;
            }
            // Negative zero survives the comparison fold because IEEE equality
            // treats it as zero — canonicalize before the index conversion,
            // which reads the sign bit and would otherwise miss element zero.
            if k == 0.0 {
                k = 0.0;
            }
            if !(0.0..len).contains(&k) {
                return Ok(Val::undef());
            }
            vm.typed_array_get(cell.get(vm), k)
        })
    }

    fn ta_set(
        &mut self,
        this: Val<'gc>,
        source: Val<'gc>,
        offset: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        // The offset conversion and every source read run page script, so the
        // receiver, the source and the entry view are native roots and are
        // reread after each call (SPEC.md §9).
        self.with_native_roots(|vm| {
            let cell = vm.typed_cell(this)?;
            let cell = vm.root_cell(cell);
            let source = vm.root_native(source);
            let view = vm.typed_view(cell.get(vm))?;
            // The validation order is observable: immutability is checked before
            // the offset conversion runs any user code, detachment is re-checked
            // after it, and an out-of-bounds target is a TypeError rather than
            // the RangeError a plain fit failure produces
            // (ECMA-262 §23.2.3.23 steps 5-12).
            if vm.scope.get(view.buffer).map_err(fail_gc)?.immutable() {
                return Err(vm.type_error("TypedArray backing is immutable"));
            }
            let start = vm.element_offset(offset)?;
            let view = vm.typed_view(cell.get(vm))?;
            if vm.is_detached(view.buffer)? {
                return Err(vm.type_error("TypedArray backing is detached"));
            }
            if vm.view_oob(&view)? {
                return Err(vm.type_error("TypedArray is out of bounds"));
            }
            let target_len = vm.exposed_count(&view)?;
            if vm.cell_kind(source.get(vm))? == Some(KIND_TYPED_ARRAY) {
                let src = source
                    .get(vm)
                    .cell
                    .ok_or_else(|| vm.type_error("TypedArray source is invalid"))?;
                let src = vm.root_cell(src);
                let src_kind = vm.cell_u32(src.get(vm))?;
                if element_is_bigint(view.kind) != element_is_bigint(src_kind) {
                    return Err(vm.type_error(
                        "Source and target typed arrays must have the same content type",
                    ));
                }
                let src_view = vm.typed_view(src.get(vm))?;
                vm.require_attached(src_view.buffer)?;
                // An out-of-bounds source is a TypeError for the same reason the
                // target is — its backing no longer covers the view extent, so
                // the element reads cannot honor the copy
                // (ECMA-262 §23.2.3.23.2 step 11).
                if vm.view_oob(&src_view)? {
                    return Err(vm.type_error("source TypedArray is out of bounds"));
                }
                let src_len = vm.exposed_count(&src_view)?;
                vm.fit(start, src_len, target_len)?;
                if view.kind == src_kind {
                    vm.copy_bytes_at(&src_view, &view, src_len, start)?;
                } else {
                    let mut values = Vec::new();
                    for index in 0..src_len {
                        values.push(vm.load_value(&src_view, index)?);
                    }
                    for (index, value) in values.into_iter().enumerate() {
                        vm.typed_array_set(cell.get(vm), (start + index as u64) as f64, value)?;
                    }
                }
                return Ok(Val::undef());
            }
            let list = vm.to_object(source.get(vm))?;
            let list = vm.root_native(list);
            let length = vm.get_str(list.get(vm), "length")?;
            let integer = vm.to_integer(length)?;
            let src_len = vm.list_len(integer)?;
            vm.fit(start, src_len, target_len)?;
            // SetTypedArrayFromArrayLike interleaves reads and writes one element
            // at a time — a source getter observes every earlier write already in
            // the target, and an abrupt getter leaves the partial copy visible
            // (ECMA-262 §23.2.3.23.1).
            for index in 0..src_len {
                let value = vm.value_at(list.get(vm), index)?;
                // Mid-iteration detachment is not an error — the current spec
                // drops the detached write silently through the integer-indexed
                // setter rather than throwing, so the loop simply continues.
                vm.typed_array_set(cell.get(vm), (start + index) as f64, value)?;
            }
            Ok(Val::undef())
        })
    }

    /// Spec: ECMA-262 §23.2.3.30. The view uses the receiver's constructor.
    fn ta_subarray(
        &mut self,
        this: Val<'gc>,
        start: Val<'gc>,
        end: Val<'gc>,
        has_end: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        // Both index coercions and the species construction run page script;
        // the receiver and its handle are native roots across them
        // (SPEC.md §9).
        self.with_native_roots(|vm| {
            let cell = vm.typed_cell(this)?;
            let cell = vm.root_cell(cell);
            let this = vm.root_native(this);
            let view = vm.typed_view(cell.get(vm))?;
            // The length snapshot is lenient — even a detached receiver reports
            // zero here rather than throwing, because both index coercions must
            // run their user code before the detached check rejects the call
            // (ECMA-262 §23.2.3.27 steps 5-11).
            let len = if vm.is_detached(view.buffer)? {
                0
            } else {
                vm.exposed_count(&view)?
            };
            let (from, to) = vm.element_range(len, start, end, has_end)?;
            let view = vm.typed_view(cell.get(vm))?;
            let size = element_size(view.kind) as u64;
            // No revalidation happens after the coercions — every computed value
            // derives from the slots captured at entry, so detachment or resizing
            // mid-coercion still forwards consistent geometry to the species
            // constructor. When the default constructor then builds the view over
            // a detached or shrunk backing it rejects naturally from inside the
            // construction, while a custom species constructor simply receives
            // the computed arguments (ECMA-262 §23.2.3.27 steps 13-17).
            let offset = vm.exact_len(view.offset + from * size)?;
            let count = vm.exact_len(to.saturating_sub(from))?;
            let buffer = Val::from_cell(view.buffer);
            // Length-tracking receivers with no end argument forward just the
            // buffer and byte offset — the constructor then tracks the backing
            // the same way the receiver did — while every other shape passes
            // the explicit element count (ECMA-262 §23.2.3.27 steps 15-17).
            let args = if is_auto_length(view.stored) && !has_end {
                vec![buffer, Val::number(offset)]
            } else {
                vec![buffer, Val::number(offset), Val::number(count)]
            };
            // `subarray` shares the receiver's backing rather than writing into
            // it, so an immutable receiver is a valid exemplar (§23.2.3.27).
            vm.species_create(this.get(vm), view.kind, args, Access::Read)
        })
    }

    /// Spec: ECMA-262 §23.2.3.27. The result uses the receiver's constructor.
    fn ta_slice(
        &mut self,
        this: Val<'gc>,
        start: Val<'gc>,
        end: Val<'gc>,
        has_end: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        // The index coercions and the species construction run page script,
        // so the receiver handle and the result are native roots
        // (SPEC.md §9).
        self.with_native_roots(|vm| {
            let cell = vm.typed_cell(this)?;
            let cell = vm.root_cell(cell);
            let len = vm.element_count(cell.get(vm))?;
            let kind = vm.cell_u32(cell.get(vm))?;
            let (from, to) = vm.element_range(len, start, end, has_end)?;
            let count = to.saturating_sub(from);
            let count_value = vm.exact_len(count)?;
            // The copy destination is validated for write access before any
            // element moves, so a species result over an immutable buffer rejects
            // here even when the copied range is empty (§23.2.3.30, accessMode
            // ~write~).
            let dest = vm.species_create(
                Val::from_cell(cell.get(vm)),
                kind,
                vec![Val::number(count_value)],
                Access::Write,
            )?;
            let dest = vm.root_native(dest);
            if count == 0 {
                return Ok(dest.get(vm));
            }
            let len_now = vm.element_count(cell.get(vm))?;
            let from = from.min(len_now);
            let to = to.min(len_now);
            let count = to.saturating_sub(from);
            if count == 0 {
                return Ok(dest.get(vm));
            }
            let Some(dest_cell) = dest.get(vm).cell else {
                return Ok(dest.get(vm));
            };
            let dest_cell = vm.root_cell(dest_cell);
            let src = vm.typed_view(cell.get(vm))?;
            let dest_view = vm.typed_view(dest_cell.get(vm))?;
            if dest_view.kind == src.kind {
                let shifted = View {
                    offset: src.offset + from * element_size(src.kind) as u64,
                    ..src
                };
                vm.copy_bytes_destructive(&shifted, &dest_view, count)?;
            } else {
                let mut values = Vec::new();
                for index in from..to {
                    values.push(vm.load_value(&src, index)?);
                }
                for (index, value) in values.into_iter().enumerate() {
                    vm.typed_array_set(dest_cell.get(vm), index as f64, value)?;
                }
            }
            Ok(dest.get(vm))
        })
    }

    fn ta_fill(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
        start: Val<'gc>,
        end: Val<'gc>,
        has_end: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        // The value conversion and both index conversions run page script,
        // so the receiver, the entry view and the return value are native
        // roots, reread after every conversion (SPEC.md §9).
        self.with_native_roots(|vm| {
            let cell = vm.typed_cell(this)?;
            let cell = vm.root_cell(cell);
            let this = vm.root_native(this);
            let view = vm.typed_view(cell.get(vm))?;
            // Fill's validation order is observable: the out-of-bounds and
            // immutable rejections happen before any conversion runs user code,
            // and the fill indices are computed against the length captured at
            // entry even when a coercion resizes the backing underneath
            // (ECMA-262 §23.2.3.12).
            if vm.is_detached(view.buffer)? || vm.view_oob(&view)? {
                return Err(vm.type_error("TypedArray is out of bounds"));
            }
            if vm.scope.get(view.buffer).map_err(fail_gc)?.immutable() {
                return Err(vm.type_error("TypedArray backing is immutable"));
            }
            let len = vm.exposed_count(&view)?;
            let kind = view.kind;
            let raw = vm.convert_raw(kind, value)?;
            let (from, to) = vm.element_range(len, start, end, has_end)?;
            // Detachment is only checked once the coercions finish — their user
            // code runs first by design, but a backing that died underneath the
            // conversion rejects the fill outright
            // (ECMA-262 §23.2.3.12 step 10).
            let view = vm.typed_view(cell.get(vm))?;
            if vm.is_detached(view.buffer)? {
                return Err(vm.type_error("TypedArray backing is detached"));
            }
            // A fixed-length view shrunk entirely out of bounds rejects the same
            // way — only length-tracking views still clamp writes against their
            // live extent (ECMA-262 §23.2.3.12 step 11, align-detached semantics).
            let view_now = vm.typed_view(cell.get(vm))?;
            if vm.view_oob(&view_now)? {
                return Err(vm.type_error("TypedArray is out of bounds"));
            }
            // Writes past the live extent drop silently — a mid-coercion shrink
            // truncates the fill rather than throwing.
            let live = if vm.is_detached(view.buffer)? {
                0
            } else {
                vm.exposed_count(&view)?
            };
            for index in from..to.min(live) {
                vm.store_raw(&view_now, index, &raw)?;
            }
            Ok(this.get(vm))
        })
    }

    fn ta_reverse(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.typed_cell(this)?;
        let view = self.typed_view(cell)?;
        self.require_attached(view.buffer)?;
        // ValidateTypedArray runs reverse with accessMode ~write~, so an
        // immutable backing rejects before the element loop — even for a view
        // whose reversal would move no elements
        // (immutable-arraybuffer revision of §23.2.3.24 step 2).
        if self.scope.get(view.buffer).map_err(fail_gc)?.immutable() {
            return Err(self.type_error("TypedArray backing is immutable"));
        }
        // Reverse mutates every element in place, so an out-of-bounds view
        // rejects during validation — length-tracking views still pass and
        // reverse live against the current extent
        // (ECMA-262 §23.2.3.24, ValidateTypedArray).
        if self.view_oob(&view)? {
            return Err(self.type_error("TypedArray is out of bounds"));
        }
        let len = self.exposed_count(&view)?;
        let mut values = Vec::new();
        for index in 0..len {
            values.push(self.load_raw(&view, index)?);
        }
        for (index, raw) in values.into_iter().rev().enumerate() {
            let Ok(index) = u64::try_from(index) else {
                break;
            };
            self.store_raw(&view, index, &raw)?;
        }
        Ok(this)
    }

    fn ta_join(&mut self, this: Val<'gc>, separator: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        // `ToString(separator)` runs page script for an object separator, so
        // the receiver handle is rooted before it (SPEC.md §9).
        self.with_native_roots(|vm| {
            let cell = vm.typed_cell(this)?;
            let cell = vm.root_cell(cell);
            let len = vm.strict_typed_length(cell.get(vm))?;
            let sep = if vm.is_undefined(separator) {
                ",".to_owned()
            } else {
                vm.to_string(separator)?
            };
            let mut out = String::new();
            let count = len as u64;
            for index in 0..count {
                if index > 0 {
                    out.push_str(&sep);
                }
                let value = vm.typed_array_get(cell.get(vm), index as f64)?;
                // Detached or shrunk reads surface as undefined and join as the
                // empty string rather than the text "undefined"
                // (ECMA-262 §23.2.3.15 step 10.c).
                if !vm.is_nullish(value) {
                    out.push_str(&vm.to_string(value)?);
                }
            }
            vm.new_string(&out)
        })
    }

    /// Spec: ECMA-262 §23.2.3.31. Each element converts through its own
    /// `toLocaleString` method rather than plain string conversion, and the
    /// separator is the host locale list separator (`,` absent Intl).
    fn ta_locale_string(
        &mut self,
        this: Val<'gc>,
        locales: Val<'gc>,
        options: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        // Each element method call runs page script and the locales/options
        // arguments are the dispatcher's copies, so the receiver and both
        // arguments are native roots for the whole loop (SPEC.md §9).
        self.with_native_roots(|vm| {
            let cell = vm.typed_cell(this)?;
            let cell = vm.root_cell(cell);
            let len = vm.strict_typed_length(cell.get(vm))?;
            let locales = vm.root_native(locales);
            let options = vm.root_native(options);
            let mut out = String::new();
            let count = len as u64;
            for index in 0..count {
                if index > 0 {
                    out.push(',');
                }
                // Reads past the live backing yield undefined and stringify as
                // the empty string rather than rejecting — the iteration bound
                // was captured at entry, so a backing that shrinks mid-callback
                // still contributes its trailing commas (ECMA-262 §23.2.3.30).
                let view_now = vm.typed_view(cell.get(vm))?;
                let value =
                    if vm.is_detached(view_now.buffer)? || index >= vm.exposed_count(&view_now)? {
                        Val::undef()
                    } else {
                        vm.typed_array_get(cell.get(vm), index as f64)?
                    };
                if vm.is_undefined(value) {
                    continue;
                }
                let method = vm.get_str(value, "toLocaleString")?;
                if !vm.is_callable(method)? {
                    return Err(vm.type_error("element toLocaleString is not callable"));
                }
                // Spec: ECMA-402 §20.1.1 — elements receive locales and options.
                let piece = vm.call_value(
                    method,
                    value,
                    &[locales.get(vm), options.get(vm)],
                    CallMode::Call,
                )?;
                out.push_str(&vm.to_string(piece)?);
            }
            vm.new_string(&out)
        })
    }

    fn ta_search(
        &mut self,
        this: Val<'gc>,
        search: Val<'gc>,
        from: Val<'gc>,
        includes: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let cell = vm.typed_cell(this)?;
            let cell = vm.root_cell(cell);
            // The search value is compared after the index coercion, which runs
            // page script, so both are native roots across it (SPEC.md §9).
            let search = vm.root_native(search);
            let len = vm.strict_typed_length(cell.get(vm))? as u64;
            if len == 0 {
                return Ok(if includes {
                    Val::bool(false)
                } else {
                    Val::number(-1.0)
                });
            }
            let start = if vm.is_undefined(from) {
                0
            } else {
                clamp_byte(len, vm.to_integer(from)?)
            };
            // The index coercion ran user code that may have detached or shrunk
            // the backing out from under the view — the search methods answer
            // that leniently with a not-found result rather than the entry-time
            // TypeError (ECMA-262 §23.2.3.15 step 9).
            // The iteration bound is the length captured at entry — positions a
            // mid-coercion shrink pushed out of bounds read back undefined. The
            // methods diverge on invalid views: includes still scans those
            // positions and can match undefined, while indexOf answers an
            // out-of-bounds or detached view with not-found
            // (ECMA-262 §23.2.3.15/16, align-detached semantics).
            if !includes {
                let view = vm.typed_view(cell.get(vm))?;
                if vm.is_detached(view.buffer)? || vm.view_oob(&view)? {
                    return Ok(Val::number(-1.0));
                }
            }
            if start >= len && !includes {
                return Ok(Val::number(-1.0));
            }
            for index in start..len {
                let value = vm.typed_array_get(cell.get(vm), index as f64)?;
                let found = if includes {
                    vm.same_value_zero(value, search.get(vm))?
                } else {
                    vm.strict_eq(value, search.get(vm))?
                };
                if found {
                    return Ok(if includes {
                        Val::bool(true)
                    } else {
                        Val::number(index as f64)
                    });
                }
            }
            Ok(if includes {
                Val::bool(false)
            } else {
                Val::number(-1.0)
            })
        })
    }

    /// Spec: ECMA-262 §23.2.3.22. The new array uses the receiver's constructor.
    fn ta_map(
        &mut self,
        this: Val<'gc>,
        callback: Val<'gc>,
        this_arg: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        // The callback runs page script, and a safepoint inside it relocates
        // the nursery. The dispatcher's argument slice and this receiver are
        // copies, so the receiver, the callback, `thisArg` and the destination
        // view are published as native roots before the first call and reread
        // through the pin (SPEC.md §9).
        self.with_native_roots(|vm| {
            let cell = vm.typed_cell(this)?;
            let cell = vm.root_cell(cell);
            let len = vm.element_count(cell.get(vm))?;
            vm.require_callback(callback, "TypedArray map callback")?;
            let kind = vm.cell_u32(cell.get(vm))?;
            let len_value = vm.exact_len(len)?;
            let this = vm.root_native(this);
            let callback = vm.root_native(callback);
            let this_arg = vm.root_native(this_arg);
            // TypedArraySpeciesCreate validates the result for write access
            // before the first callback runs, so a species result over an
            // immutable buffer rejects rather than mid-iteration and user code
            // never observes partial writes (§23.2.3.22 step 5).
            let created = vm.species_create(
                this.get(vm),
                kind,
                vec![Val::number(len_value)],
                Access::Write,
            )?;
            let Some(dest) = created.cell else {
                return Ok(created);
            };
            let created = vm.root_native(created);
            let dest = vm.root_cell(dest);
            for index in 0..len {
                let value = vm.typed_array_get(cell.get(vm), index as f64)?;
                let mapped = vm.call_value(
                    callback.get(vm),
                    this_arg.get(vm),
                    &[value, Val::number(index as f64), this.get(vm)],
                    CallMode::Call,
                )?;
                vm.typed_array_set(dest.get(vm), index as f64, mapped)?;
            }
            Ok(created.get(vm))
        })
    }

    /// Spec: ECMA-262 §23.2.3.10. Kept values are collected before the result is allocated.
    fn ta_filter(
        &mut self,
        this: Val<'gc>,
        callback: Val<'gc>,
        this_arg: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let cell = vm.typed_cell(this)?;
            let cell = vm.root_cell(cell);
            let len = vm.element_count(cell.get(vm))?;
            vm.require_callback(callback, "TypedArray filter callback")?;
            let this = vm.root_native(this);
            let callback = vm.root_native(callback);
            let this_arg = vm.root_native(this_arg);
            // Element values are immediates for both number and BigInt arrays,
            // so the kept list needs no roots of its own.
            let mut kept = Vec::new();
            for index in 0..len {
                let value = vm.typed_array_get(cell.get(vm), index as f64)?;
                let selected = vm.call_value(
                    callback.get(vm),
                    this_arg.get(vm),
                    &[value, Val::number(index as f64), this.get(vm)],
                    CallMode::Call,
                )?;
                if vm.to_boolean(selected)? {
                    kept.push(value);
                }
            }
            let kind = vm.cell_u32(cell.get(vm))?;
            let Ok(kept_len) = u64::try_from(kept.len()) else {
                return Err(vm.range_error("Invalid typed array length"));
            };
            let kept_value = vm.exact_len(kept_len)?;
            let created = vm.species_create(
                this.get(vm),
                kind,
                vec![Val::number(kept_value)],
                Access::Write,
            )?;
            let Some(dest) = created.cell else {
                return Ok(created);
            };
            let created = vm.root_native(created);
            let dest = vm.root_cell(dest);
            for (index, value) in kept.into_iter().enumerate() {
                vm.typed_array_set(dest.get(vm), index as f64, value)?;
            }
            Ok(created.get(vm))
        })
    }

    /// Spec: ECMA-262 §23.2.3.23 and §23.2.3.24.
    fn ta_reduce(
        &mut self,
        this: Val<'gc>,
        callback: Val<'gc>,
        initial: Val<'gc>,
        has_initial: bool,
        from_end: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        // The accumulator is a native local: it starts as the `initial`
        // argument, which may be an object, and every callback can reach a
        // safepoint. It is one mutable pin, and the receiver and callback are
        // roots reread after every call (SPEC.md §9).
        self.with_native_roots(|vm| {
            let cell = vm.typed_cell(this)?;
            let cell = vm.root_cell(cell);
            let len = vm.element_count(cell.get(vm))?;
            vm.require_callback(callback, "TypedArray reduce callback")?;
            if len == 0 && !has_initial {
                return Err(vm.type_error("Reduce of empty array with no initial value"));
            }
            let this = vm.root_native(this);
            let callback = vm.root_native(callback);
            let mut index = if from_end { len } else { 0 };
            let accumulator = if has_initial {
                initial
            } else if from_end {
                index -= 1;
                vm.typed_array_get(cell.get(vm), index as f64)?
            } else {
                let value = vm.typed_array_get(cell.get(vm), 0.0)?;
                index = 1;
                value
            };
            let mut accumulator = vm.native_slot(accumulator);
            if from_end {
                while index > 0 {
                    index -= 1;
                    let value = vm.typed_array_get(cell.get(vm), index as f64)?;
                    let next = vm.call_value(
                        callback.get(vm),
                        Val::undef(),
                        &[
                            accumulator.get(vm),
                            value,
                            Val::number(index as f64),
                            this.get(vm),
                        ],
                        CallMode::Call,
                    )?;
                    accumulator.set(vm, next);
                }
            } else {
                while index < len {
                    let value = vm.typed_array_get(cell.get(vm), index as f64)?;
                    let next = vm.call_value(
                        callback.get(vm),
                        Val::undef(),
                        &[
                            accumulator.get(vm),
                            value,
                            Val::number(index as f64),
                            this.get(vm),
                        ],
                        CallMode::Call,
                    )?;
                    accumulator.set(vm, next);
                    index += 1;
                }
            }
            Ok(accumulator.get(vm))
        })
    }

    /// Spec: ECMA-262 §23.2.3.29. A throwing comparator leaves the array unchanged.
    fn ta_sort(
        &mut self,
        this: Val<'gc>,
        comparefn: Val<'gc>,
        has_compare: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        // The comparator is page script and runs between element reads, so
        // the receiver, the comparator and the return value are native roots
        // (SPEC.md §9).
        self.with_native_roots(|vm| {
            let compare = vm.sort_compare(comparefn, has_compare)?;
            let compare = vm.root_native(compare.unwrap_or_else(Val::undef));
            let cell = vm.typed_cell(this)?;
            let cell = vm.root_cell(cell);
            let this = vm.root_native(this);
            // Sorting rewrites the backing in place, so immutability rejects
            // the operation during validation — ahead of every comparison, and
            // even for a zero-length receiver (immutable-arraybuffer proposal,
            // ValidateTypedArray write mode).
            let probe = vm.typed_view(cell.get(vm))?;
            if vm.scope.get(probe.buffer).map_err(fail_gc)?.immutable() {
                return Err(vm.type_error("TypedArray backing is immutable"));
            }
            let items = vm.sorted_copy(cell.get(vm), compare)?;
            vm.write_indexed(cell.get(vm), &items)?;
            Ok(this.get(vm))
        })
    }

    /// Spec: ECMA-262 §23.2.3.33. The result has the same element type.
    fn ta_to_sorted(
        &mut self,
        this: Val<'gc>,
        comparefn: Val<'gc>,
        has_compare: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let compare = vm.sort_compare(comparefn, has_compare)?;
            let compare = vm.root_native(compare.unwrap_or_else(Val::undef));
            let cell = vm.typed_cell(this)?;
            let kind = vm.cell_u32(cell)?;
            let items = vm.sorted_copy(cell, compare)?;
            let created = vm.same_type_create(kind, items.len() as u64)?;
            let Some(dest) = created.cell else {
                return Ok(created);
            };
            let created = vm.root_native(created);
            let dest = vm.root_cell(dest);
            vm.write_indexed(dest.get(vm), &items)?;
            Ok(created.get(vm))
        })
    }

    /// Spec: ECMA-262 §23.2.3.32. The result has the same element type.
    fn ta_to_reversed(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        // Element values are immediates, so the snapshot needs no roots; the
        // species construction runs page script and the result is returned
        // afterwards, so both are native locals (SPEC.md §9).
        self.with_native_roots(|vm| {
            let cell = vm.typed_cell(this)?;
            let cell = vm.root_cell(cell);
            let len = vm.element_count(cell.get(vm))?;
            let kind = vm.cell_u32(cell.get(vm))?;
            let mut items = Vec::new();
            let mut index = len;
            while index > 0 {
                index -= 1;
                items.push(vm.typed_array_get(cell.get(vm), index as f64)?);
            }
            let created = vm.same_type_create(kind, len)?;
            let Some(dest) = created.cell else {
                return Ok(created);
            };
            let created = vm.root_native(created);
            let dest = vm.root_cell(dest);
            vm.write_indexed(dest.get(vm), &items)?;
            Ok(created.get(vm))
        })
    }

    /// Spec: ECMA-262 §23.2.3.36. The result has the same element type.
    fn ta_with(
        &mut self,
        this: Val<'gc>,
        index: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        // Both conversions run page script, and the receiver handle is
        // reread afterwards for the extent check and the element loop
        // (SPEC.md §9).
        self.with_native_roots(|vm| {
            let cell = vm.typed_cell(this)?;
            let cell = vm.root_cell(cell);
            let len = vm.element_count(cell.get(vm))?;
            let kind = vm.cell_u32(cell.get(vm))?;
            let value = vm.root_native(value);
            let integer = vm.to_integer(index)?;
            let numeric = if element_is_bigint(kind) {
                let bigint = vm.to_bigint(value.get(vm))?;
                vm.new_bigint(bigint)
            } else {
                Val::number(vm.to_number(value.get(vm))?)
            };
            // Index resolution is range-free here — negatives fold against the
            // captured length, and validity judges only after the value
            // conversion runs: its user code can resize the backing, and the
            // check then applies to the post-conversion extent rather than the
            // length captured at entry (ECMA-262 §23.2.3.38 steps 5-9).
            let len_f = len as f64;
            let resolved = if integer < 0.0 {
                len_f + integer
            } else {
                integer
            };
            let actual = if resolved.is_finite()
                && resolved >= 0.0
                && resolved.fract() == 0.0
                && resolved <= u64::MAX as f64
            {
                resolved as u64
            } else {
                u64::MAX
            };
            let view_now = vm.typed_view(cell.get(vm))?;
            let live = if vm.is_detached(view_now.buffer)? {
                0
            } else {
                vm.exposed_count(&view_now)?
            };
            if actual >= live {
                return Err(vm.range_error("Invalid typed array index"));
            }
            let mut items = Vec::new();
            for slot in 0..len {
                if slot == actual {
                    items.push(numeric);
                } else {
                    items.push(vm.typed_array_get(cell.get(vm), slot as f64)?);
                }
            }
            let created = vm.same_type_create(kind, len)?;
            let Some(dest) = created.cell else {
                return Ok(created);
            };
            let created = vm.root_native(created);
            let dest = vm.root_cell(dest);
            vm.write_indexed(dest.get(vm), &items)?;
            Ok(created.get(vm))
        })
    }

    /// Spec: ECMA-262 §23.2.3.6. Overlapping copies keep the original bytes.
    fn ta_copy_within(
        &mut self,
        this: Val<'gc>,
        target: Val<'gc>,
        start: Val<'gc>,
        end: Val<'gc>,
        has_end: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        // Three index conversions run page script in order, so the receiver
        // and the return value are native roots across them (SPEC.md §9).
        self.with_native_roots(|vm| {
            let cell = vm.typed_cell(this)?;
            let cell = vm.root_cell(cell);
            let this = vm.root_native(this);
            let len = vm.element_count(cell.get(vm))?;
            // Writes restructure the backing in place, so immutability rejects
            // the operation during validation — before any index conversion runs
            // user code (ECMA-262 §23.2.3.6, ValidateTypedArray write mode).
            let probe = vm.typed_view(cell.get(vm))?;
            if vm.scope.get(probe.buffer).map_err(fail_gc)?.immutable() {
                return Err(vm.type_error("TypedArray backing is immutable"));
            }
            let target = vm.root_native(target);
            let start = vm.root_native(start);
            let end = vm.root_native(end);
            let target_index = clamp_byte(len, vm.to_integer(target.get(vm))?);
            let start_index = clamp_byte(len, vm.to_integer(start.get(vm))?);
            let end_index = if has_end && !vm.is_undefined(end.get(vm)) {
                clamp_byte(len, vm.to_integer(end.get(vm))?)
            } else {
                len
            };
            let count = end_index
                .saturating_sub(start_index)
                .min(len.saturating_sub(target_index));
            if count == 0 {
                return Ok(this.get(vm));
            }
            let len_now = vm.element_count(cell.get(vm))?;
            let count = count
                .min(len_now.saturating_sub(start_index))
                .min(len_now.saturating_sub(target_index));
            if count == 0 {
                return Ok(this.get(vm));
            }
            let view = vm.typed_view(cell.get(vm))?;
            let shifted = View {
                buffer: view.buffer,
                kind: view.kind,
                offset: view.offset + start_index * element_size(view.kind) as u64,
                stored: view.stored,
            };
            vm.copy_bytes_at(&shifted, &view, count, target_index)?;
            Ok(this.get(vm))
        })
    }

    /// Spec: ECMA-262 §23.2.3.20. `NaN` is not found, and `-0` matches `+0`.
    fn ta_last_index_of(
        &mut self,
        this: Val<'gc>,
        search: Val<'gc>,
        from: Val<'gc>,
        has_from: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let cell = vm.typed_cell(this)?;
            let cell = vm.root_cell(cell);
            let search = vm.root_native(search);
            let len = vm.strict_typed_length(cell.get(vm))? as u64;
            if len == 0 {
                return Ok(Val::number(-1.0));
            }
            let n = if has_from {
                vm.to_integer(from)?
            } else {
                (len - 1) as f64
            };
            // Same post-coercion leniency as the forward search — a backing
            // shrunk or detached inside valueOf answers not-found here
            // (ECMA-262 §23.2.3.19 step 10).
            let view = vm.typed_view(cell.get(vm))?;
            if vm.is_detached(view.buffer)? || vm.view_oob(&view)? {
                return Ok(Val::number(-1.0));
            }
            // Position arithmetic uses the length captured at entry — positions
            // a mid-coercion shrink exposed read back undefined during the scan
            // (ECMA-262 §23.2.3.19, align-detached semantics).
            if n == f64::NEG_INFINITY {
                return Ok(Val::number(-1.0));
            }
            let mut index = if n >= 0.0 {
                if n >= len as f64 { len - 1 } else { n as u64 }
            } else {
                let placed = len as f64 + n;
                if placed < 0.0 {
                    return Ok(Val::number(-1.0));
                }
                placed as u64
            };
            loop {
                let value = vm.typed_array_get(cell.get(vm), index as f64)?;
                if vm.strict_eq(value, search.get(vm))? {
                    return Ok(Val::number(index as f64));
                }
                if index == 0 {
                    break;
                }
                index -= 1;
            }
            Ok(Val::number(-1.0))
        })
    }

    /// Spec: ECMA-262 §23.2.3.11 through §23.2.3.14.
    fn ta_find(
        &mut self,
        this: Val<'gc>,
        callback: Val<'gc>,
        this_arg: Val<'gc>,
        index_mode: bool,
        from_end: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        // The callback runs page script, so the receiver, callback and
        // `thisArg` are rooted before the loop and reread after every call
        // (SPEC.md §9).
        self.with_native_roots(|vm| {
            let cell = vm.typed_cell(this)?;
            let cell = vm.root_cell(cell);
            let len = vm.element_count(cell.get(vm))?;
            vm.require_callback(callback, "TypedArray find callback")?;
            let this = vm.root_native(this);
            let callback = vm.root_native(callback);
            let this_arg = vm.root_native(this_arg);
            let mut index = if from_end { len } else { 0 };
            while if from_end { index > 0 } else { index < len } {
                if from_end {
                    index -= 1;
                }
                let value = vm.typed_array_get(cell.get(vm), index as f64)?;
                let selected = vm.call_value(
                    callback.get(vm),
                    this_arg.get(vm),
                    &[value, Val::number(index as f64), this.get(vm)],
                    CallMode::Call,
                )?;
                if vm.to_boolean(selected)? {
                    return Ok(if index_mode {
                        Val::number(index as f64)
                    } else {
                        value
                    });
                }
                if !from_end {
                    index += 1;
                }
            }
            Ok(if index_mode {
                Val::number(-1.0)
            } else {
                Val::undef()
            })
        })
    }

    /// Spec: ECMA-262 §23.2.3.28 and §23.2.3.8.
    fn ta_predicate(
        &mut self,
        this: Val<'gc>,
        callback: Val<'gc>,
        this_arg: Val<'gc>,
        every: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let cell = vm.typed_cell(this)?;
            let cell = vm.root_cell(cell);
            let len = vm.element_count(cell.get(vm))?;
            vm.require_callback(callback, "TypedArray predicate")?;
            let this = vm.root_native(this);
            let callback = vm.root_native(callback);
            let this_arg = vm.root_native(this_arg);
            for index in 0..len {
                let value = vm.typed_array_get(cell.get(vm), index as f64)?;
                let called = vm.call_value(
                    callback.get(vm),
                    this_arg.get(vm),
                    &[value, Val::number(index as f64), this.get(vm)],
                    CallMode::Call,
                )?;
                let selected = vm.to_boolean(called)?;
                if selected != every {
                    return Ok(Val::bool(!every));
                }
            }
            Ok(Val::bool(every))
        })
    }

    /// Spec: ECMA-262 §23.2.2.1. `this` is the constructor.
    fn ta_from(
        &mut self,
        ctor: Val<'gc>,
        source: Val<'gc>,
        mapfn: Val<'gc>,
        this_arg: Val<'gc>,
        has_map: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !self.is_constructor(ctor)? {
            return Err(self.type_error("TypedArray constructor is not a constructor"));
        }
        // Every step below can run page script: the mapper check, the
        // `@@iterator` getter, the iterator calls, the array-like length and
        // element getters, and the species/constructor invocation. Each value
        // still needed afterwards is a native root reread through its pin
        // (SPEC.md §9).
        self.with_native_roots(|vm| {
            let ctor = vm.root_native(ctor);
            let source = vm.root_native(source);
            let this_arg = vm.root_native(this_arg);
            let mapper = if !has_map || vm.is_undefined(mapfn) {
                None
            } else {
                vm.require_callback(mapfn, "TypedArray from mapper")?;
                Some(vm.root_native(mapfn))
            };
            // GetMethod treats a null `@@iterator` exactly like an absent one,
            // so the source is an array-like object either way
            // (§7.3.10 step 3).
            let method = vm.get(source.get(vm), PKey::Sym(SYM_ITERATOR), source.get(vm))?;
            if vm.is_nullish(method) {
                // Array-like path: LengthOfArrayLike is read first, the
                // destination is created (and validated for write access) next,
                // and only then are elements visited (immutable-arraybuffer
                // revision of §23.2.2.1 steps 8-12).
                let object = vm.to_object(source.get(vm))?;
                let object = vm.root_native(object);
                let length = vm.get_str(object.get(vm), "length")?;
                let length = vm.to_integer(length)?;
                let len = vm.list_len(length)?;
                let created = vm.create_for_write(ctor.get(vm), len)?;
                let Some(dest) = created.cell else {
                    return Ok(created);
                };
                let created = vm.root_native(created);
                let dest = vm.root_cell(dest);
                for index in 0..len {
                    let value = vm.value_at(object.get(vm), index)?;
                    let mapped = match mapper {
                        Some(mapper) => vm.call_value(
                            mapper.get(vm),
                            this_arg.get(vm),
                            &[value, Val::number(index as f64)],
                            CallMode::Call,
                        )?,
                        None => value,
                    };
                    vm.typed_array_set(dest.get(vm), index as f64, mapped)?;
                }
                return Ok(created.get(vm));
            }
            if !vm.is_callable(method)? {
                return Err(vm.type_error("Value is not iterable"));
            }
            let iter = vm.call_value(method, source.get(vm), &[], CallMode::Call)?;
            if !vm.is_object(iter)? {
                return Err(vm.type_error("Iterator is not an object"));
            }
            // The iterable path drains the iterator completely before the
            // destination exists, so construction is observable only afterwards
            // (§23.2.2.1 steps 5-6). The drained values are rooted before the
            // destination construction, which runs page script again.
            let values = vm.drain_iterator(iter)?;
            let values: Vec<NativeRoot<'gc>> = values
                .into_iter()
                .map(|value| vm.root_native(value))
                .collect();
            let Ok(len) = u64::try_from(values.len()) else {
                return Err(vm.range_error("Invalid typed array length"));
            };
            let created = vm.create_for_write(ctor.get(vm), len)?;
            let Some(dest_cell) = created.cell else {
                return Ok(created);
            };
            let created = vm.root_native(created);
            let dest = vm.root_cell(dest_cell);
            vm.write_created(dest, &values, mapper, this_arg)?;
            Ok(created.get(vm))
        })
    }

    /// Spec: ECMA-262 §23.2.2.2.
    fn ta_of(&mut self, ctor: Val<'gc>, args: &[Val<'gc>]) -> Result<Val<'gc>, Fail<'gc>> {
        let Ok(len) = u64::try_from(args.len()) else {
            return Err(self.range_error("Invalid typed array length"));
        };
        // The destination construction runs page script, so the element
        // arguments are rooted before it and the loop rereads them
        // (SPEC.md §9).
        self.with_native_roots(|vm| {
            let ctor = vm.root_native(ctor);
            let this_arg = vm.root_native(Val::undef());
            let values: Vec<NativeRoot<'gc>> =
                args.iter().map(|value| vm.root_native(*value)).collect();
            let created = vm.create_for_write(ctor.get(vm), len)?;
            let Some(dest_cell) = created.cell else {
                return Ok(created);
            };
            let created = vm.root_native(created);
            let dest = vm.root_cell(dest_cell);
            vm.write_created(dest, &values, None, this_arg)?;
            Ok(created.get(vm))
        })
    }

    fn ta_for_each(
        &mut self,
        this: Val<'gc>,
        callback: Val<'gc>,
        this_arg: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let cell = vm.typed_cell(this)?;
            let cell = vm.root_cell(cell);
            if !vm.is_callable(callback)? {
                return Err(vm.type_error("TypedArray forEach callback is not a function"));
            }
            let len = vm.strict_typed_length(cell.get(vm))?;
            let this = vm.root_native(this);
            let callback = vm.root_native(callback);
            let this_arg = vm.root_native(this_arg);
            for index in 0..len as u64 {
                let value = vm.typed_array_get(cell.get(vm), index as f64)?;
                vm.call_value(
                    callback.get(vm),
                    this_arg.get(vm),
                    &[value, Val::number(index as f64), this.get(vm)],
                    CallMode::Call,
                )?;
            }
            Ok(Val::undef())
        })
    }

    fn dv_buffer(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        // The buffer getter carries no detachment check at all — the buffer
        // object itself is the answer however it stands (ECMA-262 §25.3.4.1).
        let view = self.data_receiver(this)?;
        Ok(Val::from_cell(view.buffer))
    }

    fn dv_byte_length(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        // IsViewOutOfBounds leniency: detached or resized-out views report
        // +0 rather than throwing (ECMA-262 §25.3.4.2).
        let view = self.data_receiver(this)?;
        if self.is_detached(view.buffer)? {
            return Ok(Val::number(0.0));
        }
        Ok(Val::number(self.data_len(&view)? as f64))
    }

    fn dv_byte_offset(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let view = self.data_receiver(this)?;
        if self.is_detached(view.buffer)? {
            return Ok(Val::number(0.0));
        }
        // Out-of-bounds for a fixed-length view means its whole extent no
        // longer fits — the offset inside the buffer is not enough on its
        // own (ECMA-262 §25.3.4.3 IsViewOutOfBounds).
        let info = self.buf_of(view.buffer)?;
        let out_of_bounds = if is_auto_length(view.stored) {
            view.offset > info.len
        } else {
            match finite_index(view.stored) {
                Some(fixed) => view
                    .offset
                    .checked_add(fixed)
                    .is_none_or(|end| end > info.len),
                None => true,
            }
        };
        if out_of_bounds {
            return Ok(Val::number(0.0));
        }
        Ok(Val::number(view.offset as f64))
    }

    fn data_view_op(
        &mut self,
        callee: Val<'gc>,
        this: Val<'gc>,
        offset: Val<'gc>,
        value: Option<Val<'gc>>,
        endian: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let kind = self.callee_kind(callee)?;
        let view = self.data_receiver(this)?;
        // IsImmutableBuffer gates ahead of every other validation — even the
        // index conversion never runs for a write into an immutable backing
        // (ECMA-262 §25.3.5 SetViewValue step 3).
        if value.is_some() && self.scope.get(view.buffer).map_err(fail_gc)?.immutable() {
            return Err(self.type_error("ArrayBuffer is immutable"));
        }
        let width = element_size(kind);
        let at = self.to_index(offset)?;
        let raw = match &value {
            Some(value) => Some(self.convert_raw(kind, *value)?),
            None => None,
        };
        let little = width > 1 && self.to_boolean(endian)?;
        // IsViewOutOfBounds gates first with a TypeError: a view whose fixed
        // extent — or whose auto-length offset — no longer fits its shrunken
        // buffer is out of bounds entirely, and only a view still inside its
        // buffer reports access past its own length as a RangeError
        // (ECMA-262 §25.3.5/6, resizable-arraybuffer revision).
        if self.is_detached(view.buffer)? {
            return Err(self.type_error("ArrayBuffer is detached"));
        }
        let info = self.buf_of(view.buffer)?;
        let out_of_bounds = if is_auto_length(view.stored) {
            view.offset > info.len
        } else {
            match finite_index(view.stored) {
                Some(fixed) => view
                    .offset
                    .checked_add(fixed)
                    .is_none_or(|end| end > info.len),
                None => true,
            }
        };
        if out_of_bounds {
            return Err(self.type_error("DataView is out of bounds"));
        }
        let available = self.data_len(&view)?;
        let end = at
            .checked_add(width as u64)
            .ok_or_else(|| self.range_error("DataView offset is out of range"))?;
        if end > available {
            return Err(self.range_error("DataView offset is out of range"));
        }
        let abs = view.offset + at;
        let info = self.buf_of(view.buffer)?;
        if let Some(raw) = raw {
            let packed = pack_raw(kind, &raw, little);
            self.write_span(info.handle, abs, &packed[..width])?;
            Ok(Val::undef())
        } else {
            let bytes = self.read_span(info.handle, abs, width as u64)?;
            unpack_raw(kind, &bytes, little, self)
        }
    }

    fn is_buffer_view(&self, value: Val<'gc>) -> Result<bool, Fail<'gc>> {
        Ok(matches!(
            self.cell_kind(value)?,
            Some(KIND_TYPED_ARRAY | KIND_DATA_VIEW)
        ))
    }

    fn buffer_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        self.kind_cell(this, KIND_ARRAY_BUFFER)?
            .ok_or_else(|| self.type_error("ArrayBuffer method called on incompatible receiver"))
    }

    fn buffer_receiver(&mut self, this: Val<'gc>) -> Result<Buf<'gc>, Fail<'gc>> {
        let cell = self.buffer_cell(this)?;
        self.buf_of(cell)
    }

    fn typed_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        self.kind_cell(this, KIND_TYPED_ARRAY)?
            .ok_or_else(|| self.type_error("TypedArray method called on incompatible receiver"))
    }

    fn typed_receiver(&mut self, this: Val<'gc>) -> Result<View<'gc>, Fail<'gc>> {
        let cell = self.typed_cell(this)?;
        self.typed_view(cell)
    }

    fn data_receiver(&mut self, this: Val<'gc>) -> Result<View<'gc>, Fail<'gc>> {
        let cell = self
            .kind_cell(this, KIND_DATA_VIEW)?
            .ok_or_else(|| self.type_error("DataView method called on incompatible receiver"))?;
        let slots = self.view_slots(cell)?;
        let buffer = slots
            .buffer
            .ok_or_else(|| self.type_error("DataView has no buffer"))?;
        Ok(View {
            buffer,
            kind: 0,
            offset: slots.offset,
            stored: slots.stored,
        })
    }

    fn buf_of(&mut self, cell: Gc<'gc, JsCell>) -> Result<Buf<'gc>, Fail<'gc>> {
        let (id, resizable, max_n) = {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            (object.primitive_id(), object.strict(), object.number())
        };
        if id == 0 {
            return Err(self.type_error("ArrayBuffer is detached"));
        }
        let handle = ExternalHandle::from_raw(id);
        let len = {
            let store = self
                .scope
                .external::<crate::buffer::DataBlock>(handle, ExternalTypeTag::BACKING_STORE)
                .map_err(fail_gc)?;
            u64::try_from(store.len()).unwrap_or(0)
        };
        let max = if resizable {
            finite_index(max_n).unwrap_or(len)
        } else {
            len
        };
        Ok(Buf {
            cell,
            handle,
            len,
            resizable,
            max,
        })
    }

    /// Freeze validation for typed arrays backed by resizable buffers: any
    /// exposed element blocks freezing because the backing could still grow
    /// or shrink under the frozen shape (resizable-arraybuffer revision).
    pub(crate) fn typed_freeze_blocked(&mut self, val: Val<'gc>) -> Result<bool, Fail<'gc>> {
        let Some(view) = self.typed_view_opt(val)? else {
            return Ok(false);
        };
        // Every typed array backed by a resizable buffer refuses to freeze —
        // even a zero-length or fully-shrunken one — because the backing can
        // always regrow under the frozen shape.
        let info = self.buf_of(view.buffer)?;
        Ok(info.resizable)
    }
    /// Optional typed-array view resolution for cross-module validation that
    /// must not throw on other object kinds.
    fn typed_view_opt(&mut self, val: Val<'gc>) -> Result<Option<View<'gc>>, Fail<'gc>> {
        let Some(cell) = val.cell() else {
            return Ok(None);
        };
        if !matches!(self.cell_kind(val)?, Some(KIND_TYPED_ARRAY)) {
            return Ok(None);
        }
        Ok(Some(self.typed_view(cell)?))
    }
    fn typed_view(&mut self, cell: Gc<'gc, JsCell>) -> Result<View<'gc>, Fail<'gc>> {
        let slots = self.view_slots(cell)?;
        let buffer = slots
            .buffer
            .ok_or_else(|| self.type_error("TypedArray has no buffer"))?;
        Ok(View {
            buffer,
            kind: slots.kind,
            offset: slots.offset,
            stored: slots.stored,
        })
    }

    fn view_slots(&self, cell: Gc<'gc, JsCell>) -> Result<ViewSlots<'gc>, Fail<'gc>> {
        let (kind, offset_n, stored) = {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            (object.primitive_id(), object.number(), object.length())
        };
        let buffer = self
            .scope
            .read_field(cell, |object| object.target())
            .map_err(fail_gc)?;
        let offset = finite_index(offset_n).unwrap_or(0);
        Ok(ViewSlots {
            buffer,
            offset,
            stored,
            kind,
        })
    }

    /// True when the cell is a typed array whose backing buffer is detached —
    /// the per-step iteration validation of CreateTypedArrayIterator.
    pub(crate) fn typed_backing_detached(
        &mut self,
        cell: Gc<'gc, JsCell>,
    ) -> Result<bool, Fail<'gc>> {
        let view = self.typed_view(cell)?;
        self.is_detached(view.buffer)
    }

    /// Out-of-bounds check over a typed-array cell for consumers outside
    /// the buffer module — the iterator step validation shares the view
    /// computation rather than duplicating the extent arithmetic.
    pub(crate) fn typed_view_oob(&mut self, cell: Gc<'gc, JsCell>) -> Result<bool, Fail<'gc>> {
        let view = self.typed_view(cell)?;
        if self.is_detached(view.buffer)? {
            return Ok(false);
        }
        self.view_oob(&view)
    }

    pub(crate) fn is_detached(&self, cell: Gc<'gc, JsCell>) -> Result<bool, Fail<'gc>> {
        let id = self.scope.get(cell).map_err(fail_gc)?.primitive_id();
        if id == 0 {
            return Ok(true);
        }
        let store = self
            .scope
            .external::<crate::buffer::DataBlock>(
                ExternalHandle::from_raw(id),
                ExternalTypeTag::BACKING_STORE,
            )
            .map_err(fail_gc)?;
        Ok(store.is_detached())
    }

    fn require_attached(&mut self, cell: Gc<'gc, JsCell>) -> Result<(), Fail<'gc>> {
        if self.is_detached(cell)? {
            Err(self.type_error("ArrayBuffer is detached"))
        } else {
            Ok(())
        }
    }

    fn exposed_count(&mut self, view: &View<'gc>) -> Result<u64, Fail<'gc>> {
        let info = self.buf_of(view.buffer)?;
        Ok(exposed_elements(view, info.len))
    }

    fn view_oob(&mut self, view: &View<'gc>) -> Result<bool, Fail<'gc>> {
        let info = self.buf_of(view.buffer)?;
        Ok(view_is_oob(view, info.len))
    }

    fn data_len(&mut self, view: &View<'gc>) -> Result<u64, Fail<'gc>> {
        let info = self.buf_of(view.buffer)?;
        Ok(exposed_bytes(view.offset, view.stored, info.len))
    }

    fn convert_raw(&mut self, kind: u32, value: Val<'gc>) -> Result<Raw, Fail<'gc>> {
        if element_is_bigint(kind) {
            Ok(Raw::Big(self.to_bigint(value)?))
        } else {
            Ok(Raw::Number(self.to_number(value)?))
        }
    }

    fn load_value(&mut self, view: &View<'gc>, index: u64) -> Result<Val<'gc>, Fail<'gc>> {
        match self.load_raw(view, index)? {
            Raw::Number(number) => Ok(Val::number(number)),
            Raw::Big(bigint) => Ok(self.new_bigint(bigint)),
        }
    }

    fn load_raw(&mut self, view: &View<'gc>, index: u64) -> Result<Raw, Fail<'gc>> {
        let info = self.buf_of(view.buffer)?;
        let width = element_size(view.kind);
        let at = view.offset + index * width as u64;
        let start = usize::try_from(at).unwrap_or(usize::MAX);
        let mut fixed = [0u8; 8];
        let in_range = {
            let store = self
                .scope
                .external::<crate::buffer::DataBlock>(info.handle, ExternalTypeTag::BACKING_STORE)
                .map_err(fail_gc)?;
            store.with_bytes(|bytes| {
                let end = start.saturating_add(width);
                if start <= bytes.len() && end <= bytes.len() {
                    fixed[..width].copy_from_slice(&bytes[start..end]);
                    true
                } else {
                    false
                }
            })
        };
        if !in_range {
            return Err(self.range_error("ArrayBuffer access is out of range"));
        }
        let bits = buffer::unpack_uint(&fixed[..width], true);
        if element_is_bigint(view.kind) {
            let bigint = if view.kind == EL_BIGINT64 {
                BigInt::from_i64(bits as i64)
            } else {
                BigInt::from_u64(bits)
            };
            Ok(Raw::Big(bigint))
        } else {
            Ok(Raw::Number(buffer::number_from_bits(view.kind, bits)))
        }
    }

    fn store_raw(&mut self, view: &View<'gc>, index: u64, raw: &Raw) -> Result<(), Fail<'gc>> {
        // Immutable backing stores reject every element write — the bit is
        // fixed once the buffer becomes immutable and no internal machinery
        // writes through this path afterward
        // (immutable-arraybuffer proposal, IntegerIndexedElementSet step 8).
        if self.scope.get(view.buffer).map_err(fail_gc)?.immutable() {
            return Err(self.type_error("Cannot write to an immutable ArrayBuffer"));
        }
        let info = self.buf_of(view.buffer)?;
        let width = element_size(view.kind);
        let packed = pack_raw(view.kind, raw, true);
        let at = view.offset + index * width as u64;
        self.write_span(info.handle, at, &packed[..width])
    }

    fn copy_bytes(
        &mut self,
        src: &View<'gc>,
        dest: &View<'gc>,
        count: u64,
    ) -> Result<(), Fail<'gc>> {
        self.copy_bytes_at(src, dest, count, 0)
    }

    fn copy_bytes_at(
        &mut self,
        src: &View<'gc>,
        dest: &View<'gc>,
        count: u64,
        dest_index: u64,
    ) -> Result<(), Fail<'gc>> {
        let width = element_size(src.kind) as u64;
        let nbytes = count * width;
        let src_info = self.buf_of(src.buffer)?;
        if self.scope.get(dest.buffer).map_err(fail_gc)?.immutable() {
            return Err(self.type_error("Cannot write to an immutable ArrayBuffer"));
        }
        let dest_info = self.buf_of(dest.buffer)?;
        let bytes = self.read_span(src_info.handle, src.offset, nbytes)?;
        self.write_span(dest_info.handle, dest.offset + dest_index * width, &bytes)
    }

    /// `slice`'s same-type copy is destructive when the ranges overlap inside
    /// one backing: the spec walks forward writing each byte before reading
    /// the next, so an aliasing destination corrupts source bytes the copy
    /// has not read yet — observable through species constructors that return
    /// views over the receiver's own buffer (ECMA-262 §23.2.3.27 step 14.g.ix).
    fn copy_bytes_destructive(
        &mut self,
        src: &View<'gc>,
        dest: &View<'gc>,
        count: u64,
    ) -> Result<(), Fail<'gc>> {
        let width = element_size(src.kind) as u64;
        let nbytes = count * width;
        let src_info = self.buf_of(src.buffer)?;
        if self.scope.get(dest.buffer).map_err(fail_gc)?.immutable() {
            return Err(self.type_error("Cannot write to an immutable ArrayBuffer"));
        }
        let dest_info = self.buf_of(dest.buffer)?;
        if src_info.handle == dest_info.handle
            && src.offset < dest.offset + nbytes
            && dest.offset < src.offset + nbytes
        {
            for step in 0..nbytes {
                let byte = self.read_span(src_info.handle, src.offset + step, 1)?;
                self.write_span(dest_info.handle, dest.offset + step, &byte)?;
            }
            return Ok(());
        }
        let bytes = self.read_span(src_info.handle, src.offset, nbytes)?;
        self.write_span(dest_info.handle, dest.offset, &bytes)
    }

    /// Allocate a fixed-length shared buffer. Shared blocks never detach and
    /// never resize, so `strict` stays false and the maximum tracks the length.
    fn alloc_shared_buffer(
        &mut self,
        len: u64,
        max: Option<u64>,
        bytes: Option<Vec<u8>>,
    ) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let bytes = match bytes {
            Some(bytes) => bytes,
            None => {
                let size = usize::try_from(len)
                    .map_err(|_| self.range_error("Invalid shared buffer length"))?;
                let mut bytes = Vec::new();
                bytes
                    .try_reserve_exact(size)
                    .map_err(|_| self.range_error("Shared array buffer allocation failed"))?;
                bytes.resize(size, 0);
                bytes
            }
        };
        let handle = self.insert_data_block(crate::buffer::DataBlock::owned(bytes))?;
        let proto = self.shared_array_buffer_proto;
        let len_n = len as f64;
        let max_n = max.unwrap_or(len) as f64;
        let growable = max.is_some();
        let cell = match self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_SHARED_ARRAY_BUFFER);
            cell.set_proto(token.field(proto));
            cell.set_primitive_id(handle.raw());
            cell.set_strict(growable);
            cell.set_number(max_n);
            cell.set_length(len_n);
            cell
        }) {
            Ok(cell) => cell,
            Err(fail) => {
                let _ = self.scope.remove_external::<crate::buffer::DataBlock>(
                    handle,
                    ExternalTypeTag::BACKING_STORE,
                );
                return Err(fail);
            }
        };
        self.scope.finalization_register(
            self.buffer_registry,
            cell.erase(),
            u64::from(handle.raw()),
            None,
            Some(u64::from(handle.raw())),
        );
        Ok(cell)
    }

    /// Spec: ECMA-262 §25.2.3.1 — fixed length only; there is no options bag.
    /// Spec: ECMA-262 §25.2.3.1 — shared memory may be growable through the
    /// `maxByteLength` option but never shrinkable or detachable.
    fn shared_buffer_ctor(
        &mut self,
        length: Val<'gc>,
        options: Val<'gc>,
        has_options: bool,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("SharedArrayBuffer must be called with new"));
        }
        // Same native-local hazards as the ArrayBuffer constructor: the length
        // conversion, the options getter and the NewTarget prototype getter all
        // run page script (SPEC.md §9).
        self.with_native_roots(|vm| {
            let options = vm.root_native(options);
            let new_target = vm.root_native(new_target);
            let byte_len = if vm.is_undefined(length) {
                0
            } else {
                vm.to_index(length)?
            };
            let mut max = None;
            // Non-object options carry no maxByteLength at all — the spec
            // treats them as empty rather than rejecting them
            // (GetArrayBufferMaxByteLengthOption step 1).
            if has_options && !vm.is_undefined(options.get(vm)) && vm.is_object(options.get(vm))? {
                let raw = vm.get_str(options.get(vm), "maxByteLength")?;
                if !vm.is_undefined(raw) {
                    let limit = vm.to_index(raw)?;
                    if limit < byte_len {
                        return Err(vm.range_error("maxByteLength is less than byteLength"));
                    }
                    vm.validate_reservation(limit)?;
                    max = Some(limit);
                }
            }
            // AllocateSharedArrayBuffer runs OrdinaryCreateFromConstructor
            // before CreateSharedByteDataBlock, so a NewTarget `prototype`
            // getter throws ahead of any allocation-limit RangeError
            // (ECMA-262 §25.2.2.1.1).
            if vm.is_object(new_target.get(vm))? {
                let _ = vm.get_str(new_target.get(vm), "prototype")?;
            }
            let cell = vm.alloc_shared_buffer(byte_len, max, None)?;
            native::apply_new_target(vm, Val::from_cell(cell), new_target.get(vm))
        })
    }

    fn shared_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        self.kind_cell(this, KIND_SHARED_ARRAY_BUFFER)?
            .ok_or_else(|| self.type_error("SharedArrayBuffer receiver expected"))
    }

    fn sab_byte_length(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.shared_cell(this)?;
        let info = self.buf_of(cell)?;
        Ok(Val::number(info.len as f64))
    }

    /// `get SharedArrayBuffer.prototype.maxByteLength` — a growable block
    /// reports its construction-time ceiling, a fixed one its byte length
    /// (ECMA-262 §25.2.5.5).
    fn sab_max_byte_length(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.shared_cell(this)?;
        let info = self.buf_of(cell)?;
        Ok(Val::number(
            if info.resizable { info.max } else { info.len } as f64,
        ))
    }

    /// `get SharedArrayBuffer.prototype.growable` — the `maxByteLength`
    /// slot's presence, which survives every grow because the ceiling never
    /// changes after construction (ECMA-262 §25.2.5.4).
    fn sab_growable(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.shared_cell(this)?;
        Ok(Val::bool(self.scope.get(cell).map_err(fail_gc)?.strict()))
    }

    /// Spec: ECMA-262 §25.2.5.3 — a copy of `[first, final)` negotiated
    /// through `SpeciesConstructor` on the receiver, restricted to shared
    /// blocks. A nullish species is the `%SharedArrayBuffer%` default and is
    /// allocated directly; any user constructor runs before the identity and
    /// length validations so their side effects are observable.
    fn sab_slice(
        &mut self,
        this: Val<'gc>,
        start: Val<'gc>,
        end: Val<'gc>,
        has_end: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        // Both bound coercions and the species construction run page script,
        // so the receiver handle and the unconverted end are native roots
        // (SPEC.md §9).
        self.with_native_roots(|vm| {
            let cell = vm.shared_cell(this)?;
            let cell = vm.root_cell(cell);
            let this = vm.root_native(this);
            let end = vm.root_native(end);
            let info = vm.buf_of(cell.get(vm))?;
            let from = clamp_byte(info.len, vm.to_integer(start)?);
            // An explicit undefined end is the same as no end at all
            // (ResolveBounds treats both as the byte length).
            let final_at = if has_end && !vm.is_undefined(end.get(vm)) {
                clamp_byte(info.len, vm.to_integer(end.get(vm))?)
            } else {
                info.len
            };
            let count = final_at.saturating_sub(from);
            // SpeciesConstructor: the default %SharedArrayBuffer% is signalled by
            // `None` and allocates the copy directly, exactly like the intrinsic
            // constructor would (ECMA-262 §7.3.23, §25.2.5.3 step 14).
            let produced = match vm.buffer_species_constructor(this.get(vm))? {
                None => vm.alloc_shared_buffer(count, None, None)?,
                Some(species) => {
                    let out = vm.construct(species, vec![Val::number(count as f64)])?;
                    let Some(out_cell) = vm.kind_cell(out, KIND_SHARED_ARRAY_BUFFER)? else {
                        return Err(
                            vm.type_error("slice species result is not a SharedArrayBuffer")
                        );
                    };
                    // The species result cannot be the receiver itself and cannot
                    // be shorter than the slice; both checks run after the user
                    // constructor (ECMA-262 §25.2.5.3 steps 16-19).
                    if out_cell == cell.get(vm) {
                        return Err(
                            vm.type_error("slice species result is the same SharedArrayBuffer")
                        );
                    }
                    let out_info = vm.buf_of(out_cell)?;
                    if out_info.len < count {
                        return Err(vm.type_error("slice species result is smaller than the slice"));
                    }
                    out_cell
                }
            };
            let bytes = vm.read_span(info.handle, from, count)?;
            let dest = vm.buf_of(produced)?;
            vm.write_span(dest.handle, 0, &bytes)?;
            Ok(Val::from_cell(produced))
        })
    }

    /// Spec: ECMA-262 §25.2.5.4 — growing extends the backing store in place
    /// up to the construction-time maximum; shared memory never moves.
    fn sab_grow(&mut self, this: Val<'gc>, new_len: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.shared_cell(this)?;
        let (growable, max_n) = {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            (object.strict(), object.number())
        };
        if !growable {
            return Err(self.type_error("SharedArrayBuffer is not growable"));
        }
        let len = self.to_index(new_len)?;
        let info = self.buf_of(cell)?;
        if len as f64 > max_n {
            return Err(self.range_error("SharedArrayBuffer grow exceeds maxByteLength"));
        }
        if len < info.len {
            return Err(self.range_error("SharedArrayBuffer grow shrinks the buffer"));
        }
        self.resize_store(info.handle, len)?;
        self.scope
            .mutate_cell(cell, |c, _| c.set_length(len as f64))
            .map_err(fail_gc)?;
        Ok(Val::undef())
    }

    /// Spec: ECMA-262 §25.4.10 — a no-op hint in a single-threaded host.
    fn atomics_pause(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        Ok(Val::undef())
    }

    /// Spec: ECMA-262 §25.4.4.2/§25.4.4.3 — the receiver must be an integer
    /// typed array and the index a valid element position.
    fn atomic_view(
        &mut self,
        typed_array: Val<'gc>,
        index: Val<'gc>,
    ) -> Result<(View<'gc>, u64), Fail<'gc>> {
        self.atomic_view_waitable(typed_array, index, false, false)
    }
    /// Write-mode validation — immutable backing rejects the operation
    /// inside ValidateTypedArray, before index conversion runs user code
    /// (immutable-arraybuffer proposal, ValidateIntegerTypedArray step 3).
    fn atomic_view_write(
        &mut self,
        typed_array: Val<'gc>,
        index: Val<'gc>,
    ) -> Result<(View<'gc>, u64), Fail<'gc>> {
        let Some(cell) = self.kind_cell(typed_array, KIND_TYPED_ARRAY)? else {
            return Err(self.type_error("Atomics operations expect a typed array"));
        };
        let view = self.typed_view(cell)?;
        if self.scope.get(view.buffer).map_err(fail_gc)?.immutable() {
            return Err(self.type_error("Atomics cannot write an immutable ArrayBuffer"));
        }
        self.atomic_view_waitable(typed_array, index, false, false)
    }

    /// Spec: ECMA-262 §25.4.3.1/§25.4.3.2 — element-kind validation precedes
    /// index conversion, and `wait`/`waitAsync` further restrict the kinds to
    /// the waitable pair before any user code can run.
    ///
    /// `require_shared` distinguishes `ValidateSharedIntegerTypedArray`
    /// (`wait`/`waitAsync`, which reject a non-shared buffer before index
    /// coercion) from `ValidateIntegerTypedArray` (`notify`, which accepts a
    /// non-shared buffer and reports zero waiters).
    fn atomic_view_waitable(
        &mut self,
        typed_array: Val<'gc>,
        index: Val<'gc>,
        waitable: bool,
        require_shared: bool,
    ) -> Result<(View<'gc>, u64), Fail<'gc>> {
        let Some(cell) = self.kind_cell(typed_array, KIND_TYPED_ARRAY)? else {
            return Err(self.type_error("Atomics operations expect a typed array"));
        };
        let kind = self.cell_u32(cell)?;
        if matches!(
            kind,
            crate::buffer::EL_FLOAT16 | EL_FLOAT32 | EL_FLOAT64 | EL_UINT8_CLAMPED
        ) {
            return Err(self.type_error("Atomics operations require an integer typed array"));
        }
        if waitable && !matches!(kind, EL_INT32 | EL_BIGINT64) {
            return Err(self.type_error("Atomics.wait requires an Int32Array or BigInt64Array"));
        }
        let view = self.typed_view(cell)?;
        self.require_attached(view.buffer)?;
        if require_shared
            && self.cell_kind(Val::from_cell(view.buffer))? != Some(KIND_SHARED_ARRAY_BUFFER)
        {
            // ValidateSharedIntegerTypedArray rejects a non-shared buffer
            // before index or value coercion (the poisoned-value tests).
            return Err(self.type_error("Atomics.wait requires a shared buffer"));
        }
        // Spec: ECMA-262 §25.4.3.1 — the length snapshot precedes index
        // coercion, so a grow inside valueOf cannot rescue the access.
        let len = self.exposed_count(&view)?;
        let position = self.to_index(index)?;
        if position >= len {
            return Err(self.range_error("Atomics index is out of bounds"));
        }
        Ok((view, position))
    }

    fn atomic_bits_read(&mut self, view: &View<'gc>, index: u64) -> Result<u64, Fail<'gc>> {
        let info = self.buf_of(view.buffer)?;
        let width = element_size(view.kind);
        let at = view.offset + index * width as u64;
        let bytes = self.read_span(info.handle, at, width as u64)?;
        Ok(buffer::unpack_uint(&bytes, true))
    }

    fn atomic_bits_write(
        &mut self,
        view: &View<'gc>,
        index: u64,
        bits: u64,
    ) -> Result<(), Fail<'gc>> {
        // Read-modify-write and store operations are writes first — an
        // immutable backing rejects them before any bits land
        // (immutable-arraybuffer proposal, ValidateAtomicAccess write path).
        if self.scope.get(view.buffer).map_err(fail_gc)?.immutable() {
            return Err(self.type_error("Atomics cannot write an immutable ArrayBuffer"));
        }
        let info = self.buf_of(view.buffer)?;
        let width = element_size(view.kind);
        let at = view.offset + index * width as u64;
        let packed = buffer::pack_uint(width, bits, true);
        self.write_span(info.handle, at, &packed[..width])
    }

    /// Convert an operand to element-width bits, honoring the content type.
    fn atomic_operand_bits(
        &mut self,
        kind: u32,
        value: Val<'gc>,
    ) -> Result<(u64, Val<'gc>), Fail<'gc>> {
        if element_is_bigint(kind) {
            let bigint = self.to_bigint(value)?;
            let bits = bigint_u64_bits(&bigint);
            let shown = self.new_bigint(bigint);
            Ok((bits, shown))
        } else {
            // ToIntegerOrInfinity: the returned value is the converted
            // integer, so store(3.14) answers 3 and store(-0) answers +0.
            let number = self.to_integer(value)?;
            let number = if number == 0.0 { 0.0 } else { number };
            Ok((buffer::bits_from_number(kind, number), Val::number(number)))
        }
    }

    fn atomic_bits_value(&mut self, kind: u32, bits: u64) -> Result<Val<'gc>, Fail<'gc>> {
        if element_is_bigint(kind) {
            let bigint = if kind == EL_BIGINT64 {
                BigInt::from_i64(bits as i64)
            } else {
                BigInt::from_u64(bits)
            };
            Ok(self.new_bigint(bigint))
        } else {
            Ok(Val::number(buffer::number_from_bits(kind, bits)))
        }
    }

    /// Spec: ECMA-262 §25.4.5.
    fn atomics_load(
        &mut self,
        typed_array: Val<'gc>,
        index: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (view, position) = self.atomic_view(typed_array, index)?;
        let bits = self.atomic_bits_read(&view, position)?;
        self.atomic_bits_value(view.kind, bits)
    }

    /// Spec: ECMA-262 §25.4.9 — the result is the converted input, not the
    /// width-truncated element value.
    fn atomics_store(
        &mut self,
        typed_array: Val<'gc>,
        index: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (view, position) = self.atomic_view_write(typed_array, index)?;
        let (bits, shown) = self.atomic_operand_bits(view.kind, value)?;
        self.atomic_bits_write(&view, position, bits)?;
        Ok(shown)
    }

    /// Spec: ECMA-262 §25.4.3/§25.4.6 — read-modify-write answers the prior
    /// element value; arithmetic wraps at the element width because only the
    /// low bytes are ever written back.
    fn atomics_rmw(
        &mut self,
        typed_array: Val<'gc>,
        index: Val<'gc>,
        value: Val<'gc>,
        op: AtomicOp,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (view, position) = self.atomic_view_write(typed_array, index)?;
        let (operand, _) = self.atomic_operand_bits(view.kind, value)?;
        let prior = self.atomic_bits_read(&view, position)?;
        let next = match op {
            AtomicOp::Add => prior.wrapping_add(operand),
            AtomicOp::Sub => prior.wrapping_sub(operand),
            AtomicOp::And => prior & operand,
            AtomicOp::Or => prior | operand,
            AtomicOp::Xor => prior ^ operand,
            AtomicOp::Exchange => operand,
        };
        self.atomic_bits_write(&view, position, next)?;
        self.atomic_bits_value(view.kind, prior)
    }

    /// Spec: ECMA-262 §25.4.7 — replacement happens only on bitwise equality
    /// of the width-truncated operands.
    fn atomics_compare_exchange(
        &mut self,
        typed_array: Val<'gc>,
        index: Val<'gc>,
        expected: Val<'gc>,
        replacement: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (view, position) = self.atomic_view_write(typed_array, index)?;
        let width = element_size(view.kind);
        let mask = mask_for_width(width);
        let (expect_bits, _) = self.atomic_operand_bits(view.kind, expected)?;
        let (replace_bits, _) = self.atomic_operand_bits(view.kind, replacement)?;
        let prior = self.atomic_bits_read(&view, position)?;
        if prior & mask == expect_bits & mask {
            self.atomic_bits_write(&view, position, replace_bits)?;
        }
        self.atomic_bits_value(view.kind, prior)
    }

    /// Spec: ECMA-262 §25.4.4 — single-threaded execution is lock-free at
    /// every supported integer width.
    fn atomics_is_lock_free(&mut self, size: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let number = self.to_integer(size)?;
        Ok(Val::bool(matches!(number, 1.0 | 2.0 | 4.0 | 8.0)))
    }

    /// Spec: ECMA-262 §25.4.11 — a single-threaded agent can never be woken.
    /// Argument coercion follows spec order: view, index, value, then timeout.
    /// A mismatched value and a zero timeout return without suspending, so the
    /// host can still probe shareability and observe `not-equal`; any longer,
    /// matching wait is rejected because this agent may not block.
    fn atomics_wait(
        &mut self,
        typed_array: Val<'gc>,
        index: Val<'gc>,
        value: Val<'gc>,
        timeout: Val<'gc>,
        has_timeout: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        // `ToNumber(timeout)` runs page script after the view was validated, so
        // the viewed buffer is a native root and the bit read rebuilds the
        // view from it (SPEC.md §9).
        self.with_native_roots(|vm| {
            let (view, position) = vm.atomic_view_waitable(typed_array, index, true, true)?;
            let (expect_bits, _) = vm.atomic_operand_bits(view.kind, value)?;
            let width = element_size(view.kind);
            let mask = mask_for_width(width);
            let buffer = vm.root_cell(view.buffer);
            let ms = if has_timeout {
                vm.to_number(timeout)?
            } else {
                f64::INFINITY
            };
            // §25.4.11 step 5: NaN becomes +∞; otherwise the timeout clamps at +0.
            let t = if ms.is_nan() {
                f64::INFINITY
            } else {
                ms.max(0.0)
            };
            let view = View {
                buffer: buffer.get(vm),
                kind: view.kind,
                offset: view.offset,
                stored: view.stored,
            };
            // A mismatched value returns before any suspension decision; the
            // harness relies on this to probe shareability without blocking.
            let prior = vm.atomic_bits_read(&view, position)?;
            if prior & mask != expect_bits & mask {
                return vm.new_string("not-equal");
            }
            if t == 0.0 {
                // §25.4.11 step 14: a zero timeout still compares the value first.
                return vm.new_string("timed-out");
            }
            // §25.4.11 step 7: this shell is not an agent that may block.
            Err(vm.type_error("Atomics.wait cannot block on the main agent"))
        })
    }

    /// Spec: ECMA-262 §25.4.12 `Atomics.waitAsync`: argument validation mirrors
    /// `wait`, but a matching wait is legal without suspension. The host layer
    /// replaces the pending promise with a waiter that a matching `notify` (or a
    /// deterministic host timeout) resolves; this fallback resolves it as timed
    /// out so the result shape is always a real promise.
    fn atomics_wait_async(
        &mut self,
        typed_array: Val<'gc>,
        index: Val<'gc>,
        value: Val<'gc>,
        timeout: Val<'gc>,
        has_timeout: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let (view, position) = vm.atomic_view_waitable(typed_array, index, true, true)?;
            let (expect_bits, _) = vm.atomic_operand_bits(view.kind, value)?;
            let width = element_size(view.kind);
            let mask = mask_for_width(width);
            let buffer = vm.root_cell(view.buffer);
            let ms = if has_timeout {
                vm.to_number(timeout)?
            } else {
                f64::INFINITY
            };
            let t = if ms.is_nan() {
                f64::INFINITY
            } else {
                ms.max(0.0)
            };
            let view = View {
                buffer: buffer.get(vm),
                kind: view.kind,
                offset: view.offset,
                stored: view.stored,
            };
            let prior = vm.atomic_bits_read(&view, position)?;
            let result = vm.new_object()?;
            let same = prior & mask == expect_bits & mask;
            let immediate = if !same {
                Some("not-equal")
            } else if t == 0.0 {
                Some("timed-out")
            } else {
                None
            };
            if let Some(word) = immediate {
                vm.create_data_str(result, "async", Val::bool(false))?;
                let text = vm.new_string(word)?;
                vm.create_data_str(result, "value", text)?;
                return Ok(result);
            }
            let intrinsic = Val::from_cell(vm.promise_ctor);
            // The host replaces this placeholder promise; resolving it keeps the
            // observable shape valid for embedders without an agent host.
            let word = vm.new_string("timed-out")?;
            let promise = vm.promise_resolve_op(intrinsic, word)?;
            vm.create_data_str(result, "async", Val::bool(true))?;
            vm.create_data_str(result, "value", promise)?;
            Ok(result)
        })
    }

    /// Spec: ECMA-262 §25.4.14 — `notify` validates the integer typed array,
    /// the index (length snapshot first), then `count`, and only afterwards
    /// observes that a non-shared buffer has no waiter list and reports zero.
    /// A shared buffer has no native waiters in this single-threaded shell, so
    /// the native count is also zero; the Test262 host layer adds its own
    /// registered waiters.
    fn atomics_notify(
        &mut self,
        typed_array: Val<'gc>,
        index: Val<'gc>,
        count: Val<'gc>,
        has_count: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (_view, _position) = self.atomic_view_waitable(typed_array, index, true, false)?;
        if has_count && !self.is_undefined(count) {
            // §25.4.14 step 4: the count conversion can run user code and throw.
            let _ = self.to_integer(count)?;
        }
        // §25.4.14 step 7: non-shared memory has no blockers to wake.
        Ok(Val::number(0.0))
    }

    fn read_span(
        &mut self,
        handle: ExternalHandle,
        at: u64,
        len: u64,
    ) -> Result<Vec<u8>, Fail<'gc>> {
        let start = usize::try_from(at).unwrap_or(usize::MAX);
        let len = usize::try_from(len).unwrap_or(0);
        let copied = {
            let store = self
                .scope
                .external::<crate::buffer::DataBlock>(handle, ExternalTypeTag::BACKING_STORE)
                .map_err(fail_gc)?;
            store.with_bytes(|bytes| {
                let end = start.saturating_add(len);
                if start > bytes.len() || end > bytes.len() {
                    None
                } else {
                    Some(bytes[start..end].to_vec())
                }
            })
        };
        copied.ok_or_else(|| self.range_error("ArrayBuffer access is out of range"))
    }

    fn write_span(
        &mut self,
        handle: ExternalHandle,
        at: u64,
        bytes: &[u8],
    ) -> Result<(), Fail<'gc>> {
        let start = usize::try_from(at).unwrap_or(usize::MAX);
        let wrote = {
            let store = self
                .scope
                .external_mut::<crate::buffer::DataBlock>(handle, ExternalTypeTag::BACKING_STORE)
                .map_err(fail_gc)?;
            store.with_bytes_mut(|slice| {
                let end = start.saturating_add(bytes.len());
                if start > slice.len() || end > slice.len() {
                    false
                } else {
                    slice[start..end].copy_from_slice(bytes);
                    true
                }
            })
        };
        if wrote {
            Ok(())
        } else {
            Err(self.range_error("ArrayBuffer access is out of range"))
        }
    }

    /// The maximum of a resizable buffer is a growth promise the backing
    /// must fulfill, so it faces the same allocation ceiling as an up-front
    /// length — absurd reservations reject at construction rather than the
    /// first resize (ECMA-262 §25.1.1.1 step 6, CreateByteDataBlock).
    fn validate_reservation(&mut self, limit: u64) -> Result<(), Fail<'gc>> {
        let size =
            usize::try_from(limit).map_err(|_| self.range_error("Invalid array buffer length"))?;
        let mut probe: Vec<u8> = Vec::new();
        if probe.try_reserve_exact(size).is_err() {
            return Err(self.range_error("Array buffer allocation failed"));
        }
        Ok(())
    }

    fn resize_store(&mut self, handle: ExternalHandle, new_len: u64) -> Result<(), Fail<'gc>> {
        let new_len = usize::try_from(new_len)
            .map_err(|_| self.range_error("Invalid array buffer length"))?;
        let ok = self
            .scope
            .external_mut::<crate::buffer::DataBlock>(handle, ExternalTypeTag::BACKING_STORE)
            .map_err(fail_gc)?
            .try_resize(new_len);
        if !ok {
            return Err(self.range_error("Array buffer allocation failed"));
        }
        self.scope
            .update_external_bytes(handle, ExternalTypeTag::BACKING_STORE, new_len)
            .map_err(fail_gc)
    }

    /// Moves a backing store out of the heap and charges its bytes to the
    /// collector, so that dead buffers create the pressure that frees them.
    pub(crate) fn insert_data_block(
        &mut self,
        block: crate::buffer::DataBlock,
    ) -> Result<ExternalHandle, Fail<'gc>> {
        let len = block.len();
        self.scope
            .insert_external_sized(ExternalTypeTag::BACKING_STORE, block, len)
            .map_err(fail_gc)
    }

    fn element_offset(&mut self, offset: Val<'gc>) -> Result<u64, Fail<'gc>> {
        if self.is_undefined(offset) {
            return Ok(0);
        }
        let value = self.to_integer(offset)?;
        if !value.is_finite() || value < 0.0 {
            return Err(self.range_error("Offset is out of bounds"));
        }
        // Negative zero survives ToIntegerOrInfinity but is a valid offset
        // here — canonicalize it ahead of the index conversion, which
        // rejects -0 for the canonical-string lookup path's sake.
        finite_index(value + 0.0).ok_or_else(|| self.range_error("Offset is out of bounds"))
    }

    fn element_range(
        &mut self,
        len: u64,
        start: Val<'gc>,
        end: Val<'gc>,
        has_end: bool,
    ) -> Result<(u64, u64), Fail<'gc>> {
        // Both bounds are the native call's argument copies and the `start`
        // conversion runs page script, so the unconverted `end` is a native
        // root across it (SPEC.md §9).
        self.with_native_roots(|vm| {
            let end = vm.root_native(end);
            let from = clamp_byte(len, vm.to_integer(start)?);
            // An explicit undefined end defaults exactly like an omitted one —
            // only a present non-undefined value converts
            // (ECMA-262 §23.2.3.27 step 9).
            let to = if has_end && !vm.is_undefined(end.get(vm)) {
                clamp_byte(len, vm.to_integer(end.get(vm))?)
            } else {
                len
            };
            Ok((from, to.max(from)))
        })
    }

    fn fit(&mut self, start: u64, count: u64, len: u64) -> Result<(), Fail<'gc>> {
        if start.checked_add(count).is_none_or(|end| end > len) {
            Err(self.range_error("Offset is out of bounds"))
        } else {
            Ok(())
        }
    }

    fn callee_kind(&mut self, callee: Val<'gc>) -> Result<u32, Fail<'gc>> {
        let Some(cell) = callee.cell else {
            return Err(self.type_error("bad typed array constructor"));
        };
        self.cell_u32(cell)
    }

    fn cell_u32(&self, cell: Gc<'gc, JsCell>) -> Result<u32, Fail<'gc>> {
        Ok(self.scope.get(cell).map_err(fail_gc)?.primitive_id())
    }

    fn cell_kind(&self, value: Val<'gc>) -> Result<Option<u8>, Fail<'gc>> {
        let Some(cell) = value.cell else {
            return Ok(None);
        };
        if !self.is_object(value)? {
            return Ok(None);
        }
        Ok(Some(self.kind(cell)?))
    }

    fn kind_cell(&self, value: Val<'gc>, kind: u8) -> Result<Option<Gc<'gc, JsCell>>, Fail<'gc>> {
        let Some(cell) = value.cell else {
            return Ok(None);
        };
        if !self.is_object(value)? || self.kind(cell)? != kind {
            return Ok(None);
        }
        Ok(Some(cell))
    }

    fn element_count(&mut self, cell: Gc<'gc, JsCell>) -> Result<u64, Fail<'gc>> {
        let view = self.typed_view(cell)?;
        self.require_attached(view.buffer)?;
        if self.view_oob(&view)? {
            return Err(self.type_error("TypedArray is out of bounds"));
        }
        self.exposed_count(&view)
    }

    fn require_callback(&mut self, callback: Val<'gc>, what: &str) -> Result<(), Fail<'gc>> {
        if self.is_callable(callback)? {
            Ok(())
        } else {
            Err(self.type_error(&format!("{what} is not a function")))
        }
    }

    fn intrinsic_ctor(&mut self, kind: u32) -> Result<Val<'gc>, Fail<'gc>> {
        let ctor = self.get_str(Val::from_cell(self.global), element_name(kind))?;
        if self.is_constructor(ctor)? {
            Ok(ctor)
        } else {
            Err(self.type_error("TypedArray constructor is not a constructor"))
        }
    }

    fn sort_compare(
        &mut self,
        comparefn: Val<'gc>,
        has_compare: bool,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        if !has_compare || self.is_undefined(comparefn) {
            Ok(None)
        } else {
            self.require_callback(comparefn, "TypedArray sort compare")?;
            Ok(Some(comparefn))
        }
    }

    fn sorted_copy(
        &mut self,
        cell: Gc<'gc, JsCell>,
        compare: NativeRoot<'gc>,
    ) -> Result<Vec<Val<'gc>>, Fail<'gc>> {
        let len = self.element_count(cell)?;
        let mut items = Vec::new();
        for index in 0..len {
            items.push(self.typed_array_get(cell, index as f64)?);
        }
        // Element values are immediates; only the comparator is a handled
        // value, and each comparison rereads it through the pin because the
        // previous comparison may have collected (SPEC.md §9).
        if !self.is_undefined(compare.get(self)) {
            sort_values(&mut items, &mut |left, right| {
                self.order_by_compare(left, right, compare.get(self))
            })?;
        } else {
            let bigint = element_is_bigint(self.cell_u32(cell)?);
            sort_values(&mut items, &mut |left, right| {
                Ok(self.order_default(left, right, bigint))
            })?;
        }
        Ok(items)
    }

    fn write_indexed(
        &mut self,
        cell: Gc<'gc, JsCell>,
        items: &[Val<'gc>],
    ) -> Result<(), Fail<'gc>> {
        // The sort comparison runs user code that can detach or shrink the
        // backing — the write-back drops elements silently exactly like the
        // integer-indexed setter would rather than rejecting the whole sort
        // (ECMA-262 §23.2.3.26 step 14, IntegerIndexedElementSet semantics).
        for (index, value) in items.iter().copied().enumerate() {
            let view = self.typed_view(cell)?;
            if self.is_detached(view.buffer)? || index as u64 >= self.exposed_count(&view)? {
                continue;
            }
            self.typed_array_set(cell, index as f64, value)?;
        }
        Ok(())
    }

    /// Spec: ECMA-262 §7.3.23 (`SpeciesConstructor`) for the buffer
    /// prototypes, where the intrinsic default has no reusable object handle:
    /// `Ok(None)` means the species resolved to `%ArrayBuffer%` /
    /// `%SharedArrayBuffer%` and the caller allocates the copy directly.
    fn buffer_species_constructor(
        &mut self,
        exemplar: Val<'gc>,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        let ctor = self.get_str(exemplar, "constructor")?;
        if self.is_undefined(ctor) {
            return Ok(None);
        }
        if !self.is_object(ctor)? {
            return Err(self.type_error("constructor is not an object"));
        }
        let species = self.get(ctor, PKey::Sym(crate::native::SYM_SPECIES), ctor)?;
        if self.is_nullish(species) {
            return Ok(None);
        }
        if !self.is_constructor(species)? {
            return Err(self.type_error("species is not a constructor"));
        }
        Ok(Some(species))
    }

    /// Spec: ECMA-262 §23.2.4.3 (`TypedArraySpeciesCreate`).
    fn species_create(
        &mut self,
        exemplar: Val<'gc>,
        kind: u32,
        args: Vec<Val<'gc>>,
        access: Access,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        // Spec: ECMA-262 §23.2.4.3 (`TypedArraySpeciesCreate`). The constructor
        // property is read first; when it is an object its `@@species` value
        // overrides, with nullish species falling back to the type intrinsic.
        // Both reads run page script, so the exemplar and the constructor
        // arguments are published as roots before the first getter and reread
        // afterwards (SPEC.md §9).
        self.with_native_roots(|vm| {
            let exemplar = vm.root_native(exemplar);
            let args: Vec<NativeRoot<'gc>> = args
                .into_iter()
                .map(|value| vm.root_native(value))
                .collect();
            let found = vm.get_str(exemplar.get(vm), "constructor")?;
            let ctor = if vm.is_undefined(found) {
                vm.intrinsic_ctor(kind)?
            } else {
                if !vm.is_object(found)? {
                    return Err(vm.type_error("TypedArray constructor is not an object"));
                }
                let sp = vm.get(found, PKey::Sym(crate::native::SYM_SPECIES), found)?;
                if vm.is_undefined(sp) || vm.is_null(sp) {
                    vm.intrinsic_ctor(kind)?
                } else {
                    sp
                }
            };
            let args: Vec<Val<'gc>> = args.iter().map(|arg| arg.get(vm)).collect();
            vm.typed_array_create(ctor, args, Some(kind), access)
        })
    }

    /// Spec: ECMA-262 §23.2.4.2. The built-in constructor for `kind` is used,
    /// so the result is always freshly allocated and therefore mutable; the
    /// `~read~` mode documents that the caller never writes into an immutable
    /// buffer by design.
    fn same_type_create(&mut self, kind: u32, len: u64) -> Result<Val<'gc>, Fail<'gc>> {
        let ctor = self.intrinsic_ctor(kind)?;
        let len_value = self.exact_len(len)?;
        self.typed_array_create(ctor, vec![Val::number(len_value)], Some(kind), Access::Read)
    }

    /// Spec: ECMA-262 §23.2.4.1 (`TypedArrayCreateFromConstructor`).
    fn typed_array_create(
        &mut self,
        ctor: Val<'gc>,
        args: Vec<Val<'gc>>,
        exemplar_kind: Option<u32>,
        access: Access,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !self.is_constructor(ctor)? {
            return Err(self.type_error("TypedArray constructor is not a constructor"));
        }
        // The constructor is page script: it can collect while its arguments
        // are still live, so both are rooted before the call (SPEC.md §9).
        let (requested, created) = self.with_native_roots(|vm| {
            let ctor = vm.root_native(ctor);
            let args: Vec<NativeRoot<'gc>> = args
                .into_iter()
                .map(|value| vm.root_native(value))
                .collect();
            let requested = if args.len() == 1 {
                vm.as_number(args[0].get(vm))
            } else {
                None
            };
            let resolved: Vec<Val<'gc>> = args.iter().map(|arg| arg.get(vm)).collect();
            let created = vm.construct(ctor.get(vm), resolved)?;
            Ok((requested, created))
        })?;
        let Some(cell) = self.kind_cell(created, KIND_TYPED_ARRAY)? else {
            return Err(self.type_error("TypedArray constructor returned a non-typed array"));
        };
        // ValidateTypedArray's access gate precedes the length checks: a
        // `~write~` caller rejects a custom constructor that returned a view
        // over an immutable buffer before any element is touched
        // (immutable-arraybuffer revision of §23.2.4.1 step 3).
        if access == Access::Write && self.typed_array_immutable(cell)? {
            return Err(self.type_error("TypedArray backing is immutable"));
        }
        let len = self.element_count(cell)?;
        if let Some(requested) = requested {
            let need = finite_index(requested).unwrap_or(u64::MAX);
            if len < need {
                return Err(self.type_error("TypedArray length is shorter than requested"));
            }
        }
        if let Some(kind) = exemplar_kind
            && element_is_bigint(self.cell_u32(cell)?) != element_is_bigint(kind)
        {
            return Err(self.type_error("TypedArray content type does not match"));
        }
        Ok(created)
    }

    /// `TypedArrayCreateFromConstructor(C, « 𝔽(len) », ~write~)`: the caller is
    /// about to store elements, so a result backed by an immutable buffer is
    /// rejected before the first write (immutable-arraybuffer revision).
    fn create_for_write(&mut self, ctor: Val<'gc>, len: u64) -> Result<Val<'gc>, Fail<'gc>> {
        let len_value = self.exact_len(len)?;
        self.typed_array_create(ctor, vec![Val::number(len_value)], None, Access::Write)
    }

    /// The element loop shared by `%TypedArray%.of` and the iterable path of
    /// `%TypedArray%.from`, whose destination already exists. The mapper runs
    /// page script, so the destination, the mapper and the element list are
    /// pins the loop rereads after every call (SPEC.md §9).
    fn write_created(
        &mut self,
        dest: NativeCell,
        values: &[NativeRoot<'gc>],
        mapper: Option<NativeRoot<'gc>>,
        this_arg: NativeRoot<'gc>,
    ) -> Result<(), Fail<'gc>> {
        for (index, value) in values.iter().enumerate() {
            let Ok(index) = u64::try_from(index) else {
                break;
            };
            let mapped = match mapper {
                Some(mapper) => self.call_value(
                    mapper.get(self),
                    this_arg.get(self),
                    &[value.get(self), Val::number(index as f64)],
                    CallMode::Call,
                )?,
                None => value.get(self),
            };
            self.typed_array_set(dest.get(self), index as f64, mapped)?;
        }
        Ok(())
    }

    /// Spec: ECMA-262 §23.2.4.8. `NaN` from the comparator is `+0`.
    fn order_by_compare(
        &mut self,
        left: Val<'gc>,
        right: Val<'gc>,
        comparefn: Val<'gc>,
    ) -> Result<Ordering, Fail<'gc>> {
        let value = self.call_value(comparefn, Val::undef(), &[left, right], CallMode::Call)?;
        let number = self.to_number(value)?;
        if number.is_nan() {
            return Ok(Ordering::Equal);
        }
        Ok(match number.partial_cmp(&0.0) {
            Some(order) => order,
            None => Ordering::Equal,
        })
    }

    /// Spec: ECMA-262 §23.2.4.8. `-0` is less than `+0`, and `NaN` sorts last.
    fn order_default(&self, left: Val<'gc>, right: Val<'gc>, bigint: bool) -> Ordering {
        if bigint {
            return match (self.as_bigint(left), self.as_bigint(right)) {
                (Some(left), Some(right)) => left.cmp(&right),
                _ => Ordering::Equal,
            };
        }
        order_number(
            self.as_number(left).unwrap_or(f64::NAN),
            self.as_number(right).unwrap_or(f64::NAN),
        )
    }

    fn exact_len(&mut self, len: u64) -> Result<f64, Fail<'gc>> {
        let value = len as f64;
        if value > MAX_INDEX || value as u64 != len {
            Err(self.range_error("Invalid typed array length"))
        } else {
            Ok(value)
        }
    }

    fn list_len(&mut self, value: f64) -> Result<u64, Fail<'gc>> {
        if !value.is_finite() || value <= 0.0 {
            return Ok(0);
        }
        finite_index(value).ok_or_else(|| self.range_error("Invalid array-like length"))
    }

    fn value_at(&mut self, obj: Val<'gc>, index: u64) -> Result<Val<'gc>, Fail<'gc>> {
        if let Ok(index) = u32::try_from(index) {
            self.get_index(obj, index)
        } else {
            self.get(obj, PKey::Str(index.to_string().into()), obj)
        }
    }
}

impl Buf<'_> {}

/// Spec: ECMA-262 §23.1.3.30.1. The first abrupt comparison stops the sort.
fn sort_values<'gc>(
    items: &mut [Val<'gc>],
    compare: &mut dyn FnMut(Val<'gc>, Val<'gc>) -> Result<Ordering, Fail<'gc>>,
) -> Result<(), Fail<'gc>> {
    if items.len() < 2 {
        return Ok(());
    }
    let mid = items.len() / 2;
    sort_values(&mut items[..mid], compare)?;
    sort_values(&mut items[mid..], compare)?;
    let left = items[..mid].to_vec();
    let right = items[mid..].to_vec();
    let mut merged = Vec::new();
    let mut left_at = 0;
    let mut right_at = 0;
    while left_at < left.len() && right_at < right.len() {
        if compare(left[left_at], right[right_at])? == Ordering::Greater {
            merged.push(right[right_at]);
            right_at += 1;
        } else {
            merged.push(left[left_at]);
            left_at += 1;
        }
    }
    merged.extend_from_slice(&left[left_at..]);
    merged.extend_from_slice(&right[right_at..]);
    items.copy_from_slice(&merged);
    Ok(())
}

/// Spec: ECMA-262 §23.2.4.8.
fn order_number(left: f64, right: f64) -> Ordering {
    if left.is_nan() {
        return if right.is_nan() {
            Ordering::Equal
        } else {
            Ordering::Greater
        };
    }
    if right.is_nan() {
        return Ordering::Less;
    }
    if left == 0.0 && right == 0.0 {
        return match (left.is_sign_negative(), right.is_sign_negative()) {
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            _ => Ordering::Equal,
        };
    }
    match left.partial_cmp(&right) {
        Some(order) => order,
        None => Ordering::Equal,
    }
}

fn finite_index(value: f64) -> Option<u64> {
    if !value.is_finite() || value < 0.0 || value.fract() != 0.0 || value > MAX_INDEX {
        return None;
    }
    if value == 0.0 && value.is_sign_negative() {
        return None;
    }
    Some(value as u64)
}
fn clamp_byte(len: u64, value: f64) -> u64 {
    let len_f = len as f64;
    let value = if value.is_nan() {
        0.0
    } else if value == f64::INFINITY {
        len_f
    } else if value == f64::NEG_INFINITY {
        0.0
    } else {
        value
    };
    let value = if value < 0.0 {
        (len_f + value).max(0.0)
    } else {
        value
    };
    if value <= 0.0 {
        0
    } else if value >= len_f {
        len
    } else {
        value as u64
    }
}

fn exposed_elements(view: &View<'_>, buf_len: u64) -> u64 {
    if view_is_oob(view, buf_len) {
        return 0;
    }
    if is_auto_length(view.stored) {
        let size = element_size(view.kind) as u64;
        if size == 0 || buf_len < view.offset {
            return 0;
        }
        (buf_len - view.offset) / size
    } else {
        finite_index(view.stored).unwrap_or(0)
    }
}

fn view_is_oob(view: &View<'_>, buf_len: u64) -> bool {
    let size = element_size(view.kind) as u64;
    if size == 0 || view.offset > buf_len {
        return true;
    }
    // Length-tracking views survive partial tails — the trailing bytes that
    // cannot form an element simply expose nothing, and only an offset past
    // the end invalidates the view (resizable-arraybuffer proposal,
    // IsTypedArrayOutOfBounds).
    if is_auto_length(view.stored) {
        return false;
    }
    let Some(len) = finite_index(view.stored) else {
        return true;
    };
    view.offset
        .checked_add(len.saturating_mul(size))
        .is_none_or(|end| end > buf_len)
}

fn exposed_bytes(offset: u64, stored: f64, buf_len: u64) -> u64 {
    if is_auto_length(stored) {
        buf_len.saturating_sub(offset)
    } else {
        let Some(len) = finite_index(stored) else {
            return 0;
        };
        if offset.checked_add(len).is_none_or(|end| end > buf_len) {
            0
        } else {
            len
        }
    }
}

fn pack_raw(kind: u32, raw: &Raw, little_endian: bool) -> [u8; 8] {
    let bits = match raw {
        Raw::Number(number) => buffer::bits_from_number(kind, *number),
        Raw::Big(bigint) => bigint
            .as_uint_n(64)
            .ok()
            .and_then(|value| value.to_u64())
            .unwrap_or(0),
    };
    buffer::pack_uint(element_size(kind), bits, little_endian)
}

fn unpack_raw<'gc>(
    kind: u32,
    bytes: &[u8],
    little_endian: bool,
    vm: &mut Interp<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let bits = buffer::unpack_uint(bytes, little_endian);
    if element_is_bigint(kind) {
        let bigint = if kind == EL_BIGINT64 {
            BigInt::from_i64(bits as i64)
        } else {
            BigInt::from_u64(bits)
        };
        Ok(vm.new_bigint(bigint))
    } else {
        Ok(Val::number(buffer::number_from_bits(kind, bits)))
    }
}
