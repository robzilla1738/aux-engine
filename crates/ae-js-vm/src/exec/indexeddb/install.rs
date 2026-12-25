//! Global installation for W3C `IndexedDB` 3.0 interfaces and `window.indexedDB`.

use ae_gc::{Gc, GcError, GcScope};

use super::{
    N_IDB_CURSOR_ADVANCE, N_IDB_CURSOR_CONTINUE, N_IDB_CURSOR_CONTINUE_PK, N_IDB_CURSOR_CTOR,
    N_IDB_CURSOR_DELETE, N_IDB_CURSOR_DIRECTION, N_IDB_CURSOR_KEY, N_IDB_CURSOR_PRIMARY_KEY,
    N_IDB_CURSOR_REQUEST, N_IDB_CURSOR_SOURCE, N_IDB_CURSOR_UPDATE, N_IDB_CURSOR_VALUE,
    N_IDB_CURSOR_WITH_VALUE_CTOR, N_IDB_DB_CLOSE, N_IDB_DB_CREATE_STORE, N_IDB_DB_CTOR,
    N_IDB_DB_DELETE_STORE, N_IDB_DB_NAME, N_IDB_DB_ONABORT_GET, N_IDB_DB_ONABORT_SET,
    N_IDB_DB_ONCLOSE_GET, N_IDB_DB_ONCLOSE_SET, N_IDB_DB_ONERROR_GET, N_IDB_DB_ONERROR_SET,
    N_IDB_DB_ONVERSIONCHANGE_GET, N_IDB_DB_ONVERSIONCHANGE_SET, N_IDB_DB_STORE_NAMES,
    N_IDB_DB_TRANSACTION, N_IDB_DB_VERSION, N_IDB_FACTORY_CMP, N_IDB_FACTORY_CTOR,
    N_IDB_FACTORY_DATABASES, N_IDB_FACTORY_DELETE_DB, N_IDB_FACTORY_OPEN, N_IDB_INDEX_COUNT,
    N_IDB_INDEX_CTOR, N_IDB_INDEX_GET, N_IDB_INDEX_GET_ALL, N_IDB_INDEX_GET_ALL_KEYS,
    N_IDB_INDEX_GET_ALL_RECORDS, N_IDB_INDEX_GET_KEY, N_IDB_INDEX_KEY_PATH,
    N_IDB_INDEX_MULTI_ENTRY, N_IDB_INDEX_NAME, N_IDB_INDEX_OBJECT_STORE, N_IDB_INDEX_OPEN_CURSOR,
    N_IDB_INDEX_OPEN_KEY_CURSOR, N_IDB_INDEX_SET_NAME, N_IDB_INDEX_UNIQUE, N_IDB_OPEN_REQ_CTOR,
    N_IDB_OPEN_REQ_ONBLOCKED_GET, N_IDB_OPEN_REQ_ONBLOCKED_SET, N_IDB_OPEN_REQ_ONUPGRADE_GET,
    N_IDB_OPEN_REQ_ONUPGRADE_SET, N_IDB_PUMP, N_IDB_RANGE_BOUND, N_IDB_RANGE_CTOR,
    N_IDB_RANGE_INCLUDES, N_IDB_RANGE_LOWER, N_IDB_RANGE_LOWER_BOUND, N_IDB_RANGE_LOWER_OPEN,
    N_IDB_RANGE_ONLY, N_IDB_RANGE_UPPER, N_IDB_RANGE_UPPER_BOUND, N_IDB_RANGE_UPPER_OPEN,
    N_IDB_RECORD_CTOR, N_IDB_RECORD_KEY, N_IDB_RECORD_PRIMARY_KEY, N_IDB_RECORD_VALUE,
    N_IDB_REQ_CTOR, N_IDB_REQ_ERROR, N_IDB_REQ_ONERROR_GET, N_IDB_REQ_ONERROR_SET,
    N_IDB_REQ_ONSUCCESS_GET, N_IDB_REQ_ONSUCCESS_SET, N_IDB_REQ_READY_STATE, N_IDB_REQ_RESULT,
    N_IDB_REQ_SOURCE, N_IDB_REQ_TX, N_IDB_STORE_ADD, N_IDB_STORE_AUTO_INC, N_IDB_STORE_CLEAR,
    N_IDB_STORE_COUNT, N_IDB_STORE_CREATE_INDEX, N_IDB_STORE_CTOR, N_IDB_STORE_DELETE,
    N_IDB_STORE_DELETE_INDEX, N_IDB_STORE_GET, N_IDB_STORE_GET_ALL, N_IDB_STORE_GET_ALL_KEYS,
    N_IDB_STORE_GET_ALL_RECORDS, N_IDB_STORE_GET_KEY, N_IDB_STORE_INDEX, N_IDB_STORE_INDEX_NAMES,
    N_IDB_STORE_KEY_PATH, N_IDB_STORE_NAME, N_IDB_STORE_OPEN_CURSOR, N_IDB_STORE_OPEN_KEY_CURSOR,
    N_IDB_STORE_PUT, N_IDB_STORE_SET_NAME, N_IDB_STORE_TX, N_IDB_TX_ABORT, N_IDB_TX_COMMIT,
    N_IDB_TX_CTOR, N_IDB_TX_DB, N_IDB_TX_DURABILITY, N_IDB_TX_ERROR, N_IDB_TX_MODE,
    N_IDB_TX_OBJECT_STORE, N_IDB_TX_ONABORT_GET, N_IDB_TX_ONABORT_SET, N_IDB_TX_ONCOMPLETE_GET,
    N_IDB_TX_ONCOMPLETE_SET, N_IDB_TX_ONERROR_GET, N_IDB_TX_ONERROR_SET, N_IDB_TX_STORE_NAMES,
    N_IDB_VC_EVENT_CTOR, N_IDB_VC_EVENT_NEW_VERSION, N_IDB_VC_EVENT_OLD_VERSION,
    N_IDB_WINDOW_GETTER,
};
use crate::cell::{JsCell, KIND_ORDINARY};
use crate::native::{
    def_accessor_pair, def_brand, def_dom_attribute, def_gc, make_fn, ordinary, set_proto,
};

