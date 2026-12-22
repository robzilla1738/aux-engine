use super::*;

pub(super) fn symbol_ctor<'gc>(
    vm: &mut Interp<'gc>,
    desc: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if construct {
        return Err(vm.type_error("Symbol is not a constructor"));
    }
    let text = if vm.is_undefined(desc) {
        None
    } else {
        Some(vm.to_string(desc)?)
    };
    Ok(vm.new_symbol(text))
}

/// Spec: ECMA-262 §20.4.3.3. `SymbolDescriptiveString` uses the
/// immutable description and never invokes user conversion.
pub(super) fn symbol_to_string<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let symbol = vm.symbol_of(this)?;
    let Some(id) = vm.symbol_id(symbol) else {
        return Err(host("missing Symbol value"));
    };
    let text = format!("Symbol({})", vm.symbol_description(id).unwrap_or_default());
    vm.new_string(&text)
}

/// Spec: ECMA-262 §20.4.3.2 (`get Symbol.prototype.description`).
pub(super) fn symbol_description<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let symbol = vm.symbol_of(this)?;
    let Some(id) = vm.symbol_id(symbol) else {
        return Err(host("missing Symbol value"));
    };
    match vm.symbol_description(id) {
        Some(text) => vm.new_string(&text),
        None => Ok(Val::undef()),
    }
}

pub(super) fn symbol_for<'gc>(vm: &mut Interp<'gc>, key: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let key = vm.to_string(key)?;
    Ok(vm.symbol_for(&key))
}

pub(super) fn symbol_key_for<'gc>(
    vm: &mut Interp<'gc>,
    sym: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let Some(id) = vm.symbol_id(sym) else {
        return Err(vm.type_error("Symbol.keyFor requires a symbol"));
    };
    match vm.symbol_key(id) {
        Some(text) => vm.new_string(&text),
        None => Ok(Val::undef()),
    }
}

/// Spec: ECMA-262 §20.4.2.3, §20.4.3, and §20.4.3.3.1.
/// The prototype object is ordinary; primitive Symbols carry the immutable
/// description in the realm symbol table and boxed Symbols carry the symbol id.
pub(super) fn install_symbol_prototype<'gc>(
    scope: &mut GcScope<'gc>,
    ctor: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let proto = ordinary(scope)?;
    set_proto(scope, proto, object_proto)?;
    if !scope
        .get(ctor)?
        .props()
        .iter()
        .any(|prop| matches!(&prop.key, Key::Str(name) if name == "prototype"))
    {
        def_gc(scope, ctor, "prototype", proto, false, false, false)?;
    }
    if !scope
        .get(proto)?
        .props()
        .iter()
        .any(|prop| matches!(&prop.key, Key::Str(name) if name == "constructor"))
    {
        def_gc(scope, proto, "constructor", ctor, true, false, true)?;
    }
    install(
        scope,
        proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "toString",
                id: N_SYM_TO_STRING,
                length: 0,
            },
            Method {
                name: "valueOf",
                id: N_SYM_VALUE_OF,
                length: 0,
            },
        ],
    )?;
    def_accessor(
        scope,
        proto,
        "description",
        N_SYM_DESCRIPTION,
        function_proto,
    )?;
    let to_primitive = make_fn(
        scope,
        "[Symbol.toPrimitive]",
        1,
        N_SYM_TO_PRIMITIVE,
        function_proto,
        false,
    )?;
    // ECMA-262 §19.4.3.4: the Symbol prototype's @@toPrimitive is
    // non-writable, unlike the writable symbol-keyed methods def_sym serves.
    def_gc_key(
        scope,
        proto,
        Key::Sym(SYM_TO_PRIMITIVE),
        to_primitive,
        false,
        false,
        true,
    )?;
    def_brand(scope, proto, string_proto, "Symbol")?;
    Ok(proto)
}

/// Recover the Symbol intrinsic when restoring a snapshot written before it had a root.
pub(crate) fn restore_symbol_prototype(
    scope: &mut GcScope<'_>,
) -> Result<Option<Root<JsCell>>, GcError> {
    match scope.handle_from_named_root::<JsCell>(SYMBOL_PROTO_ROOT) {
        Ok(_) => return Ok(None),
        Err(GcError::InvalidRoot) => {}
        Err(err) => return Err(err),
    }
    let global = scope.handle_from_named_root::<JsCell>("global")?;
    let object_proto = scope.handle_from_named_root::<JsCell>("object.proto")?;
    let string_proto = scope.handle_from_named_root::<JsCell>("string.proto")?;
    let function_proto = scope.handle_from_named_root::<JsCell>("function.proto")?;
    let slot =
        scope.get(global)?.props().iter().position(|prop| {
            matches!(&prop.key, Key::Str(name) if name == "Symbol") && !prop.accessor
        });
    let existing = slot
        .map(|index| scope.read_field(global, |cell| &cell.props()[index].value.edge))
        .transpose()?
        .flatten();
    let ctor = match existing {
        Some(ctor) if scope.get(ctor)?.native_id() == N_SYMBOL => ctor,
        _ => make_fn(scope, "Symbol", 0, N_SYMBOL, function_proto, false)?,
    };
    let proto = install_symbol_prototype(scope, ctor, object_proto, string_proto, function_proto)?;
    Ok(Some(scope.root(proto)?))
}
