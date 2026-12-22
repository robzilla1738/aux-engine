use super::*;

pub(super) fn object_ctor<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
    construct: bool,
    new_target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    // Spec: ECMA-262 §20.1.1.1. Construction through a divergent NewTarget —
    // a subclass or Reflect.construct receiver — takes step 1's
    // OrdinaryCreateFromConstructor path and the value argument is ignored
    // entirely; only direct `new Object` and plain calls consult it, and
    // those return `ToObject(value)` for every non-nullish input.
    if construct && vm.is_object(new_target)? && !vm.is_object_ctor(new_target)? {
        let obj = vm.new_object()?;
        return apply_new_target(vm, obj, new_target);
    }
    if !vm.is_nullish(value) {
        return vm.to_object(value);
    }
    let obj = vm.new_object()?;
    if construct {
        apply_new_target(vm, obj, new_target)
    } else {
        Ok(obj)
    }
}

pub(super) fn object_keys<'gc>(vm: &mut Interp<'gc>, obj: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let obj = vm.to_object(obj)?;
    let keys = vm.own_keys(obj, true)?;
    let array = vm.new_array()?;
    for (index, key) in keys.iter().enumerate() {
        let idx = u32::try_from(index).map_err(|_| host("keys length overflow"))?;
        let value = vm.new_string(key)?;
        vm.create_data_index(array, idx, value)?;
    }
    Ok(array)
}

/// Spec: ECMA-262 §20.1.2.1 (`Object.assign`).
/// Roots `target`, all `sources`, and each coerced source across getters,
/// setters, and proxy traps so nursery evacuation cannot invalidate handles.
pub(super) fn object_assign<'gc>(
    vm: &mut Interp<'gc>,
    target: Val<'gc>,
    sources: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    if vm.is_nullish(target) {
        return Err(vm.type_error("Cannot convert undefined or null to object"));
    }
    vm.with_native_roots(|vm| {
        let source_roots: Vec<_> = sources.iter().map(|s| vm.root_native(*s)).collect();
        let target = vm.to_object(target)?;
        let target_root = vm.root_native(target);
        let mut source_slot = vm.native_slot(Val::undef());
        for src_root in &source_roots {
            let raw_source = src_root.get(vm);
            if vm.is_nullish(raw_source) {
                continue;
            }
            let source = vm.to_object(raw_source)?;
            source_slot.set(vm, source);
            for key in vm.own_property_keys(source_slot.get(vm))? {
                if !vm
                    .own_property(source_slot.get(vm), &key)?
                    .is_some_and(|desc| desc.enumerable)
                {
                    continue;
                }
                let src_val = source_slot.get(vm);
                let value = vm.get(src_val, key.clone(), src_val)?;
                let dst_val = target_root.get(vm);
                vm.set(dst_val, key, value, dst_val, true)?;
            }
        }
        Ok(target_root.get(vm))
    })
}

pub(super) fn object_create<'gc>(
    vm: &mut Interp<'gc>,
    proto: Val<'gc>,
    props: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !vm.is_null(proto) && !vm.is_object(proto)? {
        return Err(vm.type_error("Object prototype may only be an Object or null"));
    }
    let obj = vm.new_object()?;
    vm.set_prototype(obj, proto, true)?;
    if !vm.is_undefined(props) {
        vm.object_define_properties(obj, props)?;
    }
    Ok(obj)
}

/// `Object.freeze` (ECMA-262 §20.1.2.13): primitives pass through unchanged.
pub(super) fn object_freeze_impl<'gc>(
    vm: &mut Interp<'gc>,
    target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !vm.is_object(target)? {
        return Ok(target);
    }
    // A typed array backed by a resizable buffer can never freeze while any
    // element stays exposed — the backing could grow or shrink under the
    // frozen shape — while a zero-length or fixed-backpacking array freezes
    // like any ordinary object (resizable-arraybuffer revision to
    // ECMA-262 §20.1.2.8).
    if vm.typed_freeze_blocked(target)? {
        return Err(vm.type_error("Cannot freeze a typed array backed by a resizable buffer"));
    }
    // ECMA-262 §20.1.2.8 step 3: a false status — typically a proxy whose
    // preventExtensions trap answers false — is a TypeError, not silence.
    if !vm.set_integrity_level(target, true)? {
        return Err(vm.type_error("Cannot freeze object"));
    }
    Ok(target)
}

/// `Object.isFrozen` (ECMA-262 §20.1.2.15).
pub(super) fn object_is_frozen_impl<'gc>(
    vm: &mut Interp<'gc>,
    target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    Ok(Val::bool(vm.test_integrity_level(target, true)?))
}

/// `Object.seal` (ECMA-262 §20.1.2.25).
pub(super) fn object_seal_impl<'gc>(
    vm: &mut Interp<'gc>,
    target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !vm.is_object(target)? {
        return Ok(target);
    }
    if !vm.set_integrity_level(target, false)? {
        return Err(vm.type_error("Cannot seal object"));
    }
    Ok(target)
}

/// `Object.isSealed` (ECMA-262 §20.1.2.27).
pub(super) fn object_is_sealed_impl<'gc>(
    vm: &mut Interp<'gc>,
    target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    Ok(Val::bool(vm.test_integrity_level(target, false)?))
}

/// Spec: ECMA-262 §20.1.2.14 (`Object.hasOwn`). The object is coerced
/// before the key, unlike the prototype method.
pub(super) fn object_has_own<'gc>(
    vm: &mut Interp<'gc>,
    obj: Val<'gc>,
    key: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let obj = vm.to_object(obj)?;
    let key = vm.to_property_key(key)?;
    Ok(Val::bool(vm.own_has(obj, &key)?))
}