pub(super) const KEY_FACTORY_OBJ: &str = "idb.factory.obj";
pub(super) const KEY_FACTORY_PROTO: &str = "idb.factory.proto";
pub(super) const KEY_RANGE_PROTO: &str = "idb.range.proto";
pub(super) const KEY_REQ_PROTO: &str = "idb.req.proto";
pub(super) const KEY_OPEN_REQ_PROTO: &str = "idb.openReq.proto";
pub(super) const KEY_VC_EVENT_PROTO: &str = "idb.vcEvent.proto";
pub(super) const KEY_DB_PROTO: &str = "idb.db.proto";
pub(super) const KEY_TX_PROTO: &str = "idb.tx.proto";
pub(super) const KEY_STORE_PROTO: &str = "idb.store.proto";
pub(super) const KEY_INDEX_PROTO: &str = "idb.index.proto";
pub(super) const KEY_CURSOR_PROTO: &str = "idb.cursor.proto";
pub(super) const KEY_CURSOR_VALUE_PROTO: &str = "idb.cursorValue.proto";
pub(super) const KEY_PUMP_FN: &str = "idb.pump.fn";
pub(super) const KEY_RECORD_PROTO: &str = "idb.record.proto";

fn make_proto<'gc>(
    scope: &mut GcScope<'gc>,
    parent: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    tag: &str,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let proto = ordinary(scope)?;
    set_proto(scope, proto, parent)?;
    def_brand(scope, proto, string_proto, tag)?;
    Ok(proto)
}

#[allow(clippy::too_many_arguments)]
fn install_iface<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    cache: Gc<'gc, JsCell>,
    name: &str,
    cache_key: &str,
    ctor_id: u32,
    ctor_len: u32,
    proto: Gc<'gc, JsCell>,
    parent_ctor: Option<Gc<'gc, JsCell>>,
    function_proto: Gc<'gc, JsCell>,
    constructible: bool,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let ctor = make_fn(
        scope,
        name,
        ctor_len,
        ctor_id,
        function_proto,
        constructible,
    )?;
    if let Some(parent) = parent_ctor {
        scope.write_field(ctor, |cell| cell.proto(), Some(parent))?;
    }
    def_gc(scope, ctor, "prototype", proto, false, false, false)?;
    def_gc(scope, proto, "constructor", ctor, true, false, true)?;
    def_gc(scope, global, name, ctor, true, false, true)?;
    def_gc(scope, cache, cache_key, proto, false, false, false)?;
    Ok(ctor)
}

