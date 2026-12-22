//! Live W3C `IndexedDB` 3.0 operations, transaction lifecycle, and FIFO event-loop pump.
//!
//! Spec: W3C `IndexedDB` 3.0 §3.1–§3.7, §4.1 (`open`), §4.2 (`transaction`),
//! §4.3 (`abort`/`commit`), §5 (`IDBObjectStore`/`IDBIndex`/`IDBCursor`).

use ae_base::StoragePartitionId;
use ae_gc::Gc;
use ae_storage::{
    CursorDirection, DEFAULT_STORAGE_QUOTA, IdbDurability, IdbKey, IdbKeyRange, IdbMode,
    IndexOptions, Partition, StoreOptions, deserialize,
};

use super::convert::{
    BRAND_KEY_RANGE, extract_key_range, graph_to_js, idb_fail, idb_key_to_js, js_to_graph,
    js_to_idb_key, js_to_key_path, js_to_key_range, key_path_to_js, storage_fail,
};
use super::install::{
    KEY_CURSOR_PROTO, KEY_CURSOR_VALUE_PROTO, KEY_DB_PROTO, KEY_FACTORY_OBJ, KEY_INDEX_PROTO,
    KEY_OPEN_REQ_PROTO, KEY_PUMP_FN, KEY_RANGE_PROTO, KEY_REQ_PROTO, KEY_STORE_PROTO, KEY_TX_PROTO,
    KEY_VC_EVENT_PROTO,
};
use super::{
    IdbDomError, LiveCursor, LiveTx, OpenDb, PendingOp, direction_str, durability_str, idb_cmp,
    mode_str, parse_cursor_direction, parse_durability, parse_mode,
};
use crate::cell::{JsCell, KIND_ARRAY, KIND_DOM_EVENT, KIND_DOM_EVENT_TARGET, KIND_ORDINARY};
use crate::exec::dom_event::{FLAG_BUBBLES, FLAG_CANCELABLE, FLAG_INITIALIZED, FLAG_TRUSTED};
use crate::exec::exec_run::fail_gc;
use crate::exec::window_extra::window_this;
use crate::exec::{Fail, Interp, PKey, Val, host};
use crate::native::apply_new_target;

const BRAND_FACTORY: &str = "IDBFactory";
const BRAND_REQ: &str = "IDBRequest";
const BRAND_OPEN_REQ: &str = "IDBOpenDBRequest";
const BRAND_DB: &str = "IDBDatabase";
const BRAND_TX: &str = "IDBTransaction";
const BRAND_STORE: &str = "\0idb.brand.store";
const BRAND_INDEX: &str = "\0idb.brand.index";
const BRAND_CURSOR: &str = "\0idb.brand.cursor";
const BRAND_CURSOR_VAL: &str = "\0idb.brand.cursorValue";
const BRAND_VC_EVENT: &str = "\0idb.brand.vcEvent";

const MAX_SAFE_INTEGER_U64: u64 = 9_007_199_254_740_991;

// ---------- Helpers ----------

fn next_id(vm: &mut Interp<'_>) -> u64 {
    vm.idb.next_id = vm.idb.next_id.saturating_add(1);
    vm.idb.next_id
}

fn current_origin<'gc>(vm: &mut Interp<'gc>) -> Result<String, Fail<'gc>> {
    let url = vm.nav_current_url()?;
    let origin = url.origin().serialize();
    if origin == "null" || origin.is_empty() {
        return Err(vm.dom_exception(
            "SecurityError",
            "IndexedDB access is denied in an opaque origin.",
        ));
    }
    Ok(origin)
}

fn ensure_partition<'a>(state: &'a mut super::IdbState, origin: &str) -> &'a mut Partition {
    let next = state.next_partition_id.saturating_add(1);
    let inserted = !state.partitions.contains_key(origin);
    let part = state
        .partitions
        .entry(origin.to_owned())
        .or_insert_with(|| Partition::new(StoragePartitionId::new(next), DEFAULT_STORAGE_QUOTA));
    if inserted {
        state.next_partition_id = next;
    }
    part
}

fn cache_proto<'gc>(vm: &mut Interp<'gc>, key: &str) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
    let cache = vm.dom_cache_value()?;
    vm.get_str(cache, key)?
        .cell
        .ok_or_else(|| host("IndexedDB prototype missing from cache"))
}

fn require_brand<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    kind: u8,
    brands: &[&str],
) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
    let Some(cell) = this.cell else {
        return Err(vm.type_error("Illegal invocation"));
    };
    if vm.kind(cell)? != kind {
        return Err(vm.type_error("Illegal invocation"));
    }
    let name = vm.scope.get(cell).map_err(fail_gc)?.name().to_owned();
    if brands.iter().any(|b| *b == name) {
        Ok(cell)
    } else {
        Err(vm.type_error("Illegal invocation"))
    }
}

fn require_ordinary_brand<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    brands: &[&str],
) -> Result<Val<'gc>, Fail<'gc>> {
    let Some(cell) = this.cell else {
        return Err(vm.type_error("Illegal invocation"));
    };
    if vm.kind(cell)? != KIND_ORDINARY {
        return Err(vm.type_error("Illegal invocation"));
    }
    for brand in brands {
        let marker = vm.get_str(this, brand)?;
        if !vm.is_undefined(marker) && vm.to_boolean(marker)? {
            return Ok(this);
        }
    }
    Err(vm.type_error("Illegal invocation"))
}

fn alloc_et<'gc>(
    vm: &mut Interp<'gc>,
    proto_key: &str,
    brand: &str,
) -> Result<(String, Val<'gc>), Fail<'gc>> {
    let proto = cache_proto(vm, proto_key)?;
    let key = vm.dom_event_target_allocate_key()?;
    let cell = vm.alloc_with(|token| {
        let mut obj = JsCell::blank(KIND_DOM_EVENT_TARGET);
        obj.set_proto(token.field(proto));
        obj.assign_name(&brand);
        obj.assign_text(&key);
        obj
    })?;
    let val = Val::from_cell(cell);
    let cache = vm.dom_cache_value()?;
    vm.set_str(cache, &key, val, true)?;
    Ok((key, val))
}

fn alloc_req<'gc>(
    vm: &mut Interp<'gc>,
    open: bool,
    source: Val<'gc>,
    tx: Val<'gc>,
) -> Result<(String, Val<'gc>), Fail<'gc>> {
    let (proto_key, brand) = if open {
        (KEY_OPEN_REQ_PROTO, BRAND_OPEN_REQ)
    } else {
        (KEY_REQ_PROTO, BRAND_REQ)
    };
    let (key, val) = alloc_et(vm, proto_key, brand)?;
    let pending = vm.new_string("pending")?;
    vm.set_str(val, "\0idb.readyState", pending, true)?;
    vm.set_str(val, "\0idb.result", Val::undef(), true)?;
    vm.set_str(val, "\0idb.error", Val::null(), true)?;
    vm.set_str(val, "\0idb.source", source, true)?;
    vm.set_str(val, "\0idb.tx", tx, true)?;
    Ok((key, val))
}

fn cache_get<'gc>(vm: &mut Interp<'gc>, key: &str) -> Result<Val<'gc>, Fail<'gc>> {
    let cache = vm.dom_cache_value()?;
    vm.get_str(cache, key)
}

fn schedule_op<'gc>(vm: &mut Interp<'gc>, op: PendingOp) -> Result<(), Fail<'gc>> {
    vm.idb.queue.push_back(op);
    if !vm.idb.pump_scheduled {
        let cache = vm.dom_cache_value()?;
        let pump_fn = vm.get_str(cache, KEY_PUMP_FN)?;
        vm.queue_event_loop_task(pump_fn, &[])?;
        vm.idb.pump_scheduled = true;
    }
    Ok(())
}

fn handler_get<'gc>(
    vm: &mut Interp<'gc>,
    key: &str,
    event_type: &str,
) -> Result<Val<'gc>, Fail<'gc>> {
    Ok(vm
        .dom_find_active_idl_handler(key, event_type)?
        .map_or_else(Val::null, |rec| {
            vm.get_str(rec, "2").unwrap_or_else(|_| Val::null())
        }))
}

fn handler_set<'gc>(
    vm: &mut Interp<'gc>,
    key: &str,
    event_type: &str,
    value: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if vm.is_callable(value)? {
        vm.dom_activate_or_update_idl_handler(key, event_type, value)?;
    } else {
        vm.dom_deactivate_idl_handler(key, event_type)?;
    }
    Ok(Val::undef())
}

fn dispatch_simple<'gc>(
    vm: &mut Interp<'gc>,
    event_type: &str,
    flags: u32,
    path: &[String],
) -> Result<bool, Fail<'gc>> {
    let proto = vm
        .scope
        .handle_from_named_root::<JsCell>(crate::native::DOM_EVENT_PROTO_ROOT)
        .map_err(fail_gc)?;
    let ts = vm.dom_event_next_time_stamp()?;
    let cell = vm.alloc_with(|token| {
        let mut c = JsCell::blank(KIND_DOM_EVENT);
        c.set_proto(token.field(proto));
        c.set_primitive_id(flags);
        c.assign_text(&event_type);
        c.set_number(ts);
        c
    })?;
    let event = Val::from_cell(cell);
    vm.dom_event_attach_own_is_trusted(event)?;
    let res = vm.dom_dispatch_path_host_trusted(event, path)?;
    vm.to_boolean(res)
}

fn alloc_vc_event<'gc>(
    vm: &mut Interp<'gc>,
    event_type: &str,
    flags: u32,
    old_version: u64,
    new_version: Option<u64>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let proto = cache_proto(vm, KEY_VC_EVENT_PROTO)?;
    let ts = vm.dom_event_next_time_stamp()?;
    let cell = vm.alloc_with(|token| {
        let mut c = JsCell::blank(KIND_DOM_EVENT);
        c.set_proto(token.field(proto));
        c.set_primitive_id(flags);
        c.assign_text(&event_type);
        c.set_number(ts);
        c
    })?;
    let val = Val::from_cell(cell);
    vm.dom_event_attach_own_is_trusted(val)?;
    vm.def_val(
        cell,
        &PKey::Str(BRAND_VC_EVENT.into()),
        Val::bool(true),
        false,
        false,
        false,
    )?;
    #[allow(clippy::cast_precision_loss)]
    vm.def_val(
        cell,
        &PKey::Str("\0idb.oldVersion".into()),
        Val::number(old_version as f64),
        false,
        false,
        true,
    )?;
    #[allow(clippy::cast_precision_loss)]
    let nv = new_version.map_or_else(Val::null, |v| Val::number(v as f64));
    vm.def_val(
        cell,
        &PKey::Str("\0idb.newVersion".into()),
        nv,
        false,
        false,
        true,
    )?;
    Ok(val)
}

fn require_active_tx<'gc>(
    vm: &mut Interp<'gc>,
    tx_id: u64,
    writable: bool,
) -> Result<(), Fail<'gc>> {
    let Some(tx) = vm.idb.txs.get(&tx_id) else {
        return Err(vm.dom_exception("InvalidStateError", "transaction not found"));
    };
    if !tx.active || tx.aborted || tx.finished || tx.tx.is_none() {
        return Err(vm.dom_exception("TransactionInactiveError", "The transaction is not active."));
    }
    if writable && tx.mode == IdbMode::ReadOnly {
        return Err(vm.dom_exception("ReadOnlyError", "The transaction is read-only."));
    }
    Ok(())
}

fn read_u64_slot<'gc>(vm: &mut Interp<'gc>, obj: Val<'gc>, slot: &str) -> Result<u64, Fail<'gc>> {
    let raw = vm.get_str(obj, slot)?;
    let n = vm.to_number(raw)?;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Ok(n as u64)
}

