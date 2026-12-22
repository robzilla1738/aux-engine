use super::*;

/// Recovers `%AsyncFunction%` intrinsics in snapshots written before they had
/// roots. `Ok(None)` means the image already carries the roots.
type AsyncFunctionRoots = (Root<JsCell>, Root<JsCell>);

pub(crate) fn restore_async_function_intrinsics(
    scope: &mut GcScope<'_>,
) -> Result<Option<AsyncFunctionRoots>, GcError> {
    match scope.handle_from_named_root::<JsCell>("async.function.proto") {
        Ok(_) => return Ok(None),
        Err(GcError::InvalidRoot) => {}
        Err(err) => return Err(err),
    }
    let global = scope.handle_from_named_root::<JsCell>("global")?;
    let string_proto = scope.handle_from_named_root::<JsCell>("string.proto")?;
    let function_proto = scope.handle_from_named_root::<JsCell>("function.proto")?;
    let slot = scope.get(global)?.props.iter().position(|prop| {
        matches!(&prop.key, Key::Str(name) if name == "Function") && !prop.accessor
    });
    let existing = slot
        .map(|index| scope.read_field(global, |cell| &cell.props[index].value.edge))
        .transpose()?
        .flatten();
    let function_ctor = match existing {
        Some(ctor) if scope.get(ctor)?.native_id == N_FUNCTION => ctor,
        _ => function_proto,
    };
    let (proto, ctor) =
        install_async_function_intrinsics(scope, function_proto, function_ctor, string_proto)?;
    Ok(Some((scope.root(proto)?, scope.root(ctor)?)))
}

/// Spec: ECMA-262 §20.5.7. Restores the `%AggregateError.prototype%` root and
/// the constructor binding for snapshots written before the constructor was
/// installed, mirroring the promise restore path. `Ok(None)` means the realm
/// already carries the root.
pub(crate) fn restore_aggregate_error_intrinsics(
    scope: &mut GcScope<'_>,
) -> Result<Option<Root<JsCell>>, GcError> {
    match scope.handle_from_named_root::<JsCell>("aggregate.error.proto") {
        Ok(_) => return Ok(None),
        Err(GcError::InvalidRoot) => {}
        Err(err) => return Err(err),
    }
    let global = scope.handle_from_named_root::<JsCell>("global")?;
    let error_proto = scope.handle_from_named_root::<JsCell>("error.proto")?;
    let string_proto = scope.handle_from_named_root::<JsCell>("string.proto")?;
    let error_ctor = scope.handle_from_named_root::<JsCell>("error.ctor")?;
    let proto = blank(scope, KIND_ERROR)?;
    set_proto(scope, proto, error_proto)?;
    def_str(
        scope,
        proto,
        string_proto,
        "name",
        "AggregateError",
        true,
        false,
        true,
    )?;
    def_str(scope, proto, string_proto, "message", "", true, false, true)?;
    let ctor = ctor(
        scope,
        "AggregateError",
        2,
        N_AGGREGATE_ERROR,
        error_ctor,
        proto,
    )?;
    mutate(scope, global, |cell, token| {
        if let Some(prop) = cell
            .props
            .iter_mut()
            .find(|prop| matches!(&prop.key, Key::Str(name) if name == "AggregateError"))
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
                Key::Str("AggregateError".into()),
                value::heap_bits(ctor.compressed().raw()),
            );
            prop.value.edge = token.field(ctor);
            prop.writable = true;
            prop.enumerable = false;
            prop.configurable = true;
            cell.push_prop(prop);
        }
    })?;
    Ok(Some(scope.root(proto)?))
}

/// ECMA-262 §27.7. The constructor is intentionally not a global binding; it is
/// reached through async function instances. Dynamic source compilation is a
/// separate eval capability, so invocation remains an explicit capability error.
/// %GeneratorPrototype% (ECMA-262 §27.3.1): the shared prototype of every
/// generator object, carrying `next` / `return` / `throw` and the iterator
/// identity. Its own prototype chain reaches `Object.prototype` through
/// %IteratorPrototype% once that object exists; the ordinary-object fallback
/// keeps the chain correct for the methods test262 exercises.
pub(crate) struct GenIntrinsics<'gc> {
    pub proto: Gc<'gc, JsCell>,
    pub fn_proto: Gc<'gc, JsCell>,
    pub ctor: Gc<'gc, JsCell>,
    pub iterator_proto: Gc<'gc, JsCell>,
}

pub(crate) struct IteratorIntrinsics<'gc> {
    pub ctor: Gc<'gc, JsCell>,
    pub helper_proto: Gc<'gc, JsCell>,
}

