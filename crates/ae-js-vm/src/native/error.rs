use super::*;

pub(super) fn error_ctor<'gc>(
    vm: &mut Interp<'gc>,
    proto: Gc<'gc, JsCell>,
    name: &str,
    message: Val<'gc>,
    options: Val<'gc>,
    new_target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let text = if vm.is_undefined(message) {
        String::new()
    } else {
        vm.to_string(message)?
    };
    let err = vm.make_error(proto, name, &text)?;
    if vm.is_undefined(message) {
        // ECMA-262 §20.5.1.1: the own `message` property exists only when
        // construction received a message argument — otherwise the instance
        // inherits the prototype's.
        vm.delete(err, PKey::Str("message".into()), false)?;
    }
    // error-cause: an object options argument contributes a non-enumerable
    // own `cause` property when it carries one (ECMA-262 §20.5.1.1).
    vm.install_error_cause(err, options)?;
    apply_new_target(vm, err, new_target)
}

pub(super) fn error_to_string<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !vm.is_object(this)? {
        return Err(vm.type_error("Error.prototype.toString requires an object"));
    }
    let name = vm.get_str(this, "name")?;
    let name = if vm.is_undefined(name) {
        "Error".to_owned()
    } else {
        vm.to_string(name)?
    };
    let message = vm.get_str(this, "message")?;
    let message = if vm.is_undefined(message) {
        String::new()
    } else {
        vm.to_string(message)?
    };
    let text = if name.is_empty() {
        message
    } else if message.is_empty() {
        name
    } else {
        format!("{name}: {message}")
    };
    vm.new_string(&text)
}