/// Spec: ECMA-262 §20.1.3.2. `ToPropertyKey` deliberately runs before
/// `ToObject` so key conversion exceptions are observable even for a nullish receiver.
pub(super) fn object_proto_has_own<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    key: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let key = vm.to_property_key(key)?;
    let obj = vm.to_object(this)?;
    Ok(Val::bool(vm.own_has(obj, &key)?))
}

/// Spec: ECMA-262 §20.1.3.3. A non-object argument returns false before
/// the receiver is coerced; otherwise each `[[Prototype]]` is compared by identity.
pub(super) fn object_is_prototype_of<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    value: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !vm.is_object(value)? {
        return Ok(Val::bool(false));
    }
    let obj = vm.to_object(this)?;
    let mut current = vm.get_prototype(value)?;
    for _ in 0..MAX_PROTOTYPE_HOPS {
        if !vm.is_object(current)? {
            return Ok(Val::bool(false));
        }
        if current.same_object(obj) {
            return Ok(Val::bool(true));
        }
        vm.charge_step()?;
        current = vm.get_prototype(current)?;
    }
    Err(vm.stack_exhausted())
}

/// Spec: ECMA-262 §20.1.3.4. Key conversion precedes receiver coercion,
/// and only the receiver's own descriptor supplies `[[Enumerable]]`.
pub(super) fn object_property_is_enumerable<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    key: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let key = vm.to_property_key(key)?;
    let obj = vm.to_object(this)?;
    Ok(Val::bool(vm.own_property_is_enumerable(obj, &key)?))
}

/// Spec: ECMA-262 §20.1.3.5. This is exactly `Invoke(thisValue, "toString")`;
/// the optional ECMA-402 parameter positions are ignored.
pub(super) fn object_to_locale_string<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let method = vm.get_str(this, "toString")?;
    if !vm.is_callable(method)? {
        return Err(vm.type_error("toString is not a function"));
    }
    vm.call_value(method, this, &[], CallMode::Call)
}

/// Spec: ECMA-262 §20.1.3.8.1 (`get Object.prototype.__proto__`).
pub(super) fn object_proto_get<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let obj = vm.to_object(this)?;
    vm.get_prototype(obj)
}

/// Spec: ECMA-262 §20.1.3.8.2 (`set Object.prototype.__proto__`).
/// `RequireObjectCoercible` is a TypeError only for undefined and null; primitive
/// receivers otherwise ignore the write, as do non-object/non-null prototype values.
pub(super) fn object_proto_set<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    proto: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if vm.is_nullish(this) {
        return Err(vm.type_error("Cannot convert undefined or null to object"));
    }
    if !vm.is_null(proto) && !vm.is_object(proto)? {
        return Ok(Val::undef());
    }
    if !vm.is_object(this)? {
        return Ok(Val::undef());
    }
    vm.set_prototype(this, proto, true)?;
    Ok(Val::undef())
}

/// Spec: ECMA-262 §20.1.3.9.1–2. Receiver coercion and callable validation
/// precede key conversion; the created accessor is enumerable and configurable.
pub(super) fn object_define_accessor<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    key: Val<'gc>,
    func: Val<'gc>,
    getter: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let obj = vm.to_object(this)?;
    if !vm.is_callable(func)? {
        return Err(vm.type_error("Accessor must be a function"));
    }
    let key = vm.to_property_key(key)?;
    vm.define_legacy_accessor(obj, &key, func, getter)?;
    Ok(Val::undef())
}

/// Spec: ECMA-262 §20.1.3.9.3–4. The lookup walks the prototype chain and
/// stops at the first own property, returning undefined for data properties.
pub(super) fn object_lookup_accessor<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    key: Val<'gc>,
    getter: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let obj = vm.to_object(this)?;
    let key = vm.to_property_key(key)?;
    vm.lookup_accessor(obj, &key, getter)
}

/// Spec: ECMA-262 §20.1.2.8 and §6.2.6.4 (`FromPropertyDescriptor`).
pub(super) fn object_get_own_property_descriptor<'gc>(
    vm: &mut Interp<'gc>,
    obj: Val<'gc>,
    key: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let obj = vm.to_object(obj)?;
    let key = vm.to_property_key(key)?;
    let Some(desc) = vm.own_property(obj, &key)? else {
        return Ok(Val::undef());
    };
    vm.property_descriptor_object(&desc)
}

/// Spec: ECMA-262 §20.1.2.10–11 and §20.1.2.11.1 (`GetOwnPropertyKeys`).
pub(super) fn object_get_own_property_keys<'gc>(
    vm: &mut Interp<'gc>,
    obj: Val<'gc>,
    symbols: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let obj = vm.to_object(obj)?;
    let keys = vm.own_property_keys(obj)?;
    let out = vm.new_array()?;
    let mut index = 0u32;
    for key in keys {
        let value = match (key, symbols) {
            (PKey::Sym(id), true) => Some(Val::symbol(id)),
            (PKey::Sym(_), false) => None,
            (PKey::Index(index), false) => Some(vm.new_string(&index.to_string())?),
            (PKey::Str(text), false) => Some(vm.new_string(&text)?),
            (_, true) => None,
        };
        if let Some(value) = value {
            vm.create_data_index(out, index, value)?;
            index = index.saturating_add(1);
        }
    }
    Ok(out)
}

pub(super) fn object_tag<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<String, Fail<'gc>> {
    if vm.is_undefined(this) {
        return Ok("[object Undefined]".to_owned());
    }
    if vm.is_null(this) {
        return Ok("[object Null]".to_owned());
    }
    let obj = vm.to_object(this)?;
    let tag = vm.brand(obj)?;
    Ok(format!("[object {tag}]"))
}
