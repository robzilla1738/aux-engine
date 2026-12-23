use super::*;

impl<'gc> Interp<'gc> {
    /// Spec: ECMA-262 §10.5.13–14. GetMethod can move the call
    /// operands before the trap or the forwarding call receives them.
    /// The receiver is new.target when constructing and this otherwise.
    pub(super) fn proxy_call(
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
    pub(super) fn proxy_get_prototype(
        &mut self,
        cell: Gc<'gc, JsCell>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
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
    pub(super) fn proxy_set_prototype(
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
    pub(super) fn proxy_is_extensible(&mut self, cell: Gc<'gc, JsCell>) -> Result<bool, Fail<'gc>> {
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
    pub(super) fn proxy_prevent_extensions(
        &mut self,
        cell: Gc<'gc, JsCell>,
    ) -> Result<bool, Fail<'gc>> {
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
    pub(super) fn proxy_has(
        &mut self,
        cell: Gc<'gc, JsCell>,
        key: &PKey,
    ) -> Result<bool, Fail<'gc>> {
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
    pub(super) fn proxy_delete(
        &mut self,
        cell: Gc<'gc, JsCell>,
        key: &PKey,
    ) -> Result<bool, Fail<'gc>> {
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
    pub(super) fn proxy_get_own_property(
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

    /// `[[DefineOwnProperty]]` on a proxy (ECMA-262 §10.5.6).
    pub(super) fn proxy_define_property(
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

    /// `[[OwnPropertyKeys]]` on a proxy (ECMA-262 §10.5.11): the trap result
    /// must be a duplicate-free list of string and symbol keys covering every
    /// non-configurable target key, and exactly the target key set when the
    /// target is non-extensible.
    pub(super) fn proxy_own_keys(&mut self, cell: Gc<'gc, JsCell>) -> Result<Vec<PKey>, Fail<'gc>> {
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

    /// `[[Get]]` on a proxy (ECMA-262 §9.5.8): fire the handler's `get` trap,
    /// forwarding to the target untouched when the trap is absent. The result
    /// is constrained by the target's non-configurable, non-writable own data
    /// properties and its non-configurable getter-less accessors.
    pub(super) fn proxy_get(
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
    pub(super) fn proxy_set(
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
            .read_field(cell, |c| c.target())
            .map_err(fail_gc)?;
        let handler = self
            .scope
            .read_field(cell, |c| c.parent())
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
            .read_field(target_cell, |object| object.realm())
            .map_err(fail_gc)?;
        let cell = self.alloc_with(move |token| {
            let mut cell = JsCell::blank(KIND_PROXY);
            cell.set_proto(token.field(object_proto));
            cell.set_target(token.field(target_cell));
            cell.set_parent(token.field(handler_cell));
            cell.set_constructable(constructable);
            cell.set_strict(callable);
            cell.set_realm(token.field_option(target_realm));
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
            cell.set_proto(token.field(function_proto));
            cell.set_native_id(crate::native::N_PROXY_REVOKE);
            cell.set_target(token.field(proxy_cell));
            cell.set_length(0.0);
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
            .read_field(callee_cell, |c| c.target())
            .map_err(fail_gc)?;
        if let Some(proxy) = proxy {
            self.scope
                .mutate_cell(proxy, |object, token| {
                    object.set_target(token.field_option(None));
                    object.set_parent(token.field_option(None));
                    object.set_iter_done(true);
                })
                .map_err(fail_gc)?;
            // Drop the closure's own reference as well — revocation is final.
            self.scope
                .mutate_cell(callee_cell, |object, token| {
                    object.set_target(token.field_option(None));
                })
                .map_err(fail_gc)?;
        }
        Ok(Val::undef())
    }
}