/// ECMA-262 §27.1.2–27.1.4 (iterator helpers): %Iterator% is an abstract
/// constructor whose `.prototype` IS the shared %IteratorPrototype% root;
/// helper methods live on that root so every iterator inherits them.
/// %IteratorHelperPrototype% carries the unified `next`/`return` natives and
/// chains to the root.
pub(super) fn install_iterator_intrinsics<'gc>(
    scope: &mut GcScope<'gc>,
    iterator_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
) -> Result<IteratorIntrinsics<'gc>, GcError> {
    // Helper methods on the shared root — every iterator inherits them.
    for (name, id, length) in [
        ("map", N_ITER_MAP, 1),
        ("filter", N_ITER_FILTER, 1),
        ("take", N_ITER_TAKE, 1),
        ("drop", N_ITER_DROP, 1),
        ("flatMap", N_ITER_FLATMAP, 1),
        ("includes", N_ITER_INCLUDES, 1),
        ("join", N_ITER_JOIN, 1),
        ("chunks", N_ITER_CHUNKS, 1),
        ("windows", N_ITER_WINDOWS, 1),
        ("reduce", N_ITER_REDUCE, 1),
        ("forEach", N_ITER_FOREACH, 1),
        ("some", N_ITER_SOME, 1),
        ("every", N_ITER_EVERY, 1),
        ("find", N_ITER_FIND, 1),
        ("toArray", N_ITER_TOARRAY, 0),
    ] {
        let func = make_fn(scope, name, length, id, function_proto, false)?;
        def_gc(scope, iterator_proto, name, func, true, false, true)?;
    }

    // %IteratorPrototype%.constructor and @@toStringTag are accessor pairs:
    // the getters return %Iterator% and the constant tag, the setters apply
    // SetterThatIgnoresPrototypeProperties against the home object
    // (ECMA-262 §27.1.3.1, §27.1.3.14).
    let ctor_get = make_fn(
        scope,
        "get constructor",
        0,
        N_ITER_CTOR_GET,
        function_proto,
        false,
    )?;
    let ctor_set = make_fn(
        scope,
        "set constructor",
        1,
        N_ITER_CTOR_SET,
        function_proto,
        false,
    )?;
    def_accessor_pair_key(
        scope,
        iterator_proto,
        Key::Str("constructor".into()),
        Some(ctor_get),
        Some(ctor_set),
    )?;
    let tag_get = make_fn(
        scope,
        "get [Symbol.toStringTag]",
        0,
        N_ITER_TAG_GET,
        function_proto,
        false,
    )?;
    let tag_set = make_fn(
        scope,
        "set [Symbol.toStringTag]",
        1,
        N_ITER_TAG_SET,
        function_proto,
        false,
    )?;
    def_accessor_pair_key(
        scope,
        iterator_proto,
        Key::Sym(SYM_TO_STRING_TAG),
        Some(tag_get),
        Some(tag_set),
    )?;
    let iter_dispose = make_fn(
        scope,
        "[Symbol.dispose]",
        0,
        N_ITER_DISPOSE,
        function_proto,
        false,
    )?;
    def_sym(scope, iterator_proto, SYM_DISPOSE, iter_dispose)?;
    // %IteratorHelperPrototype% — §27.1.3.1.
    let helper_proto = ordinary(scope)?;
    set_proto(scope, helper_proto, iterator_proto)?;
    let hnext = make_fn(scope, "next", 0, N_ITER_HELPER_NEXT, function_proto, false)?;
    def_gc(scope, helper_proto, "next", hnext, true, false, true)?;
    let hret = make_fn(
        scope,
        "return",
        0,
        N_ITER_HELPER_RETURN,
        function_proto,
        false,
    )?;
    def_gc(scope, helper_proto, "return", hret, true, false, true)?;
    let htag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_STRING);
        cell.extensible = false;
        "Iterator Helper".clone_into(&mut cell.text);
        cell.proto = token.field(string_proto);
        cell
    })?;
    def_gc_key(
        scope,
        helper_proto,
        Key::Sym(SYM_TO_STRING_TAG),
        htag,
        false,
        false,
        true,
    )?;

    // %Iterator% — abstract constructor (§27.1.2.1): calling or constructing
    // with new.target === %Iterator% throws; subclassing is the use case.
    let ctor = make_fn(scope, "Iterator", 0, N_ITERATOR_CTOR, function_proto, true)?;
    def_gc(
        scope,
        ctor,
        "prototype",
        iterator_proto,
        false,
        false,
        false,
    )?;
    // `%IteratorPrototype%.constructor` is the accessor pair installed above,
    // so no data property may follow it here.
    let from = make_fn(scope, "from", 1, N_ITERATOR_FROM, function_proto, false)?;
    let concat = make_fn(scope, "concat", 0, N_ITERATOR_CONCAT, function_proto, false)?;
    def_gc(scope, ctor, "concat", concat, true, false, true)?;
    let zip = make_fn(scope, "zip", 1, N_ITERATOR_ZIP, function_proto, false)?;
    def_gc(scope, ctor, "zip", zip, true, false, true)?;
    let zip_keyed = make_fn(
        scope,
        "zipKeyed",
        1,
        N_ITERATOR_ZIP_KEYED,
        function_proto,
        false,
    )?;
    def_gc(scope, ctor, "zipKeyed", zip_keyed, true, false, true)?;
    def_gc(scope, ctor, "from", from, true, false, true)?;
    Ok(IteratorIntrinsics { ctor, helper_proto })
}