fn parse_limit<'gc>(vm: &mut Interp<'gc>, val: Val<'gc>) -> Result<Option<usize>, Fail<'gc>> {
    if vm.is_undefined(val) {
        return Ok(None);
    }
    let n = vm.to_number(val)?;
    if !n.is_finite() || n <= 0.0 {
        return Ok(Some(0));
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Ok(Some(usize::try_from(n as u64).unwrap_or(usize::MAX)))
}

fn parse_enforce_range_u64<'gc>(vm: &mut Interp<'gc>, val: Val<'gc>) -> Result<u64, Fail<'gc>> {
    let n = vm.to_number(val)?;
    if !n.is_finite() || n < 0.0 || n > MAX_SAFE_INTEGER_U64 as f64 {
        return Err(vm.type_error("version must be a finite positive integer"));
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let out = n.trunc() as u64;
    Ok(out)
}

fn alloc_key_range<'gc>(
    vm: &mut Interp<'gc>,
    lower: Val<'gc>,
    upper: Val<'gc>,
    lower_open: bool,
    upper_open: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let proto = cache_proto(vm, KEY_RANGE_PROTO)?;
    let cell = vm.alloc_with(|token| {
        let mut c = JsCell::blank(KIND_ORDINARY);
        c.set_proto(token.field(proto));
        c
    })?;
    let val = Val::from_cell(cell);
    vm.def_val(
        cell,
        &PKey::Str(BRAND_KEY_RANGE.into()),
        Val::bool(true),
        false,
        false,
        false,
    )?;
    vm.set_str(val, "\0idb.lower", lower, true)?;
    vm.set_str(val, "\0idb.upper", upper, true)?;
    vm.set_str(val, "\0idb.lowerOpen", Val::bool(lower_open), true)?;
    vm.set_str(val, "\0idb.upperOpen", Val::bool(upper_open), true)?;
    Ok(val)
}

fn make_store_obj<'gc>(
    vm: &mut Interp<'gc>,
    tx_id: u64,
    tx_val: Val<'gc>,
    store_name: &str,
) -> Result<Val<'gc>, Fail<'gc>> {
    let proto = cache_proto(vm, KEY_STORE_PROTO)?;
    let cell = vm.alloc_with(|token| {
        let mut c = JsCell::blank(KIND_ORDINARY);
        c.set_proto(token.field(proto));
        c
    })?;
    let val = Val::from_cell(cell);
    vm.def_val(
        cell,
        &PKey::Str(BRAND_STORE.into()),
        Val::bool(true),
        false,
        false,
        false,
    )?;
    #[allow(clippy::cast_precision_loss)]
    vm.set_str(val, "\0idb.txId", Val::number(tx_id as f64), true)?;
    vm.set_str(val, "\0idb.tx", tx_val, true)?;
    let name_val = vm.new_string(store_name)?;
    vm.set_str(val, "\0idb.name", name_val, true)?;
    Ok(val)
}

fn make_index_obj<'gc>(
    vm: &mut Interp<'gc>,
    tx_id: u64,
    store_val: Val<'gc>,
    store_name: &str,
    index_name: &str,
) -> Result<Val<'gc>, Fail<'gc>> {
    let proto = cache_proto(vm, KEY_INDEX_PROTO)?;
    let cell = vm.alloc_with(|token| {
        let mut c = JsCell::blank(KIND_ORDINARY);
        c.set_proto(token.field(proto));
        c
    })?;
    let val = Val::from_cell(cell);
    vm.def_val(
        cell,
        &PKey::Str(BRAND_INDEX.into()),
        Val::bool(true),
        false,
        false,
        false,
    )?;
    #[allow(clippy::cast_precision_loss)]
    vm.set_str(val, "\0idb.txId", Val::number(tx_id as f64), true)?;
    vm.set_str(val, "\0idb.store", store_val, true)?;
    let sn = vm.new_string(store_name)?;
    let idx_n = vm.new_string(index_name)?;
    vm.set_str(val, "\0idb.storeName", sn, true)?;
    vm.set_str(val, "\0idb.name", idx_n, true)?;
    Ok(val)
}

fn make_cursor_obj<'gc>(
    vm: &mut Interp<'gc>,
    cursor_id: u64,
    with_value: bool,
    source: Val<'gc>,
    req: Val<'gc>,
    direction: CursorDirection,
) -> Result<(String, Val<'gc>), Fail<'gc>> {
    let proto_key = if with_value {
        KEY_CURSOR_VALUE_PROTO
    } else {
        KEY_CURSOR_PROTO
    };
    let proto = cache_proto(vm, proto_key)?;
    let cell = vm.alloc_with(|token| {
        let mut c = JsCell::blank(KIND_ORDINARY);
        c.set_proto(token.field(proto));
        c
    })?;
    let val = Val::from_cell(cell);
    vm.def_val(
        cell,
        &PKey::Str(BRAND_CURSOR.into()),
        Val::bool(true),
        false,
        false,
        false,
    )?;
    if with_value {
        vm.def_val(
            cell,
            &PKey::Str(BRAND_CURSOR_VAL.into()),
            Val::bool(true),
            false,
            false,
            false,
        )?;
    }
    #[allow(clippy::cast_precision_loss)]
    vm.set_str(val, "\0idb.cursorId", Val::number(cursor_id as f64), true)?;
    vm.set_str(val, "\0idb.source", source, true)?;
    vm.set_str(val, "\0idb.request", req, true)?;
    let dir_val = vm.new_string(direction_str(direction))?;
    vm.set_str(val, "\0idb.direction", dir_val, true)?;
    vm.set_str(val, "\0idb.key", Val::undef(), true)?;
    vm.set_str(val, "\0idb.primaryKey", Val::undef(), true)?;
    vm.set_str(val, "\0idb.value", Val::undef(), true)?;
    let key = format!("idb.cursor.{cursor_id}");
    let cache = vm.dom_cache_value()?;
    vm.set_str(cache, &key, val, true)?;
    Ok((key, val))
}

fn settle_req_ok<'gc>(
    vm: &mut Interp<'gc>,
    req_key: &str,
    result: Val<'gc>,
    tx_id: Option<u64>,
) -> Result<(), Fail<'gc>> {
    let req = cache_get(vm, req_key)?;
    let done = vm.new_string("done")?;
    vm.set_str(req, "\0idb.readyState", done, true)?;
    vm.set_str(req, "\0idb.result", result, true)?;
    vm.set_str(req, "\0idb.error", Val::null(), true)?;
    if let Some(id) = tx_id
        && let Some(tx) = vm.idb.txs.get_mut(&id)
    {
        tx.active = true;
    }
    let _ = dispatch_simple(
        vm,
        "success",
        FLAG_INITIALIZED | FLAG_TRUSTED,
        &[req_key.to_owned()],
    )?;
    if let Some(id) = tx_id
        && let Some(tx) = vm.idb.txs.get_mut(&id)
    {
        tx.active = false;
    }
    Ok(())
}

fn settle_req_err<'gc>(
    vm: &mut Interp<'gc>,
    req_key: &str,
    err: IdbDomError,
    msg: &str,
    tx_id: Option<u64>,
) -> Result<(), Fail<'gc>> {
    let req = cache_get(vm, req_key)?;
    let done = vm.new_string("done")?;
    let exc = vm.dom_exception_value(err.name(), msg)?;
    vm.set_str(req, "\0idb.readyState", done, true)?;
    vm.set_str(req, "\0idb.result", Val::undef(), true)?;
    vm.set_str(req, "\0idb.error", exc, true)?;
    let path = if let Some(id) = tx_id
        && let Some(tx) = vm.idb.txs.get_mut(&id)
    {
        tx.active = true;
        vec![req_key.to_owned(), tx.tx_key.clone(), tx.db_key.clone()]
    } else {
        vec![req_key.to_owned()]
    };
    let not_canceled = dispatch_simple(
        vm,
        "error",
        FLAG_BUBBLES | FLAG_CANCELABLE | FLAG_INITIALIZED | FLAG_TRUSTED,
        &path,
    )?;
    if let Some(id) = tx_id {
        if let Some(tx) = vm.idb.txs.get_mut(&id) {
            tx.active = false;
        }
        if not_canceled {
            abort_tx_internal(vm, id, err, msg)?;
        }
    }
    Ok(())
}

fn abort_tx_internal<'gc>(
    vm: &mut Interp<'gc>,
    tx_id: u64,
    err: IdbDomError,
    msg: &str,
) -> Result<(), Fail<'gc>> {
    let (tx_key, already_finished) = {
        let Some(tx) = vm.idb.txs.get_mut(&tx_id) else {
            return Ok(());
        };
        if tx.finished {
            return Ok(());
        }
        if tx.aborted {
            return Ok(());
        }
        tx.aborted = true;
        tx.active = false;
        tx.error = Some(err);
        if let Some(mut inner) = tx.tx.take() {
            inner.abort();
        }
        (tx.tx_key.clone(), tx.finished)
    };
    if !already_finished {
        let tx_obj = cache_get(vm, &tx_key)?;
        let exc = vm.dom_exception_value(err.name(), msg)?;
        vm.set_str(tx_obj, "\0idb.error", exc, true)?;
        schedule_op(vm, PendingOp::FinishTx { tx_id })?;
    }
    Ok(())
}

fn bump_tx_pending(vm: &mut Interp<'_>, tx_id: u64) {
    if let Some(tx) = vm.idb.txs.get_mut(&tx_id) {
        tx.pending_requests = tx.pending_requests.saturating_add(1);
    }
}

fn maybe_schedule_finish<'gc>(vm: &mut Interp<'gc>, tx_id: u64) -> Result<(), Fail<'gc>> {
    let should_finish = if let Some(tx) = vm.idb.txs.get_mut(&tx_id) {
        tx.pending_requests = tx.pending_requests.saturating_sub(1);
        !tx.finished && tx.pending_requests == 0
    } else {
        false
    };
    if should_finish {
        schedule_op(vm, PendingOp::FinishTx { tx_id })?;
    }
    Ok(())
}

// ---------- Window / IDBFactory ----------

pub(super) fn window_indexed_db<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    window_this(vm, this, false)?;
    cache_get(vm, KEY_FACTORY_OBJ)
}

fn require_factory<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<(), Fail<'gc>> {
    require_brand(vm, this, KIND_ORDINARY, &[BRAND_FACTORY])?;
    Ok(())
}

pub(super) fn factory_open<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    name_val: Val<'gc>,
    version_val: Val<'gc>,
    arg_count: usize,
) -> Result<Val<'gc>, Fail<'gc>> {
    require_factory(vm, this)?;
    let origin = current_origin(vm)?;
    let name = vm.to_string(name_val)?;
    let version = if arg_count >= 2 && !vm.is_undefined(version_val) {
        let v = parse_enforce_range_u64(vm, version_val)?;
        if v == 0 {
            return Err(vm.type_error("The version provided must not be 0."));
        }
        Some(v)
    } else {
        None
    };
    let (req_key, req_val) = alloc_req(vm, true, Val::null(), Val::null())?;
    schedule_op(
        vm,
        PendingOp::OpenDb {
            req_key,
            origin,
            name,
            version,
        },
    )?;
    Ok(req_val)
}

pub(super) fn factory_delete_database<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    name_val: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    require_factory(vm, this)?;
    let origin = current_origin(vm)?;
    let name = vm.to_string(name_val)?;
    let (req_key, req_val) = alloc_req(vm, true, Val::null(), Val::null())?;
    schedule_op(
        vm,
        PendingOp::DeleteDb {
            req_key,
            origin,
            name,
        },
    )?;
    Ok(req_val)
}

pub(super) fn factory_databases<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    require_factory(vm, this)?;
    let origin = match current_origin(vm) {
        Ok(o) => o,
        Err(Fail::Throw(err)) => return vm.promise_reject_value(err),
        Err(other) => return Err(other),
    };
    let rows = match vm.idb.partitions.get(&origin) {
        Some(p) => p.database_names().unwrap_or_default(),
        None => Vec::new(),
    };
    let arr = vm.new_array()?;
    for (idx, (name, ver)) in rows.into_iter().enumerate() {
        let obj = vm.new_object()?;
        let n = vm.new_string(&name)?;
        vm.set_str(obj, "name", n, true)?;
        #[allow(clippy::cast_precision_loss)]
        vm.set_str(obj, "version", Val::number(ver as f64), true)?;
        let k = u32::try_from(idx).map_or_else(|_| PKey::Str(idx.to_string().into()), PKey::Index);
        vm.create_data_property_or_throw(arr, &k, obj)?;
    }
    vm.promise_resolve_op(Val::from_cell(vm.promise_ctor), arr)
}

pub(super) fn factory_cmp<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    a_val: Val<'gc>,
    b_val: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    require_factory(vm, this)?;
    let a = js_to_idb_key(vm, a_val)?;
    let b = js_to_idb_key(vm, b_val)?;
    let ord = idb_cmp(&a, &b).map_err(|e| idb_fail(vm, e, "invalid key"))?;
    Ok(Val::number(f64::from(ord)))
}

// ---------- IDBKeyRange ----------

pub(super) fn range_only<'gc>(vm: &mut Interp<'gc>, val: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let _ = js_to_idb_key(vm, val)?;
    alloc_key_range(vm, val, val, false, false)
}

