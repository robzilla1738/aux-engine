//! Script objects that receive events, the events themselves, and dispatch.
//!
//! Spec: W3C `IndexedDB` 3.0 §4.1 (`IDBRequest`), §4.2
//! (`IDBVersionChangeEvent`), and §5.9 (firing events).

use ae_gc::Gc;

use super::install::{KEY_OPEN_REQ_PROTO, KEY_REQ_PROTO, KEY_VC_EVENT_PROTO};
use super::registry;
use super::*;
use crate::cell::{JsCell, KIND_DOM_EVENT, KIND_DOM_EVENT_TARGET};
use crate::exec::PKey;
use crate::exec::dom_event::{FLAG_BUBBLES, FLAG_CANCELABLE, FLAG_INITIALIZED, FLAG_TRUSTED};
use crate::exec::exec_run::fail_gc;
use crate::native::apply_new_target;

pub(super) const BRAND_REQ: &str = "IDBRequest";
pub(super) const BRAND_OPEN_REQ: &str = "IDBOpenDBRequest";
pub(super) const BRAND_DB: &str = "IDBDatabase";
pub(super) const BRAND_TX: &str = "IDBTransaction";
const BRAND_VC_EVENT: &str = "\0idb.brand.vcEvent";
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// Trusted, initialized, neither bubbling nor cancelable.
pub(super) const PLAIN: u32 = FLAG_INITIALIZED | FLAG_TRUSTED;
/// The flags of `abort`.
pub(super) const BUBBLING: u32 = PLAIN | FLAG_BUBBLES;
/// The flags of `error`.
pub(super) const ERROR: u32 = PLAIN | FLAG_BUBBLES | FLAG_CANCELABLE;

pub(super) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    this: Val<'gc>,
    args: &[Val<'gc>],
    new_target: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let arg = |index: usize| args.get(index).copied().unwrap_or_else(Val::undef);
    let requests = &[BRAND_REQ, BRAND_OPEN_REQ];
    let opens = &[BRAND_OPEN_REQ];
    match id {
        N_IDB_REQ_RESULT => finished_slot(vm, this, "\0idb.result"),
        N_IDB_REQ_ERROR => finished_slot(vm, this, "\0idb.error"),
        N_IDB_REQ_SOURCE => request_slot(vm, this, "\0idb.source"),
        N_IDB_REQ_TX => request_slot(vm, this, "\0idb.tx"),
        N_IDB_REQ_READY_STATE => {
            let done = is_done(vm, this)?;
            vm.new_string(if done { "done" } else { "pending" })
        }
        N_IDB_REQ_ONSUCCESS_GET => handler_get(vm, this, requests, "success"),
        N_IDB_REQ_ONSUCCESS_SET => handler_set(vm, this, requests, "success", arg(0)),
        N_IDB_REQ_ONERROR_GET => handler_get(vm, this, requests, "error"),
        N_IDB_REQ_ONERROR_SET => handler_set(vm, this, requests, "error", arg(0)),
        N_IDB_OPEN_REQ_ONBLOCKED_GET => handler_get(vm, this, opens, "blocked"),
        N_IDB_OPEN_REQ_ONBLOCKED_SET => handler_set(vm, this, opens, "blocked", arg(0)),
        N_IDB_OPEN_REQ_ONUPGRADE_GET => handler_get(vm, this, opens, "upgradeneeded"),
        N_IDB_OPEN_REQ_ONUPGRADE_SET => handler_set(vm, this, opens, "upgradeneeded", arg(0)),
        N_IDB_VC_EVENT_CTOR => version_change_ctor(vm, args, new_target, construct),
        N_IDB_VC_EVENT_OLD_VERSION => version_change_slot(vm, this, "\0idb.oldVersion"),
        N_IDB_VC_EVENT_NEW_VERSION => version_change_slot(vm, this, "\0idb.newVersion"),
        _ => Err(host("unknown IndexedDB event id")),
    }
}

// ---------- The realm's registry ----------

pub(super) fn cache_proto<'gc>(
    vm: &mut Interp<'gc>,
    key: &str,
) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
    cache_get(vm, key)?
        .cell
        .ok_or_else(|| host("IndexedDB prototype missing from cache"))
}