pub(super) fn install_generator_intrinsics<'gc>(
    scope: &mut GcScope<'gc>,
    object_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    function_ctor: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
) -> Result<GenIntrinsics<'gc>, GcError> {
    // Spec chain (ECMA-262 §27.2.1, §27.3.2, §27.3.3):
    //   generator object      -> the function's own `prototype` property
    //                            (fallback %GeneratorFunction.prototype.prototype%)
    //   %Generator%           -> %IteratorPrototype% -> %Object.prototype%
    //   generator functions   -> %GeneratorFunction.prototype% -> %Function.prototype%
    //   %GeneratorFunction%   -> %Function% (the constructor itself)
    let iterator_proto = ordinary(scope)?;
    set_proto(scope, iterator_proto, object_proto)?;
    let iter_identity = make_fn(
        scope,
        "[Symbol.iterator]",
        0,
        N_ITER_IDENTITY,
        function_proto,
        false,
    )?;
    let _ = iter_identity;
    def_sym(scope, iterator_proto, SYM_ITERATOR, iter_identity)?;

    let proto = ordinary(scope)?;
    set_proto(scope, proto, iterator_proto)?;
    let next = make_fn(scope, "next", 1, N_GEN_NEXT, function_proto, false)?;
    def_gc(scope, proto, "next", next, true, false, true)?;
    let r#return = make_fn(scope, "return", 1, N_GEN_RETURN, function_proto, false)?;
    def_gc(scope, proto, "return", r#return, true, false, true)?;
    let throw = make_fn(scope, "throw", 1, N_GEN_THROW, function_proto, false)?;
    def_gc(scope, proto, "throw", throw, true, false, true)?;
    let iter = make_fn(
        scope,
        "[Symbol.iterator]",
        0,
        N_ITER_IDENTITY,
        function_proto,
        false,
    )?;
    def_sym(scope, proto, SYM_ITERATOR, iter)?;
    let tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_STRING);
        cell.extensible = false;
        "Generator".clone_into(&mut cell.text);
        cell.proto = token.field(string_proto);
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

    // %GeneratorFunction.prototype% — an ordinary object (not callable) whose
    // proto is %Function.prototype% (ECMA-262 §27.3.2.1).
    let fn_proto = ordinary(scope)?;
    set_proto(scope, fn_proto, function_proto)?;
    def_gc(scope, fn_proto, "prototype", proto, false, false, true)?;
    let fn_tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_STRING);
        cell.extensible = false;
        "GeneratorFunction".clone_into(&mut cell.text);
        cell.proto = token.field(string_proto);
        cell
    })?;
    def_gc_key(
        scope,
        fn_proto,
        Key::Sym(SYM_TO_STRING_TAG),
        fn_tag,
        false,
        false,
        true,
    )?;
    // %Generator%.constructor is %GeneratorFunction.prototype%, non-enumerable.
    def_gc(scope, proto, "constructor", fn_proto, false, false, true)?;

    // %GeneratorFunction% — a constructor object whose own proto is %Function%.
    let ctor = make_fn(
        scope,
        "GeneratorFunction",
        1,
        N_GEN_FUNCTION,
        function_ctor,
        true,
    )?;
    def_gc(scope, ctor, "prototype", fn_proto, false, false, false)?;
    def_gc(scope, fn_proto, "constructor", ctor, false, false, true)?;

    Ok(GenIntrinsics {
        proto,
        fn_proto,
        ctor,
        iterator_proto,
    })
}

