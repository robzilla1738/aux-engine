use super::*;

pub(super) fn fn_call<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    if !vm.is_callable(this)? {
        return Err(vm.type_error("Function.prototype.call called on non-function"));
    }
    let recv = args.first().copied().unwrap_or_else(Val::undef);
    let rest = if args.is_empty() { &[] } else { &args[1..] };
    vm.call_value(this, recv, rest, CallMode::Call)
}

pub(super) fn fn_apply<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    recv: Val<'gc>,
    arg_array: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !vm.is_callable(this)? {
        return Err(vm.type_error("Function.prototype.apply called on non-function"));
    }
    let mut list = Vec::new();
    if !vm.is_nullish(arg_array) {
        // CreateListFromArrayLike (ECMA-262 §7.3.18 step 2): anything that
        // is neither nullish nor an object is a TypeError before the length
        // read ever happens.
        if !vm.is_object(arg_array)? {
            return Err(vm.type_error("apply argument list is not an object"));
        }
        let len = vm.length_of(arg_array)?;
        let count = value::to_uint32(len);
        for index in 0..count {
            list.push(vm.get_index(arg_array, index)?);
        }
    }
    vm.call_value(this, recv, &list, CallMode::Call)
}

pub(super) fn fn_bind<'gc>(
    vm: &mut Interp<'gc>,
    target: Val<'gc>,
    bound_this: Val<'gc>,
    partial: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    if !vm.is_callable(target)? {
        return Err(vm.type_error("Function.prototype.bind called on non-function"));
    }
    vm.bind_function(target, bound_this, partial)
}

pub(super) fn fn_to_string<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<String, Fail<'gc>> {
    if !vm.is_callable(this)? {
        return Err(vm.type_error("Function.prototype.toString requires a function"));
    }
    // ECMA-262 §20.2.3.5 step 2: a function object with a non-empty
    // `[[SourceText]]` returns that text verbatim — user-defined functions,
    // methods, accessors, arrows, generators, async functions, and class
    // constructors all carry the exact source slice.
    if let Some(text) = vm.function_source(this)? {
        return Ok(text);
    }
    // Steps 3–5: built-ins, bound functions, proxies, and every other
    // callable without source text return an implementation-defined string
    // with NativeFunction syntax.
    Ok(native_function_source(&vm.function_name(this)?))
}

/// `function <accessor?> <name?> ( ) { [native code] }` for a built-in or
/// source-less callable.
///
/// The `name` is only emitted when it keeps the string inside the
/// NativeFunction grammar (ECMA-262 §20.2.3.5 steps 3–5): the legacy RegExp
/// statics are named `get $&` and the like, whose name is not an
/// `IdentifierName`, so it is dropped rather than making the result
/// unparseable as a NativeFunction.
fn native_function_source(name: &str) -> String {
    for accessor in ["get", "set"] {
        let rest = name
            .strip_prefix(accessor)
            .and_then(|rest| rest.strip_prefix(' '));
        if let Some(rest) = rest
            && native_name_ok(rest)
        {
            return format!("function {accessor} {rest}() {{ [native code] }}");
        }
    }
    if native_name_ok(name) {
        format!("function {name}() {{ [native code] }}")
    } else {
        "function () { [native code] }".to_owned()
    }
}

pub(super) fn bound_call<'gc>(
    vm: &mut Interp<'gc>,
    callee: Val<'gc>,
    args: &[Val<'gc>],
    new_target: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    vm.call_bound(callee, args, new_target, construct)
}