pub(super) fn range_lower_bound<'gc>(
    vm: &mut Interp<'gc>,
    lower_val: Val<'gc>,
    open_val: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let _ = js_to_idb_key(vm, lower_val)?;
    let open = vm.to_boolean(open_val)?;
    alloc_key_range(vm, lower_val, Val::undef(), open, true)
}

pub(super) fn range_upper_bound<'gc>(
    vm: &mut Interp<'gc>,
    upper_val: Val<'gc>,
    open_val: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let _ = js_to_idb_key(vm, upper_val)?;
    let open = vm.to_boolean(open_val)?;
    alloc_key_range(vm, Val::undef(), upper_val, true, open)
}

pub(super) fn range_bound<'gc>(
    vm: &mut Interp<'gc>,
    lower_val: Val<'gc>,
    upper_val: Val<'gc>,
    lower_open_val: Val<'gc>,
    upper_open_val: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let lower = js_to_idb_key(vm, lower_val)?;
    let upper = js_to_idb_key(vm, upper_val)?;
    let lower_open = vm.to_boolean(lower_open_val)?;
    let upper_open = vm.to_boolean(upper_open_val)?;
    IdbKeyRange::bound_keys(&lower, &upper, lower_open, upper_open)
        .map_err(|e| storage_fail(vm, &e))?;
    alloc_key_range(vm, lower_val, upper_val, lower_open, upper_open)
}

pub(super) fn range_prop<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    slot: &str,
) -> Result<Val<'gc>, Fail<'gc>> {
    require_ordinary_brand(vm, this, &[BRAND_KEY_RANGE])?;
    vm.get_str(this, slot)
}

pub(super) fn range_includes<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    key_val: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    require_ordinary_brand(vm, this, &[BRAND_KEY_RANGE])?;
    let range = extract_key_range(vm, this)?.ok_or_else(|| vm.type_error("Illegal invocation"))?;
    let encoded = js_to_idb_key(vm, key_val)?
        .encode()
        .map_err(|e| storage_fail(vm, &e))?;
    Ok(Val::bool(range.contains(&encoded)))
}

// ---------- IDBRequest / IDBOpenDBRequest ----------

pub(super) fn req_result<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    require_brand(
        vm,
        this,
        KIND_DOM_EVENT_TARGET,
        &[BRAND_REQ, BRAND_OPEN_REQ],
    )?;
    let rs = vm.get_str(this, "\0idb.readyState")?;
    let state = vm.to_string(rs)?;
    if state != "done" {
        return Err(vm.dom_exception("InvalidStateError", "The request has not finished."));
    }
    vm.get_str(this, "\0idb.result")
}

pub(super) fn req_error<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    require_brand(
        vm,
        this,
        KIND_DOM_EVENT_TARGET,
        &[BRAND_REQ, BRAND_OPEN_REQ],
    )?;
    let rs = vm.get_str(this, "\0idb.readyState")?;
    let state = vm.to_string(rs)?;
    if state != "done" {
        return Err(vm.dom_exception("InvalidStateError", "The request has not finished."));
    }
    vm.get_str(this, "\0idb.error")
}

pub(super) fn req_prop<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    slot: &str,
) -> Result<Val<'gc>, Fail<'gc>> {
    require_brand(
        vm,
        this,
        KIND_DOM_EVENT_TARGET,
        &[BRAND_REQ, BRAND_OPEN_REQ],
    )?;
    vm.get_str(this, slot)
}

pub(super) fn req_ready_state<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    require_brand(
        vm,
        this,
        KIND_DOM_EVENT_TARGET,
        &[BRAND_REQ, BRAND_OPEN_REQ],
    )?;
    vm.get_str(this, "\0idb.readyState")
}

pub(super) fn idb_handler_get<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    event_type: &str,
) -> Result<Val<'gc>, Fail<'gc>> {
    let cell = require_brand(
        vm,
        this,
        KIND_DOM_EVENT_TARGET,
        &[BRAND_REQ, BRAND_OPEN_REQ],
    )?;
    let key = vm.scope.get(cell).map_err(fail_gc)?.text().to_owned();
    handler_get(vm, &key, event_type)
}

pub(super) fn idb_handler_set<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    event_type: &str,
    val: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let cell = require_brand(
        vm,
        this,
        KIND_DOM_EVENT_TARGET,
        &[BRAND_REQ, BRAND_OPEN_REQ],
    )?;
    let key = vm.scope.get(cell).map_err(fail_gc)?.text().to_owned();
    handler_set(vm, &key, event_type, val)
}

pub(super) fn open_req_handler_get<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    event_type: &str,
) -> Result<Val<'gc>, Fail<'gc>> {
    let cell = require_brand(vm, this, KIND_DOM_EVENT_TARGET, &[BRAND_OPEN_REQ])?;
    let key = vm.scope.get(cell).map_err(fail_gc)?.text().to_owned();
    handler_get(vm, &key, event_type)
}

pub(super) fn open_req_handler_set<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    event_type: &str,
    val: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let cell = require_brand(vm, this, KIND_DOM_EVENT_TARGET, &[BRAND_OPEN_REQ])?;
    let key = vm.scope.get(cell).map_err(fail_gc)?.text().to_owned();
    handler_set(vm, &key, event_type, val)
}

// ---------- IDBVersionChangeEvent ----------

pub(super) fn version_change_event_ctor<'gc>(
    vm: &mut Interp<'gc>,
    type_arg: Val<'gc>,
    init: Val<'gc>,
    arg_count: usize,
    new_target: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !construct {
        return Err(vm.type_error("Constructor IDBVersionChangeEvent requires 'new'"));
    }
    if arg_count == 0 {
        return Err(vm.type_error("1 argument required, but only 0 present"));
    }
    let event_type = vm.to_string(type_arg)?;
    let mut flags = FLAG_INITIALIZED;
    let mut old_version = 0_u64;
    let mut new_version = None;
    if arg_count >= 2 && !vm.is_nullish(init) {
        if !vm.is_object(init)? {
            return Err(vm.type_error("The event init argument is not an object"));
        }
        let bubbles_val = vm.get_str(init, "bubbles")?;
        if vm.to_boolean(bubbles_val)? {
            flags |= FLAG_BUBBLES;
        }
        let cancelable_val = vm.get_str(init, "cancelable")?;
        if vm.to_boolean(cancelable_val)? {
            flags |= FLAG_CANCELABLE;
        }
        let ov = vm.get_str(init, "oldVersion")?;
        if !vm.is_undefined(ov) {
            old_version = parse_enforce_range_u64(vm, ov).unwrap_or(0);
        }
        let nv = vm.get_str(init, "newVersion")?;
        if !vm.is_nullish(nv) {
            new_version = Some(parse_enforce_range_u64(vm, nv).unwrap_or(0));
        }
    }
    let event = alloc_vc_event(vm, &event_type, flags, old_version, new_version)?;
    apply_new_target(vm, event, new_target)
}

pub(super) fn vc_event_prop<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    slot: &str,
) -> Result<Val<'gc>, Fail<'gc>> {
    let Some(cell) = this.cell else {
        return Err(vm.type_error("Illegal invocation"));
    };
    if vm.kind(cell)? != KIND_DOM_EVENT {
        return Err(vm.type_error("Illegal invocation"));
    }
    let brand = vm.get_str(this, BRAND_VC_EVENT)?;
    if vm.is_undefined(brand) || !vm.to_boolean(brand)? {
        return Err(vm.type_error("Illegal invocation"));
    }
    vm.get_str(this, slot)
}

// ---------- IDBDatabase ----------

fn require_db_id<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
    require_brand(vm, this, KIND_DOM_EVENT_TARGET, &[BRAND_DB])?;
    read_u64_slot(vm, this, "\0idb.dbId")
}

pub(super) fn db_name<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let id = require_db_id(vm, this)?;
    let name = vm
        .idb
        .dbs
        .get(&id)
        .map(|d| d.name.clone())
        .ok_or_else(|| vm.dom_exception("InvalidStateError", "database handle missing"))?;
    vm.new_string(&name)
}

pub(super) fn db_version<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let id = require_db_id(vm, this)?;
    let ver = vm
        .idb
        .dbs
        .get(&id)
        .map(|d| d.version)
        .ok_or_else(|| vm.dom_exception("InvalidStateError", "database handle missing"))?;
    #[allow(clippy::cast_precision_loss)]
    Ok(Val::number(ver as f64))
}

pub(super) fn db_store_names<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let id = require_db_id(vm, this)?;
    let names = {
        let Some(db) = vm.idb.dbs.get(&id) else {
            return Err(vm.dom_exception("InvalidStateError", "database handle missing"));
        };
        if let Some(tx_id) = db.versionchange_tx
            && let Some(live) = vm.idb.txs.get(&tx_id)
            && let Some(inner) = live.tx.as_ref()
        {
            inner.object_store_names().unwrap_or_default()
        } else if let Some(part) = vm.idb.partitions.get(&db.origin) {
            part.begin(ae_storage::TxMode::ReadOnly)
                .object_store_names(&db.name)
                .unwrap_or_default()
        } else {
            Vec::new()
        }
    };
    vm.collections_string_list(&names)
}

pub(super) fn db_create_store<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    name_val: Val<'gc>,
    options_val: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let db_id = require_db_id(vm, this)?;
    let store_name = vm.to_string(name_val)?;
    let (key_path, auto_increment) = if vm.is_nullish(options_val) {
        (None, false)
    } else {
        if !vm.is_object(options_val)? {
            return Err(vm.type_error("createObjectStore options must be an object"));
        }
        let kp_val = vm.get_str(options_val, "keyPath")?;
        let ai_val = vm.get_str(options_val, "autoIncrement")?;
        (js_to_key_path(vm, kp_val)?, vm.to_boolean(ai_val)?)
    };
    let tx_id = vm
        .idb
        .dbs
        .get(&db_id)
        .and_then(|d| d.versionchange_tx)
        .ok_or_else(|| {
            vm.dom_exception(
                "InvalidStateError",
                "createObjectStore must be called inside a versionchange transaction",
            )
        })?;
    require_active_tx(vm, tx_id, true)?;
    let opts = StoreOptions {
        key_path,
        auto_increment,
        indexes: Vec::new(),
    };
    let tx_key = {
        let Some(tx) = vm.idb.txs.get_mut(&tx_id) else {
            return Err(vm.dom_exception("TransactionInactiveError", "tx missing"));
        };
        let tx_key = tx.tx_key.clone();
        let Some(inner) = tx.tx.as_mut() else {
            return Err(vm.dom_exception("TransactionInactiveError", "tx finished"));
        };
        if let Err(err) = inner.create_store_with_options(&store_name, &opts) {
            return Err(storage_fail(vm, &err));
        }
        tx_key
    };
    let tx_val = cache_get(vm, &tx_key)?;
    make_store_obj(vm, tx_id, tx_val, &store_name)
}

pub(super) fn db_delete_store<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    name_val: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let db_id = require_db_id(vm, this)?;
    let store_name = vm.to_string(name_val)?;
    let tx_id = vm
        .idb
        .dbs
        .get(&db_id)
        .and_then(|d| d.versionchange_tx)
        .ok_or_else(|| {
            vm.dom_exception(
                "InvalidStateError",
                "deleteObjectStore must be called inside a versionchange transaction",
            )
        })?;
    require_active_tx(vm, tx_id, true)?;
    let Some(tx) = vm.idb.txs.get_mut(&tx_id) else {
        return Err(vm.dom_exception("TransactionInactiveError", "tx missing"));
    };
    let Some(inner) = tx.tx.as_mut() else {
        return Err(vm.dom_exception("TransactionInactiveError", "tx finished"));
    };
    if let Err(err) = inner.delete_store(&store_name) {
        return Err(storage_fail(vm, &err));
    }
    Ok(Val::undef())
}

