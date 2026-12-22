use super::*;

/// `WeakSet` (ECMA-262 §24.4.1.1). Calling it without `new` is a `TypeError`.
pub(super) fn weak_set_ctor<'gc>(
    vm: &mut Interp<'gc>,
    iterable: Val<'gc>,
    construct: bool,
    new_target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !construct {
        return Err(vm.type_error("WeakSet constructor cannot be invoked without 'new'"));
    }
    let set = vm.new_weak_set()?;
    let set = apply_new_target(vm, set, new_target)?;
    if vm.is_nullish(iterable) {
        return Ok(set);
    }
    vm.set_load_iterable(set, iterable)
}

/// `WeakMap` (ECMA-262 §24.3.1.1). Calling it without `new` is a `TypeError`.
pub(super) fn weak_map_ctor<'gc>(
    vm: &mut Interp<'gc>,
    iterable: Val<'gc>,
    construct: bool,
    new_target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !construct {
        return Err(vm.type_error("WeakMap constructor cannot be invoked without 'new'"));
    }
    let map = vm.new_weak_map()?;
    let map = apply_new_target(vm, map, new_target)?;
    if vm.is_nullish(iterable) {
        return Ok(map);
    }
    vm.map_load_iterable(map, iterable)
}

/// `Set` (ECMA-262 §24.2.1). Calling it without `new` is a `TypeError`.
pub(super) fn set_ctor<'gc>(
    vm: &mut Interp<'gc>,
    iterable: Val<'gc>,
    construct: bool,
    new_target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !construct {
        return Err(vm.type_error("Set constructor cannot be invoked without 'new'"));
    }
    let set = vm.new_set()?;
    let set = apply_new_target(vm, set, new_target)?;
    if vm.is_nullish(iterable) {
        return Ok(set);
    }
    vm.set_load_iterable(set, iterable)
}

/// `Map` (ECMA-262 §24.1.1). Calling it without `new` is a `TypeError`.
pub(super) fn map_ctor<'gc>(
    vm: &mut Interp<'gc>,
    iterable: Val<'gc>,
    construct: bool,
    new_target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !construct {
        return Err(vm.type_error("Map constructor cannot be invoked without 'new'"));
    }
    let map = vm.new_map()?;
    let map = apply_new_target(vm, map, new_target)?;
    if vm.is_nullish(iterable) {
        return Ok(map);
    }
    vm.map_load_iterable(map, iterable)
}

pub(super) fn set_proto_builtin<'gc>(
    vm: &mut Interp<'gc>,
    obj: Val<'gc>,
    proto: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    // Spec: ECMA-262 §20.1.2.23 — null and undefined receivers throw through
    // RequireObjectCoercible, but every other primitive passes straight
    // through unchanged; only objects reach [[SetPrototypeOf]].
    if vm.is_nullish(obj) {
        return Err(vm.type_error("Object.setPrototypeOf called on null or undefined"));
    }
    if !vm.is_object(obj)? {
        return Ok(obj);
    }
    vm.set_prototype(obj, proto, true)?;
    Ok(obj)
}

/// Spec: ECMA-262 §24.4.2 and §24.4.3. No `size`, `clear`, `forEach`, or `@@iterator`.
pub(super) fn install_weak_set<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let ctor = ctor(scope, "WeakSet", 0, N_WEAKSET, function_proto, proto)?;
    install(
        scope,
        proto,
        proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "add",
                id: N_WEAKSET_ADD,
                length: 1,
            },
            Method {
                name: "delete",
                id: N_WEAKSET_DELETE,
                length: 1,
            },
            Method {
                name: "has",
                id: N_WEAKSET_HAS,
                length: 1,
            },
        ],
    )?;
    let tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_STRING);
        cell.extensible = false;
        "WeakSet".clone_into(&mut cell.text);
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
    Ok(ctor)
}

/// `WeakRef` (ECMA-262 §24.5) — constructor plus the shared prototype carrying
/// `deref`. The constructor validates CanBeHeldWeakly at runtime.
pub(super) fn install_weak_ref<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let ctor = ctor(scope, "WeakRef", 1, N_WEAKREF, function_proto, proto)?;
    install(
        scope,
        proto,
        proto,
        string_proto,
        function_proto,
        &[Method {
            name: "deref",
            id: N_WEAKREF_DEREF,
            length: 0,
        }],
    )?;
    let tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(crate::cell::KIND_STRING);
        cell.extensible = false;
        "WeakRef".clone_into(&mut cell.text);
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
    Ok(ctor)
}

