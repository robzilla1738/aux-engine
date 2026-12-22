use super::*;

pub(crate) fn ordinary<'gc>(scope: &mut GcScope<'gc>) -> Result<Gc<'gc, JsCell>, GcError> {
    scope.alloc(JsCell::ordinary())
}

pub(super) fn blank<'gc>(scope: &mut GcScope<'gc>, kind: u8) -> Result<Gc<'gc, JsCell>, GcError> {
    scope.alloc(JsCell::blank(kind))
}

pub(super) fn mutate<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    f: impl FnOnce(&mut JsCell, &GcBarrierToken<'gc>),
) -> Result<(), GcError> {
    scope.mutate_cell(obj, f)?;
    Ok(())
}

/// Builds the Test262 `$262` host object for explicit test-runner installation
/// (never attached to normal web globals during [`bootstrap`]).
pub(crate) fn build_test262_host<'gc>(
    scope: &mut GcScope<'gc>,
    object_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    module_source_ctor: Option<Gc<'gc, JsCell>>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let host_262 = ordinary(scope)?;
    set_proto(scope, host_262, object_proto)?;
    for (name, length, id) in [
        ("detachArrayBuffer", 1, N_262_DETACH),
        ("createRealm", 0, N_262_CREATE_REALM),
        ("evalScript", 1, N_262_EVAL_SCRIPT),
    ] {
        let method = make_fn(scope, name, length, id, function_proto, false)?;
        def_gc(scope, host_262, name, method, true, false, true)?;
    }
    let htmldda = blank(scope, crate::cell::KIND_HTMLDDA)?;
    set_proto(scope, htmldda, object_proto)?;
    def_gc(scope, host_262, "IsHTMLDDA", htmldda, true, false, true)?;
    if let Some(ctor_cell) = module_source_ctor {
        def_gc(
            scope,
            host_262,
            "AbstractModuleSource",
            ctor_cell,
            true,
            false,
            true,
        )?;
    }
    Ok(host_262)
}

pub(crate) fn make_fn<'gc>(
    scope: &mut GcScope<'gc>,
    name: &str,
    length: u32,
    id: u32,
    function_proto: Gc<'gc, JsCell>,
    constructable: bool,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let func = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_FUNCTION);
        cell.set_proto(token.field(function_proto));
        cell.set_native_id(id);
        cell.set_constructable(constructable);
        cell.assign_name(name);
        cell.set_length(f64::from(length));
        cell
    })?;
    def_num(
        scope,
        func,
        "length",
        value::float_bits(f64::from(length)),
        false,
        false,
        true,
    )?;
    Ok(func)
}

pub(super) fn ctor<'gc>(
    scope: &mut GcScope<'gc>,
    name: &str,
    length: u32,
    id: u32,
    function_proto: Gc<'gc, JsCell>,
    instance_proto: Gc<'gc, JsCell>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let func = make_fn(scope, name, length, id, function_proto, true)?;
    def_gc(
        scope,
        func,
        "prototype",
        instance_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        instance_proto,
        "constructor",
        func,
        true,
        false,
        true,
    )?;
    Ok(func)
}

pub(super) fn install<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    _object_proto: Gc<'gc, JsCell>,
    _string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    methods: &[Method],
) -> Result<(), GcError> {
    for method in methods {
        let func = make_fn(
            scope,
            method.name,
            method.length,
            method.id,
            function_proto,
            false,
        )?;
        def_gc(scope, obj, method.name, func, true, false, true)?;
    }
    Ok(())
}

/// [`install`] for a Web IDL interface prototype or namespace object.
///
/// Spec: WHATWG Web IDL §3.7.4: an operation property is
/// `{ [[Writable]]: true, [[Enumerable]]: true, [[Configurable]]: true }`.
/// `install` itself stays non-enumerable because the ECMAScript builtins it also
/// installs (`Function.prototype`, `Number.isFinite`, …) must stay hidden from
/// `for`-`in` and `Object.keys`.
pub(crate) fn install_enumerable<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    methods: &[Method],
) -> Result<(), GcError> {
    install(
        scope,
        obj,
        object_proto,
        string_proto,
        function_proto,
        methods,
    )?;
    scope.mutate_cell(obj, |cell, _| {
        for method in methods {
            for prop in cell.props_mut() {
                if matches!(&prop.key, Key::Str(name) if name == method.name) {
                    prop.enumerable = true;
                }
            }
        }
    })
}

pub(crate) fn def_gc<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    key: &str,
    value: Gc<'gc, JsCell>,
    writable: bool,
    enumerable: bool,
    configurable: bool,
) -> Result<(), GcError> {
    def_gc_key(
        scope,
        obj,
        Key::Str(key.into()),
        value,
        writable,
        enumerable,
        configurable,
    )
}

fn upsert_prop(cell: &mut JsCell, prop: Prop) {
    let pos = match &prop.key {
        Key::Str(name) => cell.prop_pos_str(name),
        Key::Sym(sym) => cell.prop_pos_sym(*sym),
    };
    if let Some(index) = pos {
        cell.props_mut()[index] = prop;
    } else {
        cell.push_prop(prop);
    }
}

pub(crate) fn def_gc_key<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    key: Key,
    value: Gc<'gc, JsCell>,
    writable: bool,
    enumerable: bool,
    configurable: bool,
) -> Result<(), GcError> {
    scope.mutate_cell(obj, |cell, token| {
        let mut prop = Prop::data(key, value::heap_bits(value.compressed().raw()));
        prop.value.edge = token.field(value);
        prop.writable = writable;
        prop.enumerable = enumerable;
        prop.configurable = configurable;
        upsert_prop(cell, prop);
    })?;
    Ok(())
}

