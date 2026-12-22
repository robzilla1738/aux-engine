use super::*;

/// `BigInt(value)` (ECMA-262 §21.2.1.1). Step 1: a `[[Construct]]` attempt
/// is a `TypeError`; the rest is the realm's `bigint_from_value`.
pub(super) fn bigint_ctor_fn<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if construct {
        return Err(vm.type_error("BigInt is not a constructor"));
    }
    let bigint = vm.bigint_from_value(value)?;
    Ok(vm.new_bigint(bigint))
}

/// Spec: ECMA-262 §21.2.3.3. Validate the receiver before coercing the radix.
pub(super) fn bigint_to_string<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    radix: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let primitive = vm.bigint_of(this)?;
    let radix = if vm.is_undefined(radix) {
        10.0
    } else {
        vm.to_integer(radix)?
    };
    if !(2.0..=36.0).contains(&radix) {
        return Err(vm.range_error("BigInt radix must be between 2 and 36"));
    }
    let bigint = vm
        .as_bigint(primitive)
        .ok_or_else(|| host("missing BigInt value"))?;
    vm.new_string(&bigint.to_string_radix(value::to_uint32(radix)))
}

/// `BigInt.asIntN` / `BigInt.asUintN` (ECMA-262 §21.2.2.1–2): `ToIndex` on
/// the width first, then `ToBigInt` on the value (so a Number value is a
/// `TypeError`, unlike through the `BigInt` function itself), then wrap.
pub(super) fn bigint_as_n<'gc>(
    vm: &mut Interp<'gc>,
    bits: Val<'gc>,
    value: Val<'gc>,
    signed: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let bits = vm.to_index(bits)?;
    let bigint = vm.to_bigint(value)?;
    let wrapped = if signed {
        bigint.as_int_n(bits)
    } else {
        bigint.as_uint_n(bits)
    };
    match wrapped {
        Ok(wrapped) => Ok(vm.new_bigint(wrapped)),
        Err(_) => Err(vm.range_error("Maximum BigInt size exceeded")),
    }
}

/// Spec: ECMA-262 §21.2.1 and §21.2.2.1–2.
pub(super) fn make_bigint_ctor<'gc>(
    scope: &mut GcScope<'gc>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let bigint_ctor = make_fn(scope, "BigInt", 1, N_BIGINT, function_proto, true)?;
    let as_int_n = make_fn(scope, "asIntN", 2, N_BIGINT_AS_INT_N, function_proto, false)?;
    let as_uint_n = make_fn(
        scope,
        "asUintN",
        2,
        N_BIGINT_AS_UINT_N,
        function_proto,
        false,
    )?;
    def_gc(scope, bigint_ctor, "asIntN", as_int_n, true, false, true)?;
    def_gc(scope, bigint_ctor, "asUintN", as_uint_n, true, false, true)?;
    Ok(bigint_ctor)
}

/// Spec: ECMA-262 §21.2.2.3 and §21.2.3.
pub(super) fn install_bigint_prototype<'gc>(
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
    def_gc(scope, proto, "constructor", ctor, true, false, true)?;
    install(
        scope,
        proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "toLocaleString",
                id: N_BIGINT_TO_LOCALE_STRING,
                length: 0,
            },
            Method {
                name: "toString",
                id: N_BIGINT_TO_STRING,
                length: 0,
            },
            Method {
                name: "valueOf",
                id: N_BIGINT_VALUE_OF,
                length: 0,
            },
        ],
    )?;
    let tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_STRING);
        cell.set_extensible(false);
        cell.assign_text("BigInt");
        cell.set_proto(token.field(string_proto));
        cell
    })?;
    def_gc_key(
        scope,
        proto,
        Key::Sym(SYM_TO_STRING_TAG),
        tag,
        false,
        false,
        true,
    )?;
    Ok(proto)
}

/// Recover the intrinsic when restoring a snapshot written before it had a root.
pub(crate) fn restore_bigint_prototype(
    scope: &mut GcScope<'_>,
) -> Result<Option<Root<JsCell>>, GcError> {
    match scope.handle_from_named_root::<JsCell>(BIGINT_PROTO_ROOT) {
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
            matches!(&prop.key, Key::Str(name) if name == "BigInt") && !prop.accessor
        });
    let existing = slot
        .map(|index| scope.read_field(global, |cell| &cell.props()[index].value.edge))
        .transpose()?
        .flatten();
    let ctor = match existing {
        Some(ctor) if scope.get(ctor)?.native_id() == N_BIGINT => ctor,
        _ => make_bigint_ctor(scope, function_proto)?,
    };
    let proto = install_bigint_prototype(scope, ctor, object_proto, string_proto, function_proto)?;
    Ok(Some(scope.root(proto)?))
}
