use super::*;
use crate::cell::{DENSE_MAX_LEN, Element, ElementTable};
use crate::exec::{fail_gc, write_slot};

fn own_has_numeric_prop(object: &JsCell) -> bool {
    object.props().iter().any(|prop| {
        matches!(&prop.key, Key::Str(text) if text.as_bytes().first().is_some_and(u8::is_ascii_digit))
    })
}

/// Returns `Some((cell, len))` when `val` is an ordinary `Array` whose elements
/// are plain writable/enumerable/configurable dense slots and whose prototype
/// chain carries no indexed properties (ECMA-262 §23.1.3).
fn dense_plain_array<'gc>(
    vm: &mut Interp<'gc>,
    val: Val<'gc>,
    need_writable_len: bool,
) -> Result<Option<(Gc<'gc, JsCell>, u64)>, Fail<'gc>> {
    let Some(cell) = val.cell() else {
        return Ok(None);
    };
    let (is_eligible, len) = {
        let object = vm.scope.get(cell).map_err(fail_gc)?;
        if object.kind() != KIND_ARRAY
            || (need_writable_len && (!object.length_writable() || !object.extensible()))
        {
            return Ok(None);
        }
        let len_f = object.length();
        if !len_f.is_finite() || len_f < 0.0 || len_f > 4_294_967_294.0 || len_f.fract() != 0.0 {
            return Ok(None);
        }
        let len = len_f as u64;
        let Ok(len_usize) = usize::try_from(len) else {
            return Ok(None);
        };
        if own_has_numeric_prop(object) {
            return Ok(None);
        }
        let dense_ok = object
            .elements_map()
            .is_none_or(|elements| elements.is_dense_plain(len_usize));
        (dense_ok, len)
    };
    if !is_eligible || !vm.sparse_scan_eligible(val)? {
        return Ok(None);
    }
    Ok(Some((cell, len)))
}

fn read_dense_range<'gc>(
    vm: &Interp<'gc>,
    cell: Gc<'gc, JsCell>,
    start: usize,
    end: usize,
) -> Result<Vec<Option<Val<'gc>>>, Fail<'gc>> {
    let object = vm.scope.get(cell).map_err(fail_gc)?;
    let Some(elements) = object.elements_map() else {
        return Ok(Vec::new());
    };
    let hi = end.min(elements.dense_len());
    let lo = start.min(hi);
    let mut out = Vec::with_capacity(hi - lo);
    for idx in lo..hi {
        match elements.dense_get(idx) {
            Some(element) => out.push(Some(vm.read_slot(&element.slot)?)),
            None => out.push(None),
        }
    }
    Ok(out)
}

fn write_dense_slice<'gc>(
    vm: &mut Interp<'gc>,
    out_cell: Gc<'gc, JsCell>,
    dst_start: usize,
    values: &[Option<Val<'gc>>],
    final_len: u64,
) -> Result<(), Fail<'gc>> {
    vm.scope
        .mutate_cell(out_cell, |object, token| {
            let elements = object.elements_map_mut();
            let items = values.iter().map(|entry| {
                entry.map(|value| {
                    let mut element = Element::default();
                    write_slot(token, &mut element.slot, value);
                    element
                })
            });
            elements.splice_dense(dst_start, dst_start, items);
            object.set_length(final_len as f64);
        })
        .map_err(fail_gc)
}

fn is_fresh_plain_array<'gc>(
    vm: &mut Interp<'gc>,
    val: Val<'gc>,
    max_dense_len: usize,
    expected_len: u64,
) -> Result<Option<Gc<'gc, JsCell>>, Fail<'gc>> {
    let Some(cell) = val.cell() else {
        return Ok(None);
    };
    let ok = {
        let object = vm.scope.get(cell).map_err(fail_gc)?;
        object.kind() == KIND_ARRAY
            && object.extensible()
            && object.length_writable()
            && object.length() == expected_len as f64
            && !own_has_numeric_prop(object)
            && object
                .elements_map()
                .is_none_or(|elements| elements.is_dense_plain(max_dense_len))
    };
    if !ok || !vm.sparse_scan_eligible(val)? {
        return Ok(None);
    }
    Ok(Some(cell))
}

pub(super) fn array_ctor<'gc>(
    vm: &mut Interp<'gc>,
    args: &[Val<'gc>],
    construct: bool,
    new_target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if args.len() == 1 {
        if let Some(n) = vm.as_number(args[0]) {
            let len = value::to_uint32(n);
            if f64::from(len) != n || n < 0.0 {
                return Err(vm.range_error("Invalid array length"));
            }
            let array = vm.new_array()?;
            vm.set_length(array, f64::from(len))?;
            return if construct {
                apply_new_target(vm, array, new_target)
            } else {
                Ok(array)
            };
        }
    }
    vm.with_native_roots(|vm| {
        let new_array = vm.new_array()?;
        let array = vm.root_native(new_array);
        let new_target = vm.root_native(new_target);
        let args: Vec<_> = args.iter().map(|value| vm.root_native(*value)).collect();
        for (index, value) in args.iter().enumerate() {
            vm.safepoint_poll()?;
            let idx = u32::try_from(index).map_err(|_| host("array length overflow"))?;
            vm.create_data_index(array.get(vm), idx, value.get(vm))?;
        }
        if construct {
            apply_new_target(vm, array.get(vm), new_target.get(vm))
        } else {
            Ok(array.get(vm))
        }
    })
}

/// `Array.prototype.toLocaleString` (ECMA-262 §23.1.3.5): every index is
/// read — holes included — with nullish elements rendering empty and the
/// rest converting through their own observable `toLocaleString` method.
pub(super) fn array_to_locale_string<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    locales: Val<'gc>,
    options: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let locales = vm.root_native(locales);
        let options = vm.root_native(options);
        let len = array_len(vm, this.get(vm))?;
        let mut element_slot = vm.native_slot(Val::undef());
        let mut out = String::new();
        let mut index = 0u32;
        while index < len {
            vm.safepoint_poll()?;
            if index > 0 {
                out.push(',');
            }
            let element = vm.get_index(this.get(vm), index)?;
            element_slot.set(vm, element);
            if !vm.is_nullish(element_slot.get(vm)) {
                let func = vm.get_str(element_slot.get(vm), "toLocaleString")?;
                if !vm.is_callable(func)? {
                    return Err(vm.type_error("toLocaleString is not callable"));
                }
                let func = vm.root_native(func);
                // Spec: ECMA-402 §20.1.1 step 6.c.i — the element conversion
                // receives the caller's locales and options.
                let rendered = vm.call_value(
                    func.get(vm),
                    element_slot.get(vm),
                    &[locales.get(vm), options.get(vm)],
                    CallMode::Call,
                )?;
                out.push_str(&vm.to_string(rendered)?);
            }
            index += 1;
        }
        vm.new_string(&out)
    })
}

pub(super) fn array_push<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let arguments: Vec<NativeRoot<'gc>> = args
            .iter()
            .map(|argument| vm.root_native(*argument))
            .collect();
        let mut len = array_len64(vm, this.get(vm))?;
        // `Set` operations for each appended element precede the length update,
        // and the whole operation throws RangeError when the result would pass
        // 2^53-1 (ECMA-262 §23.1.3.23 steps 2 and 6).
        if len + arguments.len() as u64 > 9_007_199_254_740_991 {
            return Err(vm.type_error("push exceeds the maximum length 2^53 - 1"));
        }
        for value in arguments {
            vm.safepoint_poll()?;
            vm.set_index64(this.get(vm), len, value.get(vm))?;
            len += 1;
        }
        let n = len as f64;
        vm.set_length(this.get(vm), n)?;
        Ok(Val::number(n))
    })
}