/// Spec: ECMA-262 §24.3.2 and §24.3.3. No `size`, `clear`, `forEach`, or `@@iterator`.
/// `FinalizationRegistry` (ECMA-262 §24.6) — constructor plus the shared
/// prototype carrying `register`/`unregister`.
pub(super) fn install_final_reg<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let ctor = ctor(
        scope,
        "FinalizationRegistry",
        1,
        N_FINALREG,
        function_proto,
        proto,
    )?;
    install(
        scope,
        proto,
        proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "register",
                id: N_FINALREG_REGISTER,
                length: 2,
            },
            Method {
                name: "unregister",
                id: N_FINALREG_UNREGISTER,
                length: 1,
            },
        ],
    )?;
    let tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(crate::cell::KIND_STRING);
        cell.extensible = false;
        "FinalizationRegistry".clone_into(&mut cell.text);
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
    Ok(ctor)
}

/// `DisposableStack` (ECMA-262 §27.3 explicit resource management) —
/// constructor plus the prototype carrying `use`/`adopt`/`defer`/`move`/
/// `dispose`, the `disposed` accessor, and the `@@dispose` alias.
pub(super) fn install_disposable_stack<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let ctor = ctor(
        scope,
        "DisposableStack",
        0,
        N_DISP_STACK,
        function_proto,
        proto,
    )?;
    install(
        scope,
        proto,
        proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "use",
                id: N_DISP_USE,
                length: 1,
            },
            Method {
                name: "adopt",
                id: N_DISP_ADOPT,
                length: 2,
            },
            Method {
                name: "defer",
                id: N_DISP_DEFER,
                length: 1,
            },
            Method {
                name: "move",
                id: N_DISP_MOVE,
                length: 0,
            },
        ],
    )?;
    // `@@dispose` is the exact same function object as `dispose` — create it
    // once and publish under both keys (ECMA-262 §27.3.3.7).
    let dispose = make_fn(scope, "dispose", 0, N_DISP_DISPOSE, function_proto, false)?;
    def_gc(scope, proto, "dispose", dispose, true, false, true)?;
    def_sym(scope, proto, SYM_DISPOSE, dispose)?;
    let disposed = make_fn(
        scope,
        "get disposed",
        0,
        N_DISP_DISPOSED,
        function_proto,
        false,
    )?;
    def_getter(scope, proto, "disposed", disposed)?;
    let tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(crate::cell::KIND_STRING);
        cell.extensible = false;
        "DisposableStack".clone_into(&mut cell.text);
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
    Ok(ctor)
}

/// `AsyncDisposableStack` (ECMA-262 §27.4) — the async counterpart; disposal
/// awaits each resource's result through `disposeAsync`.
pub(super) fn install_async_disposable_stack<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let ctor = ctor(
        scope,
        "AsyncDisposableStack",
        0,
        N_ADISP_STACK,
        function_proto,
        proto,
    )?;
    install(
        scope,
        proto,
        proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "use",
                id: N_ADISP_USE,
                length: 1,
            },
            Method {
                name: "adopt",
                id: N_ADISP_ADOPT,
                length: 2,
            },
            Method {
                name: "defer",
                id: N_ADISP_DEFER,
                length: 1,
            },
            Method {
                name: "move",
                id: N_ADISP_MOVE,
                length: 0,
            },
        ],
    )?;
    let dispose = make_fn(
        scope,
        "disposeAsync",
        0,
        N_ADISP_DISPOSE,
        function_proto,
        false,
    )?;
    def_gc(scope, proto, "disposeAsync", dispose, true, false, true)?;
    def_sym(scope, proto, SYM_ASYNC_DISPOSE, dispose)?;
    let disposed = make_fn(
        scope,
        "get disposed",
        0,
        N_ADISP_DISPOSED,
        function_proto,
        false,
    )?;
    def_getter(scope, proto, "disposed", disposed)?;
    let tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(crate::cell::KIND_STRING);
        cell.extensible = false;
        "AsyncDisposableStack".clone_into(&mut cell.text);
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
    Ok(ctor)
}

pub(super) fn install_weak_map<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let ctor = ctor(scope, "WeakMap", 0, N_WEAKMAP, function_proto, proto)?;
    install(
        scope,
        proto,
        proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "delete",
                id: N_WEAKMAP_DELETE,
                length: 1,
            },
            Method {
                name: "get",
                id: N_WEAKMAP_GET,
                length: 1,
            },
            Method {
                name: "getOrInsert",
                id: N_WEAKMAP_GET_OR_INSERT,
                length: 2,
            },
            Method {
                name: "getOrInsertComputed",
                id: N_WEAKMAP_GET_OR_INSERT_COMPUTED,
                length: 2,
            },
            Method {
                name: "has",
                id: N_WEAKMAP_HAS,
                length: 1,
            },
            Method {
                name: "set",
                id: N_WEAKMAP_SET,
                length: 2,
            },
        ],
    )?;
    let tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_STRING);
        cell.extensible = false;
        "WeakMap".clone_into(&mut cell.text);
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
    Ok(ctor)
}