pub(super) fn db_transaction<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    store_names_val: Val<'gc>,
    mode_val: Val<'gc>,
    options_val: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let db_id = require_db_id(vm, this)?;
    let scope: Vec<String> = if let Some(cell) = store_names_val.cell
        && vm.kind(cell)? == KIND_ARRAY
    {
        let len_f64 = vm.scope.get(cell).map_err(fail_gc)?.length();
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let len = usize::try_from(len_f64 as u64).unwrap_or(0);
        let mut out = Vec::with_capacity(len);
        for i in 0..len {
            let k = u32::try_from(i).map_or_else(|_| PKey::Str(i.to_string().into()), PKey::Index);
            let item = vm.get(store_names_val, k, store_names_val)?;
            out.push(vm.to_string(item)?);
        }
        out
    } else {
        vec![vm.to_string(store_names_val)?]
    };
    if scope.is_empty() {
        return Err(vm.dom_exception("InvalidAccessError", "scope must not be empty"));
    }
    let mode_s = if vm.is_undefined(mode_val) {
        "readonly".to_owned()
    } else {
        vm.to_string(mode_val)?
    };
    let mode = parse_mode(&mode_s).map_err(|e| idb_fail(vm, e, "invalid transaction mode"))?;
    let durability = if vm.is_nullish(options_val) {
        IdbDurability::Default
    } else if vm.is_object(options_val)? {
        let dv = vm.get_str(options_val, "durability")?;
        if vm.is_undefined(dv) {
            IdbDurability::Default
        } else {
            let ds = vm.to_string(dv)?;
            parse_durability(Some(&ds)).map_err(|e| idb_fail(vm, e, "invalid durability"))?
        }
    } else {
        return Err(vm.type_error("transaction options must be an object"));
    };
    let (origin, db_name, db_key, closed, has_vc) = {
        let Some(db) = vm.idb.dbs.get(&db_id) else {
            return Err(vm.dom_exception("InvalidStateError", "database handle missing"));
        };
        (
            db.origin.clone(),
            db.name.clone(),
            db.key.clone(),
            db.closed,
            db.versionchange_tx.is_some(),
        )
    };
    if closed || has_vc {
        return Err(vm.dom_exception(
            "InvalidStateError",
            "database connection is closing or upgrading",
        ));
    }
    let scope_refs: Vec<&str> = scope.iter().map(String::as_str).collect();
    let Some(part) = vm.idb.partitions.get(&origin) else {
        return Err(vm.dom_exception("NotFoundError", "database missing"));
    };
    let detached = match part.begin_idb_tx(&db_name, mode, &scope_refs, durability) {
        Ok(t) => t,
        Err(err) => return Err(storage_fail(vm, &err)),
    };
    let tx_id = next_id(vm);
    let (tx_key, tx_val) = alloc_et(vm, KEY_TX_PROTO, BRAND_TX)?;
    #[allow(clippy::cast_precision_loss)]
    vm.set_str(tx_val, "\0idb.txId", Val::number(tx_id as f64), true)?;
    vm.set_str(tx_val, "\0idb.db", this, true)?;
    vm.set_str(tx_val, "\0idb.error", Val::null(), true)?;
    vm.idb.txs.insert(
        tx_id,
        LiveTx {
            origin,
            db_id,
            tx: Some(detached),
            mode,
            durability,
            scope,
            active: true,
            aborted: false,
            finished: false,
            error: None,
            pending_requests: 0,
            tx_key,
            db_key,
            open_req_key: None,
        },
    );
    schedule_op(vm, PendingOp::FinishTx { tx_id })?;
    Ok(tx_val)
}

pub(super) fn db_close<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let db_id = require_db_id(vm, this)?;
    let pair = {
        let Some(db) = vm.idb.dbs.get_mut(&db_id) else {
            return Ok(Val::undef());
        };
        if db.closed {
            None
        } else {
            db.closed = true;
            Some((db.origin.clone(), db.name.clone()))
        }
    };
    if let Some((origin, name)) = pair
        && let Some(part) = vm.idb.partitions.get_mut(&origin)
    {
        let _ = part.close_connection(&name);
    }
    Ok(Val::undef())
}

pub(super) fn db_handler_get<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    event_type: &str,
) -> Result<Val<'gc>, Fail<'gc>> {
    let cell = require_brand(vm, this, KIND_DOM_EVENT_TARGET, &[BRAND_DB])?;
    let key = vm.scope.get(cell).map_err(fail_gc)?.text().to_owned();
    handler_get(vm, &key, event_type)
}

pub(super) fn db_handler_set<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    event_type: &str,
    val: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let cell = require_brand(vm, this, KIND_DOM_EVENT_TARGET, &[BRAND_DB])?;
    let key = vm.scope.get(cell).map_err(fail_gc)?.text().to_owned();
    handler_set(vm, &key, event_type, val)
}

// ---------- IDBTransaction ----------

fn require_tx_id<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
    require_brand(vm, this, KIND_DOM_EVENT_TARGET, &[BRAND_TX])?;
    read_u64_slot(vm, this, "\0idb.txId")
}

pub(super) fn tx_store_names<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let tx_id = require_tx_id(vm, this)?;
    let names = {
        let Some(tx) = vm.idb.txs.get(&tx_id) else {
            return Err(vm.dom_exception("InvalidStateError", "transaction missing"));
        };
        if let Some(inner) = tx.tx.as_ref() {
            inner.scope().unwrap_or_else(|_| tx.scope.clone())
        } else {
            tx.scope.clone()
        }
    };
    vm.collections_string_list(&names)
}

pub(super) fn tx_mode<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let tx_id = require_tx_id(vm, this)?;
    let Some(tx) = vm.idb.txs.get(&tx_id) else {
        return Err(vm.dom_exception("InvalidStateError", "transaction missing"));
    };
    let mode = tx.mode;
    vm.new_string(mode_str(mode))
}

pub(super) fn tx_durability<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let tx_id = require_tx_id(vm, this)?;
    let Some(tx) = vm.idb.txs.get(&tx_id) else {
        return Err(vm.dom_exception("InvalidStateError", "transaction missing"));
    };
    let d = tx.durability;
    vm.new_string(durability_str(d))
}

pub(super) fn tx_db<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    require_brand(vm, this, KIND_DOM_EVENT_TARGET, &[BRAND_TX])?;
    vm.get_str(this, "\0idb.db")
}

pub(super) fn tx_error<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    require_brand(vm, this, KIND_DOM_EVENT_TARGET, &[BRAND_TX])?;
    vm.get_str(this, "\0idb.error")
}

pub(super) fn tx_object_store<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    name_val: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let tx_id = require_tx_id(vm, this)?;
    let name = vm.to_string(name_val)?;
    let in_scope = {
        let Some(tx) = vm.idb.txs.get(&tx_id) else {
            return Err(vm.dom_exception("InvalidStateError", "transaction missing"));
        };
        if tx.mode == IdbMode::VersionChange {
            tx.tx
                .as_ref()
                .and_then(|t| t.object_store_names().ok())
                .is_some_and(|names| names.iter().any(|n| n == &name))
        } else {
            tx.scope.iter().any(|n| n == &name)
        }
    };
    if !in_scope {
        return Err(vm.dom_exception(
            "NotFoundError",
            "The specified object store was not found in this transaction.",
        ));
    }
    make_store_obj(vm, tx_id, this, &name)
}

pub(super) fn tx_commit<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let tx_id = require_tx_id(vm, this)?;
    require_active_tx(vm, tx_id, false)?;
    if let Some(tx) = vm.idb.txs.get_mut(&tx_id) {
        tx.active = false;
    }
    schedule_op(vm, PendingOp::FinishTx { tx_id })?;
    Ok(Val::undef())
}

pub(super) fn tx_abort<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let tx_id = require_tx_id(vm, this)?;
    let finished = vm
        .idb
        .txs
        .get(&tx_id)
        .is_none_or(|tx| tx.finished || tx.aborted);
    if finished {
        return Err(vm.dom_exception("InvalidStateError", "The transaction has already finished."));
    }
    abort_tx_internal(vm, tx_id, IdbDomError::Abort, "Transaction aborted.")?;
    Ok(Val::undef())
}

pub(super) fn tx_handler_get<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    event_type: &str,
) -> Result<Val<'gc>, Fail<'gc>> {
    let cell = require_brand(vm, this, KIND_DOM_EVENT_TARGET, &[BRAND_TX])?;
    let key = vm.scope.get(cell).map_err(fail_gc)?.text().to_owned();
    handler_get(vm, &key, event_type)
}

pub(super) fn tx_handler_set<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    event_type: &str,
    val: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let cell = require_brand(vm, this, KIND_DOM_EVENT_TARGET, &[BRAND_TX])?;
    let key = vm.scope.get(cell).map_err(fail_gc)?.text().to_owned();
    handler_set(vm, &key, event_type, val)
}

// ---------- IDBObjectStore ----------

fn require_store<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<(u64, String), Fail<'gc>> {
    require_ordinary_brand(vm, this, &[BRAND_STORE])?;
    let tx_id = read_u64_slot(vm, this, "\0idb.txId")?;
    let raw_name = vm.get_str(this, "\0idb.name")?;
    let name = vm.to_string(raw_name)?;
    Ok((tx_id, name))
}

pub(super) fn store_name<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    require_ordinary_brand(vm, this, &[BRAND_STORE])?;
    vm.get_str(this, "\0idb.name")
}

pub(super) fn store_tx<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    require_ordinary_brand(vm, this, &[BRAND_STORE])?;
    vm.get_str(this, "\0idb.tx")
}

pub(super) fn store_key_path<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let (tx_id, name) = require_store(vm, this)?;
    let kp = vm
        .idb
        .txs
        .get(&tx_id)
        .and_then(|t| t.tx.as_ref())
        .and_then(|inner| inner.store_options(&name).ok())
        .and_then(|o| o.key_path);
    key_path_to_js(vm, kp.as_ref())
}

pub(super) fn store_auto_inc<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let (tx_id, name) = require_store(vm, this)?;
    let ai = vm
        .idb
        .txs
        .get(&tx_id)
        .and_then(|t| t.tx.as_ref())
        .and_then(|inner| inner.store_options(&name).ok())
        .is_some_and(|o| o.auto_increment);
    Ok(Val::bool(ai))
}

pub(super) fn store_index_names<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let (tx_id, name) = require_store(vm, this)?;
    let mut names: Vec<String> = vm
        .idb
        .txs
        .get(&tx_id)
        .and_then(|t| t.tx.as_ref())
        .and_then(|inner| inner.index_specs(&name).ok())
        .map(|specs| specs.into_iter().map(|s| s.name).collect())
        .unwrap_or_default();
    names.sort();
    vm.collections_string_list(&names)
}

pub(super) fn store_put<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    val: Val<'gc>,
    key_val: Val<'gc>,
    overwrite: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let (tx_id, store) = require_store(vm, this)?;
    require_active_tx(vm, tx_id, true)?;
    let explicit_key = if vm.is_undefined(key_val) {
        None
    } else {
        Some(js_to_idb_key(vm, key_val)?)
    };
    let (graph, root) = js_to_graph(vm, val)?;
    let tx_val = vm.get_str(this, "\0idb.tx")?;
    let (req_key, req_val) = alloc_req(vm, false, this, tx_val)?;
    bump_tx_pending(vm, tx_id);
    schedule_op(
        vm,
        PendingOp::Put {
            tx_id,
            req_key,
            store,
            explicit_key,
            graph,
            root,
            overwrite,
        },
    )?;
    Ok(req_val)
}

pub(super) fn store_get<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    query: Val<'gc>,
    key_only: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let (tx_id, store) = require_store(vm, this)?;
    require_active_tx(vm, tx_id, false)?;
    let range = js_to_key_range(vm, query)?;
    let tx_val = vm.get_str(this, "\0idb.tx")?;
    let (req_key, req_val) = alloc_req(vm, false, this, tx_val)?;
    bump_tx_pending(vm, tx_id);
    schedule_op(
        vm,
        PendingOp::Get {
            tx_id,
            req_key,
            store,
            index: None,
            range,
            key_only,
        },
    )?;
    Ok(req_val)
}

pub(super) fn store_get_all<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    query: Val<'gc>,
    count_val: Val<'gc>,
    keys_only: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let (tx_id, store) = require_store(vm, this)?;
    require_active_tx(vm, tx_id, false)?;
    let range = js_to_key_range(vm, query)?;
    let limit = parse_limit(vm, count_val)?;
    let tx_val = vm.get_str(this, "\0idb.tx")?;
    let (req_key, req_val) = alloc_req(vm, false, this, tx_val)?;
    bump_tx_pending(vm, tx_id);
    schedule_op(
        vm,
        PendingOp::GetAll {
            tx_id,
            req_key,
            store,
            index: None,
            range,
            limit,
            keys_only,
        },
    )?;
    Ok(req_val)
}

pub(super) fn store_delete<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    query: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let (tx_id, store) = require_store(vm, this)?;
    require_active_tx(vm, tx_id, true)?;
    let range = js_to_key_range(vm, query)?;
    let tx_val = vm.get_str(this, "\0idb.tx")?;
    let (req_key, req_val) = alloc_req(vm, false, this, tx_val)?;
    bump_tx_pending(vm, tx_id);
    schedule_op(
        vm,
        PendingOp::Delete {
            tx_id,
            req_key,
            store,
            range,
        },
    )?;
    Ok(req_val)
}

