//! Runtime helpers driven by `ae-specgen`-generated WebIDL binding tables.
//!
//! Spec: WHATWG Web IDL §3.2 (types/coercions), §3.7.1 (interface objects and
//! `@@unscopables`), §3.7.2 (constructors), §3.7.3 (attributes), §3.7.4
//! (operations), §3.7.5 (constants), §3.7.10 (value/pair iterables), and
//! WHATWG HTML §4.13.6 (`[CEReactions]`).

use crate::bindings::{CoercionKind, InterfaceSpec, IterableKind, OpSpec};
use crate::cell::{JsCell, KIND_ORDINARY, Key};
use crate::exec::{Fail, Interp, Val};
use crate::native::{
    SYM_ITERATOR, SYM_UNSCOPABLES, blank, def_accessor_pair, def_brand,
    def_constructible_interface, def_gc, def_gc_key, def_interface, def_num, def_sym, make_fn,
};
use crate::value;
use ae_gc::{Gc, GcError, GcScope};

/// Looks up an operation descriptor by `(name, is_static)` inside `spec`.
pub(crate) fn find_op(
    spec: &InterfaceSpec,
    name: &str,
    is_static: bool,
) -> Option<&'static OpSpec> {
    spec.operations
        .iter()
        .find(|op| op.is_static == is_static && op.name == name)
}

/// Checks Web IDL §3.7.4 minimum required argument count before conversions.
#[allow(dead_code)]
pub(crate) fn check_min_args<'gc>(
    vm: &mut Interp<'gc>,
    spec: &InterfaceSpec,
    op_name: &str,
    is_static: bool,
    arg_count: usize,
) -> Result<(), Fail<'gc>> {
    if let Some(op) = find_op(spec, op_name, is_static)
        && arg_count < op.min_args
    {
        let required = op.min_args;
        let plural = if required == 1 { "" } else { "s" };
        return Err(vm.type_error(&format!(
            "{required} argument{plural} required, but only {arg_count} present"
        )));
    }
    Ok(())
}

/// Checks a receiver's non-forgeable internal cell-kind brand slot.
///
/// Spec: WHATWG Web IDL §3.7.1 (interface brand checks).
#[allow(dead_code)]
pub(crate) fn check_cell_brand<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    spec: &InterfaceSpec,
    expected_kind: u8,
) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
    let cell = this.cell().ok_or_else(|| {
        vm.type_error(&format!(
            "Illegal invocation: receiver is not a {}",
            spec.name
        ))
    })?;
    if vm.kind(cell)? != expected_kind {
        return Err(vm.type_error(&format!(
            "Illegal invocation: receiver is not a {}",
            spec.name
        )));
    }
    Ok(cell)
}

/// Coerces a JS argument according to the generated [`CoercionKind`].
///
/// Spec: WHATWG Web IDL §3.2 (ECMAScript type mapping).
#[allow(dead_code)]
pub(crate) fn coerce_arg<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
    kind: CoercionKind,
) -> Result<Val<'gc>, Fail<'gc>> {
    match kind {
        CoercionKind::DomString | CoercionKind::UsvString | CoercionKind::ByteString => {
            let s = vm.to_string(value)?;
            vm.new_string(&s)
        }
        CoercionKind::NullableDomString | CoercionKind::NullableUsvString => {
            if vm.is_null(value) || vm.is_undefined(value) {
                Ok(Val::null())
            } else {
                let s = vm.to_string(value)?;
                vm.new_string(&s)
            }
        }
        CoercionKind::LegacyNullToEmptyString => {
            if vm.is_null(value) {
                vm.new_string("")
            } else {
                let s = vm.to_string(value)?;
                vm.new_string(&s)
            }
        }
        CoercionKind::Boolean => Ok(Val::bool(vm.to_boolean(value)?)),
        CoercionKind::NullableBoolean => {
            if vm.is_null(value) || vm.is_undefined(value) {
                Ok(Val::null())
            } else {
                Ok(Val::bool(vm.to_boolean(value)?))
            }
        }
        CoercionKind::Long => {
            let n = vm.to_number(value)?;
            let wrapped = if n.is_finite() {
                f64::from(n.trunc() as i64 as i32)
            } else {
                0.0
            };
            Ok(Val::number(wrapped))
        }
        CoercionKind::UnsignedLong => {
            let n = vm.to_number(value)?;
            let wrapped = if n.is_finite() {
                f64::from(n.trunc() as i64 as u32)
            } else {
                0.0
            };
            Ok(Val::number(wrapped))
        }
        CoercionKind::Double => {
            let n = vm.to_number(value)?;
            if !n.is_finite() {
                return Err(vm.type_error("Value is non-finite and not unrestricted double"));
            }
            Ok(Val::number(n))
        }
        CoercionKind::UnrestrictedDouble => Ok(Val::number(vm.to_number(value)?)),
        CoercionKind::Undefined => Ok(Val::undef()),
        CoercionKind::Any | CoercionKind::Object | CoercionKind::InterfaceOrUnion => Ok(value),
    }
}