pub(super) fn array_pop<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let len = array_len64(vm, this.get(vm))?;
        if len == 0 {
            vm.set_length(this.get(vm), 0.0)?;
            return Ok(Val::undef());
        }
        let index = len - 1;
        let value = vm.get_index64(this.get(vm), index)?;
        let value = vm.root_native(value);
        vm.delete_index64(this.get(vm), index)?;
        vm.set_length(this.get(vm), index as f64)?;
        Ok(value.get(vm))
    })
}

pub(super) fn array_shift<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        if let Some((cell, len)) = dense_plain_array(vm, this.get(vm), true)? {
            if len == 0 {
                return Ok(Val::undef());
            }
            let first = {
                let object = vm.scope.get(cell).map_err(fail_gc)?;
                match object.elements_map().and_then(|e| e.dense_get(0)) {
                    Some(element) => vm.read_slot(&element.slot)?,
                    None => Val::undef(),
                }
            };
            vm.scope
                .mutate_cell(cell, |object, _| {
                    if let Some(elements) = object.elements_map_mut_opt() {
                        let _ = elements.pop_front_dense();
                    }
                    object.set_length((len - 1) as f64);
                })
                .map_err(fail_gc)?;
            return Ok(first);
        }
        let len = array_len64(vm, this.get(vm))?;
        if len == 0 {
            vm.set_length(this.get(vm), 0.0)?;
            return Ok(Val::undef());
        }
        let first = vm.get_index64(this.get(vm), 0)?;
        let first = vm.root_native(first);
        move_array_tail(vm, this, 0..len - 1, 1, 0)?;
        vm.delete_index64(this.get(vm), len - 1)?;
        vm.set_length(this.get(vm), (len - 1) as f64)?;
        Ok(first.get(vm))
    })
}

pub(super) fn array_unshift<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let arguments: Vec<NativeRoot<'gc>> = args
            .iter()
            .map(|argument| vm.root_native(*argument))
            .collect();
        if !arguments.is_empty()
            && let Some((cell, len)) = dense_plain_array(vm, this.get(vm), true)?
            && len.saturating_add(arguments.len() as u64) <= DENSE_MAX_LEN as u64
        {
            let add = arguments.len() as u64;
            let values: Vec<Val<'gc>> = arguments.iter().map(|arg| arg.get(vm)).collect();
            let new_len = len + add;
            vm.scope
                .mutate_cell(cell, |object, token| {
                    let elements = object.elements_map_mut();
                    elements.push_front_dense_rev(values.iter().rev().map(|value| {
                        let mut element = Element::default();
                        write_slot(token, &mut element.slot, *value);
                        element
                    }));
                    object.set_length(new_len as f64);
                })
                .map_err(fail_gc)?;
            return Ok(Val::number(new_len as f64));
        }
        let len = array_len64(vm, this.get(vm))?;
        let add = arguments.len() as u64;
        // §23.1.3.36 step 4.a: the new length may not exceed 2^53-1.
        if len as f64 + add as f64 > 9_007_199_254_740_991.0 {
            return Err(vm.type_error("Invalid array length"));
        }
        if add != 0 {
            move_array_tail(vm, this, 0..len, 0, add)?;
        }
        for (offset, value) in arguments.iter().enumerate() {
            vm.set_index64(this.get(vm), offset as u64, value.get(vm))?;
        }
        let n = len as f64 + add as f64;
        vm.set_length(this.get(vm), n)?;
        Ok(Val::number(n))
    })
}

/// Spec: ECMA-262 §23.1.3, shift, unshift and splice. Walk toward
/// the vacated end so writes never clobber a source that is still needed.
fn move_array_tail<'gc>(
    vm: &mut Interp<'gc>,
    this: NativeRoot<'gc>,
    positions: std::ops::Range<u64>,
    source: u64,
    destination: u64,
) -> Result<(), Fail<'gc>> {
    let mut indices = vm.move_indices(this.get(vm), positions, source, destination)?;
    while let Some(index) = if destination > source {
        indices.next_back()
    } else {
        indices.next()
    } {
        vm.charge_step()?;
        vm.safepoint_poll()?;
        if vm.has_index64(this.get(vm), index + source)? {
            let value = vm.get_index64(this.get(vm), index + source)?;
            vm.set_index64(this.get(vm), index + destination, value)?;
        } else {
            vm.delete_index64(this.get(vm), index + destination)?;
        }
    }
    Ok(())
}

/// `Array.prototype.toString` (ECMA-262 §23.1.3.33): delegates to the
/// receiver's own-or-inherited `join` when callable, falling back to the
/// generic object tag conversion otherwise — so overridden joins and
/// array-likes both observe the spec ordering.
pub(super) fn array_to_string<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let join = vm.get_str(this.get(vm), "join")?;
        if vm.is_callable(join)? {
            let join = vm.root_native(join);
            return vm.call_value(join.get(vm), this.get(vm), &[], CallMode::Call);
        }
        let tag = vm.brand(this.get(vm))?;
        let text = format!("[object {tag}]");
        vm.new_string(&text)
    })
}

pub(super) fn array_join<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    sep: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let separator_value = vm.root_native(sep);
        // §23.1.3.13 step 3 reads LengthOfArrayLike before the separator is
        // converted; a separator that resizes a typed-array receiver therefore
        // cannot change the number of visited indices.
        let len = array_len(vm, this.get(vm))?;
        let sep = if vm.is_undefined(separator_value.get(vm)) {
            ",".to_owned()
        } else {
            vm.to_string(separator_value.get(vm))?
        };
        let mut out = String::new();
        // Separators depend only on index, never on presence: exactly `index`
        // separators precede the content at `index`, and `len - 1` total exist.
        // Sparse jumping therefore needs only separator-count arithmetic.
        let mut emitted: u32 = 0;
        let mut index = 0u32;
        let mut value_slot = vm.native_slot(Val::undef());
        while index < len {
            vm.charge_step()?;
            vm.safepoint_poll()?;
            if let Some(jumped) = vm.sparse_jump(this.get(vm), index, len)? {
                if jumped >= len {
                    break;
                }
                index = jumped;
            }
            let need = index.saturating_sub(emitted);
            if need > 0 {
                out.push_str(&sep.repeat(need as usize));
                emitted = index;
            }
            let value = vm.get_index(this.get(vm), index)?;
            value_slot.set(vm, value);
            if !vm.is_nullish(value_slot.get(vm)) {
                out.push_str(&vm.to_string(value_slot.get(vm))?);
            }
            index = index.saturating_add(1);
        }
        if len > 0 {
            let trailing = (len - 1).saturating_sub(emitted);
            if trailing > 0 {
                out.push_str(&sep.repeat(trailing as usize));
            }
        }
        vm.new_string(&out)
    })
}

pub(super) fn array_filter<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    callback: Val<'gc>,
    this_arg: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let callback = vm.root_native(callback);
        let this_arg = vm.root_native(this_arg);
        let len = array_len(vm, this.get(vm))?;
        if !vm.is_callable(callback.get(vm))? {
            return Err(vm.type_error("Array.prototype.filter callback is not a function"));
        }

        let out = vm.array_species_create(this.get(vm), 0.0)?;
        let out = vm.root_native(out);
        let mut value_slot = vm.native_slot(Val::undef());
        let mut next = 0u32;
        let mut index = 0u32;
        while index < len {
            vm.safepoint_poll()?;
            let source = this.get(vm);
            if let Some(jumped) = vm.sparse_jump(source, index, len)? {
                if jumped >= len {
                    break;
                }
                index = jumped;
            }
            if vm.has_index(this.get(vm), index)? {
                let value = vm.get_index(this.get(vm), index)?;
                value_slot.set(vm, value);
                let keep = vm.call_value(
                    callback.get(vm),
                    this_arg.get(vm),
                    &[
                        value_slot.get(vm),
                        Val::number(f64::from(index)),
                        this.get(vm),
                    ],
                    CallMode::Call,
                )?;
                if vm.to_boolean(keep)? {
                    vm.create_data_index(out.get(vm), next, value_slot.get(vm))?;
                    next = next.saturating_add(1);
                }
            }
            index = index.saturating_add(1);
        }
        Ok(out.get(vm))
    })
}