/// Defines one Web IDL attribute accessor pair.
///
/// Spec: WHATWG Web IDL §3.7.3: an attribute property is
/// `{ [[Get]]: G, [[Set]]: S, [[Enumerable]]: true, [[Configurable]]: true }`.
pub(crate) fn def_accessor_pair<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    key: &str,
    getter: Option<Gc<'gc, JsCell>>,
    setter: Option<Gc<'gc, JsCell>>,
) -> Result<(), GcError> {
    def_accessor_pair_key_enumerable(scope, obj, Key::Str(key.into()), getter, setter, true)
}

/// Defines one `[LegacyUnforgeable]` Web IDL attribute accessor pair.
///
/// Spec: WHATWG Web IDL §3.7.3: an attribute declared `[LegacyUnforgeable]`
/// is `{ [[Get]]: G, [[Set]]: S or undefined, [[Enumerable]]: true,
/// [[Configurable]]: false }` and lives as an own property of each platform
/// object instance instead of the interface prototype object.
pub(crate) fn def_unforgeable_accessor_pair<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    key: &str,
    getter: Option<Gc<'gc, JsCell>>,
    setter: Option<Gc<'gc, JsCell>>,
) -> Result<(), GcError> {
    scope.mutate_cell(obj, |cell, token| {
        let mut prop = Prop::data(Key::Str(key.into()), value::undef());
        prop.accessor = true;
        prop.writable = false;
        prop.enumerable = true;
        prop.configurable = false;
        if let Some(getter) = getter {
            prop.getter = token.field(getter);
        }
        if let Some(setter) = setter {
            prop.setter = token.field(setter);
        }
        upsert_prop(cell, prop);
    })?;
    Ok(())
}

/// Defines one ECMAScript built-in accessor pair, non-enumerable.
///
/// Spec: ECMA-262 §6.1.7.1 and §17: built-in accessor properties are
/// non-enumerable. Only Web IDL interface members are enumerable (§3.7.3).
pub(super) fn def_builtin_accessor_pair<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    key: &str,
    getter: Option<Gc<'gc, JsCell>>,
    setter: Option<Gc<'gc, JsCell>>,
) -> Result<(), GcError> {
    def_accessor_pair_key_enumerable(scope, obj, Key::Str(key.into()), getter, setter, false)
}

/// [`def_accessor_pair`] spelled out with enumerable accessors, for the
/// window-linked event handlers enumerated by `Body-FrameSet-Event-Handlers`.
/// Every Web IDL accessor helper is enumerable now; this name stays because the
/// event handlers read as one group.
pub(crate) fn def_enumerable_accessor_pair<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    key: &str,
    getter: Option<Gc<'gc, JsCell>>,
    setter: Option<Gc<'gc, JsCell>>,
) -> Result<(), GcError> {
    def_accessor_pair_key_enumerable(scope, obj, Key::Str(key.into()), getter, setter, true)
}

pub(super) fn def_accessor_pair_key<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    key: Key,
    getter: Option<Gc<'gc, JsCell>>,
    setter: Option<Gc<'gc, JsCell>>,
) -> Result<(), GcError> {
    def_accessor_pair_key_enumerable(scope, obj, key, getter, setter, false)
}

/// [`def_accessor_pair_key`] with an enumerable flag.
///
/// Spec: WHATWG Web IDL §3.7.3/§3.7.4: attribute and operation properties are
/// `{ [[Writable]]: true, [[Enumerable]]: true, [[Configurable]]: configurable }`,
/// so every interface-member helper here passes `true`.
pub(super) fn def_accessor_pair_key_enumerable<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    key: Key,
    getter: Option<Gc<'gc, JsCell>>,
    setter: Option<Gc<'gc, JsCell>>,
    enumerable: bool,
) -> Result<(), GcError> {
    scope.mutate_cell(obj, |cell, token| {
        let mut prop = Prop::data(key, value::undef());
        prop.accessor = true;
        prop.writable = false;
        prop.enumerable = enumerable;
        prop.configurable = true;
        if let Some(getter) = getter {
            prop.getter = token.field(getter);
        }
        if let Some(setter) = setter {
            prop.setter = token.field(setter);
        }
        upsert_prop(cell, prop);
    })?;
    Ok(())
}

pub(super) fn def_getter<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    key: &str,
    getter: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    def_builtin_accessor_pair(scope, obj, key, Some(getter), None)
}

pub(super) fn def_sym<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    symbol: u32,
    value: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    def_gc_key(scope, obj, Key::Sym(symbol), value, true, false, true)
}

pub(crate) fn def_num<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    key: &str,
    bits: u64,
    writable: bool,
    enumerable: bool,
    configurable: bool,
) -> Result<(), GcError> {
    scope.mutate_cell(obj, |cell, _| {
        let mut prop = Prop::data(Key::Str(key.into()), bits);
        prop.writable = writable;
        prop.enumerable = enumerable;
        prop.configurable = configurable;
        upsert_prop(cell, prop);
    })?;
    Ok(())
}

pub(crate) fn def_str<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    key: &str,
    text: &str,
    writable: bool,
    enumerable: bool,
    configurable: bool,
) -> Result<(), GcError> {
    let value = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_STRING);
        cell.set_extensible(false);
        cell.assign_text(text);
        cell.set_proto(token.field(string_proto));
        cell
    })?;
    def_gc(scope, obj, key, value, writable, enumerable, configurable)
}
