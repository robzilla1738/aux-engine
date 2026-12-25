//! `indexedDB` (`IDBFactory`) and `IDBKeyRange`.
//!
//! Spec: W3C `IndexedDB` 3.0 §4.3 (`IDBFactory`) and §4.7 (`IDBKeyRange`).

use std::cmp::Ordering;

use ae_storage::{IdbKey, IdbKeyRange};

use super::convert::{
    BRAND_KEY_RANGE, idb_key_to_js, js_to_encoded_key, js_to_idb_key, js_to_key_range,
};
use super::events::{cache_get, cache_proto, new_request};
use super::install::{KEY_FACTORY_OBJ, KEY_RANGE_PROTO};
use super::*;
use crate::cell::{JsCell, KIND_ORDINARY};
use crate::exec::PKey;
use crate::exec::exec_run::fail_gc;
use crate::exec::window_extra::window_this;

const BRAND_FACTORY: &str = "IDBFactory";
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

pub(super) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    match id {
        N_IDB_WINDOW_GETTER => {
            window_this(vm, this, false)?;
            cache_get(vm, KEY_FACTORY_OBJ)
        }
        N_IDB_FACTORY_OPEN => open(vm, this, args),
        N_IDB_FACTORY_DELETE_DB => delete_database(vm, this, args),
        N_IDB_FACTORY_DATABASES => databases(vm, this),
        N_IDB_FACTORY_CMP => compare(vm, this, args),
        N_IDB_RANGE_ONLY
        | N_IDB_RANGE_LOWER_BOUND
        | N_IDB_RANGE_UPPER_BOUND
        | N_IDB_RANGE_BOUND => new_range(vm, id, args),
        N_IDB_RANGE_LOWER => range_slot(vm, this, "\0idb.lower"),
        N_IDB_RANGE_UPPER => range_slot(vm, this, "\0idb.upper"),
        N_IDB_RANGE_LOWER_OPEN => range_slot(vm, this, "\0idb.lowerOpen"),
        N_IDB_RANGE_UPPER_OPEN => range_slot(vm, this, "\0idb.upperOpen"),
        N_IDB_RANGE_INCLUDES => includes(vm, this, args),
        _ => Err(host("unknown IndexedDB factory id")),
    }
}

fn require_factory<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<(), Fail<'gc>> {
    if let Some(cell) = this.cell
        && vm.kind(cell)? == KIND_ORDINARY
        && vm.scope.get(cell).map_err(fail_gc)?.name() == BRAND_FACTORY
    {
        return Ok(());
    }
    Err(vm.type_error("Illegal invocation"))
}

fn required<'gc>(vm: &mut Interp<'gc>, args: &[Val<'gc>], count: usize) -> Result<(), Fail<'gc>> {
    if args.len() < count {
        return Err(vm.type_error(&format!(
            "{count} arguments required, but only {} present",
            args.len()
        )));
    }
    Ok(())
}

/// Fails in a document that has no storage.
fn require_storage<'gc>(vm: &mut Interp<'gc>) -> Result<(), Fail<'gc>> {
    let origin = vm.nav_current_url()?.origin().serialize();
    if origin == "null" || origin.is_empty() || vm.idb.host.is_none() {
        return Err(vm.dom_exception(
            "SecurityError",
            "IndexedDB access is denied for this document.",
        ));
    }
    Ok(())
}

fn open<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    require_factory(vm, this)?;
    required(vm, args, 1)?;
    let name = vm.string_units(args[0])?;
    let version = match args.get(1) {
        Some(&value) if !vm.is_undefined(value) => Some(open_version(vm, value)?),
        _ => None,
    };
    require_storage(vm)?;
    let (key, request) = new_request(vm, true, Val::null(), Val::null())?;
    let (id, connection, upgrade) = (vm.idb.id(), vm.idb.id(), vm.idb.id());
    let kind = RequestKind::Open {
        connection,
        upgrade,
        name: name.clone(),
    };
    vm.idb.requests.insert(id, Request { key, kind });
    vm.idb.command(
        Command::Open {
            request: id,
            connection,
            upgrade,
            name,
            version,
        },
        0,
    );
    vm.idb_wake()?;
    Ok(request)
}

/// Web IDL `[EnforceRange] unsigned long long`, which `open` also rejects at 0.
fn open_version<'gc>(vm: &mut Interp<'gc>, value: Val<'gc>) -> Result<u64, Fail<'gc>> {
    let number = vm.to_number(value)?;
    if !number.is_finite() || number < 1.0 || number > MAX_SAFE_INTEGER {
        return Err(vm.type_error("The version must be a positive integer."));
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Ok(number.trunc() as u64)
}

fn delete_database<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    require_factory(vm, this)?;
    required(vm, args, 1)?;
    let name = vm.string_units(args[0])?;
    require_storage(vm)?;
    let (key, request) = new_request(vm, true, Val::null(), Val::null())?;
    let id = vm.idb.id();
    vm.idb.requests.insert(
        id,
        Request {
            key,
            kind: RequestKind::Delete,
        },
    );
    vm.idb
        .command(Command::DeleteDatabase { request: id, name }, 0);
    vm.idb_wake()?;
    Ok(request)
}