pub(super) fn array_reduce<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    callback: Val<'gc>,
    initial: Option<Val<'gc>>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let callback = vm.root_native(callback);
        let len = array_len(vm, this.get(vm))?;
        if !vm.is_callable(callback.get(vm))? {
            return Err(vm.type_error("Array.prototype.reduce callback is not a function"));
        }

        let mut acc = vm.native_slot(initial.unwrap_or_else(Val::undef));
        let mut has_acc = initial.is_some();
        let mut value_slot = vm.native_slot(Val::undef());
        let mut index = 0u32;
        while index < len {
            vm.safepoint_poll()?;
            let source = this.get(vm);
            if let Some(jumped) = vm.sparse_jump(source, index, len)? {
                if jumped >= len {
                    break;
                }
                index = jumped;
            }
            if vm.has_index(this.get(vm), index)? {
                let value = vm.get_index(this.get(vm), index)?;
                value_slot.set(vm, value);
                if has_acc {
                    let reduced = vm.call_value(
                        callback.get(vm),
                        Val::undef(),
                        &[
                            acc.get(vm),
                            value_slot.get(vm),
                            Val::number(f64::from(index)),
                            this.get(vm),
                        ],
                        CallMode::Call,
                    )?;
                    acc.set(vm, reduced);
                } else {
                    acc.set(vm, value_slot.get(vm));
                    has_acc = true;
                }
            }
            index = index.saturating_add(1);
        }
        if has_acc {
            Ok(acc.get(vm))
        } else {
            Err(vm.type_error("Reduce of empty array with no initial value"))
        }
    })
}

pub(super) fn array_each<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    callback: Val<'gc>,
    this_arg: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let callback = vm.root_native(callback);
        let this_arg = vm.root_native(this_arg);
        let len = array_len(vm, this.get(vm))?;
        if !vm.is_callable(callback.get(vm))? {
            return Err(vm.type_error("Array.prototype.forEach callback is not a function"));
        }

        let mut index = 0u32;
        while index < len {
            vm.safepoint_poll()?;
            if let Some(jumped) = vm.sparse_jump(this.get(vm), index, len)? {
                if jumped >= len {
                    break;
                }
                index = jumped;
            }
            if vm.has_index(this.get(vm), index)? {
                let value = vm.get_index(this.get(vm), index)?;
                let _ = vm.call_value(
                    callback.get(vm),
                    this_arg.get(vm),
                    &[value, Val::number(f64::from(index)), this.get(vm)],
                    CallMode::Call,
                )?;
            }
            index = index.saturating_add(1);
        }
        Ok(Val::undef())
    })
}

/// Spec: ECMA-262 §23.1.3, slice and splice. Read present indices in
/// ascending order, rechecking sparse eligibility after each observable Get.
fn copy_array_segment<'gc>(
    vm: &mut Interp<'gc>,
    this: NativeRoot<'gc>,
    start: u64,
    count: u64,
) -> Result<NativeRoot<'gc>, Fail<'gc>> {
    let out = vm.array_species_create(this.get(vm), count as f64)?;
    let out = vm.root_native(out);
    if count <= DENSE_MAX_LEN as u64
        && let Some((src_cell, _)) = dense_plain_array(vm, this.get(vm), false)?
        && let Some(dst_cell) = is_fresh_plain_array(vm, out.get(vm), 0, count)?
        && let (Ok(start_usize), Ok(end_usize)) = (
            usize::try_from(start),
            usize::try_from(start.saturating_add(count)),
        )
    {
        let values = read_dense_range(vm, src_cell, start_usize, end_usize)?;
        write_dense_slice(vm, dst_cell, 0, &values, count)?;
        return Ok(out);
    }
    let mut index = start;
    let end = start + count;
    while index < end {
        vm.charge_step()?;
        vm.safepoint_poll()?;
        if let Some(next) = vm.sparse_jump_fwd64(this.get(vm), index)? {
            if next >= end {
                break;
            }
            index = next;
        }
        if vm.has_index64(this.get(vm), index)? {
            let value = vm.get_index64(this.get(vm), index)?;
            vm.create_data_index64(out.get(vm), index - start, value)?;
        }
        index += 1;
    }
    vm.set_length(out.get(vm), count as f64)?;
    Ok(out)
}

pub(super) fn array_slice<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    start: Val<'gc>,
    end: Val<'gc>,
    has_end: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let start_value = vm.root_native(start);
        let end_value = vm.root_native(end);
        let len = array_len64(vm, this.get(vm))?;
        let start = clamp_index64(len, vm.to_integer(start_value.get(vm))?);
        let end = if has_end && !vm.is_undefined(end_value.get(vm)) {
            clamp_index64(len, vm.to_integer(end_value.get(vm))?)
        } else {
            len
        };
        let out = copy_array_segment(vm, this, start, end.saturating_sub(start))?;
        Ok(out.get(vm))
    })
}

/// `Array.prototype.find` (§23.1.3.9), `findIndex` (§23.1.3.10),
/// `every` (§23.1.3.6), and `some` (§23.1.3.29).
/// Holes are skipped. `every` on an empty list is `true`.
pub(super) fn array_scan<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    callback: Val<'gc>,
    this_arg: Val<'gc>,
    scan: ArrayScan,
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let callback = vm.root_native(callback);
        let this_arg = vm.root_native(this_arg);
        let len = array_len(vm, this.get(vm))?;
        if !vm.is_callable(callback.get(vm))? {
            let name = match scan {
                ArrayScan::Find => "find",
                ArrayScan::FindIndex => "findIndex",
                ArrayScan::Some => "some",
                ArrayScan::Every => "every",
            };
            return Err(vm.type_error(&format!(
                "Array.prototype.{name} callback is not a function"
            )));
        }
        // `some` and `every` gate each index on HasProperty — holes never reach
        // the callback. `find` and `findIndex` read every index through Get, so a
        // hole invokes the callback with undefined at its exact position and no
        // sparse skipping is observably legal.
        let gated = matches!(scan, ArrayScan::Some | ArrayScan::Every);
        let mut value_slot = vm.native_slot(Val::undef());
        let mut index = 0u32;
        while index < len {
            vm.safepoint_poll()?;
            let source = this.get(vm);
            if gated {
                if let Some(jumped) = vm.sparse_jump(source, index, len)? {
                    if jumped >= len {
                        break;
                    }
                    index = jumped;
                }
            }
            if !gated || vm.has_index(this.get(vm), index)? {
                let value = vm.get_index(this.get(vm), index)?;
                value_slot.set(vm, value);
                let hit = vm.call_value(
                    callback.get(vm),
                    this_arg.get(vm),
                    &[
                        value_slot.get(vm),
                        Val::number(f64::from(index)),
                        this.get(vm),
                    ],
                    CallMode::Call,
                )?;
                let yes = vm.to_boolean(hit)?;
                match scan {
                    ArrayScan::Find if yes => return Ok(value_slot.get(vm)),
                    ArrayScan::FindIndex if yes => return Ok(Val::number(f64::from(index))),
                    ArrayScan::Some if yes => return Ok(Val::bool(true)),
                    ArrayScan::Every if !yes => return Ok(Val::bool(false)),
                    _ => {}
                }
            }
            index = index.saturating_add(1);
        }
        Ok(match scan {
            ArrayScan::Find => Val::undef(),
            ArrayScan::FindIndex => Val::number(-1.0),
            ArrayScan::Some => Val::bool(false),
            ArrayScan::Every => Val::bool(true),
        })
    })
}