fn add_method<'gc>(
    scope: &mut GcScope<'gc>,
    target: Gc<'gc, JsCell>,
    name: &str,
    len: u32,
    id: u32,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    let f = make_fn(scope, name, len, id, function_proto, false)?;
    def_gc(scope, target, name, f, true, true, true)
}

fn add_handler_attr<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    name: &str,
    get_id: u32,
    set_id: u32,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    let g = make_fn(
        scope,
        &format!("get {name}"),
        0,
        get_id,
        function_proto,
        false,
    )?;
    let s = make_fn(
        scope,
        &format!("set {name}"),
        1,
        set_id,
        function_proto,
        false,
    )?;
    def_accessor_pair(scope, proto, name, Some(g), Some(s))
}

/// Installs all W3C `IndexedDB` 3.0 interfaces and `window.indexedDB`.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub(crate) fn install<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    cache: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    event_target_proto: Gc<'gc, JsCell>,
    event_target_ctor: Gc<'gc, JsCell>,
    event_proto: Gc<'gc, JsCell>,
    event_ctor: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    let pump = make_fn(scope, "idbPump", 0, N_IDB_PUMP, function_proto, false)?;
    def_gc(scope, cache, KEY_PUMP_FN, pump, false, false, false)?;

    // 1. IDBFactory + window.indexedDB
    let factory_proto = make_proto(scope, object_proto, string_proto, "IDBFactory")?;
    for (name, len, id) in [
        ("open", 1, N_IDB_FACTORY_OPEN),
        ("deleteDatabase", 1, N_IDB_FACTORY_DELETE_DB),
        ("databases", 0, N_IDB_FACTORY_DATABASES),
        ("cmp", 2, N_IDB_FACTORY_CMP),
    ] {
        add_method(scope, factory_proto, name, len, id, function_proto)?;
    }
    install_iface(
        scope,
        global,
        cache,
        "IDBFactory",
        KEY_FACTORY_PROTO,
        N_IDB_FACTORY_CTOR,
        0,
        factory_proto,
        None,
        function_proto,
        false,
    )?;
    let factory_obj = scope.alloc_with(|token| {
        let mut c = JsCell::blank(KIND_ORDINARY);
        c.set_proto(token.field(factory_proto));
        c.assign_name("IDBFactory");
        c
    })?;
    def_gc(
        scope,
        cache,
        KEY_FACTORY_OBJ,
        factory_obj,
        false,
        false,
        false,
    )?;
    def_dom_attribute(
        scope,
        global,
        "indexedDB",
        N_IDB_WINDOW_GETTER,
        function_proto,
    )?;

    // 2. IDBKeyRange
    let range_proto = make_proto(scope, object_proto, string_proto, "IDBKeyRange")?;
    for (name, id) in [
        ("lower", N_IDB_RANGE_LOWER),
        ("upper", N_IDB_RANGE_UPPER),
        ("lowerOpen", N_IDB_RANGE_LOWER_OPEN),
        ("upperOpen", N_IDB_RANGE_UPPER_OPEN),
    ] {
        def_dom_attribute(scope, range_proto, name, id, function_proto)?;
    }
    add_method(
        scope,
        range_proto,
        "includes",
        1,
        N_IDB_RANGE_INCLUDES,
        function_proto,
    )?;
    let range_ctor = install_iface(
        scope,
        global,
        cache,
        "IDBKeyRange",
        KEY_RANGE_PROTO,
        N_IDB_RANGE_CTOR,
        0,
        range_proto,
        None,
        function_proto,
        false,
    )?;
    for (name, len, id) in [
        ("only", 1, N_IDB_RANGE_ONLY),
        ("lowerBound", 1, N_IDB_RANGE_LOWER_BOUND),
        ("upperBound", 1, N_IDB_RANGE_UPPER_BOUND),
        ("bound", 2, N_IDB_RANGE_BOUND),
    ] {
        add_method(scope, range_ctor, name, len, id, function_proto)?;
    }

    // 3. IDBVersionChangeEvent
    let vc_proto = make_proto(scope, event_proto, string_proto, "IDBVersionChangeEvent")?;
    for (name, id) in [
        ("oldVersion", N_IDB_VC_EVENT_OLD_VERSION),
        ("newVersion", N_IDB_VC_EVENT_NEW_VERSION),
    ] {
        def_dom_attribute(scope, vc_proto, name, id, function_proto)?;
    }
    install_iface(
        scope,
        global,
        cache,
        "IDBVersionChangeEvent",
        KEY_VC_EVENT_PROTO,
        N_IDB_VC_EVENT_CTOR,
        1,
        vc_proto,
        Some(event_ctor),
        function_proto,
        true,
    )?;

    // 4. IDBRequest + IDBOpenDBRequest
    let req_proto = make_proto(scope, event_target_proto, string_proto, "IDBRequest")?;
    for (name, id) in [
        ("result", N_IDB_REQ_RESULT),
        ("error", N_IDB_REQ_ERROR),
        ("source", N_IDB_REQ_SOURCE),
        ("transaction", N_IDB_REQ_TX),
        ("readyState", N_IDB_REQ_READY_STATE),
    ] {
        def_dom_attribute(scope, req_proto, name, id, function_proto)?;
    }
    add_handler_attr(
        scope,
        req_proto,
        "onsuccess",
        N_IDB_REQ_ONSUCCESS_GET,
        N_IDB_REQ_ONSUCCESS_SET,
        function_proto,
    )?;
    add_handler_attr(
        scope,
        req_proto,
        "onerror",
        N_IDB_REQ_ONERROR_GET,
        N_IDB_REQ_ONERROR_SET,
        function_proto,
    )?;
    let req_ctor = install_iface(
        scope,
        global,
        cache,
        "IDBRequest",
        KEY_REQ_PROTO,
        N_IDB_REQ_CTOR,
        0,
        req_proto,
        Some(event_target_ctor),
        function_proto,
        false,
    )?;

    let open_req_proto = make_proto(scope, req_proto, string_proto, "IDBOpenDBRequest")?;
    add_handler_attr(
        scope,
        open_req_proto,
        "onblocked",
        N_IDB_OPEN_REQ_ONBLOCKED_GET,
        N_IDB_OPEN_REQ_ONBLOCKED_SET,
        function_proto,
    )?;
    add_handler_attr(
        scope,
        open_req_proto,
        "onupgradeneeded",
        N_IDB_OPEN_REQ_ONUPGRADE_GET,
        N_IDB_OPEN_REQ_ONUPGRADE_SET,
        function_proto,
    )?;
    install_iface(
        scope,
        global,
        cache,
        "IDBOpenDBRequest",
        KEY_OPEN_REQ_PROTO,
        N_IDB_OPEN_REQ_CTOR,
        0,
        open_req_proto,
        Some(req_ctor),
        function_proto,
        false,
    )?;

    // 5. IDBDatabase
    let db_proto = make_proto(scope, event_target_proto, string_proto, "IDBDatabase")?;
    for (name, id) in [
        ("name", N_IDB_DB_NAME),
        ("version", N_IDB_DB_VERSION),
        ("objectStoreNames", N_IDB_DB_STORE_NAMES),
    ] {
        def_dom_attribute(scope, db_proto, name, id, function_proto)?;
    }
    for (name, len, id) in [
        ("createObjectStore", 1, N_IDB_DB_CREATE_STORE),
        ("deleteObjectStore", 1, N_IDB_DB_DELETE_STORE),
        ("transaction", 1, N_IDB_DB_TRANSACTION),
        ("close", 0, N_IDB_DB_CLOSE),
    ] {
        add_method(scope, db_proto, name, len, id, function_proto)?;
    }
    for (name, get_id, set_id) in [
        ("onabort", N_IDB_DB_ONABORT_GET, N_IDB_DB_ONABORT_SET),
        ("onclose", N_IDB_DB_ONCLOSE_GET, N_IDB_DB_ONCLOSE_SET),
        ("onerror", N_IDB_DB_ONERROR_GET, N_IDB_DB_ONERROR_SET),
        (
            "onversionchange",
            N_IDB_DB_ONVERSIONCHANGE_GET,
            N_IDB_DB_ONVERSIONCHANGE_SET,
        ),
    ] {
        add_handler_attr(scope, db_proto, name, get_id, set_id, function_proto)?;
    }
    install_iface(
        scope,
        global,
        cache,
        "IDBDatabase",
        KEY_DB_PROTO,
        N_IDB_DB_CTOR,
        0,
        db_proto,
        Some(event_target_ctor),
        function_proto,
        false,
    )?;

    // 6. IDBTransaction
    let tx_proto = make_proto(scope, event_target_proto, string_proto, "IDBTransaction")?;
    for (name, id) in [
        ("objectStoreNames", N_IDB_TX_STORE_NAMES),
        ("mode", N_IDB_TX_MODE),
        ("durability", N_IDB_TX_DURABILITY),
        ("db", N_IDB_TX_DB),
        ("error", N_IDB_TX_ERROR),
    ] {
        def_dom_attribute(scope, tx_proto, name, id, function_proto)?;
    }
    for (name, len, id) in [
        ("objectStore", 1, N_IDB_TX_OBJECT_STORE),
        ("commit", 0, N_IDB_TX_COMMIT),
        ("abort", 0, N_IDB_TX_ABORT),
    ] {
        add_method(scope, tx_proto, name, len, id, function_proto)?;
    }
    for (name, get_id, set_id) in [
        ("onabort", N_IDB_TX_ONABORT_GET, N_IDB_TX_ONABORT_SET),
        (
            "oncomplete",
            N_IDB_TX_ONCOMPLETE_GET,
            N_IDB_TX_ONCOMPLETE_SET,
        ),
        ("onerror", N_IDB_TX_ONERROR_GET, N_IDB_TX_ONERROR_SET),
    ] {
        add_handler_attr(scope, tx_proto, name, get_id, set_id, function_proto)?;
    }
    install_iface(
        scope,
        global,
        cache,
        "IDBTransaction",
        KEY_TX_PROTO,
        N_IDB_TX_CTOR,
        0,
        tx_proto,
        Some(event_target_ctor),
        function_proto,
        false,
    )?;

    // 7. IDBObjectStore
    let store_proto = make_proto(scope, object_proto, string_proto, "IDBObjectStore")?;
    for (name, id) in [
        ("keyPath", N_IDB_STORE_KEY_PATH),
        ("indexNames", N_IDB_STORE_INDEX_NAMES),
        ("transaction", N_IDB_STORE_TX),
        ("autoIncrement", N_IDB_STORE_AUTO_INC),
    ] {
        def_dom_attribute(scope, store_proto, name, id, function_proto)?;
    }
    add_handler_attr(
        scope,
        store_proto,
        "name",
        N_IDB_STORE_NAME,
        N_IDB_STORE_SET_NAME,
        function_proto,
    )?;
    for (name, len, id) in [
        ("put", 1, N_IDB_STORE_PUT),
        ("add", 1, N_IDB_STORE_ADD),
        ("get", 1, N_IDB_STORE_GET),
        ("getKey", 1, N_IDB_STORE_GET_KEY),
        ("getAll", 0, N_IDB_STORE_GET_ALL),
        ("getAllKeys", 0, N_IDB_STORE_GET_ALL_KEYS),
        ("getAllRecords", 0, N_IDB_STORE_GET_ALL_RECORDS),
        ("delete", 1, N_IDB_STORE_DELETE),
        ("clear", 0, N_IDB_STORE_CLEAR),
        ("count", 0, N_IDB_STORE_COUNT),
        ("openCursor", 0, N_IDB_STORE_OPEN_CURSOR),
        ("openKeyCursor", 0, N_IDB_STORE_OPEN_KEY_CURSOR),
        ("createIndex", 2, N_IDB_STORE_CREATE_INDEX),
        ("deleteIndex", 1, N_IDB_STORE_DELETE_INDEX),
        ("index", 1, N_IDB_STORE_INDEX),
    ] {
        add_method(scope, store_proto, name, len, id, function_proto)?;
    }
    install_iface(
        scope,
        global,
        cache,
        "IDBObjectStore",
        KEY_STORE_PROTO,
        N_IDB_STORE_CTOR,
        0,
        store_proto,
        None,
        function_proto,
        false,
    )?;

    // 8. IDBIndex
    let index_proto = make_proto(scope, object_proto, string_proto, "IDBIndex")?;
    for (name, id) in [
        ("objectStore", N_IDB_INDEX_OBJECT_STORE),
        ("keyPath", N_IDB_INDEX_KEY_PATH),
        ("multiEntry", N_IDB_INDEX_MULTI_ENTRY),
        ("unique", N_IDB_INDEX_UNIQUE),
    ] {
        def_dom_attribute(scope, index_proto, name, id, function_proto)?;
    }
    add_handler_attr(
        scope,
        index_proto,
        "name",
        N_IDB_INDEX_NAME,
        N_IDB_INDEX_SET_NAME,
        function_proto,
    )?;
    for (name, len, id) in [
        ("get", 1, N_IDB_INDEX_GET),
        ("getKey", 1, N_IDB_INDEX_GET_KEY),
        ("getAll", 0, N_IDB_INDEX_GET_ALL),
        ("getAllKeys", 0, N_IDB_INDEX_GET_ALL_KEYS),
        ("getAllRecords", 0, N_IDB_INDEX_GET_ALL_RECORDS),
        ("count", 0, N_IDB_INDEX_COUNT),
        ("openCursor", 0, N_IDB_INDEX_OPEN_CURSOR),
        ("openKeyCursor", 0, N_IDB_INDEX_OPEN_KEY_CURSOR),
    ] {
        add_method(scope, index_proto, name, len, id, function_proto)?;
    }
    install_iface(
        scope,
        global,
        cache,
        "IDBIndex",
        KEY_INDEX_PROTO,
        N_IDB_INDEX_CTOR,
        0,
        index_proto,
        None,
        function_proto,
        false,
    )?;

    // 9. IDBCursor + IDBCursorWithValue
    let cursor_proto = make_proto(scope, object_proto, string_proto, "IDBCursor")?;
    for (name, id) in [
        ("source", N_IDB_CURSOR_SOURCE),
        ("direction", N_IDB_CURSOR_DIRECTION),
        ("key", N_IDB_CURSOR_KEY),
        ("primaryKey", N_IDB_CURSOR_PRIMARY_KEY),
        ("request", N_IDB_CURSOR_REQUEST),
    ] {
        def_dom_attribute(scope, cursor_proto, name, id, function_proto)?;
    }
    for (name, len, id) in [
        ("advance", 1, N_IDB_CURSOR_ADVANCE),
        ("continue", 0, N_IDB_CURSOR_CONTINUE),
        ("continuePrimaryKey", 2, N_IDB_CURSOR_CONTINUE_PK),
        ("update", 1, N_IDB_CURSOR_UPDATE),
        ("delete", 0, N_IDB_CURSOR_DELETE),
    ] {
        add_method(scope, cursor_proto, name, len, id, function_proto)?;
    }
    let cursor_ctor = install_iface(
        scope,
        global,
        cache,
        "IDBCursor",
        KEY_CURSOR_PROTO,
        N_IDB_CURSOR_CTOR,
        0,
        cursor_proto,
        None,
        function_proto,
        false,
    )?;

    let cursor_val_proto = make_proto(scope, cursor_proto, string_proto, "IDBCursorWithValue")?;
    def_dom_attribute(
        scope,
        cursor_val_proto,
        "value",
        N_IDB_CURSOR_VALUE,
        function_proto,
    )?;
    install_iface(
        scope,
        global,
        cache,
        "IDBCursorWithValue",
        KEY_CURSOR_VALUE_PROTO,
        N_IDB_CURSOR_WITH_VALUE_CTOR,
        0,
        cursor_val_proto,
        Some(cursor_ctor),
        function_proto,
        false,
    )?;

    // 10. IDBRecord, one row of `getAllRecords`.
    let record_proto = make_proto(scope, object_proto, string_proto, "IDBRecord")?;
    for (name, id) in [
        ("key", N_IDB_RECORD_KEY),
        ("primaryKey", N_IDB_RECORD_PRIMARY_KEY),
        ("value", N_IDB_RECORD_VALUE),
    ] {
        def_dom_attribute(scope, record_proto, name, id, function_proto)?;
    }
    install_iface(
        scope,
        global,
        cache,
        "IDBRecord",
        KEY_RECORD_PROTO,
        N_IDB_RECORD_CTOR,
        0,
        record_proto,
        None,
        function_proto,
        false,
    )?;

    Ok(())
}