fn databases<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    require_factory(vm, this)?;
    match require_storage(vm) {
        Ok(()) => {}
        Err(Fail::Throw(error)) => return vm.promise_reject_value(error),
        Err(other) => return Err(other),
    }
    let constructor = Val::from_cell(vm.promise_ctor);
    let capability = vm.promise_with_resolvers(constructor, false)?;
    let id = vm.idb.id();
    let key = format!("idb.databases.{id}");
    let cache = vm.dom_cache_value()?;
    vm.set_str(cache, &key, capability, true)?;
    vm.idb.requests.insert(
        id,
        Request {
            key,
            kind: RequestKind::Databases,
        },
    );
    vm.idb.command(Command::ListDatabases { request: id }, 0);
    vm.idb_wake()?;
    vm.get_str(capability, "promise")
}

fn compare<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    require_factory(vm, this)?;
    required(vm, args, 2)?;
    let first = js_to_idb_key(vm, args[0])?;
    let second = js_to_idb_key(vm, args[1])?;
    Ok(Val::number(match first.spec_cmp(&second) {
        Ordering::Less => -1.0,
        Ordering::Equal => 0.0,
        Ordering::Greater => 1.0,
    }))
}

/// The key a bound holds: the converted copy, not the caller's object.
fn bound_value<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
) -> Result<(Val<'gc>, IdbKey), Fail<'gc>> {
    let key = js_to_idb_key(vm, value)?;
    Ok((idb_key_to_js(vm, &key)?, key))
}

fn alloc_range<'gc>(
    vm: &mut Interp<'gc>,
    lower: Val<'gc>,
    upper: Val<'gc>,
    lower_open: bool,
    upper_open: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let proto = cache_proto(vm, KEY_RANGE_PROTO)?;
    let cell = vm.alloc_with(|token| {
        let mut object = JsCell::blank(KIND_ORDINARY);
        object.set_proto(token.field(proto));
        object
    })?;
    let range = Val::from_cell(cell);
    vm.def_val(
        cell,
        &PKey::Str(BRAND_KEY_RANGE.into()),
        Val::bool(true),
        false,
        false,
        false,
    )?;
    vm.set_str(range, "\0idb.lower", lower, true)?;
    vm.set_str(range, "\0idb.upper", upper, true)?;
    vm.set_str(range, "\0idb.lowerOpen", Val::bool(lower_open), true)?;
    vm.set_str(range, "\0idb.upperOpen", Val::bool(upper_open), true)?;
    Ok(range)
}

fn new_range<'gc>(vm: &mut Interp<'gc>, id: u32, args: &[Val<'gc>]) -> Result<Val<'gc>, Fail<'gc>> {
    required(vm, args, if id == N_IDB_RANGE_BOUND { 2 } else { 1 })?;
    let flag = |vm: &mut Interp<'gc>, index: usize| match args.get(index) {
        Some(&value) => vm.to_boolean(value),
        None => Ok(false),
    };
    match id {
        N_IDB_RANGE_ONLY => {
            let (value, _) = bound_value(vm, args[0])?;
            alloc_range(vm, value, value, false, false)
        }
        N_IDB_RANGE_LOWER_BOUND => {
            let open = flag(vm, 1)?;
            let (value, _) = bound_value(vm, args[0])?;
            alloc_range(vm, value, Val::undef(), open, true)
        }
        N_IDB_RANGE_UPPER_BOUND => {
            let open = flag(vm, 1)?;
            let (value, _) = bound_value(vm, args[0])?;
            alloc_range(vm, Val::undef(), value, true, open)
        }
        _ => {
            let (lower_open, upper_open) = (flag(vm, 2)?, flag(vm, 3)?);
            let (lower, low) = bound_value(vm, args[0])?;
            let (upper, high) = bound_value(vm, args[1])?;
            match low.spec_cmp(&high) {
                Ordering::Greater => {}
                Ordering::Equal if lower_open || upper_open => {}
                _ => return alloc_range(vm, lower, upper, lower_open, upper_open),
            }
            Err(vm.dom_exception("DataError", "The lower bound is above the upper bound."))
        }
    }
}

fn require_range<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<(), Fail<'gc>> {
    if let Some(cell) = this.cell
        && vm.kind(cell)? == KIND_ORDINARY
    {
        let brand = vm.get_str(this, BRAND_KEY_RANGE)?;
        if vm.to_boolean(brand)? {
            return Ok(());
        }
    }
    Err(vm.type_error("Illegal invocation"))
}

fn range_slot<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    slot: &str,
) -> Result<Val<'gc>, Fail<'gc>> {
    require_range(vm, this)?;
    vm.get_str(this, slot)
}

fn includes<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    require_range(vm, this)?;
    required(vm, args, 1)?;
    let range: IdbKeyRange = js_to_key_range(vm, this)?;
    let key = js_to_encoded_key(vm, args[0])?;
    Ok(Val::bool(range.contains(&key)))
}
