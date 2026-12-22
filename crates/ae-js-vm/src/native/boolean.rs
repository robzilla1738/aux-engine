use super::*;

pub(super) fn bool_ctor<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
    construct: bool,
    new_target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let bit = vm.to_boolean(value)?;
    if construct {
        let obj = vm.new_bool_box(bit)?;
        apply_new_target(vm, obj, new_target)
    } else {
        Ok(Val::bool(bit))
    }
}