pub(super) fn store_clear<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let (tx_id, store) = require_store(vm, this)?;
    require_active_tx(vm, tx_id, true)?;
    let tx_val = vm.get_str(this, "\0idb.tx")?;
    let (req_key, req_val) = alloc_req(vm, false, this, tx_val)?;
    bump_tx_pending(vm, tx_id);
    schedule_op(
        vm,
        PendingOp::Clear {
            tx_id,
            req_key,
            store,
        },
    )?;
    Ok(req_val)
}

pub(super) fn store_count<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    query: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let (tx_id, store) = require_store(vm, this)?;
    require_active_tx(vm, tx_id, false)?;
    let range = js_to_key_range(vm, query)?;
    let tx_val = vm.get_str(this, "\0idb.tx")?;
    let (req_key, req_val) = alloc_req(vm, false, this, tx_val)?;
    bump_tx_pending(vm, tx_id);
    schedule_op(
        vm,
        PendingOp::Count {
            tx_id,
            req_key,
            store,
            index: None,
            range,
        },
    )?;
    Ok(req_val)
}

pub(super) fn store_open_cursor<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    query: Val<'gc>,
    dir_val: Val<'gc>,
    with_value: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let (tx_id, store) = require_store(vm, this)?;
    require_active_tx(vm, tx_id, false)?;
    let range = js_to_key_range(vm, query)?;
    let dir_s = if vm.is_undefined(dir_val) {
        None
    } else {
        Some(vm.to_string(dir_val)?)
    };
    let direction = parse_cursor_direction(dir_s.as_deref())
        .map_err(|e| idb_fail(vm, e, "invalid direction"))?;
    let tx_val = vm.get_str(this, "\0idb.tx")?;
    let (req_key, req_val) = alloc_req(vm, false, this, tx_val)?;
    let cursor_id = next_id(vm);
    let (cursor_key, _cursor_val) =
        make_cursor_obj(vm, cursor_id, with_value, this, req_val, direction)?;
    let sc = vm
        .idb
        .txs
        .get(&tx_id)
        .and_then(|t| t.tx.as_ref())
        .and_then(|inner| inner.store_cursor(&store, range, direction).ok());
    vm.idb.cursors.insert(
        cursor_id,
        LiveCursor {
            tx_id,
            index: None,
            direction,
            with_value,
            got_value: false,
            store_cursor: sc,
            index_cursor: None,
            last_key: None,
            last_primary_key: None,
            req_key: req_key.clone(),
            cursor_key,
        },
    );
    bump_tx_pending(vm, tx_id);
    schedule_op(
        vm,
        PendingOp::CursorOpen {
            tx_id,
            cursor_id,
            req_key,
        },
    )?;
    Ok(req_val)
}

pub(super) fn store_create_index<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    name_val: Val<'gc>,
    kp_val: Val<'gc>,
    options_val: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let (tx_id, store) = require_store(vm, this)?;
    require_active_tx(vm, tx_id, true)?;
    let index_name = vm.to_string(name_val)?;
    let key_path = js_to_key_path(vm, kp_val)?;
    let (unique, multi_entry) = if vm.is_nullish(options_val) {
        (false, false)
    } else if vm.is_object(options_val)? {
        let u_val = vm.get_str(options_val, "unique")?;
        let m_val = vm.get_str(options_val, "multiEntry")?;
        (vm.to_boolean(u_val)?, vm.to_boolean(m_val)?)
    } else {
        return Err(vm.type_error("createIndex options must be an object"));
    };
    let opts = IndexOptions {
        name: index_name.clone(),
        key_path,
        unique,
        multi_entry,
    };
    let Some(tx) = vm.idb.txs.get_mut(&tx_id) else {
        return Err(vm.dom_exception("TransactionInactiveError", "tx missing"));
    };
    if tx.mode != IdbMode::VersionChange {
        return Err(vm.dom_exception(
            "InvalidStateError",
            "createIndex must be called inside a versionchange transaction",
        ));
    }
    let Some(inner) = tx.tx.as_mut() else {
        return Err(vm.dom_exception("TransactionInactiveError", "tx finished"));
    };
    if let Err(err) = inner.create_index_with_options(&store, &opts) {
        return Err(storage_fail(vm, &err));
    }
    make_index_obj(vm, tx_id, this, &store, &index_name)
}

pub(super) fn store_delete_index<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    name_val: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let (tx_id, store) = require_store(vm, this)?;
    require_active_tx(vm, tx_id, true)?;
    let index_name = vm.to_string(name_val)?;
    let Some(tx) = vm.idb.txs.get_mut(&tx_id) else {
        return Err(vm.dom_exception("TransactionInactiveError", "tx missing"));
    };
    if tx.mode != IdbMode::VersionChange {
        return Err(vm.dom_exception(
            "InvalidStateError",
            "deleteIndex must be called inside a versionchange transaction",
        ));
    }
    let Some(inner) = tx.tx.as_mut() else {
        return Err(vm.dom_exception("TransactionInactiveError", "tx finished"));
    };
    if let Err(err) = inner.delete_index(&store, &index_name) {
        return Err(storage_fail(vm, &err));
    }
    Ok(Val::undef())
}

pub(super) fn store_index<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    name_val: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let (tx_id, store) = require_store(vm, this)?;
    let index_name = vm.to_string(name_val)?;
    let exists = vm
        .idb
        .txs
        .get(&tx_id)
        .and_then(|t| t.tx.as_ref())
        .and_then(|inner| inner.index_specs(&store).ok())
        .is_some_and(|specs| specs.iter().any(|s| s.name == index_name));
    if !exists {
        return Err(vm.dom_exception("NotFoundError", "The specified index was not found."));
    }
    make_index_obj(vm, tx_id, this, &store, &index_name)
}

// ---------- IDBIndex ----------

fn require_index<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<(u64, String, String), Fail<'gc>> {
    require_ordinary_brand(vm, this, &[BRAND_INDEX])?;
    let tx_id = read_u64_slot(vm, this, "\0idb.txId")?;
    let raw_store = vm.get_str(this, "\0idb.storeName")?;
    let store = vm.to_string(raw_store)?;
    let raw_name = vm.get_str(this, "\0idb.name")?;
    let name = vm.to_string(raw_name)?;
    Ok((tx_id, store, name))
}

fn find_index_options(
    vm: &Interp<'_>,
    tx_id: u64,
    store: &str,
    index: &str,
) -> Option<IndexOptions> {
    vm.idb
        .txs
        .get(&tx_id)
        .and_then(|t| t.tx.as_ref())
        .and_then(|inner| inner.store_options(store).ok())
        .and_then(|opts| opts.indexes.into_iter().find(|i| i.name == index))
}

pub(super) fn index_name<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    require_ordinary_brand(vm, this, &[BRAND_INDEX])?;
    vm.get_str(this, "\0idb.name")
}

pub(super) fn index_store<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    require_ordinary_brand(vm, this, &[BRAND_INDEX])?;
    vm.get_str(this, "\0idb.store")
}

pub(super) fn index_key_path<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let (tx_id, store, name) = require_index(vm, this)?;
    let kp = find_index_options(vm, tx_id, &store, &name).and_then(|o| o.key_path);
    key_path_to_js(vm, kp.as_ref())
}

pub(super) fn index_bool_prop<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    multi_entry: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let (tx_id, store, name) = require_index(vm, this)?;
    let opt = find_index_options(vm, tx_id, &store, &name);
    let flag = opt.is_some_and(|o| if multi_entry { o.multi_entry } else { o.unique });
    Ok(Val::bool(flag))
}

pub(super) fn index_get<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    query: Val<'gc>,
    key_only: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let (tx_id, store, index) = require_index(vm, this)?;
    require_active_tx(vm, tx_id, false)?;
    let range = js_to_key_range(vm, query)?;
    let store_val = vm.get_str(this, "\0idb.store")?;
    let tx_val = vm.get_str(store_val, "\0idb.tx")?;
    let (req_key, req_val) = alloc_req(vm, false, this, tx_val)?;
    bump_tx_pending(vm, tx_id);
    schedule_op(
        vm,
        PendingOp::Get {
            tx_id,
            req_key,
            store,
            index: Some(index),
            range,
            key_only,
        },
    )?;
    Ok(req_val)
}

pub(super) fn index_get_all<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    query: Val<'gc>,
    count_val: Val<'gc>,
    keys_only: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let (tx_id, store, index) = require_index(vm, this)?;
    require_active_tx(vm, tx_id, false)?;
    let range = js_to_key_range(vm, query)?;
    let limit = parse_limit(vm, count_val)?;
    let store_val = vm.get_str(this, "\0idb.store")?;
    let tx_val = vm.get_str(store_val, "\0idb.tx")?;
    let (req_key, req_val) = alloc_req(vm, false, this, tx_val)?;
    bump_tx_pending(vm, tx_id);
    schedule_op(
        vm,
        PendingOp::GetAll {
            tx_id,
            req_key,
            store,
            index: Some(index),
            range,
            limit,
            keys_only,
        },
    )?;
    Ok(req_val)
}

pub(super) fn index_count<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    query: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let (tx_id, store, index) = require_index(vm, this)?;
    require_active_tx(vm, tx_id, false)?;
    let range = js_to_key_range(vm, query)?;
    let store_val = vm.get_str(this, "\0idb.store")?;
    let tx_val = vm.get_str(store_val, "\0idb.tx")?;
    let (req_key, req_val) = alloc_req(vm, false, this, tx_val)?;
    bump_tx_pending(vm, tx_id);
    schedule_op(
        vm,
        PendingOp::Count {
            tx_id,
            req_key,
            store,
            index: Some(index),
            range,
        },
    )?;
    Ok(req_val)
}

pub(super) fn index_open_cursor<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    query: Val<'gc>,
    dir_val: Val<'gc>,
    with_value: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let (tx_id, store, index) = require_index(vm, this)?;
    require_active_tx(vm, tx_id, false)?;
    let range = js_to_key_range(vm, query)?;
    let dir_s = if vm.is_undefined(dir_val) {
        None
    } else {
        Some(vm.to_string(dir_val)?)
    };
    let direction = parse_cursor_direction(dir_s.as_deref())
        .map_err(|e| idb_fail(vm, e, "invalid direction"))?;
    let store_val = vm.get_str(this, "\0idb.store")?;
    let tx_val = vm.get_str(store_val, "\0idb.tx")?;
    let (req_key, req_val) = alloc_req(vm, false, this, tx_val)?;
    let cursor_id = next_id(vm);
    let (cursor_key, _cursor_val) =
        make_cursor_obj(vm, cursor_id, with_value, this, req_val, direction)?;
    let ic = vm
        .idb
        .txs
        .get(&tx_id)
        .and_then(|t| t.tx.as_ref())
        .and_then(|inner| inner.index_cursor(&store, &index, range, direction).ok());
    vm.idb.cursors.insert(
        cursor_id,
        LiveCursor {
            tx_id,
            index: Some(index),
            direction,
            with_value,
            got_value: false,
            store_cursor: None,
            index_cursor: ic,
            last_key: None,
            last_primary_key: None,
            req_key: req_key.clone(),
            cursor_key,
        },
    );
    bump_tx_pending(vm, tx_id);
    schedule_op(
        vm,
        PendingOp::CursorOpen {
            tx_id,
            cursor_id,
            req_key,
        },
    )?;
    Ok(req_val)
}

// ---------- IDBCursor / IDBCursorWithValue ----------

fn require_cursor_id<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
    require_ordinary_brand(vm, this, &[BRAND_CURSOR])?;
    read_u64_slot(vm, this, "\0idb.cursorId")
}

pub(super) fn cursor_prop<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    slot: &str,
) -> Result<Val<'gc>, Fail<'gc>> {
    require_ordinary_brand(vm, this, &[BRAND_CURSOR])?;
    vm.get_str(this, slot)
}

pub(super) fn cursor_direction<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    require_ordinary_brand(vm, this, &[BRAND_CURSOR])?;
    vm.get_str(this, "\0idb.direction")
}

pub(super) fn cursor_value<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    require_ordinary_brand(vm, this, &[BRAND_CURSOR_VAL])?;
    vm.get_str(this, "\0idb.value")
}