/// `Array.prototype.flat` (ECMA-262 §23.1.3.13). An omitted depth is 1.
///
/// A negative depth flattens nothing. Holes are skipped, so the result is dense.
pub(super) fn array_flat<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    depth: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let depth_value = vm.root_native(depth);
        let len = array_len(vm, this.get(vm))?;
        let depth = if vm.is_undefined(depth_value.get(vm)) {
            1.0
        } else {
            let number = vm.to_integer(depth_value.get(vm))?;
            if number < 0.0 { 0.0 } else { number }
        };
        let out = vm.array_species_create(this.get(vm), 0.0)?;
        let out = vm.root_native(out);
        flatten_into(
            vm,
            out.get(vm),
            this.get(vm),
            len,
            depth,
            None,
            Val::undef(),
        )?;
        Ok(out.get(vm))
    })
}

/// `Array.prototype.flatMap` (ECMA-262 §23.1.3.14). The mapper runs first, then one level of flattening.
pub(super) fn array_flat_map<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    mapper: Val<'gc>,
    this_arg: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let mapper_value = vm.root_native(mapper);
        let receiver = vm.root_native(this_arg);
        let len = array_len(vm, this.get(vm))?;
        if !vm.is_callable(mapper_value.get(vm))? {
            return Err(vm.type_error("Array.prototype.flatMap callback is not a function"));
        }
        let out = vm.array_species_create(this.get(vm), 0.0)?;
        let out = vm.root_native(out);
        flatten_into(
            vm,
            out.get(vm),
            this.get(vm),
            len,
            1.0,
            Some(mapper_value.get(vm)),
            receiver.get(vm),
        )?;
        Ok(out.get(vm))
    })
}

/// Spec: ECMA-262 §23.1.3.13.1 `FlattenIntoArray`.
///
/// The mapper applies only to the first source. A cyclic array at a depth that
/// would recurse forever is a `RangeError`, which is the call-stack limit of
/// the recursive algorithm. Nested lists use a heap stack, so a deep acyclic
/// list is not limited by the native stack.
fn flatten_into<'gc>(
    vm: &mut Interp<'gc>,
    out: Val<'gc>,
    source: Val<'gc>,
    len: u32,
    depth: f64,
    mapper: Option<Val<'gc>>,
    this_arg: Val<'gc>,
) -> Result<(), Fail<'gc>> {
    struct Frame<'gc> {
        source: NativeRoot<'gc>,
        len: u32,
        index: u32,
        depth: f64,
        map: bool,
    }

    vm.with_native_roots(|vm| {
        let out = vm.root_native(out);
        let source = vm.root_native(source);
        let mapper = mapper.map(|mapper| vm.root_native(mapper));
        let this_arg = vm.root_native(this_arg);
        let mut element_slot = vm.native_slot(Val::undef());
        let mut stack = Vec::new();
        stack
            .try_reserve(1)
            .map_err(|_| vm.type_error("Invalid array length"))?;
        stack.push(Frame {
            source,
            len,
            index: 0,
            depth,
            map: mapper.is_some(),
        });
        let mut target = 0u32;
        while !stack.is_empty() {
            vm.safepoint_poll()?;
            let finished = stack.last().is_some_and(|top| top.index >= top.len);
            if finished {
                stack.pop();
                continue;
            }
            let (index, source, depth, map) = match stack.last_mut() {
                Some(top) => {
                    let read = (top.index, top.source, top.depth, top.map);
                    top.index += 1;
                    read
                }
                None => break,
            };
            if !vm.has_index(source.get(vm), index)? {
                continue;
            }
            let element = vm.get_index(source.get(vm), index)?;
            element_slot.set(vm, element);
            if map {
                let Some(mapper) = mapper else {
                    return Err(vm.type_error("Array.prototype.flatMap callback is not a function"));
                };
                let mapped = vm.call_value(
                    mapper.get(vm),
                    this_arg.get(vm),
                    &[
                        element_slot.get(vm),
                        Val::number(f64::from(index)),
                        source.get(vm),
                    ],
                    CallMode::Call,
                )?;
                element_slot.set(vm, mapped);
            }
            let element = element_slot.get(vm);
            if depth > 0.0 && vm.is_array(element)? {
                // A finite depth reaches 0. Only +∞ on a cycle recurses forever.
                if depth.is_infinite()
                    && stack
                        .iter()
                        .any(|frame| frame.source.get(vm).same_object(element))
                {
                    return Err(vm.stack_exhausted());
                }
                let child_len = value::to_uint32(vm.length_of(element)?);
                let child_depth = if depth.is_infinite() {
                    depth
                } else {
                    depth - 1.0
                };
                let child = vm.root_native(element_slot.get(vm));
                stack
                    .try_reserve(1)
                    .map_err(|_| vm.type_error("Invalid array length"))?;
                stack.push(Frame {
                    source: child,
                    len: child_len,
                    index: 0,
                    depth: child_depth,
                    map: false,
                });
                continue;
            }
            let Some(next) = target.checked_add(1) else {
                return Err(vm.type_error("Invalid array length"));
            };
            vm.create_data_index(out.get(vm), target, element_slot.get(vm))?;
            target = next;
        }
        // Flattened indices are contiguous from zero, so an array result tracks
        // its own length through the index-definition exotic behavior — and a
        // non-array species result must never gain a length property at all.
        Ok(())
    })
}

/// `Array.prototype.at` (ECMA-262 §23.1.3.1). A negative index counts from the end.
/// `Array.prototype.reduceRight` (ECMA-262 §23.1.3.24). Identical to
/// `reduce` except elements are visited in descending index order.
pub(super) fn array_reduce_right<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    callback: Val<'gc>,
    initial: Option<Val<'gc>>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let callback = vm.root_native(callback);
        let len = array_len64(vm, this.get(vm))?;
        if !vm.is_callable(callback.get(vm))? {
            return Err(vm.type_error("Array.prototype.reduceRight callback is not a function"));
        }

        let mut acc = vm.native_slot(initial.unwrap_or_else(Val::undef));
        let mut has_acc = initial.is_some();
        let mut value_slot = vm.native_slot(Val::undef());
        let mut index = len;
        while index > 0 {
            vm.safepoint_poll()?;
            index -= 1;
            let source = this.get(vm);
            if let Some(jumped) = vm.sparse_jump_rev(source, index)? {
                if jumped == u64::MAX {
                    break;
                }
                index = jumped;
            }
            if vm.has_index64(this.get(vm), index)? {
                let value = vm.get_index64(this.get(vm), index)?;
                value_slot.set(vm, value);
                if has_acc {
                    let reduced = vm.call_value(
                        callback.get(vm),
                        Val::undef(),
                        &[
                            acc.get(vm),
                            value_slot.get(vm),
                            Val::number(index as f64),
                            this.get(vm),
                        ],
                        CallMode::Call,
                    )?;
                    acc.set(vm, reduced);
                } else {
                    acc.set(vm, value_slot.get(vm));
                    has_acc = true;
                }
            }
        }
        if has_acc {
            Ok(acc.get(vm))
        } else {
            Err(vm.type_error("Reduce of empty array with no initial value"))
        }
    })
}

