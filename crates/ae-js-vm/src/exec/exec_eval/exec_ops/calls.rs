use super::*;

pub(super) struct FuncSnap<'gc> {
    pub(super) native_id: u32,
    pub(super) func_id: u32,
    pub(super) strict: bool,
    pub(super) arrow: bool,
    pub(super) constructable: bool,
    pub(super) derived: bool,
    pub(super) class_ctor: bool,
    pub(super) env: Option<Gc<'gc, JsCell>>,
    pub(super) this_val: Val<'gc>,
    pub(super) target_val: Val<'gc>,
}

enum Invoke<'gc> {
    Done(Val<'gc>),
    Pushed,
}

impl<'gc> Interp<'gc> {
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
            cell.set_proto(token.field(proto));
            if let Some(env) = param_env {
                cell.set_target(token.field(env));
                if !mapped.is_empty() {
                    cell.extra_mut().set_keys(mapped);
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

    pub(crate) fn do_return(&mut self, value: Val<'gc>) -> Result<(), Fail<'gc>> {
        if let Some(index) = self.open_finally()? {
            self.set_phase(index, Phase::InFinally)?;
            self.set_pending(Pending::Return(value))?;
            let info = self.try_info(index)?;
            self.restore_env(info.env_len)?;
            self.restore_args(info.arg_len, info.mark_len)?;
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
                        .read_field(cell, |object| object.home())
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
                        .map(|object| object.arrow())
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
                .read_field(cell, |object| object.realm())
                .ok()
                .flatten()
                .unwrap_or(self.global)
        } else {
            self.global
        };
        let cell = self.alloc_with(move |token| {
            let mut cell = JsCell::blank(KIND_FUNCTION);
            cell.set_proto(token.field(proto));
            cell.set_realm(token.field(realm));
            cell.set_env(token.field_option(env));
            cell.set_func_id(func);
            cell.set_name(name);
            cell.set_source_text(source);
            cell.set_length(length);
            cell.set_strict(strict);
            cell.set_arrow(arrow);
            cell.set_constructable(constructable);
            cell.set_derived(derived);
            cell.set_class_ctor(meta.class_ctor);
            if this_uninit
                || this_bits != value::undef()
                || this_cell.is_some()
                || target_bits != value::undef()
                || target_cell.is_some()
                || captured_ctor.is_some()
            {
                let extra = cell.extra_mut();
                extra.set_captured_this_imm(if this_uninit {
                    value::uninit()
                } else {
                    this_bits
                });
                extra.set_captured_this(token.field_option(this_cell));
                extra.set_captured_target_imm(target_bits);
                extra.set_captured_target(token.field_option(target_cell));
                extra.set_captured_ctor(token.field_option(captured_ctor));
            }
            cell.set_home(token.field_option(arrow_home));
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
        let name = self.scope.get(cell).map_err(fail_gc)?.name().to_owned();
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
            .write_field(cell, |object| object.home(), home.cell)
            .map_err(fail_gc)?;
        Ok(())
    }

    pub(crate) fn op_try(
        &mut self,
        catch_pc: u32,
        finally_pc: u32,
        end_pc: u32,
    ) -> Result<(), Fail<'gc>> {
        let env_len = self.envs.len();
        let arg_len = self.arg_stack.len();
        let mark_len = self.marks.len();
        let frame = self.frames.last_mut().ok_or_else(|| host("no frame"))?;
        // `fetch` already advanced the pc past this instruction.
        let start_pc = u32::try_from(frame.pc.saturating_sub(1)).unwrap_or(u32::MAX);
        frame.tries.push(TryRec {
            start_pc,
            catch_pc,
            finally_pc,
            end_pc,
            env_len,
            arg_len,
            mark_len,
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
            self.restore_args(info.arg_len, info.mark_len)?;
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

    pub(super) fn resume_pin_val(&self, index: usize) -> Val<'gc> {
        Val::from_cell(self.resume_pins[index])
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
                let text = self.scope.get(cell).map_err(fail_gc)?.text().to_owned();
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
                .read_field(cell, |object| object.realm())
                .map_err(fail_gc)?,
            None => None,
        };
        let cell = self.alloc_with(move |token| {
            let mut cell = JsCell::blank(KIND_FUNCTION);
            cell.set_proto(token.field(proto));
            cell.set_native_id(N_BOUND);
            cell.set_constructable(constructable);
            cell.set_length(length);
            cell.set_name(name);
            cell.set_target(token.field(target_cell));
            let extra = cell.extra_mut();
            extra.set_captured_this_imm(this_bits);
            extra.set_captured_this(token.field_option(this_cell));
            cell.set_realm(token.field_option(target_realm));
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
        let label = self.scope.get(cell).map_err(fail_gc)?.name().to_owned();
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
            .read_field(cell, |object| object.target())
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
        let current = self.scope.get(cell).map_err(fail_gc)?.name().to_owned();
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
            .mutate_cell_payload(cell, |object| object.set_name(base))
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
        Ok(self.scope.get(cell).map_err(fail_gc)?.name().to_owned())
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
        if object.kind() != KIND_FUNCTION || object.native_id() != 0 {
            return Ok(None);
        }
        Ok(object.source_text().map(|text| String::clone(text)))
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
        if !self.code_policy.eval {
            return Err(self.code_blocked());
        }
        self.compile_dynamic_function(args, is_async, is_generator, callee, new_target, construct)
    }

    fn code_blocked(&mut self) -> Fail<'gc> {
        self.error_fail(
            self.eval_error_proto,
            "EvalError",
            "the document's Content Security Policy blocks compiling strings",
        )
    }

    /// [`Self::create_dynamic_function`] without the string compilation policy,
    /// which does not cover event handler attributes.
    pub(crate) fn compile_dynamic_function(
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
                        cell.set_realm(token.field(realm));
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
            (guard.kind(), guard.iter_done())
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
}

impl crate::Realm {
    /// Installs the Test262 `$262` host object onto this realm's global.
    ///
    /// Web pages never receive `$262`; only Test262 runners and unit tests call this.
    ///
    /// # Errors
    /// Returns [`crate::VmError`] when the realm cannot allocate or attach `$262`.
    pub fn install_test262_host(&mut self) -> Result<(), crate::VmError> {
        self.with_interp(|vm| {
            let global = vm.global;
            vm.install_test262_on(global)
                .map_err(|fail| vm.fail_to_vm(fail))
        })
    }
}

impl<'gc> Interp<'gc> {
    /// Installs the Test262 `$262` host object on `global` (never called for
    /// normal web pages; used by `test262_runner`, `$262.createRealm`, and unit tests).
    pub(crate) fn install_test262_on(&mut self, global: Gc<'gc, JsCell>) -> Result<(), Fail<'gc>> {
        let object_proto = self
            .realm_intrinsic(global, 2)?
            .unwrap_or(self.object_proto);
        let function_proto = self
            .realm_intrinsic(global, 3)?
            .unwrap_or(self.function_proto);
        let slots = self
            .scope
            .read_field(global, |cell| cell.target())
            .map_err(fail_gc)?
            .ok_or_else(|| host("realm global lacks its intrinsic table"))?;
        let ams_ctor = self.get_str(Val::from_cell(slots), "ams_ctor")?;
        let host_262 = crate::native::build_test262_host(
            &mut self.scope,
            object_proto,
            function_proto,
            ams_ctor.cell(),
        )
        .map_err(|err| host(err.to_string()))?;
        self.def_val(
            global,
            &PKey::Str("$262".into()),
            Val::from_cell(host_262),
            true,
            false,
            true,
        )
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
            .read_field(global_handle, |cell| cell.target())
            .map_err(fail_gc)?
            .ok_or_else(|| host("realm global lacks its intrinsic table"))?;
        self.install_test262_on(global_handle)?;
        let global_val = Val::from_cell(global_handle);
        // The realm record and its eval entry point belong to the child realm:
        // its intrinsics, not the creating realm's, chain them.
        let object_proto = self
            .realm_intrinsic(global_handle, 2)?
            .unwrap_or(self.object_proto);
        let realm_cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ORDINARY);
            cell.set_proto(token.field(object_proto));
            cell.set_target(token.field(slots_cell));
            cell
        })?;
        let realm_obj = Val::from_cell(realm_cell);
        self.create_data_str(realm_obj, "global", global_val)?;
        let function_proto = self
            .realm_intrinsic(global_handle, 3)?
            .unwrap_or(self.function_proto);
        let eval_fn = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_FUNCTION);
            cell.set_proto(token.field(function_proto));
            cell.set_realm(token.field(global_handle));
            cell.set_native_id(crate::native::N_262_REALM_EVAL);
            cell.set_length(1.0);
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
            .read_field(this_cell, |c| c.target())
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
                .read_field(cell, |object| object.realm())
                .ok()
                .flatten();
            let lexical = self
                .scope
                .read_field(cell, |object| object.env())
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
        if !self.code_policy.eval {
            return Err(self.code_blocked());
        }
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
        let caller_private: std::sync::Arc<Vec<(String, String)>> = if direct {
            self.frames
                .get(caller_index)
                .and_then(|frame| self.program.functions.get(value::u32_as_usize(frame.func)))
                .map(|func| std::sync::Arc::clone(&func.private_names))
                .unwrap_or_default()
        } else {
            std::sync::Arc::default()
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

    pub(super) fn take_args(&mut self) -> Result<Vec<Val<'gc>>, Fail<'gc>> {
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
                let derived = self.scope.get(ctor).map_err(fail_gc)?.derived();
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
                    .read_field(cell, |object| object.home())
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

    pub(super) fn func_snap(&self, callee: Val<'gc>) -> Result<FuncSnap<'gc>, Fail<'gc>> {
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
                object.native_id(),
                object.func_id(),
                object.strict(),
                object.arrow(),
                object.constructable(),
                object.derived(),
                object.class_ctor(),
                object.captured_this_imm(),
                object.captured_this_field().raw().raw(),
                object.captured_target_imm(),
                object.captured_target_field().raw().raw(),
            )
        };
        let env = self
            .scope
            .read_field(cell, |object| object.env())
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

    pub(super) fn set_frame_this(&mut self, value: Val<'gc>) -> Result<(), Fail<'gc>> {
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
                    cell.extra_mut()
                        .set_captured_this(token.field_option(value.cell));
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
            arg_base,
            mark_base,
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
                frame.arg_base,
                frame.mark_base,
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
                    write_slot(token, cell.extra_mut().promise_result_mut(), result);
                    cell.set_iter_index(2);
                })
                .map_err(fail_gc)?;
            self.envs.truncate(entry);
            self.arg_stack.truncate(arg_base);
            self.marks.truncate(mark_base);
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
            self.arg_stack.truncate(arg_base);
            self.marks.truncate(mark_base);
            self.frames.pop();
            if !async_suspended {
                self.store_result(dst, Val::from_cell(promise))?;
            }
            return Ok(());
        }
        self.envs.truncate(entry);
        // A caught throw mid-argument-list may have left pushes behind in
        // this frame; the frame boundary clears them so the caller's next
        // `take_args` sees only its own arguments.
        self.arg_stack.truncate(arg_base);
        self.marks.truncate(mark_base);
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
                    .unwrap_or(object.proto())
            })?;
            out.push(value);
        }
        Ok(out)
    }
}

pub(super) fn copied<'gc>(args: &[Val<'gc>]) -> Vec<Val<'gc>> {
    let mut out = Vec::with_capacity(args.len());
    out.extend_from_slice(args);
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