pub(super) fn cursor_advance<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    count_val: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let cursor_id = require_cursor_id(vm, this)?;
    let count = parse_enforce_range_u64(vm, count_val)?;
    if count == 0 {
        return Err(vm.type_error("advance count must be greater than 0"));
    }
    let count_u32 = u32::try_from(count).unwrap_or(u32::MAX);
    let (tx_id, req_key) = {
        let Some(cur) = vm.idb.cursors.get(&cursor_id) else {
            return Err(vm.dom_exception("InvalidStateError", "cursor missing"));
        };
        (cur.tx_id, cur.req_key.clone())
    };
    require_active_tx(vm, tx_id, false)?;
    if let Some(cur) = vm.idb.cursors.get_mut(&cursor_id) {
        if !cur.got_value {
            return Err(vm.dom_exception("InvalidStateError", "cursor has no value"));
        }
        cur.got_value = false;
    }
    bump_tx_pending(vm, tx_id);
    schedule_op(
        vm,
        PendingOp::CursorStep {
            tx_id,
            cursor_id,
            req_key,
            advance_count: Some(count_u32),
            continue_key: None,
            continue_pk: None,
        },
    )?;
    Ok(Val::undef())
}

pub(super) fn cursor_continue<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    key_val: Val<'gc>,
    _unused: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let cursor_id = require_cursor_id(vm, this)?;
    let continue_key = if vm.is_undefined(key_val) {
        None
    } else {
        Some(
            js_to_idb_key(vm, key_val)?
                .encode()
                .map_err(|e| storage_fail(vm, &e))?,
        )
    };
    let (tx_id, req_key, direction, last_key) = {
        let Some(cur) = vm.idb.cursors.get(&cursor_id) else {
            return Err(vm.dom_exception("InvalidStateError", "cursor missing"));
        };
        (
            cur.tx_id,
            cur.req_key.clone(),
            cur.direction,
            cur.last_key.clone(),
        )
    };
    require_active_tx(vm, tx_id, false)?;
    if let (Some(target), Some(last)) = (continue_key.as_deref(), last_key.as_deref()) {
        let bad = if direction.is_reverse() {
            target >= last
        } else {
            target <= last
        };
        if bad {
            return Err(vm.dom_exception(
                "DataError",
                "continue key must advance past current cursor key",
            ));
        }
    }
    if let Some(cur) = vm.idb.cursors.get_mut(&cursor_id) {
        if !cur.got_value {
            return Err(vm.dom_exception("InvalidStateError", "cursor has no value"));
        }
        cur.got_value = false;
    }
    bump_tx_pending(vm, tx_id);
    schedule_op(
        vm,
        PendingOp::CursorStep {
            tx_id,
            cursor_id,
            req_key,
            advance_count: None,
            continue_key,
            continue_pk: None,
        },
    )?;
    Ok(Val::undef())
}

pub(super) fn cursor_continue_primary_key<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    key_val: Val<'gc>,
    pk_val: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let cursor_id = require_cursor_id(vm, this)?;
    let key_enc = js_to_idb_key(vm, key_val)?
        .encode()
        .map_err(|e| storage_fail(vm, &e))?;
    let pk_enc = js_to_idb_key(vm, pk_val)?
        .encode()
        .map_err(|e| storage_fail(vm, &e))?;
    let (tx_id, req_key, is_index, direction) = {
        let Some(cur) = vm.idb.cursors.get(&cursor_id) else {
            return Err(vm.dom_exception("InvalidStateError", "cursor missing"));
        };
        (
            cur.tx_id,
            cur.req_key.clone(),
            cur.index.is_some(),
            cur.direction,
        )
    };
    require_active_tx(vm, tx_id, false)?;
    if !is_index
        || matches!(
            direction,
            CursorDirection::NextUnique | CursorDirection::PrevUnique
        )
    {
        return Err(vm.dom_exception(
            "InvalidAccessError",
            "continuePrimaryKey requires an index cursor with direction next or prev",
        ));
    }
    if let Some(cur) = vm.idb.cursors.get_mut(&cursor_id) {
        if !cur.got_value {
            return Err(vm.dom_exception("InvalidStateError", "cursor has no value"));
        }
        cur.got_value = false;
    }
    bump_tx_pending(vm, tx_id);
    schedule_op(
        vm,
        PendingOp::CursorStep {
            tx_id,
            cursor_id,
            req_key,
            advance_count: None,
            continue_key: Some(key_enc),
            continue_pk: Some(pk_enc),
        },
    )?;
    Ok(Val::undef())
}

pub(super) fn cursor_update<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    val: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let cursor_id = require_cursor_id(vm, this)?;
    let (tx_id, got_value) = {
        let Some(cur) = vm.idb.cursors.get(&cursor_id) else {
            return Err(vm.dom_exception("InvalidStateError", "cursor missing"));
        };
        (cur.tx_id, cur.got_value)
    };
    require_active_tx(vm, tx_id, true)?;
    if !got_value {
        return Err(vm.dom_exception("InvalidStateError", "cursor has no value"));
    }
    let (graph, root) = js_to_graph(vm, val)?;
    let source = vm.get_str(this, "\0idb.source")?;
    let tx_val = vm.get_str(source, "\0idb.tx")?;
    let tx_val = if vm.is_undefined(tx_val) {
        let sv = vm.get_str(source, "\0idb.store")?;
        vm.get_str(sv, "\0idb.tx")?
    } else {
        tx_val
    };
    let (req_key, req_val) = alloc_req(vm, false, this, tx_val)?;
    bump_tx_pending(vm, tx_id);
    schedule_op(
        vm,
        PendingOp::CursorUpdate {
            tx_id,
            cursor_id,
            req_key,
            graph,
            root,
        },
    )?;
    Ok(req_val)
}

pub(super) fn cursor_delete<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let cursor_id = require_cursor_id(vm, this)?;
    let (tx_id, got_value) = {
        let Some(cur) = vm.idb.cursors.get(&cursor_id) else {
            return Err(vm.dom_exception("InvalidStateError", "cursor missing"));
        };
        (cur.tx_id, cur.got_value)
    };
    require_active_tx(vm, tx_id, true)?;
    if !got_value {
        return Err(vm.dom_exception("InvalidStateError", "cursor has no value"));
    }
    let source = vm.get_str(this, "\0idb.source")?;
    let tx_val = vm.get_str(source, "\0idb.tx")?;
    let tx_val = if vm.is_undefined(tx_val) {
        let sv = vm.get_str(source, "\0idb.store")?;
        vm.get_str(sv, "\0idb.tx")?
    } else {
        tx_val
    };
    let (req_key, req_val) = alloc_req(vm, false, this, tx_val)?;
    bump_tx_pending(vm, tx_id);
    schedule_op(
        vm,
        PendingOp::CursorDelete {
            tx_id,
            cursor_id,
            req_key,
        },
    )?;
    Ok(req_val)
}

// ---------- FIFO Queue Pump ----------

pub(super) fn pump_queue<'gc>(vm: &mut Interp<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    vm.idb.pump_scheduled = false;
    while let Some(op) = vm.idb.queue.pop_front() {
        run_op(vm, op)?;
    }
    Ok(Val::undef())
}