/// `Array.prototype.lastIndexOf` (ECMA-262 §23.1.3.17). The fromIndex is
/// clamped to `len - 1` rather than `len`; negative values count back from
/// the end, and a still-negative result means no search happens at all.
/// `ToLength` of the receiver's `length` property, saturated to the array-index
/// domain: negatives clamp to 0 and values beyond u32::MAX saturate, since no
/// array index can exist at or above 2^32 (ECMA-262 §7.1.15, §6.1.7).
/// Full `ToLength` result in the extended scan domain, clamped to 2^53-1
/// (ECMA-262 §7.1.15). Generic array methods on array-likes can legally scan
/// positions beyond the u32 array-index range.
/// `clamp_index` in the extended scan domain (ECMA-262 §23.1.3.17 step 5):
/// positive fromIndex truncates and clamps into `0..len`, negative counts
/// back from the end with still-negative meaning "scan everything".
fn clamp_index64(len: u64, n: f64) -> u64 {
    if n == f64::INFINITY {
        return len;
    }
    if n == f64::NEG_INFINITY {
        return 0;
    }
    if n >= 0.0 {
        let pos = n.trunc();
        if pos >= len as f64 { len } else { pos as u64 }
    } else {
        let back = len as f64 + n.trunc();
        if back < 0.0 { 0 } else { back as u64 }
    }
}

fn array_len64<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
    let n = vm.length_of(this)?;
    if n.is_nan() || n <= 0.0 {
        return Ok(0);
    }
    if !n.is_finite() || n >= 9_007_199_254_740_991.0 {
        return Ok(9_007_199_254_740_991);
    }
    Ok(n.trunc() as u64)
}

fn array_len<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<u32, Fail<'gc>> {
    Ok(u32_len(vm.length_of(this)?))
}

pub(super) fn array_last_index_of<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let search = vm.root_native(args.first().copied().unwrap_or_else(Val::undef));
        let from_value = vm.root_native(args.get(1).copied().unwrap_or_else(Val::undef));
        let len = array_len64(vm, this.get(vm))?;
        if len == 0 {
            return Ok(Val::number(-1.0));
        }
        // ECMA-262 §23.1.3.18 step 5: the fromIndex conversion is keyed on
        // argument PRESENCE — an explicit undefined still coerces through
        // ToIntegerOrInfinity into +0 rather than defaulting to len - 1.
        let n = if args.len() < 2 {
            len as f64 - 1.0
        } else {
            vm.to_integer(from_value.get(vm))?
        };
        let len_f = len as f64;
        let start = if n == f64::INFINITY || n >= len_f {
            len - 1
        } else if n == f64::NEG_INFINITY {
            return Ok(Val::number(-1.0));
        } else if n >= 0.0 {
            (n as u64).min(len - 1)
        } else {
            let back = len_f + n;
            if back < 0.0 {
                return Ok(Val::number(-1.0));
            }
            back as u64
        };
        let mut index = start;
        loop {
            vm.safepoint_poll()?;
            if let Some(jumped) = vm.sparse_jump_rev(this.get(vm), index)? {
                if jumped == u64::MAX {
                    break;
                }
                index = jumped;
            }
            if vm.has_index64(this.get(vm), index)? {
                let value = vm.get_index64(this.get(vm), index)?;
                if vm.strict_eq(value, search.get(vm))? {
                    return Ok(Val::number(index as f64));
                }
            }
            if index == 0 {
                break;
            }
            index -= 1;
        }
        Ok(Val::number(-1.0))
    })
}

/// `Array.prototype.findLast` / `findLastIndex` (ECMA-262 §23.1.3.10-11).
/// The descending counterpart of [`array_scan`].
pub(super) fn array_scan_rev<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    callback: Val<'gc>,
    this_arg: Val<'gc>,
    scan: ArrayScan,
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let callback = vm.root_native(callback);
        let this_arg = vm.root_native(this_arg);
        let len = array_len64(vm, this.get(vm))?;
        if !vm.is_callable(callback.get(vm))? {
            return Err(vm.type_error("Array.prototype.findLast callback is not a function"));
        }

        let mut value_slot = vm.native_slot(Val::undef());
        let mut index = len;
        while index > 0 {
            vm.safepoint_poll()?;
            index -= 1;
            // `findLast`/`findLastIndex` read every index through Get in reverse —
            // holes invoke the callback with undefined at their exact position, so
            // neither sparse skipping nor a HasProperty gate is observably legal.
            let value = vm.get_index64(this.get(vm), index)?;
            value_slot.set(vm, value);
            let hit = vm.call_value(
                callback.get(vm),
                this_arg.get(vm),
                &[value_slot.get(vm), Val::number(index as f64), this.get(vm)],
                CallMode::Call,
            )?;
            let yes = vm.to_boolean(hit)?;
            match scan {
                ArrayScan::Find if yes => return Ok(value_slot.get(vm)),
                ArrayScan::FindIndex if yes => return Ok(Val::number(index as f64)),
                _ => {}
            }
        }
        Ok(match scan {
            ArrayScan::Find => Val::undef(),
            _ => Val::number(-1.0),
        })
    })
}

/// Spec: ECMA-262 §23.1.3.25. Skip a run of pairs only when neither
/// side has observable keys. Recheck after every swap, as getters and
/// setters can change later pairs.
pub(super) fn array_reverse<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let len = array_len64(vm, this.get(vm))?;
        let mut lower = 0u64;
        let mut lower_value = vm.native_slot(Val::undef());
        let mut upper_value = vm.native_slot(Val::undef());
        while lower < len / 2 {
            vm.charge_step()?;
            vm.safepoint_poll()?;
            if let Some(first) = vm.sparse_jump_fwd64(this.get(vm), lower)?
                && let Some(last) = vm.sparse_jump_rev(this.get(vm), len - lower - 1)?
            {
                lower = first.min((len - 1).checked_sub(last).unwrap_or(u64::MAX));
                if lower >= len / 2 {
                    break;
                }
            }
            let upper = len - lower - 1;
            let lower_exists = vm.has_index64(this.get(vm), lower)?;
            // §23.1.3.20 step 7.f: the lower Get happens before the upper Has,
            // so a lower getter that truncates the array changes upperExists.
            if lower_exists {
                let value = vm.get_index64(this.get(vm), lower)?;
                lower_value.set(vm, value);
            } else {
                lower_value.set(vm, Val::undef());
            }
            let upper_exists = vm.has_index64(this.get(vm), upper)?;
            if upper_exists {
                let value = vm.get_index64(this.get(vm), upper)?;
                upper_value.set(vm, value);
            } else {
                upper_value.set(vm, Val::undef());
            }
            match (lower_exists, upper_exists) {
                (true, true) => {
                    vm.set_index64(this.get(vm), lower, upper_value.get(vm))?;
                    vm.set_index64(this.get(vm), upper, lower_value.get(vm))?;
                }
                (true, false) => {
                    vm.delete_index64(this.get(vm), lower)?;
                    vm.set_index64(this.get(vm), upper, lower_value.get(vm))?;
                }
                (false, true) => {
                    vm.set_index64(this.get(vm), lower, upper_value.get(vm))?;
                    vm.delete_index64(this.get(vm), upper)?;
                }
                (false, false) => {}
            }
            lower += 1;
        }
        Ok(this.get(vm))
    })
}

/// `Array.prototype.fill` (ECMA-262 §23.1.3.6). Fills are dense writes: the
/// output range inherently costs one store per index in every engine.
pub(super) fn array_fill<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    value: Val<'gc>,
    start: Val<'gc>,
    end: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let fill_value = vm.root_native(value);
        let start_value = vm.root_native(start);
        let end_value = vm.root_native(end);
        let len = array_len64(vm, this.get(vm))?;
        let start = clamp_index64(
            len,
            if vm.is_undefined(start_value.get(vm)) {
                0.0
            } else {
                vm.to_integer(start_value.get(vm))?
            },
        );
        let end = clamp_index64(
            len,
            if vm.is_undefined(end_value.get(vm)) {
                len as f64
            } else {
                vm.to_integer(end_value.get(vm))?
            },
        );
        let mut index = start;
        while index < end {
            vm.safepoint_poll()?;
            vm.set_index64(this.get(vm), index, fill_value.get(vm))?;
            index += 1;
        }
        Ok(this.get(vm))
    })
}