/// Runs a DOM mutation closure inside a `[CEReactions]` scope when `ce_reactions`
/// is true on the generated descriptor (WHATWG HTML §4.13.6).
#[allow(dead_code)]
pub(crate) fn with_ce_reactions<'gc, T>(
    vm: &mut Interp<'gc>,
    ce_reactions: bool,
    f: impl FnOnce(&mut Interp<'gc>) -> Result<T, Fail<'gc>>,
) -> Result<T, Fail<'gc>> {
    let result = f(vm)?;
    if ce_reactions {
        vm.ce_flush_if_pending()?;
    }
    Ok(result)
}

/// Installs the interface's `@@toStringTag` brand from `spec.name`.
///
/// Spec: WHATWG Web IDL §3.7.1.
pub(crate) fn install_interface_brand<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    spec: &InterfaceSpec,
) -> Result<(), GcError> {
    def_brand(scope, proto, string_proto, spec.name)
}

/// Installs all Web IDL constants from `spec.consts` on both `ctor` and `proto`.
///
/// Spec: WHATWG Web IDL §3.7.5 (constants).
pub(crate) fn install_interface_consts<'gc>(
    scope: &mut GcScope<'gc>,
    ctor: Gc<'gc, JsCell>,
    proto: Gc<'gc, JsCell>,
    spec: &InterfaceSpec,
) -> Result<(), GcError> {
    for c in spec.consts {
        let bits = value::float_bits(c.value);
        def_num(scope, ctor, c.name, bits, false, true, false)?;
        def_num(scope, proto, c.name, bits, false, true, false)?;
    }
    Ok(())
}

/// Installs `@@unscopables` on `proto` when `spec.unscopables` is non-empty.
///
/// Spec: WHATWG Web IDL §3.7.1.
#[allow(dead_code)]
pub(crate) fn install_interface_unscopables<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    spec: &InterfaceSpec,
) -> Result<(), GcError> {
    if spec.unscopables.is_empty() {
        return Ok(());
    }
    let unscopables = blank(scope, KIND_ORDINARY)?;
    for name in spec.unscopables {
        def_num(
            scope,
            unscopables,
            name,
            value::bool_bits(true),
            true,
            true,
            true,
        )?;
    }
    def_gc_key(
        scope,
        proto,
        Key::Sym(SYM_UNSCOPABLES),
        unscopables,
        false,
        false,
        true,
    )
}

/// Installs enumerable Web IDL instance operations on `proto` using lengths
/// straight from `spec.operations`.
///
/// Spec: WHATWG Web IDL §3.7.4.
pub(crate) fn install_interface_ops<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    spec: &InterfaceSpec,
    bindings: &[(&str, u32)],
) -> Result<(), GcError> {
    for &(name, id) in bindings {
        let length = find_op(spec, name, false).map_or(0, |op| op.length as u32);
        let func = make_fn(scope, name, length, id, function_proto, false)?;
        def_gc(scope, proto, name, func, true, true, true)?;
    }
    Ok(())
}