pub(crate) struct AsyncGenIntrinsics<'gc> {
    pub proto: Gc<'gc, JsCell>,
    pub fn_proto: Gc<'gc, JsCell>,
    pub ctor: Gc<'gc, JsCell>,
}

pub(super) fn install_async_generator_intrinsics<'gc>(
    scope: &mut GcScope<'gc>,
    function_proto: Gc<'gc, JsCell>,
    function_ctor: Gc<'gc, JsCell>,
    iterator_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
) -> Result<AsyncGenIntrinsics<'gc>, GcError> {
    // Spec chain (ECMA-262 §27.7.2, §27.7.3, §27.1.3): %AsyncGenerator% sits
    // below %AsyncIteratorPrototype% — a distinct object carrying the
    // @@asyncIterator identity — itself below %IteratorPrototype%;
    // %AsyncGeneratorFunction.prototype% below %Function.prototype%,
    // %AsyncGeneratorFunction% below %Function%.
    let async_iterator_proto = ordinary(scope)?;
    set_proto(scope, async_iterator_proto, iterator_proto)?;
    let async_identity = make_fn(
        scope,
        "[Symbol.asyncIterator]",
        0,
        N_ITER_IDENTITY,
        function_proto,
        false,
    )?;
    let _ = async_identity;
    def_sym(
        scope,
        async_iterator_proto,
        SYM_ASYNC_ITERATOR,
        async_identity,
    )?;
    let async_dispose = make_fn(
        scope,
        "[Symbol.asyncDispose]",
        0,
        N_ASYNC_ITER_DISPOSE,
        function_proto,
        false,
    )?;
    def_sym(
        scope,
        async_iterator_proto,
        SYM_ASYNC_DISPOSE,
        async_dispose,
    )?;
    let proto = ordinary(scope)?;
    set_proto(scope, proto, async_iterator_proto)?;
    let next = make_fn(scope, "next", 1, N_AGEN_NEXT, function_proto, false)?;
    def_gc(scope, proto, "next", next, true, false, true)?;
    let r#return = make_fn(scope, "return", 1, N_AGEN_RETURN, function_proto, false)?;
    def_gc(scope, proto, "return", r#return, true, false, true)?;
    let throw = make_fn(scope, "throw", 1, N_AGEN_THROW, function_proto, false)?;
    def_gc(scope, proto, "throw", throw, true, false, true)?;
    let tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_STRING);
        cell.extensible = false;
        "AsyncGenerator".clone_into(&mut cell.text);
        cell.proto = token.field(string_proto);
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

    let fn_proto = ordinary(scope)?;
    set_proto(scope, fn_proto, function_proto)?;
    def_gc(scope, fn_proto, "prototype", proto, false, false, true)?;
    let fn_tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_STRING);
        cell.extensible = false;
        "AsyncGeneratorFunction".clone_into(&mut cell.text);
        cell.proto = token.field(string_proto);
        cell
    })?;
    def_gc_key(
        scope,
        fn_proto,
        Key::Sym(SYM_TO_STRING_TAG),
        fn_tag,
        false,
        false,
        true,
    )?;
    def_gc(scope, proto, "constructor", fn_proto, false, false, true)?;

    let ctor = make_fn(
        scope,
        "AsyncGeneratorFunction",
        1,
        N_ASYNC_GEN_FUNCTION,
        function_ctor,
        true,
    )?;
    def_gc(scope, ctor, "prototype", fn_proto, false, false, false)?;
    def_gc(scope, fn_proto, "constructor", ctor, false, false, true)?;

    Ok(AsyncGenIntrinsics {
        proto,
        fn_proto,
        ctor,
    })
}

pub(super) fn install_async_function_intrinsics<'gc>(
    scope: &mut GcScope<'gc>,
    function_proto: Gc<'gc, JsCell>,
    function_ctor: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
) -> Result<(Gc<'gc, JsCell>, Gc<'gc, JsCell>), GcError> {
    let proto = ordinary(scope)?;
    set_proto(scope, proto, function_proto)?;
    let ctor = ctor(
        scope,
        "AsyncFunction",
        1,
        N_ASYNC_FUNCTION,
        function_ctor,
        proto,
    )?;
    def_str(
        scope,
        ctor,
        string_proto,
        "name",
        "AsyncFunction",
        false,
        false,
        true,
    )?;
    let tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_STRING);
        cell.extensible = false;
        "AsyncFunction".clone_into(&mut cell.text);
        cell.proto = token.field(string_proto);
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
    Ok((proto, ctor))
}