/// `Array.prototype.copyWithin` (ECMA-262 §23.1.3.3). Copy direction is
/// significant when the ranges overlap; holes in the source delete the
/// corresponding target elements.
pub(super) fn array_copy_within<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    target: Val<'gc>,
    from: Val<'gc>,
    end: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let target_value = vm.root_native(target);
        let from_value = vm.root_native(from);
        let end_value = vm.root_native(end);
        let len = array_len64(vm, this.get(vm))?;
        let to = clamp_index64(len, vm.to_integer(target_value.get(vm))?);
        let from = clamp_index64(len, vm.to_integer(from_value.get(vm))?);
        let final_ = clamp_index64(
            len,
            if vm.is_undefined(end_value.get(vm)) {
                len as f64
            } else {
                vm.to_integer(end_value.get(vm))?
            },
        );
        let count = final_.saturating_sub(from).min(len - to.min(len));
        if count == 0 || to >= len {
            return Ok(this.get(vm));
        }
        let backward = from < to && to < from + count;
        if backward {
            let mut step = count;
            while step > 0 {
                vm.safepoint_poll()?;
                step -= 1;
                let from_i = from + step;
                let to_i = to + step;
                if vm.has_index64(this.get(vm), from_i)? {
                    let value = vm.get_index64(this.get(vm), from_i)?;
                    vm.set_index64(this.get(vm), to_i, value)?;
                } else {
                    vm.delete_index64(this.get(vm), to_i)?;
                }
            }
        } else {
            for step in 0..count {
                vm.safepoint_poll()?;
                let from_i = from + step;
                let to_i = to + step;
                if vm.has_index64(this.get(vm), from_i)? {
                    let value = vm.get_index64(this.get(vm), from_i)?;
                    vm.set_index64(this.get(vm), to_i, value)?;
                } else {
                    vm.delete_index64(this.get(vm), to_i)?;
                }
            }
        }
        Ok(this.get(vm))
    })
}

/// Spec: ECMA-262 §23.1.3, splice and toSpliced. Coerce each argument
/// exactly once, before allocating the result or visiting indexed properties.
fn splice_bounds<'gc>(
    vm: &mut Interp<'gc>,
    len: u64,
    args: &[NativeRoot<'gc>],
) -> Result<(u64, u64, u64), Fail<'gc>> {
    let Some(first) = args.first() else {
        return Ok((0, 0, len));
    };
    let start = clamp_index64(len, vm.to_integer(first.get(vm))?);
    let delete = if let Some(count) = args.get(1) {
        (vm.to_integer(count.get(vm))? as u64).min(len - start)
    } else {
        len - start
    };
    let new_len = len - delete + args.len().saturating_sub(2) as u64;
    if new_len > 9_007_199_254_740_991 {
        return Err(vm.type_error("Invalid array length"));
    }
    Ok((start, delete, new_len))
}

/// `Array.prototype.splice` (ECMA-262 §23.1.3.29). The deleted segment is
/// copied out dense-with-holes first, then the tail is shifted in whichever
/// direction the length delta requires — right shifts walk backward so no
/// element is overwritten before it is read.
pub(super) fn array_splice<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let arguments: Vec<NativeRoot<'gc>> = args
            .iter()
            .map(|argument| vm.root_native(*argument))
            .collect();
        let len = array_len64(vm, this.get(vm))?;
        let (start, delete, new_len) = splice_bounds(vm, len, &arguments)?;
        let removed = copy_array_segment(vm, this, start, delete)?;
        let insert = arguments.len().saturating_sub(2) as u64;
        if new_len <= DENSE_MAX_LEN as u64
            && let Some((cell, cur_len)) = dense_plain_array(vm, this.get(vm), true)?
            && cur_len == len
            && let (Ok(start_usize), Ok(del_end_usize)) = (
                usize::try_from(start),
                usize::try_from(start.saturating_add(delete)),
            )
        {
            let inserted: Vec<Val<'gc>> = arguments.iter().skip(2).map(|arg| arg.get(vm)).collect();
            vm.scope
                .mutate_cell(cell, |object, token| {
                    let elements = object.elements_map_mut();
                    let items = inserted.iter().map(|value| {
                        let mut element = Element::default();
                        write_slot(token, &mut element.slot, *value);
                        Some(element)
                    });
                    elements.splice_dense(start_usize, del_end_usize, items);
                    object.set_length(new_len as f64);
                })
                .map_err(fail_gc)?;
            return Ok(removed.get(vm));
        }
        if insert != delete {
            move_array_tail(vm, this, start..len - delete, delete, insert)?;
        }
        if new_len < len {
            for key in vm.move_indices(this.get(vm), new_len..len, 0, 0)?.rev() {
                vm.charge_step()?;
                vm.safepoint_poll()?;
                vm.delete_index64(this.get(vm), key)?;
            }
        }
        for (offset, item) in arguments.iter().skip(2).enumerate() {
            vm.set_index64(this.get(vm), start + offset as u64, item.get(vm))?;
        }
        vm.set_length(this.get(vm), new_len as f64)?;
        Ok(removed.get(vm))
    })
}

/// `Array.prototype.sort` (ECMA-262 §23.1.3.30). Present values are snapshotted
/// before any comparator call, sorted stably — `undefined` always orders after
/// defined values and never reaches the comparator — written back densely, and
/// the positions beyond the sorted count are deleted so holes stay holes.
pub(super) fn array_sort<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    comparator: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let has_comparator = !vm.is_undefined(comparator);
    if has_comparator && !vm.is_callable(comparator)? {
        return Err(vm.type_error("Array.prototype.sort comparator is not a function"));
    }
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let comparator = vm.root_native(comparator);
        let len = array_len(vm, this.get(vm))?;
        let mut items: Vec<NativeRoot<'gc>> = Vec::new();
        let mut index = 0u32;
        while index < len {
            vm.safepoint_poll()?;
            let source = this.get(vm);
            if let Some(jumped) = vm.sparse_jump(source, index, len)? {
                if jumped >= len {
                    break;
                }
                index = jumped;
            }
            if vm.has_index(this.get(vm), index)? {
                let value = vm.get_index(this.get(vm), index)?;
                items.push(vm.root_native(value));
            }
            index = index.saturating_add(1);
        }
        // Bottom-up stable merge sort driven manually so comparator errors
        // propagate immediately: the first thrown error aborts the sort. Entries
        // are native roots rather than raw value words because a comparator can
        // move every object it is ordering.
        let mut failure: Option<Fail<'gc>> = None;
        let mut list = items;
        let len_items = list.len();
        let mut width = 1usize;
        let mut scratch = list.clone();
        'outer: while width < len_items {
            let mut i = 0usize;
            while i < len_items {
                let mid = (i + width).min(len_items);
                let end = (i + 2 * width).min(len_items);
                let (mut l, mut r, mut w) = (i, mid, i);
                while l < mid && r < end {
                    vm.safepoint_poll()?;
                    let ord = match sort_compare(
                        vm,
                        list[l].get(vm),
                        list[r].get(vm),
                        comparator.get(vm),
                        has_comparator,
                    ) {
                        Ok(ord) => ord,
                        Err(err) => {
                            failure = Some(err);
                            break 'outer;
                        }
                    };
                    if ord == std::cmp::Ordering::Greater {
                        scratch[w] = list[r];
                        r += 1;
                    } else {
                        scratch[w] = list[l];
                        l += 1;
                    }
                    w += 1;
                }
                while l < mid {
                    scratch[w] = list[l];
                    l += 1;
                    w += 1;
                }
                while r < end {
                    scratch[w] = list[r];
                    r += 1;
                    w += 1;
                }
                i += 2 * width;
            }
            list.copy_from_slice(&scratch);
            width *= 2;
        }
        if let Some(err) = failure {
            return Err(err);
        }
        let count = list.len() as u32;
        for (i, value) in list.iter().enumerate() {
            vm.safepoint_poll()?;
            vm.set_index(this.get(vm), i as u32, value.get(vm))?;
        }
        let mut k = count;
        while k < len {
            vm.safepoint_poll()?;
            vm.delete_index(this.get(vm), k)?;
            k += 1;
        }
        Ok(this.get(vm))
    })
}

