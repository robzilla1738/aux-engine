//! Runtime helpers driven by `ae-specgen`-generated WebIDL binding tables.
//!
//! Spec: WHATWG Web IDL §3.7.1 (interface objects), §3.7.2 (constructors),
//! §3.7.4 (operations), and §3.7.5 (constants).

use crate::bindings::{InterfaceSpec, OpSpec};
use crate::cell::JsCell;
use crate::native::{
    def_brand, def_constructible_interface, def_gc, def_interface, def_num, make_fn,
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