/// Installs Web IDL static operations on `ctor` using lengths from `spec.operations`.
///
/// Spec: WHATWG Web IDL §3.7.4.
#[allow(dead_code)]
pub(crate) fn install_interface_static_ops<'gc>(
    scope: &mut GcScope<'gc>,
    ctor: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    spec: &InterfaceSpec,
    bindings: &[(&str, u32)],
) -> Result<(), GcError> {
    for &(name, id) in bindings {
        let length = find_op(spec, name, true).map_or(0, |op| op.length as u32);
        let func = make_fn(scope, name, length, id, function_proto, false)?;
        def_gc(scope, ctor, name, func, true, true, true)?;
    }
    Ok(())
}

/// Installs a Web IDL attribute accessor pair on `proto`, omitting any setter
/// when the generated descriptor marks the attribute `readonly`.
///
/// Spec: WHATWG Web IDL §3.7.3.
#[allow(dead_code)]
pub(crate) fn install_interface_attr<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    spec: &InterfaceSpec,
    name: &str,
    getter_id: u32,
    setter_id: Option<u32>,
) -> Result<(), GcError> {
    let readonly = spec
        .attributes
        .iter()
        .find(|a| !a.is_static && a.name == name)
        .is_some_and(|a| a.readonly);
    let getter = make_fn(
        scope,
        &format!("get {name}"),
        0,
        getter_id,
        function_proto,
        false,
    )?;
    let setter = match (readonly, setter_id) {
        (false, Some(id)) => Some(make_fn(
            scope,
            &format!("set {name}"),
            1,
            id,
            function_proto,
            false,
        )?),
        _ => None,
    };
    def_accessor_pair(scope, proto, name, Some(getter), setter)
}

/// Installs a generated interface object (constructible or non-constructible)
/// with `spec.name` and `spec.ctor_length`.
///
/// Spec: WHATWG Web IDL §3.7.1–§3.7.2.
pub(crate) fn install_interface_object<'gc>(
    scope: &mut GcScope<'gc>,
    spec: &InterfaceSpec,
    proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    parent_ctor: Option<Gc<'gc, JsCell>>,
    ctor_id: Option<u32>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    match (spec.constructable, ctor_id) {
        (true, Some(id)) => def_constructible_interface(
            scope,
            spec.name,
            spec.ctor_length as u32,
            id,
            proto,
            function_proto,
            parent_ctor,
        ),
        _ => def_interface(scope, spec.name, proto, function_proto, parent_ctor),
    }
}

/// Installs `@@iterator` for value or pair iterable declarations.
///
/// Spec: WHATWG Web IDL §3.7.10.
#[allow(dead_code)]
pub(crate) fn install_iterable_spec<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    spec: &InterfaceSpec,
    values_fn_id: u32,
    entries_fn_id: Option<u32>,
) -> Result<(), GcError> {
    let Some(kind) = spec.iterable else {
        return Ok(());
    };
    let (name, id) = match (kind, entries_fn_id) {
        (IterableKind::Pair, Some(eid)) => ("entries", eid),
        _ => ("values", values_fn_id),
    };
    let iter_fn = make_fn(scope, name, 0, id, function_proto, false)?;
    def_sym(scope, proto, SYM_ITERATOR, iter_fn)
}

/// Exposes `ctor` on `global` plus any `[LegacyWindowAlias]` identifiers.
///
/// Spec: WHATWG Web IDL §3.7.1 (`[LegacyWindowAlias]`).
#[allow(dead_code)]
pub(crate) fn expose_interface_on_global<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    spec: &InterfaceSpec,
    ctor: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    if !spec.exposed_window || spec.no_interface_object {
        return Ok(());
    }
    def_gc(scope, global, spec.name, ctor, true, false, true)?;
    for alias in spec.legacy_window_aliases {
        def_gc(scope, global, alias, ctor, true, false, true)?;
    }
    Ok(())
}
