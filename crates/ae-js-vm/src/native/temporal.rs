use super::*;

/// Installs the `Temporal` namespace (Temporal §1): the eight value
/// constructors with their prototypes, `Temporal.Now`, and
/// `Date.prototype.toTemporalInstant` (Temporal §14.9.1).
///
/// Every Temporal function carries its realm-global, and that global keeps
/// the realm's `%Temporal.X.prototype%` intrinsics in a hidden, script-
/// unreachable list on its `home` edge, so results are created with the
/// prototypes of the function's own realm (ECMA-262 §10.1.14) and the whole
/// graph is rooted and snapshotted with the global.
pub(super) fn install_temporal<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    date_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    use crate::temporal::{Class, N_DATE_TO_TEMPORAL_INSTANT, N_TEMPORAL_BASE, Place, TABLE};

    fn tag<'gc>(
        scope: &mut GcScope<'gc>,
        obj: Gc<'gc, JsCell>,
        string_proto: Gc<'gc, JsCell>,
        text: &str,
    ) -> Result<(), GcError> {
        let value = scope.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_STRING);
            cell.set_extensible(false);
            cell.assign_text(text);
            cell.set_proto(token.field(string_proto));
            cell
        })?;
        def_gc_key(
            scope,
            obj,
            Key::Sym(SYM_TO_STRING_TAG),
            value,
            false,
            false,
            true,
        )
    }
    fn realm_fn<'gc>(
        scope: &mut GcScope<'gc>,
        global: Gc<'gc, JsCell>,
        function_proto: Gc<'gc, JsCell>,
        name: &str,
        length: u32,
        id: u32,
    ) -> Result<Gc<'gc, JsCell>, GcError> {
        let func = make_fn(scope, name, length, id, function_proto, false)?;
        scope.mutate_cell(func, |cell, token| {
            cell.set_realm(token.field(global));
        })?;
        Ok(func)
    }

    let temporal = ordinary(scope)?;
    set_proto(scope, temporal, object_proto)?;
    tag(scope, temporal, string_proto, "Temporal")?;
    let intrinsics = ordinary(scope)?;

    let ids = || (N_TEMPORAL_BASE..).zip(TABLE.iter());
    for class in Class::VALUE_CLASSES {
        let proto = ordinary(scope)?;
        set_proto(scope, proto, object_proto)?;
        let mut constructor = None;
        for (id, entry) in ids().filter(|(_, entry)| entry.class == class) {
            match entry.place {
                Place::Ctor => {
                    let func = ctor(scope, entry.name, entry.length, id, function_proto, proto)?;
                    scope.mutate_cell(func, |cell, token| {
                        cell.set_realm(token.field(global));
                    })?;
                    constructor = Some(func);
                }
                Place::Static => {
                    if let Some(owner) = constructor {
                        let func =
                            realm_fn(scope, global, function_proto, entry.name, entry.length, id)?;
                        def_gc(scope, owner, entry.name, func, true, false, true)?;
                    }
                }
                Place::Getter => {
                    let name = format!("get {}", entry.name);
                    let func = realm_fn(scope, global, function_proto, &name, 0, id)?;
                    def_getter(scope, proto, entry.name, func)?;
                }
                Place::Method => {
                    let func =
                        realm_fn(scope, global, function_proto, entry.name, entry.length, id)?;
                    def_gc(scope, proto, entry.name, func, true, false, true)?;
                }
            }
        }
        tag(
            scope,
            proto,
            string_proto,
            &format!("Temporal.{}", class.name()),
        )?;
        if let Some(func) = constructor {
            def_gc(scope, temporal, class.name(), func, true, false, true)?;
        }
        def_gc(scope, intrinsics, class.name(), proto, false, false, false)?;
    }

    let now = ordinary(scope)?;
    set_proto(scope, now, object_proto)?;
    for (id, entry) in ids().filter(|(_, entry)| entry.class == Class::Now) {
        let func = realm_fn(scope, global, function_proto, entry.name, entry.length, id)?;
        def_gc(scope, now, entry.name, func, true, false, true)?;
    }
    tag(scope, now, string_proto, "Temporal.Now")?;
    def_gc(scope, temporal, "Now", now, true, false, true)?;

    let to_instant = realm_fn(
        scope,
        global,
        function_proto,
        "toTemporalInstant",
        0,
        N_DATE_TO_TEMPORAL_INSTANT,
    )?;
    def_gc(
        scope,
        date_proto,
        "toTemporalInstant",
        to_instant,
        true,
        false,
        true,
    )?;

    scope.mutate_cell(global, |cell, token| {
        cell.set_home(token.field(intrinsics));
    })?;
    def_gc(scope, global, "Temporal", temporal, true, false, true)
}