pub(super) fn cache_get<'gc>(vm: &mut Interp<'gc>, key: &str) -> Result<Val<'gc>, Fail<'gc>> {
    let cache = vm.dom_cache_value()?;
    let found = vm.get_str(cache, key)?;
    // A pending request is not a property of the registry itself.
    if found.cell.is_none() && registry::is_request_key(key) {
        return registry::pending(vm, key);
    }
    Ok(found)
}

/// Lets the collector take an object whose events have all been delivered.
pub(super) fn release<'gc>(vm: &mut Interp<'gc>, key: &str) -> Result<(), Fail<'gc>> {
    if registry::is_request_key(key) {
        return registry::forget(vm, key);
    }
    let cache = vm.dom_cache_value()?;
    vm.set_str(cache, key, Val::undef(), true)
}

/// A new event target of one `IndexedDB` interface, held by the registry until
/// [`release`].
pub(super) fn new_target_object<'gc>(
    vm: &mut Interp<'gc>,
    proto_key: &str,
    brand: &str,
) -> Result<(String, Val<'gc>), Fail<'gc>> {
    let key = vm.dom_event_target_allocate_key()?;
    let val = target_object(vm, proto_key, brand, &key)?;
    let cache = vm.dom_cache_value()?;
    vm.set_str(cache, &key, val, true)?;
    Ok((key, val))
}

fn target_object<'gc>(
    vm: &mut Interp<'gc>,
    proto_key: &str,
    brand: &str,
    key: &str,
) -> Result<Val<'gc>, Fail<'gc>> {
    let proto = cache_proto(vm, proto_key)?;
    let cell = vm.alloc_with(|token| {
        let mut object = JsCell::blank(KIND_DOM_EVENT_TARGET);
        object.set_proto(token.field(proto));
        object.assign_name(brand);
        object.assign_text(key);
        object
    })?;
    Ok(Val::from_cell(cell))
}

/// The receiver as one of `brands`, with its registry key.
pub(super) fn require_target<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    brands: &[&str],
) -> Result<String, Fail<'gc>> {
    let Some(cell) = this.cell else {
        return Err(vm.type_error("Illegal invocation"));
    };
    if vm.kind(cell)? != KIND_DOM_EVENT_TARGET {
        return Err(vm.type_error("Illegal invocation"));
    }
    let object = vm.scope.get(cell).map_err(fail_gc)?;
    if !brands.contains(&object.name()) {
        return Err(vm.type_error("Illegal invocation"));
    }
    Ok(object.text().to_owned())
}

/// A hidden number slot of a script object.
pub(super) fn id_slot<'gc>(
    vm: &mut Interp<'gc>,
    object: Val<'gc>,
    slot: &str,
) -> Result<u64, Fail<'gc>> {
    if object.cell.is_none() {
        return Err(vm.type_error("Illegal invocation"));
    }
    let value = vm.get_str(object, slot)?;
    match vm.as_number(value) {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        Some(number) if number >= 0.0 => Ok(number as u64),
        _ => Err(vm.type_error("Illegal invocation")),
    }
}

pub(super) fn number_value<'gc>(number: u64) -> Val<'gc> {
    #[allow(clippy::cast_precision_loss)]
    Val::number(number as f64)
}

pub(super) fn set_id_slot<'gc>(
    vm: &mut Interp<'gc>,
    object: Val<'gc>,
    slot: &str,
    id: u64,
) -> Result<(), Fail<'gc>> {
    vm.set_str(object, slot, number_value(id), true)
}

// ---------- Requests ----------

