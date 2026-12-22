use super::*;

impl<'gc> Interp<'gc> {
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
            cell.set_proto(token.field(proto));
            if !keys.is_empty() {
                cell.extra_mut().set_keys(keys);
            }
            if let Some(retained_cell) = retained.and_then(|value| value.cell) {
                cell.set_home(token.field(retained_cell));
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
                    .get(value::u32_as_usize(object.iter_index()))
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
            .read_field(iter, |cell| cell.home())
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
            cell.set_proto(token.field(proto));
            cell.set_target(token.field(state_cell));
            cell.set_primitive_id(kind);
            cell.set_length(counter);
            cell
        })?;
        Ok(Val::from_cell(cell))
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
            .read_field(cell, |c| c.target())
            .map_err(fail_gc)?
            .ok_or_else(|| host("iterator helper missing its state"))?;
        let (length, kind) = {
            let c = self.scope.get(cell).map_err(fail_gc)?;
            (c.length(), c.primitive_id())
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
            .mutate_cell_payload(cell, |object| object.set_length(value))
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
            .mutate_cell_payload(cell, |object| object.set_iter_done(true));
    }

    /// Reads the helper completion bit from its cell.
    fn iter_helper_completed(&mut self, cell: Gc<'gc, JsCell>) -> Result<bool, Fail<'gc>> {
        Ok(self.scope.get(cell).map_err(fail_gc)?.iter_done())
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
    pub(super) fn kinded_iter_proto(
        &mut self,
        cache_key: &str,
        tag: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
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
            cell.set_proto(token.field(function_proto));
            cell.set_native_id(crate::native::N_ITER_NEXT);
            cell.assign_name("next");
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
                cell.set_proto(token.field(function_proto));
                cell.set_native_id(id);
                cell.assign_name(name);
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
            .read_field(cell, |c| c.target())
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
            .read_field(cell, |c| c.target())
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
            cell.set_proto(token.field(proto_cell));
            cell.set_target(token.field(state_cell));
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
            cell.set_proto(token.field(proto));
            cell.set_target(token.field(target));
            cell.set_primitive_id(mode);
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
        if self.scope.get(cell).map_err(fail_gc)?.iter_done() {
            return self.iter_result(Val::undef(), true);
        }
        let mode = self.scope.get(cell).map_err(fail_gc)?.primitive_id();
        if mode == ITER_RE_MATCHALL {
            return self.regexp_iterator_step(cell);
        }
        if mode == ITER_TA_KEY || mode == ITER_TA_ENTRY || mode == ITER_TA_VALUE {
            return self.typed_array_iterator_step(cell, mode);
        }
        if mode != 0 && mode != ITER_ARR_KEY && mode != ITER_ARR_ENTRY {
            return self.map_iterator_step(cell, mode);
        }
        let index = self.scope.get(cell).map_err(fail_gc)?.iter_index();
        let Some(target) = self
            .scope
            .read_field(cell, |object| object.target())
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
        let index = self.scope.get(iter).map_err(fail_gc)?.iter_index();
        let Some(target) = self
            .scope
            .read_field(iter, |object| object.target())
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

    pub(super) fn close_on_fail(&mut self, iter: Val<'gc>, fail: Fail<'gc>) -> Fail<'gc> {
        // ECMA-262 §7.4.6 IteratorClose step 5: when the completion being
        // propagated is already a throw, it survives whatever the closing
        // sequence itself does — a missing or abrupt `return`, or a result
        // that is not an object, never masks the original error.
        let _ = self.iter_close(iter);
        fail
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
            .mutate_cell_payload(cell, |object| object.set_iter_index(index))
            .map_err(fail_gc)?;
        Ok(())
    }

    pub(super) fn bump_iter(&mut self, cell: Gc<'gc, JsCell>) -> Result<(), Fail<'gc>> {
        self.scope
            .mutate_cell_payload(cell, |object| {
                object.set_iter_index(object.iter_index().saturating_add(1))
            })
            .map_err(fail_gc)?;
        Ok(())
    }

    pub(super) fn finish_iter(&mut self, cell: Gc<'gc, JsCell>) -> Result<(), Fail<'gc>> {
        let raw = cell.compressed().raw();
        if !self.closed_iters.contains(&raw) {
            self.closed_iters.push(raw);
        }
        self.scope
            .mutate_cell_payload(cell, |object| {
                if object.kind() == KIND_ITER {
                    object.set_iter_done(true);
                }
            })
            .map_err(fail_gc)?;
        Ok(())
    }

    pub(super) fn mark_closed(&mut self, iter: Val<'gc>) -> Result<(), Fail<'gc>> {
        let Some(cell) = iter.cell else { return Ok(()) };
        self.finish_iter(cell)
    }
}