#[allow(clippy::too_many_lines)]
fn run_op<'gc>(vm: &mut Interp<'gc>, op: PendingOp) -> Result<(), Fail<'gc>> {
    match op {
        PendingOp::OpenDb {
            req_key,
            origin,
            name,
            version,
        } => exec_open_db(vm, &req_key, &origin, &name, version),
        PendingOp::DeleteDb {
            req_key,
            origin,
            name,
        } => exec_delete_db(vm, &req_key, &origin, &name),
        PendingOp::Put {
            tx_id,
            req_key,
            store,
            explicit_key,
            mut graph,
            root,
            overwrite,
        } => {
            if tx_aborted(vm, tx_id) {
                settle_req_err(
                    vm,
                    &req_key,
                    IdbDomError::Abort,
                    "Transaction aborted.",
                    Some(tx_id),
                )?;
                return maybe_schedule_finish(vm, tx_id);
            }
            let res = vm
                .idb
                .txs
                .get_mut(&tx_id)
                .and_then(|t| t.tx.as_mut())
                .ok_or(ae_storage::StorageError::TransactionInactive)
                .and_then(|inner| {
                    inner.put_value(&store, explicit_key.as_ref(), &mut graph, root, overwrite)
                });
            match res {
                Ok(key) => {
                    let kv = idb_key_to_js(vm, &key)?;
                    settle_req_ok(vm, &req_key, kv, Some(tx_id))?;
                }
                Err(err) => {
                    settle_req_err(
                        vm,
                        &req_key,
                        IdbDomError::from_storage(&err),
                        &err.to_string(),
                        Some(tx_id),
                    )?;
                }
            }
            maybe_schedule_finish(vm, tx_id)
        }
        PendingOp::Get {
            tx_id,
            req_key,
            store,
            index,
            range,
            key_only,
        } => {
            if tx_aborted(vm, tx_id) {
                settle_req_err(
                    vm,
                    &req_key,
                    IdbDomError::Abort,
                    "Transaction aborted.",
                    Some(tx_id),
                )?;
                return maybe_schedule_finish(vm, tx_id);
            }
            let res = vm
                .idb
                .txs
                .get(&tx_id)
                .and_then(|t| t.tx.as_ref())
                .ok_or(ae_storage::StorageError::TransactionInactive)
                .and_then(|inner| {
                    if let Some(idx_name) = index.as_deref() {
                        let entries = inner.index_entries(&store, idx_name, &range)?;
                        Ok(entries.into_iter().next().map(|e| (e.primary_key, e.value)))
                    } else {
                        let recs = inner.records(&store, &range)?;
                        Ok(recs.into_iter().next().map(|r| (r.key, r.value)))
                    }
                });
            match res {
                Ok(None) => settle_req_ok(vm, &req_key, Val::undef(), Some(tx_id))?,
                Ok(Some((pk_bytes, val_bytes))) => {
                    let out = if key_only {
                        let pk = IdbKey::decode(&pk_bytes).map_err(|e| storage_fail(vm, &e))?;
                        idb_key_to_js(vm, &pk)?
                    } else {
                        let (g, root) = deserialize(&val_bytes).map_err(|_| {
                            vm.dom_exception("UnknownError", "corrupt structured record")
                        })?;
                        graph_to_js(vm, &g, root)?
                    };
                    settle_req_ok(vm, &req_key, out, Some(tx_id))?;
                }
                Err(err) => {
                    settle_req_err(
                        vm,
                        &req_key,
                        IdbDomError::from_storage(&err),
                        &err.to_string(),
                        Some(tx_id),
                    )?;
                }
            }
            maybe_schedule_finish(vm, tx_id)
        }
        PendingOp::GetAll {
            tx_id,
            req_key,
            store,
            index,
            range,
            limit,
            keys_only,
        } => {
            if tx_aborted(vm, tx_id) {
                settle_req_err(
                    vm,
                    &req_key,
                    IdbDomError::Abort,
                    "Transaction aborted.",
                    Some(tx_id),
                )?;
                return maybe_schedule_finish(vm, tx_id);
            }
            let res = vm
                .idb
                .txs
                .get(&tx_id)
                .and_then(|t| t.tx.as_ref())
                .ok_or(ae_storage::StorageError::TransactionInactive)
                .and_then(|inner| {
                    if let Some(idx_name) = index.as_deref() {
                        let mut rows = inner.index_entries(&store, idx_name, &range)?;
                        if let Some(max) = limit {
                            rows.truncate(max);
                        }
                        Ok(rows
                            .into_iter()
                            .map(|r| (r.primary_key, r.value))
                            .collect::<Vec<_>>())
                    } else if keys_only {
                        Ok(inner
                            .keys(&store, &range, limit)?
                            .into_iter()
                            .map(|k| (k, Vec::new()))
                            .collect())
                    } else {
                        Ok(inner
                            .get_all(&store, &range, limit)?
                            .into_iter()
                            .map(|r| (r.key, r.value))
                            .collect())
                    }
                });
            match res {
                Ok(rows) => {
                    let arr = vm.new_array()?;
                    for (i, (pk_bytes, val_bytes)) in rows.into_iter().enumerate() {
                        let elem = if keys_only {
                            let pk = IdbKey::decode(&pk_bytes).map_err(|e| storage_fail(vm, &e))?;
                            idb_key_to_js(vm, &pk)?
                        } else {
                            let (g, root) = deserialize(&val_bytes).map_err(|_| {
                                vm.dom_exception("UnknownError", "corrupt structured record")
                            })?;
                            graph_to_js(vm, &g, root)?
                        };
                        let k = u32::try_from(i)
                            .map_or_else(|_| PKey::Str(i.to_string().into()), PKey::Index);
                        vm.create_data_property_or_throw(arr, &k, elem)?;
                    }
                    settle_req_ok(vm, &req_key, arr, Some(tx_id))?;
                }
                Err(err) => {
                    settle_req_err(
                        vm,
                        &req_key,
                        IdbDomError::from_storage(&err),
                        &err.to_string(),
                        Some(tx_id),
                    )?;
                }
            }
            maybe_schedule_finish(vm, tx_id)
        }
        PendingOp::Delete {
            tx_id,
            req_key,
            store,
            range,
        } => {
            if tx_aborted(vm, tx_id) {
                settle_req_err(
                    vm,
                    &req_key,
                    IdbDomError::Abort,
                    "Transaction aborted.",
                    Some(tx_id),
                )?;
                return maybe_schedule_finish(vm, tx_id);
            }
            let res = vm
                .idb
                .txs
                .get_mut(&tx_id)
                .and_then(|t| t.tx.as_mut())
                .ok_or(ae_storage::StorageError::TransactionInactive)
                .and_then(|inner| {
                    let keys = inner.keys(&store, &range, None)?;
                    for k in keys {
                        inner.delete(&store, &k)?;
                    }
                    Ok(())
                });
            match res {
                Ok(()) => settle_req_ok(vm, &req_key, Val::undef(), Some(tx_id))?,
                Err(err) => {
                    settle_req_err(
                        vm,
                        &req_key,
                        IdbDomError::from_storage(&err),
                        &err.to_string(),
                        Some(tx_id),
                    )?;
                }
            }
            maybe_schedule_finish(vm, tx_id)
        }
        PendingOp::Clear {
            tx_id,
            req_key,
            store,
        } => {
            if tx_aborted(vm, tx_id) {
                settle_req_err(
                    vm,
                    &req_key,
                    IdbDomError::Abort,
                    "Transaction aborted.",
                    Some(tx_id),
                )?;
                return maybe_schedule_finish(vm, tx_id);
            }
            let res = vm
                .idb
                .txs
                .get_mut(&tx_id)
                .and_then(|t| t.tx.as_mut())
                .ok_or(ae_storage::StorageError::TransactionInactive)
                .and_then(|inner| inner.clear(&store));
            match res {
                Ok(_) => settle_req_ok(vm, &req_key, Val::undef(), Some(tx_id))?,
                Err(err) => {
                    settle_req_err(
                        vm,
                        &req_key,
                        IdbDomError::from_storage(&err),
                        &err.to_string(),
                        Some(tx_id),
                    )?;
                }
            }
            maybe_schedule_finish(vm, tx_id)
        }
        PendingOp::Count {
            tx_id,
            req_key,
            store,
            index,
            range,
        } => {
            if tx_aborted(vm, tx_id) {
                settle_req_err(
                    vm,
                    &req_key,
                    IdbDomError::Abort,
                    "Transaction aborted.",
                    Some(tx_id),
                )?;
                return maybe_schedule_finish(vm, tx_id);
            }
            let res = vm
                .idb
                .txs
                .get(&tx_id)
                .and_then(|t| t.tx.as_ref())
                .ok_or(ae_storage::StorageError::TransactionInactive)
                .and_then(|inner| {
                    if let Some(idx_name) = index.as_deref() {
                        Ok(inner.index_entries(&store, idx_name, &range)?.len())
                    } else {
                        inner.count(&store, &range)
                    }
                });
            match res {
                #[allow(clippy::cast_precision_loss)]
                Ok(n) => settle_req_ok(vm, &req_key, Val::number(n as f64), Some(tx_id))?,
                Err(err) => {
                    settle_req_err(
                        vm,
                        &req_key,
                        IdbDomError::from_storage(&err),
                        &err.to_string(),
                        Some(tx_id),
                    )?;
                }
            }
            maybe_schedule_finish(vm, tx_id)
        }
        PendingOp::CursorOpen {
            tx_id,
            cursor_id,
            req_key,
        } => exec_cursor_step(vm, tx_id, cursor_id, &req_key, None, None, None),
        PendingOp::CursorStep {
            tx_id,
            cursor_id,
            req_key,
            advance_count,
            continue_key,
            continue_pk,
        } => exec_cursor_step(
            vm,
            tx_id,
            cursor_id,
            &req_key,
            advance_count,
            continue_key,
            continue_pk,
        ),
        PendingOp::CursorUpdate {
            tx_id,
            cursor_id,
            req_key,
            mut graph,
            root,
        } => {
            if tx_aborted(vm, tx_id) {
                settle_req_err(
                    vm,
                    &req_key,
                    IdbDomError::Abort,
                    "Transaction aborted.",
                    Some(tx_id),
                )?;
                return maybe_schedule_finish(vm, tx_id);
            }
            let res = {
                let cur = vm.idb.cursors.get(&cursor_id);
                let tx = vm.idb.txs.get_mut(&tx_id).and_then(|t| t.tx.as_mut());
                match (cur, tx) {
                    (Some(c), Some(inner)) => {
                        if let Some(sc) = c.store_cursor.as_ref() {
                            inner.update_current_value(sc, &mut graph, root)
                        } else if let Some(ic) = c.index_cursor.as_ref() {
                            inner.update_current_index_value(ic, &mut graph, root)
                        } else {
                            Err(ae_storage::StorageError::NotFound)
                        }
                    }
                    _ => Err(ae_storage::StorageError::TransactionInactive),
                }
            };
            match res {
                Ok(key) => {
                    let kv = idb_key_to_js(vm, &key)?;
                    settle_req_ok(vm, &req_key, kv, Some(tx_id))?;
                }
                Err(err) => {
                    settle_req_err(
                        vm,
                        &req_key,
                        IdbDomError::from_storage(&err),
                        &err.to_string(),
                        Some(tx_id),
                    )?;
                }
            }
            maybe_schedule_finish(vm, tx_id)
        }
        PendingOp::CursorDelete {
            tx_id,
            cursor_id,
            req_key,
        } => {
            if tx_aborted(vm, tx_id) {
                settle_req_err(
                    vm,
                    &req_key,
                    IdbDomError::Abort,
                    "Transaction aborted.",
                    Some(tx_id),
                )?;
                return maybe_schedule_finish(vm, tx_id);
            }
            let res = {
                let cur = vm.idb.cursors.get(&cursor_id);
                let tx = vm.idb.txs.get_mut(&tx_id).and_then(|t| t.tx.as_mut());
                match (cur, tx) {
                    (Some(c), Some(inner)) => {
                        if let Some(sc) = c.store_cursor.as_ref() {
                            inner.delete_current(sc)
                        } else if let Some(ic) = c.index_cursor.as_ref() {
                            inner.delete_current_index(ic)
                        } else {
                            Err(ae_storage::StorageError::NotFound)
                        }
                    }
                    _ => Err(ae_storage::StorageError::TransactionInactive),
                }
            };
            match res {
                Ok(_) => settle_req_ok(vm, &req_key, Val::undef(), Some(tx_id))?,
                Err(err) => {
                    settle_req_err(
                        vm,
                        &req_key,
                        IdbDomError::from_storage(&err),
                        &err.to_string(),
                        Some(tx_id),
                    )?;
                }
            }
            maybe_schedule_finish(vm, tx_id)
        }
        PendingOp::FinishTx { tx_id } => exec_finish_tx(vm, tx_id),
    }
}

fn tx_aborted(vm: &Interp<'_>, tx_id: u64) -> bool {
    vm.idb
        .txs
        .get(&tx_id)
        .is_none_or(|t| t.aborted || t.finished || t.tx.is_none())
}

fn exec_cursor_step<'gc>(
    vm: &mut Interp<'gc>,
    tx_id: u64,
    cursor_id: u64,
    req_key: &str,
    advance_count: Option<u32>,
    continue_key: Option<Vec<u8>>,
    continue_pk: Option<Vec<u8>>,
) -> Result<(), Fail<'gc>> {
    if tx_aborted(vm, tx_id) {
        settle_req_err(
            vm,
            req_key,
            IdbDomError::Abort,
            "Transaction aborted.",
            Some(tx_id),
        )?;
        return maybe_schedule_finish(vm, tx_id);
    }
    let step_res = {
        let Some(cur) = vm.idb.cursors.get_mut(&cursor_id) else {
            return maybe_schedule_finish(vm, tx_id);
        };
        let Some(inner) = vm.idb.txs.get(&tx_id).and_then(|t| t.tx.as_ref()) else {
            return maybe_schedule_finish(vm, tx_id);
        };
        let reverse = cur.direction.is_reverse();
        if let Some(sc) = cur.store_cursor.as_mut() {
            if let Some(count) = advance_count {
                inner
                    .advance(sc, count)
                    .map(|opt| opt.map(|e| (e.key.clone(), e.key, e.value)))
            } else {
                loop {
                    match inner.step(sc) {
                        Ok(None) => break Ok(None),
                        Ok(Some(e)) => {
                            if let Some(target) = continue_key.as_deref() {
                                let ok = if reverse {
                                    e.key.as_slice() <= target
                                } else {
                                    e.key.as_slice() >= target
                                };
                                if !ok {
                                    continue;
                                }
                            }
                            break Ok(Some((e.key.clone(), e.key, e.value)));
                        }
                        Err(err) => break Err(err),
                    }
                }
            }
        } else if let Some(ic) = cur.index_cursor.as_mut() {
            let mut remaining = advance_count.unwrap_or(1);
            loop {
                match inner.step_index(ic) {
                    Ok(None) => break Ok(None),
                    Ok(Some(e)) => {
                        if let Some(target) = continue_key.as_deref() {
                            let cmp_k = e.index_key.as_slice().cmp(target);
                            let skip = if reverse {
                                cmp_k == std::cmp::Ordering::Greater
                            } else {
                                cmp_k == std::cmp::Ordering::Less
                            };
                            if skip {
                                continue;
                            }
                            if let Some(pk_target) = continue_pk.as_deref()
                                && cmp_k == std::cmp::Ordering::Equal
                            {
                                let cmp_pk = e.primary_key.as_slice().cmp(pk_target);
                                let skip_pk = if reverse {
                                    cmp_pk == std::cmp::Ordering::Greater
                                } else {
                                    cmp_pk == std::cmp::Ordering::Less
                                };
                                if skip_pk {
                                    continue;
                                }
                            }
                        }
                        if remaining > 1 {
                            remaining -= 1;
                            continue;
                        }
                        break Ok(Some((e.index_key, e.primary_key, e.value)));
                    }
                    Err(err) => break Err(err),
                }
            }
        } else {
            Ok(None)
        }
    };
    match step_res {
        Ok(None) => settle_req_ok(vm, req_key, Val::null(), Some(tx_id))?,
        Ok(Some((key_bytes, pk_bytes, val_bytes))) => {
            let (with_value, cursor_key) = {
                let Some(cur) = vm.idb.cursors.get_mut(&cursor_id) else {
                    return maybe_schedule_finish(vm, tx_id);
                };
                cur.got_value = true;
                cur.last_key = Some(key_bytes.clone());
                cur.last_primary_key = Some(pk_bytes.clone());
                (cur.with_value, cur.cursor_key.clone())
            };
            let cursor_val = cache_get(vm, &cursor_key)?;
            let k = IdbKey::decode(&key_bytes).map_err(|e| storage_fail(vm, &e))?;
            let pk = IdbKey::decode(&pk_bytes).map_err(|e| storage_fail(vm, &e))?;
            let k_js = idb_key_to_js(vm, &k)?;
            let pk_js = idb_key_to_js(vm, &pk)?;
            vm.set_str(cursor_val, "\0idb.key", k_js, true)?;
            vm.set_str(cursor_val, "\0idb.primaryKey", pk_js, true)?;
            if with_value {
                let (g, root) = deserialize(&val_bytes)
                    .map_err(|_| vm.dom_exception("UnknownError", "corrupt structured record"))?;
                let v_js = graph_to_js(vm, &g, root)?;
                vm.set_str(cursor_val, "\0idb.value", v_js, true)?;
            }
            settle_req_ok(vm, req_key, cursor_val, Some(tx_id))?;
        }
        Err(err) => {
            settle_req_err(
                vm,
                req_key,
                IdbDomError::from_storage(&err),
                &err.to_string(),
                Some(tx_id),
            )?;
        }
    }
    maybe_schedule_finish(vm, tx_id)
}

