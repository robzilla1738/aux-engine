use super::*;

impl<'gc> Interp<'gc> {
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

    /// `MapIteratorPrototype.next` (ECMA-262 §24.1.5.2).
    pub(super) fn map_iterator_step(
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

    pub(super) fn require_set(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Set method called on an incompatible receiver"));
        };
        if self.kind(cell)? != KIND_SET {
            return Err(self.type_error("Set method called on an incompatible receiver"));
        }
        Ok(cell)
    }

    pub(super) fn require_map(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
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
