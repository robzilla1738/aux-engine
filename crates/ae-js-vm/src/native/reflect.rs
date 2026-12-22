use super::*;

fn reflect_target<'gc>(vm: &mut Interp<'gc>, target: Val<'gc>) -> Result<(), Fail<'gc>> {
    if vm.is_object(target)? {
        Ok(())
    } else {
        Err(vm.type_error("Reflect target must be an object"))
    }
}

/// `CreateListFromArrayLike` for the Reflect argument-list object.
fn reflect_list<'gc>(vm: &mut Interp<'gc>, args: Val<'gc>) -> Result<Vec<Val<'gc>>, Fail<'gc>> {
    if !vm.is_object(args)? {
        return Err(vm.type_error("CreateListFromArrayLike called on non-object"));
    }
    let length = vm.length_of(args)?.clamp(0.0, 4_294_967_295.0) as u32;
    let mut list = Vec::new();
    for index in 0..length {
        list.push(vm.get_index(args, index)?);
    }
    Ok(list)
}

pub(super) fn reflect_apply<'gc>(
    vm: &mut Interp<'gc>,
    target: Val<'gc>,
    this_arg: Val<'gc>,
    args: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !vm.is_callable(target)? {
        return Err(vm.type_error("Reflect.apply target must be callable"));
    }
    let list = reflect_list(vm, args)?;
    vm.call_value(target, this_arg, &list, CallMode::Call)
}

pub(super) fn reflect_construct<'gc>(
    vm: &mut Interp<'gc>,
    target: Val<'gc>,
    args: Val<'gc>,
    new_target: Val<'gc>,
    has_new_target: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !vm.is_constructor(target)? {
        return Err(vm.type_error("Reflect.construct target must be a constructor"));
    }
    let new_target = if has_new_target { new_target } else { target };
    if !vm.is_constructor(new_target)? {
        return Err(vm.type_error("Reflect.construct newTarget must be a constructor"));
    }
    let list = reflect_list(vm, args)?;
    vm.construct_with_new_target(target, list, new_target)
}

pub(super) fn reflect_define_property<'gc>(
    vm: &mut Interp<'gc>,
    target: Val<'gc>,
    key: Val<'gc>,
    attrs: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    reflect_target(vm, target)?;
    let key = vm.val_key(key)?;
    let desc = vm.property_descriptor(attrs)?;
    Ok(Val::bool(vm.define_own_property(target, &key, desc)?))
}

pub(super) fn reflect_delete_property<'gc>(
    vm: &mut Interp<'gc>,
    target: Val<'gc>,
    key: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    reflect_target(vm, target)?;
    let key = vm.val_key(key)?;
    vm.delete(target, key, false).map(Val::bool)
}

pub(super) fn reflect_get<'gc>(
    vm: &mut Interp<'gc>,
    target: Val<'gc>,
    key: Val<'gc>,
    receiver: Val<'gc>,
    has_receiver: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    reflect_target(vm, target)?;
    let key = vm.val_key(key)?;
    vm.get(target, key, if has_receiver { receiver } else { target })
}

pub(super) fn reflect_get_own_descriptor<'gc>(
    vm: &mut Interp<'gc>,
    target: Val<'gc>,
    key: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    reflect_target(vm, target)?;
    let key = vm.val_key(key)?;
    let Some(desc) = vm.own_property(target, &key)? else {
        return Ok(Val::undef());
    };
    descriptor_object(vm, desc)
}

pub(super) fn reflect_get_prototype<'gc>(
    vm: &mut Interp<'gc>,
    target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    reflect_target(vm, target)?;
    vm.get_prototype(target)
}

pub(super) fn reflect_has<'gc>(
    vm: &mut Interp<'gc>,
    target: Val<'gc>,
    key: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    reflect_target(vm, target)?;
    let key = vm.val_key(key)?;
    vm.has(target, &key).map(Val::bool)
}

pub(super) fn reflect_is_extensible<'gc>(
    vm: &mut Interp<'gc>,
    target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    reflect_target(vm, target)?;
    vm.extensible(target).map(Val::bool)
}

pub(super) fn reflect_own_keys<'gc>(
    vm: &mut Interp<'gc>,
    target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    reflect_target(vm, target)?;
    let keys = vm.own_property_keys(target)?;
    let array = vm.new_array()?;
    for (index, key) in keys.iter().enumerate() {
        let index = u32::try_from(index).map_err(|_| host("ownKeys length overflow"))?;
        let value = vm.key_value(key)?;
        vm.create_data_index(array, index, value)?;
    }
    Ok(array)
}

pub(super) fn reflect_prevent_extensions<'gc>(
    vm: &mut Interp<'gc>,
    target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    reflect_target(vm, target)?;
    vm.prevent_extensions(target).map(Val::bool)
}

pub(super) fn reflect_set<'gc>(
    vm: &mut Interp<'gc>,
    target: Val<'gc>,
    key: Val<'gc>,
    value: Val<'gc>,
    receiver: Val<'gc>,
    has_receiver: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    reflect_target(vm, target)?;
    let key = vm.val_key(key)?;
    vm.set_property_status(
        target,
        key,
        value,
        if has_receiver { receiver } else { target },
    )
    .map(Val::bool)
}

pub(super) fn reflect_set_prototype<'gc>(
    vm: &mut Interp<'gc>,
    target: Val<'gc>,
    proto: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    reflect_target(vm, target)?;
    if !vm.is_null(proto) && !vm.is_object(proto)? {
        return Err(vm.type_error("Object prototype may only be an Object or null"));
    }
    vm.set_prototype_status(target, proto).map(Val::bool)
}