fn exec_open_db<'gc>(
    vm: &mut Interp<'gc>,
    req_key: &str,
    origin: &str,
    name: &str,
    requested: Option<u64>,
) -> Result<(), Fail<'gc>> {
    let existing = {
        let part = ensure_partition(&mut vm.idb, origin);
        part.begin(ae_storage::TxMode::ReadOnly)
            .database_version(name)
            .unwrap_or(None)
    };
    let target = match (existing, requested) {
        (Some(cur), Some(req)) if req < cur => {
            return settle_req_err(
                vm,
                req_key,
                IdbDomError::Version,
                "The requested version is less than the existing version.",
                None,
            );
        }
        (Some(cur), None) => {
            return open_existing_db(vm, req_key, origin, name, cur);
        }
        (Some(cur), Some(req)) if req == cur => {
            return open_existing_db(vm, req_key, origin, name, cur);
        }
        (None, req) => (0_u64, req.unwrap_or(1)),
        (Some(cur), Some(req)) => (cur, req),
    };
    let (old_version, new_version) = target;
    let other_keys: Vec<String> = vm
        .idb
        .dbs
        .values()
        .filter(|d| !d.closed && d.origin == origin && d.name == name)
        .map(|d| d.key.clone())
        .collect();
    for db_key in other_keys {
        let ev = alloc_vc_event(
            vm,
            "versionchange",
            FLAG_INITIALIZED | FLAG_TRUSTED,
            old_version,
            Some(new_version),
        )?;
        let _ = vm.dom_dispatch_path_host_trusted(ev, &[db_key])?;
    }
    let open_count = vm
        .idb
        .partitions
        .get(origin)
        .map_or(0, |p| p.connection_count(name));
    if open_count > 0 {
        let ev = alloc_vc_event(
            vm,
            "blocked",
            FLAG_INITIALIZED | FLAG_TRUSTED,
            old_version,
            Some(new_version),
        )?;
        let _ = vm.dom_dispatch_path_host_trusted(ev, &[req_key.to_owned()])?;
        return settle_req_err(
            vm,
            req_key,
            IdbDomError::Abort,
            "Upgrade blocked by open database connections.",
            None,
        );
    }
    let Some(part) = vm.idb.partitions.get(origin) else {
        return Err(vm.dom_exception("UnknownError", "partition missing"));
    };
    let detached = match part.begin_idb_upgrade(name, new_version) {
        Ok(t) => t,
        Err(err) => {
            return settle_req_err(
                vm,
                req_key,
                IdbDomError::from_storage(&err),
                &err.to_string(),
                None,
            );
        }
    };
    let db_id = next_id(vm);
    let tx_id = next_id(vm);
    let (db_key, db_val) = alloc_et(vm, KEY_DB_PROTO, BRAND_DB)?;
    #[allow(clippy::cast_precision_loss)]
    vm.set_str(db_val, "\0idb.dbId", Val::number(db_id as f64), true)?;
    let (tx_key, tx_val) = alloc_et(vm, KEY_TX_PROTO, BRAND_TX)?;
    #[allow(clippy::cast_precision_loss)]
    vm.set_str(tx_val, "\0idb.txId", Val::number(tx_id as f64), true)?;
    vm.set_str(tx_val, "\0idb.db", db_val, true)?;
    vm.set_str(tx_val, "\0idb.error", Val::null(), true)?;

    vm.idb.dbs.insert(
        db_id,
        OpenDb {
            origin: origin.to_owned(),
            name: name.to_owned(),
            version: new_version,
            key: db_key.clone(),
            closed: false,
            versionchange_tx: Some(tx_id),
        },
    );
    vm.idb.txs.insert(
        tx_id,
        LiveTx {
            origin: origin.to_owned(),
            db_id,
            tx: Some(detached),
            mode: IdbMode::VersionChange,
            durability: IdbDurability::Default,
            scope: Vec::new(),
            active: true,
            aborted: false,
            finished: false,
            error: None,
            pending_requests: 0,
            tx_key,
            db_key,
            open_req_key: Some(req_key.to_owned()),
        },
    );

    let req = cache_get(vm, req_key)?;
    let done = vm.new_string("done")?;
    vm.set_str(req, "\0idb.readyState", done, true)?;
    vm.set_str(req, "\0idb.result", db_val, true)?;
    vm.set_str(req, "\0idb.tx", tx_val, true)?;

    let ev = alloc_vc_event(
        vm,
        "upgradeneeded",
        FLAG_INITIALIZED | FLAG_TRUSTED,
        old_version,
        Some(new_version),
    )?;
    let _ = vm.dom_dispatch_path_host_trusted(ev, &[req_key.to_owned()])?;
    if let Some(tx) = vm.idb.txs.get_mut(&tx_id) {
        tx.active = false;
    }
    let should_finish = vm
        .idb
        .txs
        .get(&tx_id)
        .is_some_and(|tx| !tx.finished && tx.pending_requests == 0);
    if should_finish {
        schedule_op(vm, PendingOp::FinishTx { tx_id })?;
    }
    Ok(())
}

fn open_existing_db<'gc>(
    vm: &mut Interp<'gc>,
    req_key: &str,
    origin: &str,
    name: &str,
    version: u64,
) -> Result<(), Fail<'gc>> {
    if let Some(part) = vm.idb.partitions.get_mut(origin) {
        let _ = part.open_connection(name);
    }
    let db_id = next_id(vm);
    let (db_key, db_val) = alloc_et(vm, KEY_DB_PROTO, BRAND_DB)?;
    #[allow(clippy::cast_precision_loss)]
    vm.set_str(db_val, "\0idb.dbId", Val::number(db_id as f64), true)?;
    vm.idb.dbs.insert(
        db_id,
        OpenDb {
            origin: origin.to_owned(),
            name: name.to_owned(),
            version,
            key: db_key,
            closed: false,
            versionchange_tx: None,
        },
    );
    settle_req_ok(vm, req_key, db_val, None)
}

fn exec_delete_db<'gc>(
    vm: &mut Interp<'gc>,
    req_key: &str,
    origin: &str,
    name: &str,
) -> Result<(), Fail<'gc>> {
    let existing = vm
        .idb
        .partitions
        .get(origin)
        .and_then(|p| {
            p.begin(ae_storage::TxMode::ReadOnly)
                .database_version(name)
                .ok()
        })
        .flatten();
    let Some(old_version) = existing else {
        let ev = alloc_vc_event(vm, "success", FLAG_INITIALIZED | FLAG_TRUSTED, 0, None)?;
        let req = cache_get(vm, req_key)?;
        let done = vm.new_string("done")?;
        vm.set_str(req, "\0idb.readyState", done, true)?;
        vm.set_str(req, "\0idb.result", Val::undef(), true)?;
        let _ = vm.dom_dispatch_path_host_trusted(ev, &[req_key.to_owned()])?;
        return Ok(());
    };
    let other_keys: Vec<String> = vm
        .idb
        .dbs
        .values()
        .filter(|d| !d.closed && d.origin == origin && d.name == name)
        .map(|d| d.key.clone())
        .collect();
    for db_key in other_keys {
        let ev = alloc_vc_event(
            vm,
            "versionchange",
            FLAG_INITIALIZED | FLAG_TRUSTED,
            old_version,
            None,
        )?;
        let _ = vm.dom_dispatch_path_host_trusted(ev, &[db_key])?;
    }
    let open_count = vm
        .idb
        .partitions
        .get(origin)
        .map_or(0, |p| p.connection_count(name));
    if open_count > 0 {
        let ev = alloc_vc_event(
            vm,
            "blocked",
            FLAG_INITIALIZED | FLAG_TRUSTED,
            old_version,
            None,
        )?;
        let _ = vm.dom_dispatch_path_host_trusted(ev, &[req_key.to_owned()])?;
        return settle_req_err(
            vm,
            req_key,
            IdbDomError::Abort,
            "Delete blocked by open database connections.",
            None,
        );
    }
    if let Some(part) = vm.idb.partitions.get_mut(origin)
        && let Err(err) = part.delete_database(name)
    {
        return settle_req_err(
            vm,
            req_key,
            IdbDomError::from_storage(&err),
            &err.to_string(),
            None,
        );
    }
    let req = cache_get(vm, req_key)?;
    let done = vm.new_string("done")?;
    vm.set_str(req, "\0idb.readyState", done, true)?;
    vm.set_str(req, "\0idb.result", Val::undef(), true)?;
    let ev = alloc_vc_event(
        vm,
        "success",
        FLAG_INITIALIZED | FLAG_TRUSTED,
        old_version,
        None,
    )?;
    let _ = vm.dom_dispatch_path_host_trusted(ev, &[req_key.to_owned()])?;
    Ok(())
}

fn exec_finish_tx<'gc>(vm: &mut Interp<'gc>, tx_id: u64) -> Result<(), Fail<'gc>> {
    let (origin, db_id, mode, aborted, inner, tx_key, db_key, open_req_key, err_opt) = {
        let Some(tx) = vm.idb.txs.get_mut(&tx_id) else {
            return Ok(());
        };
        if tx.finished || (!tx.aborted && tx.pending_requests > 0) {
            return Ok(());
        }
        tx.finished = true;
        tx.active = false;
        (
            tx.origin.clone(),
            tx.db_id,
            tx.mode,
            tx.aborted,
            tx.tx.take(),
            tx.tx_key.clone(),
            tx.db_key.clone(),
            tx.open_req_key.clone(),
            tx.error,
        )
    };
    if let Some(db) = vm.idb.dbs.get_mut(&db_id)
        && db.versionchange_tx == Some(tx_id)
    {
        db.versionchange_tx = None;
    }
    let mut commit_err = None;
    if !aborted
        && let Some(detached) = inner
        && let Some(part) = vm.idb.partitions.get_mut(&origin)
        && let Err(err) = part.commit_idb_tx(detached)
    {
        commit_err = Some(err);
    }
    let failed = aborted || commit_err.is_some();
    if let Some(req_k) = open_req_key.as_deref() {
        let req = cache_get(vm, req_k)?;
        vm.set_str(req, "\0idb.tx", Val::null(), true)?;
        if failed {
            let e = err_opt.unwrap_or_else(|| {
                commit_err
                    .as_ref()
                    .map_or(IdbDomError::Abort, IdbDomError::from_storage)
            });
            let msg = commit_err.as_ref().map_or(
                "The transaction was aborted.".to_owned(),
                ToString::to_string,
            );
            let exc = vm.dom_exception_value(e.name(), &msg)?;
            vm.set_str(req, "\0idb.result", Val::undef(), true)?;
            vm.set_str(req, "\0idb.error", exc, true)?;
            let tx_obj = cache_get(vm, &tx_key)?;
            vm.set_str(tx_obj, "\0idb.error", exc, true)?;
            let _ = dispatch_simple(
                vm,
                "abort",
                FLAG_BUBBLES | FLAG_INITIALIZED | FLAG_TRUSTED,
                &[tx_key, db_key],
            )?;
            let _ = dispatch_simple(
                vm,
                "error",
                FLAG_BUBBLES | FLAG_CANCELABLE | FLAG_INITIALIZED | FLAG_TRUSTED,
                &[req_k.to_owned()],
            )?;
            return Ok(());
        }
        if mode == IdbMode::VersionChange
            && let Some(db) = vm.idb.dbs.get(&db_id)
            && !db.closed
            && let Some(part) = vm.idb.partitions.get_mut(&origin)
        {
            let _ = part.open_connection(&db.name);
        }
        let _ = dispatch_simple(vm, "complete", FLAG_INITIALIZED | FLAG_TRUSTED, &[tx_key])?;
        let _ = dispatch_simple(
            vm,
            "success",
            FLAG_INITIALIZED | FLAG_TRUSTED,
            &[req_k.to_owned()],
        )?;
        return Ok(());
    }
    if failed {
        if let Some(err) = commit_err {
            let tx_obj = cache_get(vm, &tx_key)?;
            let exc =
                vm.dom_exception_value(IdbDomError::from_storage(&err).name(), &err.to_string())?;
            vm.set_str(tx_obj, "\0idb.error", exc, true)?;
        }
        let _ = dispatch_simple(
            vm,
            "abort",
            FLAG_BUBBLES | FLAG_INITIALIZED | FLAG_TRUSTED,
            &[tx_key, db_key],
        )?;
    } else {
        let _ = dispatch_simple(vm, "complete", FLAG_INITIALIZED | FLAG_TRUSTED, &[tx_key])?;
    }
    Ok(())
}