/// Spec: ECMA-262 §24.2.2 and §24.2.3. `keys`, `values`, and `@@iterator` are one function.
pub(super) fn install_set<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let ctor = ctor(scope, "Set", 0, N_SET, function_proto, proto)?;
    install(
        scope,
        proto,
        proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "add",
                id: N_SET_ADD,
                length: 1,
            },
            Method {
                name: "has",
                id: N_SET_HAS,
                length: 1,
            },
            Method {
                name: "delete",
                id: N_SET_DELETE,
                length: 1,
            },
            Method {
                name: "clear",
                id: N_SET_CLEAR,
                length: 0,
            },
            Method {
                name: "forEach",
                id: N_SET_FOREACH,
                length: 1,
            },
            Method {
                name: "union",
                id: N_SET_UNION,
                length: 1,
            },
            Method {
                name: "intersection",
                id: N_SET_INTERSECTION,
                length: 1,
            },
            Method {
                name: "difference",
                id: N_SET_DIFFERENCE,
                length: 1,
            },
            Method {
                name: "symmetricDifference",
                id: N_SET_SYM_DIFF,
                length: 1,
            },
            Method {
                name: "isSubsetOf",
                id: N_SET_IS_SUBSET,
                length: 1,
            },
            Method {
                name: "isSupersetOf",
                id: N_SET_IS_SUPERSET,
                length: 1,
            },
            Method {
                name: "isDisjointFrom",
                id: N_SET_IS_DISJOINT,
                length: 1,
            },
        ],
    )?;
    let values = make_fn(scope, "values", 0, N_SET_VALUES, function_proto, false)?;
    def_gc(scope, proto, "values", values, true, false, true)?;
    def_gc(scope, proto, "keys", values, true, false, true)?;
    def_sym(scope, proto, SYM_ITERATOR, values)?;
    let entries = make_fn(scope, "entries", 0, N_SET_ENTRIES, function_proto, false)?;
    def_gc(scope, proto, "entries", entries, true, false, true)?;
    let size = make_fn(scope, "get size", 0, N_SET_SIZE, function_proto, false)?;
    def_getter(scope, proto, "size", size)?;
    let tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_STRING);
        cell.extensible = false;
        "Set".clone_into(&mut cell.text);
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
    Ok(ctor)
}

/// Spec: ECMA-262 §24.1.2 and §24.1.3.
pub(super) fn install_map<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let ctor = ctor(scope, "Map", 0, N_MAP, function_proto, proto)?;
    install(
        scope,
        proto,
        proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "set",
                id: N_MAP_SET,
                length: 2,
            },
            Method {
                name: "getOrInsert",
                id: N_MAP_GET_OR_INSERT,
                length: 2,
            },
            Method {
                name: "getOrInsertComputed",
                id: N_MAP_GET_OR_INSERT_COMPUTED,
                length: 2,
            },
            Method {
                name: "get",
                id: N_MAP_GET,
                length: 1,
            },
            Method {
                name: "has",
                id: N_MAP_HAS,
                length: 1,
            },
            Method {
                name: "delete",
                id: N_MAP_DELETE,
                length: 1,
            },
            Method {
                name: "clear",
                id: N_MAP_CLEAR,
                length: 0,
            },
            Method {
                name: "forEach",
                id: N_MAP_FOREACH,
                length: 1,
            },
            Method {
                name: "keys",
                id: N_MAP_KEYS,
                length: 0,
            },
            Method {
                name: "values",
                id: N_MAP_VALUES,
                length: 0,
            },
        ],
    )?;
    let entries = make_fn(scope, "entries", 0, N_MAP_ENTRIES, function_proto, false)?;
    def_gc(scope, proto, "entries", entries, true, false, true)?;
    def_sym(scope, proto, SYM_ITERATOR, entries)?;
    let size = make_fn(scope, "get size", 0, N_MAP_SIZE, function_proto, false)?;
    def_getter(scope, proto, "size", size)?;
    let tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_STRING);
        cell.extensible = false;
        "Map".clone_into(&mut cell.text);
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
    Ok(ctor)
}

pub(crate) fn set_proto<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    scope.write_field(obj, |cell| &cell.proto, Some(proto))
}