/// A pending `IDBRequest` or `IDBOpenDBRequest`.
pub(super) fn new_request<'gc>(
    vm: &mut Interp<'gc>,
    open: bool,
    source: Val<'gc>,
    txn: Val<'gc>,
) -> Result<(String, Val<'gc>), Fail<'gc>> {
    let (proto, brand) = if open {
        (KEY_OPEN_REQ_PROTO, BRAND_OPEN_REQ)
    } else {
        (KEY_REQ_PROTO, BRAND_REQ)
    };
    let (key, request) = registry::keep(vm, |vm, key| target_object(vm, proto, brand, key))?;
    set_pending(vm, request)?;
    vm.set_str(request, "\0idb.source", source, true)?;
    vm.set_str(request, "\0idb.tx", txn, true)?;
    Ok((key, request))
}

pub(super) fn set_pending<'gc>(vm: &mut Interp<'gc>, request: Val<'gc>) -> Result<(), Fail<'gc>> {
    vm.set_str(request, "\0idb.done", Val::bool(false), true)?;
    vm.set_str(request, "\0idb.result", Val::undef(), true)?;
    vm.set_str(request, "\0idb.error", Val::null(), true)
}

pub(super) fn set_done<'gc>(
    vm: &mut Interp<'gc>,
    request: Val<'gc>,
    result: Val<'gc>,
    error: Val<'gc>,
) -> Result<(), Fail<'gc>> {
    vm.set_str(request, "\0idb.done", Val::bool(true), true)?;
    vm.set_str(request, "\0idb.result", result, true)?;
    vm.set_str(request, "\0idb.error", error, true)
}

fn request_slot<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    slot: &str,
) -> Result<Val<'gc>, Fail<'gc>> {
    require_target(vm, this, &[BRAND_REQ, BRAND_OPEN_REQ])?;
    vm.get_str(this, slot)
}

fn is_done<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<bool, Fail<'gc>> {
    let done = request_slot(vm, this, "\0idb.done")?;
    vm.to_boolean(done)
}

/// `result` and `error`, which exist only once the request is done.
fn finished_slot<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    slot: &str,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !is_done(vm, this)? {
        return Err(vm.dom_exception("InvalidStateError", "The request has not finished."));
    }
    vm.get_str(this, slot)
}

// ---------- Handlers ----------

pub(super) fn handler_get<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    brands: &[&str],
    event: &str,
) -> Result<Val<'gc>, Fail<'gc>> {
    let key = require_target(vm, this, brands)?;
    Ok(vm
        .dom_find_active_idl_handler(&key, event)?
        .map_or_else(Val::null, |record| {
            vm.get_str(record, "2").unwrap_or_else(|_| Val::null())
        }))
}

pub(super) fn handler_set<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    brands: &[&str],
    event: &str,
    value: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let key = require_target(vm, this, brands)?;
    if vm.is_callable(value)? {
        vm.dom_activate_or_update_idl_handler(&key, event, value)?;
    } else {
        vm.dom_deactivate_idl_handler(&key, event)?;
    }
    Ok(Val::undef())
}

// ---------- IDBVersionChangeEvent ----------

fn new_event<'gc>(
    vm: &mut Interp<'gc>,
    proto: Gc<'gc, JsCell>,
    event: &str,
    flags: u32,
) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
    let time_stamp = vm.dom_event_next_time_stamp()?;
    let cell = vm.alloc_with(|token| {
        let mut object = JsCell::blank(KIND_DOM_EVENT);
        object.set_proto(token.field(proto));
        object.set_primitive_id(flags);
        object.assign_text(event);
        object.set_number(time_stamp);
        object
    })?;
    vm.dom_event_attach_own_is_trusted(Val::from_cell(cell))?;
    Ok(cell)
}

fn new_version_change<'gc>(
    vm: &mut Interp<'gc>,
    event: &str,
    flags: u32,
    old_version: u64,
    new_version: Option<u64>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let proto = cache_proto(vm, KEY_VC_EVENT_PROTO)?;
    let cell = new_event(vm, proto, event, flags)?;
    let new_version = new_version.map_or_else(Val::null, number_value);
    for (slot, value) in [
        (BRAND_VC_EVENT, Val::bool(true)),
        ("\0idb.oldVersion", number_value(old_version)),
        ("\0idb.newVersion", new_version),
    ] {
        vm.def_val(cell, &PKey::Str(slot.into()), value, false, false, true)?;
    }
    Ok(Val::from_cell(cell))
}