/// The shared sort ordering (ECMA-262 §23.1.3.30 `SortCompare`): `undefined`
/// never reaches the comparator, and the default ordering compares string
/// conversions by UTF-16 code unit.
fn sort_compare<'gc>(
    vm: &mut Interp<'gc>,
    x: Val<'gc>,
    y: Val<'gc>,
    comparator: Val<'gc>,
    has_comparator: bool,
) -> Result<std::cmp::Ordering, Fail<'gc>> {
    let x_undef = vm.is_undefined(x);
    let y_undef = vm.is_undefined(y);
    if x_undef && y_undef {
        return Ok(std::cmp::Ordering::Equal);
    }
    if x_undef {
        return Ok(std::cmp::Ordering::Greater);
    }
    if y_undef {
        return Ok(std::cmp::Ordering::Less);
    }
    vm.with_native_roots(|vm| {
        let x = vm.root_native(x);
        let y = vm.root_native(y);
        let comparator = vm.root_native(comparator);
        if has_comparator {
            let result = vm.call_value(
                comparator.get(vm),
                Val::undef(),
                &[x.get(vm), y.get(vm)],
                CallMode::Call,
            )?;
            let n = vm.to_number(result)?;
            if n == 0.0 || n.is_nan() {
                return Ok(std::cmp::Ordering::Equal);
            }
            return Ok(if n < 0.0 {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Greater
            });
        }
        let xs = vm.to_string(x.get(vm))?;
        let ys = vm.to_string(y.get(vm))?;
        let xu: Vec<u16> = xs.encode_utf16().collect();
        let yu: Vec<u16> = ys.encode_utf16().collect();
        Ok(xu.cmp(&yu))
    })
}

/// `Array.prototype.with` (ECMA-262 §23.1.3.38). Unlike `[[Set]]`, an
/// out-of-range index is a RangeError rather than a length extension.
pub(super) fn array_with<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    index: Val<'gc>,
    value: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let index_value = vm.root_native(index);
        let replacement = vm.root_native(value);
        let len = checked_array_len(vm, this.get(vm))?;
        let n = vm.to_integer(index_value.get(vm))?;
        let len_f = f64::from(len);
        let actual = if n >= 0.0 {
            if n == f64::INFINITY || n >= len_f {
                return Err(vm.range_error("Invalid index"));
            }
            value::to_uint32(n)
        } else {
            let back = len_f + n;
            if n == f64::NEG_INFINITY || back < 0.0 {
                return Err(vm.range_error("Invalid index"));
            }
            value::to_uint32(back)
        };
        // §23.1.3.39 step 5.b: the replaced index yields the argument, so its
        // source property is never read.
        let out = vm.new_array()?;
        let out = vm.root_native(out);
        for k in 0..len {
            vm.safepoint_poll()?;
            let element = if k == actual {
                replacement.get(vm)
            } else {
                vm.get_index(this.get(vm), k)?
            };
            vm.create_data_index(out.get(vm), k, element)?;
        }
        vm.set_length(out.get(vm), f64::from(len))?;
        Ok(out.get(vm))
    })
}

/// `Array.prototype.toReversed` (ECMA-262 §23.1.3.34). The copy is dense:
/// holes reverse into `undefined` values, not holes.
pub(super) fn array_to_reversed<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let len = checked_array_len(vm, this.get(vm))?;
        let out = vm.new_array()?;
        let out = vm.root_native(out);
        let mut index = 0u32;
        // §23.1.3.34 reads the source from the last element to the first, which
        // is observable when a getter mutates the array.
        while index < len {
            vm.safepoint_poll()?;
            let from = len - 1 - index;
            let value = vm.get_index(this.get(vm), from)?;
            vm.create_data_index(out.get(vm), index, value)?;
            index = index.saturating_add(1);
        }
        vm.set_length(out.get(vm), f64::from(len))?;
        Ok(out.get(vm))
    })
}

/// `Array.prototype.toSorted` (ECMA-262 §23.1.3.35). Sorts a dense copy, so
/// holes participate as `undefined` values and order before the end exactly
/// like real undefineds.
pub(super) fn array_to_sorted<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    comparator: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let has_comparator = !vm.is_undefined(comparator);
    if has_comparator && !vm.is_callable(comparator)? {
        return Err(vm.type_error("Array.prototype.toSorted comparator is not a function"));
    }
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let comparator = vm.root_native(comparator);
        let len = checked_array_len(vm, this.get(vm))?;
        let out = dense_copy(vm, this.get(vm), len)?;
        let out = vm.root_native(out);
        array_sort(vm, out.get(vm), comparator.get(vm))
    })
}

/// `Array.prototype.toSpliced` (ECMA-262 §23.1.3.36). Splices a dense copy;
/// the result length is `len - deleteCount + insertCount`.
pub(super) fn array_to_spliced<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let arguments: Vec<NativeRoot<'gc>> = args
            .iter()
            .map(|argument| vm.root_native(*argument))
            .collect();
        let len = array_len64(vm, this.get(vm))?;
        let (start, delete, new_len) = splice_bounds(vm, len, &arguments)?;
        if new_len > u64::from(u32::MAX) {
            return Err(vm.range_error("Invalid array length"));
        }
        let out = vm.new_array()?;
        let out = vm.root_native(out);
        let insert = arguments.len().saturating_sub(2) as u64;
        for index in 0..new_len {
            vm.charge_step()?;
            vm.safepoint_poll()?;
            let value = if index < start {
                vm.get_index64(this.get(vm), index)?
            } else if index < start + insert {
                arguments[(index - start) as usize + 2].get(vm)
            } else {
                vm.get_index64(this.get(vm), index - insert + delete)?
            };
            vm.create_data_index(out.get(vm), index as u32, value)?;
        }
        Ok(out.get(vm))
    })
}

pub(super) fn array_at<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    index: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let index_value = vm.root_native(index);
        let len = array_len(vm, this.get(vm))?;
        // Spec: ECMA-262 §7.1.25 `ToAbsoluteIndex`. Non-finite values stay put.
        let mut k = vm.to_integer(index_value.get(vm))?;
        if k.is_finite() && k < 0.0 {
            k += f64::from(len);
        }
        if !(0.0..f64::from(len)).contains(&k) {
            return Ok(Val::undef());
        }
        vm.get_index(this.get(vm), value::to_uint32(k))
    })
}

