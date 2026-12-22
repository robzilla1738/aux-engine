use super::*;

pub(super) fn regexp_ctor<'gc>(
    vm: &mut Interp<'gc>,
    callee: Val<'gc>,
    pattern: Val<'gc>,
    flags: Val<'gc>,
    new_target: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    // ECMA-262 §22.2.4.1: `IsRegExp` decides the whole shape of the
    // conversion, and for a RegExp-like object the source (plus flags, when
    // the second argument is absent) arrives through ordinary property reads
    // so user getters run in spec order.
    let pattern_is_regexp = vm.is_regexp_spec(pattern)?;
    // Step 2.b: a call with no `new.target` whose pattern names this very
    // constructor answers the argument itself, so `RegExp(re) === re`.
    if !construct && pattern_is_regexp && vm.is_undefined(flags) {
        let pattern_ctor = vm.get_str(pattern, "constructor")?;
        if vm.same_value(pattern_ctor, callee)? {
            return Ok(pattern);
        }
    }
    let (source, flag) = if pattern_is_regexp {
        let source_val = vm.get_str(pattern, "source")?;
        let source = vm.to_string(source_val)?;
        let flag = if vm.is_undefined(flags) {
            let flags_val = vm.get_str(pattern, "flags")?;
            vm.to_string(flags_val)?
        } else {
            vm.to_string(flags)?
        };
        (source, flag)
    } else {
        let source = if vm.is_undefined(pattern) {
            String::new()
        } else {
            vm.to_string(pattern)?
        };
        let flag = if vm.is_undefined(flags) {
            String::new()
        } else {
            vm.to_string(flags)?
        };
        (source, flag)
    };
    let made = vm.new_regexp(&source, &flag)?;
    // ECMA-262 §B.2.5.1: `compile` rejects subclass instances. A divergent
    // `new.target` is the subclass (or a `Reflect.construct` target).
    if vm.is_object(new_target)? && new_target.cell() != callee.cell() {
        vm.mark_regexp_subclass(made)?;
    }
    // OrdinaryCreateFromConstructor: subclassed construction receives its
    // prototype from newTarget.prototype — a `class R extends RegExp`
    // instance must chain through R.prototype so subclass methods resolve.
    apply_new_target(vm, made, new_target)
}

/// `RegExp.prototype.test` (ECMA-262 §22.2.6.14): the match itself goes through
/// the overridable `RegExpExec`, so an own `exec` decides the answer.
pub(super) fn regexp_test<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    text: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    vm.with_native_roots(|vm| {
        let this_root = vm.root_native(this);
        let text_val = vm.coerce_primitive_string(text)?;
        let found = vm.regexp_exec_abstract_val(this_root.get(vm), text_val)?;
        Ok(Val::bool(!vm.is_null(found)))
    })
}

pub(super) fn regexp_exec_builtin<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    text: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    vm.with_native_roots(|vm| {
        let this_root = vm.root_native(this);
        let text_val = vm.coerce_primitive_string(text)?;
        let text_root = vm.root_native(text_val);
        let has_indices = vm.regexp_flags(this_root.get(vm))?.contains('d');
        match vm.regexp_test_val(this_root.get(vm), text_root.get(vm))? {
            None => Ok(Val::null()),
            Some(found) => vm.regexp_result_flagged_val(text_root.get(vm), &found, has_indices),
        }
    })
}

pub(super) fn regexp_to_string<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    // ECMA-262 §22.2.6.13: both components arrive through the observable
    // `source` and `flags` properties — the flags getter emits them in
    // canonical order and user overrides may lie or throw.
    if !vm.is_object(this)? {
        return Err(vm.type_error("RegExp.prototype.toString requires an object"));
    }
    let source_val = vm.get_str(this, "source")?;
    let source = vm.string_units(source_val)?;
    let flags_val = vm.get_str(this, "flags")?;
    let flags = vm.string_units(flags_val)?;
    let mut text = Vec::with_capacity(source.len().saturating_add(flags.len()).saturating_add(2));
    text.push(u16::from(b'/'));
    text.extend(source);
    text.push(u16::from(b'/'));
    text.extend(flags);
    vm.new_string_units(&text)
}
