use super::*;

impl<'gc> Interp<'gc> {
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
        if !self.scope.get(cell).map_err(fail_gc)?.arrow() {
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

    /// Ordered super access: the base resolves strictly before the key
    /// conversion runs, so mutations fired by user conversion code cannot
    /// relocate the lookup (ECMA-262 §13.3.7.1 — GetSuperBase precedes
    /// ToPropertyKey).
    pub(in crate::exec) fn get_super_val(&mut self, raw: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let (proto, receiver) = self.super_base()?;
        let converted = self.prop_key_val(raw)?;
        let key = self.val_key(converted)?;
        self.walk_get(Some(proto), &key, receiver)
    }

    /// Write twin of the ordered read — same base-then-convert contract.
    pub(in crate::exec) fn set_super_val(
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
    pub(in crate::exec) fn get_super_memo(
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
    pub(in crate::exec) fn set_super_memo(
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
            .read_field(obj_cell, |c| c.proto())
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
                KIND_FUNCTION if self.scope.get(cell).map_err(fail_gc)?.native_id() == N_BOUND => {
                    self.scope
                        .read_field(cell, |object| object.target())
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

    pub(super) fn make_instance(&mut self, new_target: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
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

    pub(super) fn run_inits(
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
            .read_field(cell, |object| object.home())
            .map_err(fail_gc)?;
        let Some(home) = home else {
            return Err(self.type_error("super is not available"));
        };
        let proto = self
            .proto_of(home)?
            .ok_or_else(|| self.type_error("super prototype is null"))?;
        Ok((proto, receiver))
    }

    pub(super) fn instance_of(
        &mut self,
        value: Val<'gc>,
        ctor: Val<'gc>,
    ) -> Result<bool, Fail<'gc>> {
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
            && self.scope.get(cell).map_err(fail_gc)?.native_id() == crate::native::N_BOUND
        {
            let target = self
                .scope
                .read_field(cell, |object| object.target())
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