pub(super) fn array_index_of<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    search: Val<'gc>,
    from: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let search = vm.root_native(search);
        let from_value = vm.root_native(from);
        let len = array_len64(vm, this.get(vm))?;
        if len == 0 {
            return Ok(Val::number(-1.0));
        }
        let mut index = clamp_index64(
            len,
            if vm.is_undefined(from_value.get(vm)) {
                0.0
            } else {
                vm.to_integer(from_value.get(vm))?
            },
        );
        if let Some((cell, dense_len_u64)) = dense_plain_array(vm, this.get(vm), false)? {
            let dense_len = {
                let object = vm.scope.get(cell).map_err(fail_gc)?;
                object
                    .elements_map()
                    .map_or(0, ElementTable::dense_len)
                    .min(usize::try_from(dense_len_u64).unwrap_or(usize::MAX))
            };
            let mut idx = usize::try_from(index).unwrap_or(usize::MAX);
            while idx < dense_len {
                if idx.trailing_zeros() >= 12 {
                    vm.safepoint_poll()?;
                }
                let Some(cell) = this.get(vm).cell() else {
                    return Ok(Val::number(-1.0));
                };
                let value = {
                    let object = vm.scope.get(cell).map_err(fail_gc)?;
                    match object.elements_map().and_then(|e| e.dense_get(idx)) {
                        Some(element) => Some(vm.read_slot(&element.slot)?),
                        None => None,
                    }
                };
                if let Some(value) = value
                    && vm.strict_eq(value, search.get(vm))?
                {
                    return Ok(Val::number(idx as f64));
                }
                idx += 1;
            }
            return Ok(Val::number(-1.0));
        }
        while index < len {
            vm.safepoint_poll()?;
            if let Some(jumped) = vm.sparse_jump_fwd64(this.get(vm), index)? {
                if jumped == u64::MAX || jumped >= len {
                    break;
                }
                index = jumped;
            }
            if vm.has_index64(this.get(vm), index)? {
                let value = vm.get_index64(this.get(vm), index)?;
                if vm.strict_eq(value, search.get(vm))? {
                    return Ok(Val::number(index as f64));
                }
            }
            index = index.saturating_add(1);
        }
        Ok(Val::number(-1.0))
    })
}

pub(super) fn array_includes<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    search: Val<'gc>,
    from: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let search = vm.root_native(search);
        let from_value = vm.root_native(from);
        let len = array_len64(vm, this.get(vm))?;
        if len == 0 {
            return Ok(Val::bool(false));
        }
        let mut index = clamp_index64(
            len,
            if vm.is_undefined(from_value.get(vm)) {
                0.0
            } else {
                vm.to_integer(from_value.get(vm))?
            },
        );
        while index < len {
            vm.charge_step()?;
            vm.safepoint_poll()?;
            // ECMA-262 §23.1.3.13 step 7: every index reads through `Get` — holes
            // are not skipped, they read as undefined and match an undefined
            // search element. Sparse scans skip hole spans in bulk, and the span
            // is a match when undefined is the search value; eligibility screening
            // guarantees no prototype chain contributes those indices.
            if let Some(jumped) = vm.sparse_jump_fwd64(this.get(vm), index)? {
                if jumped > index && vm.is_undefined(search.get(vm)) {
                    return Ok(Val::bool(true));
                }
                if jumped >= len {
                    break;
                }
                index = jumped;
            }
            let value = vm.get_index64(this.get(vm), index)?;
            if vm.same_value_zero(value, search.get(vm))? {
                return Ok(Val::bool(true));
            }
            index = index.saturating_add(1);
        }
        Ok(Val::bool(false))
    })
}

pub(super) fn array_concat<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    // ECMA-262 §23.1.3.1 steps 1-2: the receiver coerces through ToObject
    // before anything else — a primitive this contributes its wrapper as
    // the first element and species resolution reads the wrapper.
    let o = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let receiver = vm.root_native(o);
        let out = vm.array_species_create(receiver.get(vm), 0.0)?;
        let out = vm.root_native(out);
        let mut next = 0u32;
        let mut parts = vec![receiver];
        parts.extend(args.iter().map(|argument| vm.root_native(*argument)));
        for part in parts {
            vm.safepoint_poll()?;
            // ECMA-262 §22.1.3.1 IsConcatSpreadable: @@isConcatSpreadable when
            // present overrides the default IsArray test — either direction.
            let mut spreadable = vm.is_array(part.get(vm))?;
            if vm.is_object(part.get(vm))? {
                let mark = vm.get(
                    part.get(vm),
                    crate::exec::PKey::Sym(SYM_IS_CONCAT_SPREADABLE),
                    part.get(vm),
                )?;
                if !vm.is_undefined(mark) {
                    spreadable = vm.to_boolean(mark)?;
                }
            }
            if spreadable {
                // ECMA-262 §7.1.15 ToLength: negative and NaN lengths clamp to
                // zero — raw ToUint32 would wrap them into huge positives.
                let raw_len = vm.length_of(part.get(vm))?.max(0.0);
                // §23.1.3.1 step 5.c.iii: the result length may not pass
                // 2^53 - 1 — check before the u32 iteration truncates the count.
                if f64::from(next) + raw_len > 9007199254740991.0 {
                    return Err(vm.type_error(
                        "Array.prototype.concat result length exceeds the integer limit",
                    ));
                }
                let len = value::to_uint32(raw_len);
                if usize::try_from(next)
                    .ok()
                    .zip(usize::try_from(len).ok())
                    .is_some_and(|(dst, count)| dst.saturating_add(count) <= DENSE_MAX_LEN)
                    && let Some((src_cell, _)) = dense_plain_array(vm, part.get(vm), false)?
                    && let Some(dst_cell) =
                        is_fresh_plain_array(vm, out.get(vm), next as usize, u64::from(next))?
                {
                    let values = read_dense_range(vm, src_cell, 0, len as usize)?;
                    let dst_start = next as usize;
                    let new_next = next.saturating_add(len);
                    write_dense_slice(vm, dst_cell, dst_start, &values, u64::from(new_next))?;
                    next = new_next;
                    continue;
                }
                let mut index = 0u32;
                while index < len {
                    vm.safepoint_poll()?;
                    if let Some(jumped) = vm.sparse_jump(part.get(vm), index, len)? {
                        if jumped >= len {
                            // The trailing holes write nothing yet still span the
                            // result — the final length depends on every skipped
                            // position, not only the ones carrying values.
                            next = next.saturating_add(len.saturating_sub(index));
                            break;
                        }
                        next = next.saturating_add(jumped.saturating_sub(index));
                        index = jumped;
                    }
                    if vm.has_index(part.get(vm), index)? {
                        let value = vm.get_index(part.get(vm), index)?;
                        vm.create_data_index(out.get(vm), next, value)?;
                    }
                    next = next.saturating_add(1);
                    index = index.saturating_add(1);
                }
            } else {
                vm.create_data_index(out.get(vm), next, part.get(vm))?;
                next = next.saturating_add(1);
            }
        }
        // Holes never materialize writes, yet the result length still spans
        // them: spreading a length-6 source with three trailing holes answers
        // a length-6 array. Indexed writes alone cannot express that, so the
        // final position lands on the length explicitly.
        vm.set_length(out.get(vm), f64::from(next))?;
        Ok(out.get(vm))
    })
}

/// Clamps a `ToIntegerOrInfinity` index argument into `0..=len` (ECMA-262 §23.1.3
/// method index semantics). `+Infinity` clamps to `len` so iteration never starts
/// and searches report not-found; `-Infinity` and `NaN` collapse to `0`. Finite
/// negative values count back from the end. Using `ToUint32` here would be a spec
/// bug: its modulo arithmetic maps `Infinity` to 0 and restarts scans from the
/// first element.
pub(super) fn clamp_index(len: u32, n: f64) -> u32 {
    let len_f = f64::from(len);
    if n.is_nan() {
        return 0;
    }
    if n == f64::INFINITY {
        return len;
    }
    if n == f64::NEG_INFINITY {
        return 0;
    }
    let n = if n < 0.0 { (len_f + n).max(0.0) } else { n };
    let clamped = n.min(len_f);
    if clamped <= 0.0 {
        0
    } else {
        // `clamped` is finite, non-negative, and at most `len`, so the modulo
        // arithmetic inside `to_uint32` is exact here.
        value::to_uint32(clamped).min(len)
    }
}
