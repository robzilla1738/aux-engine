use super::*;

pub(super) fn install_promise<'gc>(
    scope: &mut GcScope<'gc>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(Gc<'gc, JsCell>, Gc<'gc, JsCell>), GcError> {
    let proto = ordinary(scope)?;
    set_proto(scope, proto, object_proto)?;
    let promise_ctor = ctor(scope, "Promise", 1, N_PROMISE, function_proto, proto)?;
    install(
        scope,
        proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "then",
                id: N_PROMISE_THEN,
                length: 2,
            },
            Method {
                name: "catch",
                id: N_PROMISE_CATCH,
                length: 1,
            },
            Method {
                name: "finally",
                id: N_PROMISE_FINALLY,
                length: 1,
            },
        ],
    )?;
    let resolve = make_fn(
        scope,
        "resolve",
        1,
        N_PROMISE_RESOLVE,
        function_proto,
        false,
    )?;
    let reject = make_fn(scope, "reject", 1, N_PROMISE_REJECT, function_proto, false)?;
    def_gc(scope, promise_ctor, "resolve", resolve, true, false, true)?;
    def_gc(scope, promise_ctor, "reject", reject, true, false, true)?;
    // Spec: ECMA-262 §27.2.4.10 (`get Promise[%Symbol.species%]`). The
    // constructor owns a configurable, non-enumerable getter that returns its
    // receiver.
    let species = make_fn(
        scope,
        "get [Symbol.species]",
        0,
        N_PROMISE_SPECIES,
        function_proto,
        false,
    )?;
    def_accessor_pair_key(
        scope,
        promise_ctor,
        Key::Sym(SYM_SPECIES),
        Some(species),
        None,
    )?;
    for (name, id, length) in [
        ("all", N_PROMISE_ALL, 1),
        ("allKeyed", N_PROMISE_ALL_KEYED, 1),
        ("allSettledKeyed", N_PROMISE_ALL_SETTLED_KEYED, 1),
        ("allSettled", N_PROMISE_ALLSETTLED, 1),
        ("any", N_PROMISE_ANY, 1),
        ("race", N_PROMISE_RACE, 1),
        ("try", N_PROMISE_TRY, 1),
        ("withResolvers", N_PROMISE_WITHRESOLVERS, 0),
    ] {
        let method = make_fn(scope, name, length, id, function_proto, false)?;
        def_gc(scope, promise_ctor, name, method, true, false, true)?;
    }
    def_brand(scope, proto, string_proto, "Promise")?;
    Ok((proto, promise_ctor))
}

/// Recover Promise intrinsics when restoring a snapshot written before they had roots.
/// The constructor and prototype are recreated with stable native ids; because a
/// pre-Promise image cannot contain a native `%Promise%`, any prior user binding named
/// `Promise` is replaced by the intrinsic just as a fresh realm binding would be.
type PromiseRoots = (Root<JsCell>, Root<JsCell>);

pub(crate) fn restore_promise_intrinsics(
    scope: &mut GcScope<'_>,
) -> Result<Option<PromiseRoots>, GcError> {
    match scope.handle_from_named_root::<JsCell>("promise.proto") {
        Ok(_) => return Ok(None),
        Err(GcError::InvalidRoot) => {}
        Err(err) => return Err(err),
    }
    let global = scope.handle_from_named_root::<JsCell>("global")?;
    let object_proto = scope.handle_from_named_root::<JsCell>("object.proto")?;
    let string_proto = scope.handle_from_named_root::<JsCell>("string.proto")?;
    let function_proto = scope.handle_from_named_root::<JsCell>("function.proto")?;
    let (proto, ctor) = install_promise(scope, object_proto, string_proto, function_proto)?;
    mutate(scope, global, |cell, token| {
        if let Some(prop) = cell
            .props_mut()
            .iter_mut()
            .find(|prop| matches!(&prop.key, Key::Str(name) if name == "Promise"))
        {
            prop.accessor = false;
            prop.value.imm = value::heap_bits(ctor.compressed().raw());
            prop.value.edge = token.field(ctor);
            prop.getter = ae_gc::GcField::null();
            prop.setter = ae_gc::GcField::null();
            prop.writable = true;
            prop.enumerable = false;
            prop.configurable = true;
        } else {
            let mut prop = Prop::data(
                Key::Str("Promise".into()),
                value::heap_bits(ctor.compressed().raw()),
            );
            prop.value.edge = token.field(ctor);
            prop.writable = true;
            prop.enumerable = false;
            prop.configurable = true;
            cell.push_prop(prop);
        }
    })?;
    Ok(Some((scope.root(proto)?, scope.root(ctor)?)))
}