fn version_member<'gc>(vm: &mut Interp<'gc>, value: Val<'gc>) -> Result<u64, Fail<'gc>> {
    let number = vm.to_number(value)?;
    if !number.is_finite() || number < 0.0 || number > MAX_SAFE_INTEGER {
        return Err(vm.type_error("version is out of range"));
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Ok(number.trunc() as u64)
}

fn version_change_ctor<'gc>(
    vm: &mut Interp<'gc>,
    args: &[Val<'gc>],
    new_target: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !construct {
        return Err(vm.type_error("Constructor IDBVersionChangeEvent requires 'new'"));
    }
    let Some(&event) = args.first() else {
        return Err(vm.type_error("1 argument required, but only 0 present"));
    };
    let event = vm.to_string(event)?;
    let mut flags = FLAG_INITIALIZED;
    let mut old_version = 0;
    let mut new_version = None;
    if let Some(&init) = args.get(1)
        && !vm.is_nullish(init)
    {
        if !vm.is_object(init)? {
            return Err(vm.type_error("The event init argument is not an object"));
        }
        for (member, flag) in [("bubbles", FLAG_BUBBLES), ("cancelable", FLAG_CANCELABLE)] {
            let value = vm.get_str(init, member)?;
            if vm.to_boolean(value)? {
                flags |= flag;
            }
        }
        let value = vm.get_str(init, "newVersion")?;
        if !vm.is_nullish(value) {
            new_version = Some(version_member(vm, value)?);
        }
        let value = vm.get_str(init, "oldVersion")?;
        if !vm.is_undefined(value) {
            old_version = version_member(vm, value)?;
        }
    }
    let event = new_version_change(vm, &event, flags, old_version, new_version)?;
    apply_new_target(vm, event, new_target)
}

fn version_change_slot<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    slot: &str,
) -> Result<Val<'gc>, Fail<'gc>> {
    let is_event = match this.cell {
        Some(cell) => vm.kind(cell)? == KIND_DOM_EVENT,
        None => false,
    };
    if is_event {
        let brand = vm.get_str(this, BRAND_VC_EVENT)?;
        if vm.to_boolean(brand)? {
            return vm.get_str(this, slot);
        }
    }
    Err(vm.type_error("Illegal invocation"))
}

// ---------- Dispatch ----------

/// What the listeners of a dispatched event did.
#[derive(Debug, Clone, Copy)]
pub(super) struct Dispatched {
    /// `preventDefault()` was not called.
    pub not_canceled: bool,
    /// A listener threw.
    pub threw: bool,
}

/// Dispatches `event` along `path` and runs the microtasks it queued.
fn dispatch<'gc>(
    vm: &mut Interp<'gc>,
    event: Val<'gc>,
    path: &[String],
) -> Result<Dispatched, Fail<'gc>> {
    let errors = vm.listener_errors;
    let result = vm.dom_dispatch_path_host_trusted(event, path)?;
    let not_canceled = vm.to_boolean(result)?;
    let threw = vm.listener_errors != errors;
    vm.drain_microtasks()?;
    Ok(Dispatched {
        not_canceled,
        threw,
    })
}

/// Fires a plain `Event`.
pub(super) fn fire<'gc>(
    vm: &mut Interp<'gc>,
    event: &str,
    flags: u32,
    path: &[String],
) -> Result<Dispatched, Fail<'gc>> {
    let proto = vm
        .scope
        .handle_from_named_root::<JsCell>(crate::native::DOM_EVENT_PROTO_ROOT)
        .map_err(fail_gc)?;
    let cell = new_event(vm, proto, event, flags)?;
    dispatch(vm, Val::from_cell(cell), path)
}

/// Fires an `IDBVersionChangeEvent`.
pub(super) fn fire_version_change<'gc>(
    vm: &mut Interp<'gc>,
    event: &str,
    path: &[String],
    old_version: u64,
    new_version: Option<u64>,
) -> Result<Dispatched, Fail<'gc>> {
    let event = new_version_change(vm, event, PLAIN, old_version, new_version)?;
    dispatch(vm, event, path)
}

impl<'gc> Interp<'gc> {
    /// Returns an `IndexedDB` object that already released its registry entry
    /// to the registry, so a script's own `dispatchEvent` can reach it.
    pub(crate) fn idb_retain_target(
        &mut self,
        target: Val<'gc>,
        cell: Gc<'gc, JsCell>,
        key: &str,
    ) -> Result<(), Fail<'gc>> {
        if !self
            .scope
            .get(cell)
            .map_err(fail_gc)?
            .name()
            .starts_with("IDB")
        {
            return Ok(());
        }
        let cache = self.dom_cache_value()?;
        self.set_str(cache, key, target, true)
    }
}
