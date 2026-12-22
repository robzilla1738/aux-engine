use super::*;

/// `%ShadowRealm%` and `%ShadowRealm.prototype%` (ShadowRealm proposal).
/// The constructor is construct-only (`new ShadowRealm()`); `evaluate` and
/// `importValue` are ordinary non-constructor builtins on the prototype.
pub(super) fn install_shadow_realm<'gc>(
    scope: &mut GcScope<'gc>,
    object_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let ctor = make_fn(
        scope,
        "ShadowRealm",
        0,
        N_SHADOW_REALM,
        function_proto,
        true,
    )?;
    let proto = ordinary(scope)?;
    set_proto(scope, proto, object_proto)?;
    def_gc(scope, ctor, "prototype", proto, false, false, false)?;
    let evaluate = make_fn(
        scope,
        "evaluate",
        1,
        N_SHADOW_REALM_EVALUATE,
        function_proto,
        false,
    )?;
    def_gc(scope, proto, "evaluate", evaluate, true, false, true)?;
    let import_value = make_fn(
        scope,
        "importValue",
        2,
        N_SHADOW_REALM_IMPORT_VALUE,
        function_proto,
        false,
    )?;
    def_gc(scope, proto, "importValue", import_value, true, false, true)?;
    // The initial value of @@toStringTag is the primitive string
    // "ShadowRealm" with { writable: false, enumerable: false, configurable:
    // true }.
    let tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(crate::cell::KIND_STRING);
        cell.extensible = false;
        "ShadowRealm".clone_into(&mut cell.text);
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
