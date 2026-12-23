//! `IDBObjectStore`, `IDBIndex`, and `IDBRecord`.
//!
//! Spec: W3C `IndexedDB` 3.0 §4.5 (`IDBObjectStore`) and §4.6 (`IDBIndex`).
//! Errors are thrown in the order each method's steps list them.

use ae_storage::idb::{Direction, Op, Want};
use ae_storage::{CloneError, IdbKeyPath, IdbKeyRange};

use super::convert::{
    extract_key_range, js_to_encoded_key, js_to_graph, js_to_key_path, js_to_key_range,
    key_path_to_js,
};
use super::database::transaction_object;
use super::events::{cache_proto, id_slot, new_request, set_id_slot};
use super::install::{KEY_INDEX_PROTO, KEY_STORE_PROTO};
use super::*;
use crate::cell::{
    KIND_ARRAY, KIND_ARRAY_BUFFER, KIND_DATA_VIEW, KIND_DATE, KIND_ORDINARY, KIND_TYPED_ARRAY,
};

/// A store or index handle: which transaction, store, and index it names.
#[derive(Debug, Clone, Copy)]
pub(super) struct Handle {
    pub txn: u64,
    pub connection: u64,
    pub store: u64,
    pub index: Option<u64>,
}

pub(super) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let arg = |index: usize| args.get(index).copied().unwrap_or_else(Val::undef);
    let indexed = matches!(
        id,
        N_IDB_INDEX_CTOR
            ..=N_IDB_INDEX_OPEN_KEY_CURSOR | N_IDB_INDEX_GET_ALL_RECORDS | N_IDB_INDEX_SET_NAME
    );
    let handle = require_handle(vm, this, indexed)?;
    match id {
        N_IDB_STORE_NAME | N_IDB_INDEX_NAME => name(vm, this, handle),
        N_IDB_STORE_TX => vm.get_str(this, "\0idb.tx"),
        N_IDB_INDEX_OBJECT_STORE => vm.get_str(this, "\0idb.storeHandle"),
        N_IDB_STORE_KEY_PATH | N_IDB_INDEX_KEY_PATH => vm.get_str(this, "\0idb.keyPath"),
        N_IDB_STORE_AUTO_INC => vm.get_str(this, "\0idb.autoIncrement"),
        N_IDB_INDEX_UNIQUE => vm.get_str(this, "\0idb.unique"),
        N_IDB_INDEX_MULTI_ENTRY => vm.get_str(this, "\0idb.multiEntry"),
        N_IDB_STORE_INDEX_NAMES => index_names(vm, handle),
        N_IDB_STORE_SET_NAME | N_IDB_INDEX_SET_NAME => rename(vm, this, handle, args),
        N_IDB_STORE_PUT | N_IDB_STORE_ADD => put(vm, this, handle, args, id == N_IDB_STORE_PUT),
        N_IDB_STORE_GET | N_IDB_INDEX_GET => get(vm, this, handle, args, false),
        N_IDB_STORE_GET_KEY | N_IDB_INDEX_GET_KEY => get(vm, this, handle, args, true),
        N_IDB_STORE_GET_ALL | N_IDB_INDEX_GET_ALL => get_all(vm, this, handle, args, Want::Values),
        N_IDB_STORE_GET_ALL_KEYS | N_IDB_INDEX_GET_ALL_KEYS => {
            get_all(vm, this, handle, args, Want::Keys)
        }
        N_IDB_STORE_GET_ALL_RECORDS | N_IDB_INDEX_GET_ALL_RECORDS => {
            get_all(vm, this, handle, args, Want::Records)
        }
        N_IDB_STORE_COUNT | N_IDB_INDEX_COUNT => count(vm, this, handle, arg(0)),
        N_IDB_STORE_DELETE => delete(vm, this, handle, args),
        N_IDB_STORE_CLEAR => clear(vm, this, handle),
        N_IDB_STORE_OPEN_CURSOR | N_IDB_INDEX_OPEN_CURSOR => {
            open_cursor(vm, this, handle, args, true)
        }
        N_IDB_STORE_OPEN_KEY_CURSOR | N_IDB_INDEX_OPEN_KEY_CURSOR => {
            open_cursor(vm, this, handle, args, false)
        }
        N_IDB_STORE_CREATE_INDEX => create_index(vm, this, handle, args),
        N_IDB_STORE_DELETE_INDEX => delete_index(vm, this, handle, args),
        N_IDB_STORE_INDEX => index(vm, this, handle, args),
        _ => Err(host("unknown IndexedDB store id")),
    }
}

// ---------- Handles ----------

fn require_handle<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    indexed: bool,
) -> Result<Handle, Fail<'gc>> {
    let is_object = match this.cell {
        Some(cell) => vm.kind(cell)? == KIND_ORDINARY,
        None => false,
    };
    if !is_object {
        return Err(vm.type_error("Illegal invocation"));
    }
    let index = vm.get_str(this, "\0idb.index")?;
    let index = vm.as_number(index);
    if index.is_some() != indexed {
        return Err(vm.type_error("Illegal invocation"));
    }
    Ok(Handle {
        store: id_slot(vm, this, "\0idb.store")?,
        txn: id_slot(vm, this, "\0idb.txn")?,
        connection: id_slot(vm, this, "\0idb.conn")?,
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        index: index.map(|uid| uid as u64),
    })
}

fn deleted<'gc>(vm: &mut Interp<'gc>) -> Fail<'gc> {
    vm.dom_exception(
        "InvalidStateError",
        "The object store or index has been deleted.",
    )
}

/// The store, and index, a handle names, unless either has been deleted.
pub(super) fn existing(state: &IdbState, handle: Handle) -> Option<(&Store, Option<&Index>)> {
    let store = state
        .connections
        .get(&handle.connection)?
        .stores
        .iter()
        .find(|store| store.uid == handle.store)?;
    let index = match handle.index {
        Some(uid) => Some(store.indexes.iter().find(|index| index.uid == uid)?),
        None => None,
    };
    Some((store, index))
}

/// What the server is to read through a handle.
pub(super) fn source<'gc>(vm: &mut Interp<'gc>, handle: Handle) -> Result<Source, Fail<'gc>> {
    let source = existing(&vm.idb, handle).map(|(store, index)| Source {
        store: store.schema.name.clone(),
        index: index.map(|index| index.schema.name.clone()),
    });
    source.ok_or_else(|| deleted(vm))
}

pub(super) fn require_active<'gc>(vm: &mut Interp<'gc>, txn: u64) -> Result<(), Fail<'gc>> {
    let active = vm
        .idb
        .transactions
        .get(&txn)
        .is_some_and(|found| found.active && !found.aborted && !found.committing);
    if active {
        return Ok(());
    }
    Err(vm.dom_exception("TransactionInactiveError", "The transaction is not active."))
}

pub(super) fn require_writable<'gc>(vm: &mut Interp<'gc>, txn: u64) -> Result<(), Fail<'gc>> {
    let read_only = vm
        .idb
        .transactions
        .get(&txn)
        .is_some_and(|found| found.mode == Mode::ReadOnly);
    if read_only {
        return Err(vm.dom_exception("ReadOnlyError", "The transaction is read-only."));
    }
    Ok(())
}

/// The handle exists and its transaction takes requests.
fn require_usable<'gc>(vm: &mut Interp<'gc>, handle: Handle) -> Result<Source, Fail<'gc>> {
    let source = source(vm, handle)?;
    require_active(vm, handle.txn)?;
    Ok(source)
}

/// The store object a transaction hands out, the same one each time.
pub(super) fn store_handle<'gc>(
    vm: &mut Interp<'gc>,
    txn: u64,
    txn_object: Val<'gc>,
    uid: u64,
) -> Result<Val<'gc>, Fail<'gc>> {
    let handles = vm.get_str(txn_object, "\0idb.handles")?;
    let slot = uid.to_string();
    let existing_handle = vm.get_str(handles, &slot)?;
    if !vm.is_undefined(existing_handle) {
        return Ok(existing_handle);
    }
    let connection = id_slot(vm, txn_object, "\0idb.conn")?;
    let found = vm
        .idb
        .connections
        .get(&connection)
        .and_then(|c| c.stores.iter().find(|store| store.uid == uid))
        .map(|store| store.schema.clone())
        .ok_or_else(|| host("IndexedDB store vanished"))?;
    let object = handle_object(vm, KEY_STORE_PROTO, txn_object, uid)?;
    set_id_slot(vm, object, "\0idb.txn", txn)?;
    set_id_slot(vm, object, "\0idb.conn", connection)?;
    let name = vm.new_string_units(&found.name)?;
    vm.set_str(object, "\0idb.name", name, true)?;
    let key_path = key_path_to_js(vm, found.key_path.as_ref())?;
    vm.set_str(object, "\0idb.keyPath", key_path, true)?;
    vm.set_str(
        object,
        "\0idb.autoIncrement",
        Val::bool(found.auto_increment),
        true,
    )?;
    let indexes = vm.new_object()?;
    vm.set_str(object, "\0idb.indexHandles", indexes, true)?;
    vm.set_str(handles, &slot, object, true)?;
    Ok(object)
}

fn handle_object<'gc>(
    vm: &mut Interp<'gc>,
    proto_key: &str,
    txn_object: Val<'gc>,
    store: u64,
) -> Result<Val<'gc>, Fail<'gc>> {
    let proto = cache_proto(vm, proto_key)?;
    let object = vm.new_object()?;
    let cell = object.cell.ok_or_else(|| host("object without a cell"))?;
    vm.scope
        .write_field(cell, |cell| cell.proto(), Some(proto))
        .map_err(crate::exec::exec_run::fail_gc)?;
    vm.set_str(object, "\0idb.tx", txn_object, true)?;
    set_id_slot(vm, object, "\0idb.store", store)?;
    Ok(object)
}

fn index_handle<'gc>(
    vm: &mut Interp<'gc>,
    store_object: Val<'gc>,
    handle: Handle,
    uid: u64,
) -> Result<Val<'gc>, Fail<'gc>> {
    let handles = vm.get_str(store_object, "\0idb.indexHandles")?;
    let slot = uid.to_string();
    let existing_handle = vm.get_str(handles, &slot)?;
    if !vm.is_undefined(existing_handle) {
        return Ok(existing_handle);
    }
    let schema = existing(
        &vm.idb,
        Handle {
            index: Some(uid),
            ..handle
        },
    )
    .and_then(|(_, index)| index.map(|index| index.schema.clone()))
    .ok_or_else(|| host("IndexedDB index vanished"))?;
    let txn_object = vm.get_str(store_object, "\0idb.tx")?;
    let object = handle_object(vm, KEY_INDEX_PROTO, txn_object, handle.store)?;
    set_id_slot(vm, object, "\0idb.index", uid)?;
    set_id_slot(vm, object, "\0idb.txn", handle.txn)?;
    set_id_slot(vm, object, "\0idb.conn", handle.connection)?;
    vm.set_str(object, "\0idb.storeHandle", store_object, true)?;
    let name = vm.new_string_units(&schema.name)?;
    vm.set_str(object, "\0idb.name", name, true)?;
    let key_path = key_path_to_js(vm, Some(&schema.key_path))?;
    vm.set_str(object, "\0idb.keyPath", key_path, true)?;
    vm.set_str(object, "\0idb.unique", Val::bool(schema.unique), true)?;
    vm.set_str(
        object,
        "\0idb.multiEntry",
        Val::bool(schema.multi_entry),
        true,
    )?;
    vm.set_str(handles, &slot, object, true)?;
    Ok(object)
}

/// A `DOMStringList` of names in code unit order.
pub(super) fn string_list<'gc>(
    vm: &mut Interp<'gc>,
    mut names: Vec<Name>,
) -> Result<Val<'gc>, Fail<'gc>> {
    names.sort_unstable();
    vm.collections_string_list_units(&names)
}

fn index_names<'gc>(vm: &mut Interp<'gc>, handle: Handle) -> Result<Val<'gc>, Fail<'gc>> {
    let names = existing(&vm.idb, handle)
        .map(|(store, _)| {
            store
                .indexes
                .iter()
                .map(|index| index.schema.name.clone())
                .collect()
        })
        .unwrap_or_default();
    string_list(vm, names)
}

/// The current name: an aborted upgrade restores it. A deleted store or index
/// keeps the last one it had.
fn name<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>, handle: Handle) -> Result<Val<'gc>, Fail<'gc>> {
    let current = existing(&vm.idb, handle).map(|(store, index)| {
        index.map_or_else(|| store.schema.name.clone(), |i| i.schema.name.clone())
    });
    match current {
        Some(name) => vm.new_string_units(&name),
        None => vm.get_str(this, "\0idb.name"),
    }
}

// ---------- Requests ----------

/// Queues `op` and returns its request.
pub(super) fn data_request<'gc>(
    vm: &mut Interp<'gc>,
    source_object: Val<'gc>,
    txn: u64,
    op: Op,
    bytes: usize,
) -> Result<Val<'gc>, Fail<'gc>> {
    let txn_object = transaction_object(vm, txn)?;
    let (key, request) = new_request(vm, false, source_object, txn_object)?;
    let id = vm.idb.id();
    vm.idb.requests.insert(
        id,
        Request {
            key,
            kind: RequestKind::Data,
        },
    );
    place(vm, txn, id, op, bytes);
    Ok(request)
}

/// Adds a request to its transaction's queue and sends the operation.
pub(super) fn place(vm: &mut Interp<'_>, txn: u64, request: u64, op: Op, bytes: usize) {
    if let Some(found) = vm.idb.transactions.get_mut(&txn) {
        found.requests.push_back(request);
    }
    vm.idb.command(Command::Request { txn, request, op }, bytes);
}

/// Converts and checks the value to store, with the transaction closed to the
/// getters the clone runs.
pub(super) fn clone_value<'gc>(
    vm: &mut Interp<'gc>,
    txn: u64,
    value: Val<'gc>,
) -> Result<(ae_storage::Graph, ae_storage::NodeId), Fail<'gc>> {
    let set = |vm: &mut Interp<'gc>, active: bool| {
        if let Some(found) = vm.idb.transactions.get_mut(&txn)
            && !found.aborted
        {
            found.active = active;
        }
    };
    set(vm, false);
    let cloned = js_to_graph(vm, value);
    set(vm, true);
    cloned
}

pub(super) fn serialize<'gc>(
    vm: &mut Interp<'gc>,
    graph: &ae_storage::Graph,
    root: ae_storage::NodeId,
) -> Result<Vec<u8>, Fail<'gc>> {
    ae_storage::serialize(graph, root).map_err(|error| match error {
        CloneError::DataClone => vm.dom_exception("DataCloneError", "The value cannot be cloned."),
        CloneError::Corrupt => vm.dom_exception("UnknownError", "The value cannot be encoded."),
    })
}

fn put<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    handle: Handle,
    args: &[Val<'gc>],
    overwrite: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let Some(&value) = args.first() else {
        return Err(vm.type_error("1 argument required, but only 0 present"));
    };
    let explicit = args.get(1).copied().filter(|key| !vm.is_undefined(*key));
    let source = require_usable(vm, handle)?;
    require_writable(vm, handle.txn)?;
    let Some((store, _)) = existing(&vm.idb, handle) else {
        return Err(deleted(vm));
    };
    let key_path = store.schema.key_path.clone();
    let generated = store.schema.auto_increment;
    if key_path.is_some() && explicit.is_some() {
        return Err(vm.dom_exception("DataError", "This store takes its keys from the value."));
    }
    if key_path.is_none() && !generated && explicit.is_none() {
        return Err(vm.dom_exception("DataError", "This store needs a key."));
    }
    let key = explicit.map(|key| js_to_encoded_key(vm, key)).transpose()?;
    let (graph, root) = clone_value(vm, handle.txn, value)?;
    if let Some(path) = &key_path {
        match path.evaluate(&graph, root) {
            Ok(Some(_)) => {}
            Ok(None) if generated && path.can_inject(&graph, root) => {}
            _ => {
                return Err(vm.dom_exception(
                    "DataError",
                    "The key path does not yield a usable key from this value.",
                ));
            }
        }
    }
    let value = serialize(vm, &graph, root)?;
    let bytes = value.len();
    let op = Op::Put {
        store: source.store,
        value,
        key,
        overwrite,
    };
    data_request(vm, this, handle.txn, op, bytes)
}

/// A query that must name something.
fn required_range<'gc>(vm: &mut Interp<'gc>, args: &[Val<'gc>]) -> Result<IdbKeyRange, Fail<'gc>> {
    let Some(&query) = args.first() else {
        return Err(vm.type_error("1 argument required, but only 0 present"));
    };
    if vm.is_nullish(query) {
        return Err(vm.dom_exception("DataError", "No key or key range was given."));
    }
    js_to_key_range(vm, query)
}

fn get<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    handle: Handle,
    args: &[Val<'gc>],
    keys_only: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if args.is_empty() {
        return Err(vm.type_error("1 argument required, but only 0 present"));
    }
    let source = require_usable(vm, handle)?;
    let range = required_range(vm, args)?;
    let op = Op::Get {
        source,
        range,
        keys_only,
    };
    data_request(vm, this, handle.txn, op, 0)
}

/// Web IDL `[EnforceRange] unsigned long`.
pub(super) fn unsigned_long<'gc>(vm: &mut Interp<'gc>, value: Val<'gc>) -> Result<u32, Fail<'gc>> {
    let number = vm.to_number(value)?;
    let whole = number.trunc();
    if !number.is_finite() || whole < 0.0 || whole > f64::from(u32::MAX) {
        return Err(vm.type_error("The count is out of range."));
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Ok(whole as u32)
}

const DIRECTIONS: [(&str, Direction); 4] = [
    ("next", Direction::Next),
    ("nextunique", Direction::NextUnique),
    ("prev", Direction::Prev),
    ("prevunique", Direction::PrevUnique),
];

pub(super) fn direction_name(direction: Direction) -> &'static str {
    DIRECTIONS
        .iter()
        .find(|(_, d)| *d == direction)
        .map_or("", |(name, _)| name)
}

fn parse_direction<'gc>(vm: &mut Interp<'gc>, value: Val<'gc>) -> Result<Direction, Fail<'gc>> {
    if vm.is_undefined(value) {
        return Ok(Direction::Next);
    }
    let text = vm.to_string(value)?;
    match DIRECTIONS.iter().find(|(name, _)| *name == text) {
        Some(&(_, direction)) => Ok(direction),
        None => Err(vm.type_error(&format!("'{text}' is not a cursor direction"))),
    }
}

/// Whether a value is meant as a query rather than an options dictionary.
fn is_query<'gc>(vm: &mut Interp<'gc>, value: Val<'gc>) -> Result<bool, Fail<'gc>> {
    if !vm.is_object(value)? {
        return Ok(true);
    }
    let Some(cell) = value.cell else {
        return Ok(true);
    };
    let kind = vm.kind(cell)?;
    if matches!(
        kind,
        KIND_ARRAY | KIND_DATE | KIND_ARRAY_BUFFER | KIND_TYPED_ARRAY | KIND_DATA_VIEW
    ) {
        return Ok(true);
    }
    Ok(extract_key_range(vm, value)?.is_some())
}

/// The arguments of `getAll`, `getAllKeys`, and `getAllRecords`.
struct GetAll {
    query: IdbKeyRange,
    limit: Option<u32>,
    direction: Direction,
}

/// Reads an `IDBGetAllOptions` dictionary; the query is converted by the
/// caller once the method's state checks have passed.
fn options<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
) -> Result<(Val<'gc>, Option<u32>, Direction), Fail<'gc>> {
    if vm.is_nullish(value) {
        return Ok((Val::undef(), None, Direction::Next));
    }
    if !vm.is_object(value)? {
        return Err(vm.type_error("The options must be an object."));
    }
    let count = vm.get_str(value, "count")?;
    let count = if vm.is_undefined(count) {
        None
    } else {
        Some(unsigned_long(vm, count)?)
    };
    let direction = vm.get_str(value, "direction")?;
    let direction = parse_direction(vm, direction)?;
    let query = vm.get_str(value, "query")?;
    Ok((query, count, direction))
}

fn get_all_arguments<'gc>(
    vm: &mut Interp<'gc>,
    handle: Handle,
    args: &[Val<'gc>],
    want: Want,
) -> Result<(Source, GetAll), Fail<'gc>> {
    let first = args.first().copied().unwrap_or_else(Val::undef);
    let second = args.get(1).copied().unwrap_or_else(Val::undef);
    let as_query = want != Want::Records && (vm.is_nullish(first) || is_query(vm, first)?);
    let (query, limit, direction) = if as_query {
        let limit = if vm.is_undefined(second) {
            None
        } else {
            Some(unsigned_long(vm, second)?)
        };
        (first, limit, Direction::Next)
    } else {
        options(vm, first)?
    };
    let source = require_usable(vm, handle)?;
    let query = js_to_key_range(vm, query)?;
    Ok((
        source,
        GetAll {
            query,
            limit: limit.filter(|limit| *limit > 0),
            direction,
        },
    ))
}

fn get_all<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    handle: Handle,
    args: &[Val<'gc>],
    want: Want,
) -> Result<Val<'gc>, Fail<'gc>> {
    let (source, wanted) = get_all_arguments(vm, handle, args, want)?;
    let op = Op::GetAll {
        source,
        range: wanted.query,
        limit: wanted.limit,
        direction: wanted.direction,
        want,
    };
    data_request(vm, this, handle.txn, op, 0)
}

fn count<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    handle: Handle,
    query: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let source = require_usable(vm, handle)?;
    let range = js_to_key_range(vm, query)?;
    data_request(vm, this, handle.txn, Op::Count { source, range }, 0)
}

fn delete<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    handle: Handle,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    if args.is_empty() {
        return Err(vm.type_error("1 argument required, but only 0 present"));
    }
    let source = require_usable(vm, handle)?;
    require_writable(vm, handle.txn)?;
    let range = required_range(vm, args)?;
    let op = Op::Delete {
        store: source.store,
        range,
    };
    data_request(vm, this, handle.txn, op, 0)
}

fn clear<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>, handle: Handle) -> Result<Val<'gc>, Fail<'gc>> {
    let source = require_usable(vm, handle)?;
    require_writable(vm, handle.txn)?;
    let op = Op::Clear {
        store: source.store,
    };
    data_request(vm, this, handle.txn, op, 0)
}

fn open_cursor<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    handle: Handle,
    args: &[Val<'gc>],
    with_value: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let query = args.first().copied().unwrap_or_else(Val::undef);
    let direction = args.get(1).copied().unwrap_or_else(Val::undef);
    let direction = parse_direction(vm, direction)?;
    let source = require_usable(vm, handle)?;
    let range = js_to_key_range(vm, query)?;
    super::cursor::open(vm, this, handle, source, range, direction, with_value)
}

// ---------- Schema ----------

/// The transaction of a handle, when it is an upgrade that takes requests.
fn require_upgrade<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    handle: Handle,
) -> Result<(), Fail<'gc>> {
    // The mode is read from the transaction object, which outlives the record.
    let txn_object = vm.get_str(this, "\0idb.tx")?;
    let mode = vm.get_str(txn_object, "\0idb.mode")?;
    if vm.to_string(mode)? != "versionchange" {
        return Err(vm.dom_exception(
            "InvalidStateError",
            "Only an upgrade transaction can change the schema.",
        ));
    }
    source(vm, handle)?;
    require_active(vm, handle.txn)
}

fn schema_command(vm: &mut Interp<'_>, txn: u64, op: Op) {
    vm.idb.command(
        Command::Request {
            txn,
            request: 0,
            op,
        },
        0,
    );
}

fn store_of(state: &mut IdbState, handle: Handle) -> Option<&mut Store> {
    state
        .connections
        .get_mut(&handle.connection)?
        .stores
        .iter_mut()
        .find(|store| store.uid == handle.store)
}

/// `createIndex`'s key path, which may not be null.
fn index_key_path<'gc>(vm: &mut Interp<'gc>, value: Val<'gc>) -> Result<IdbKeyPath, Fail<'gc>> {
    if let Some(path) = js_to_key_path(vm, value)? {
        return Ok(path);
    }
    let text = vm.to_string(value)?;
    IdbKeyPath::parse_single(&text).map_err(|_| vm.dom_exception("SyntaxError", "invalid keyPath"))
}

fn create_index<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    handle: Handle,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let (Some(&name), Some(&path)) = (args.first(), args.get(1)) else {
        return Err(vm.type_error("2 arguments required"));
    };
    let name = vm.string_units(name)?;
    let mut unique = false;
    let mut multi_entry = false;
    if let Some(&options) = args.get(2)
        && !vm.is_nullish(options)
    {
        if !vm.is_object(options)? {
            return Err(vm.type_error("createIndex options must be an object"));
        }
        let value = vm.get_str(options, "multiEntry")?;
        multi_entry = vm.to_boolean(value)?;
        let value = vm.get_str(options, "unique")?;
        unique = vm.to_boolean(value)?;
    }
    require_upgrade(vm, this, handle)?;
    let exists = existing(&vm.idb, handle)
        .is_some_and(|(store, _)| store.indexes.iter().any(|i| i.schema.name == name));
    if exists {
        return Err(vm.dom_exception("ConstraintError", "An index of that name exists."));
    }
    let key_path = index_key_path(vm, path)?;
    if multi_entry && matches!(key_path, IdbKeyPath::Sequence(_)) {
        return Err(vm.dom_exception(
            "InvalidAccessError",
            "A multiEntry index needs a single key path.",
        ));
    }
    let uid = vm.idb.id();
    let schema = IndexSchema {
        name: name.clone(),
        key_path: key_path.clone(),
        unique,
        multi_entry,
    };
    let store = source(vm, handle)?.store;
    if let Some(found) = store_of(&mut vm.idb, handle) {
        found.indexes.push(Index { uid, schema });
    }
    schema_command(
        vm,
        handle.txn,
        Op::CreateIndex {
            store,
            name,
            key_path,
            unique,
            multi_entry,
        },
    );
    index_handle(vm, this, handle, uid)
}

fn delete_index<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    handle: Handle,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let Some(&name) = args.first() else {
        return Err(vm.type_error("1 argument required, but only 0 present"));
    };
    let name = vm.string_units(name)?;
    require_upgrade(vm, this, handle)?;
    let store = source(vm, handle)?.store;
    let removed = store_of(&mut vm.idb, handle).and_then(|found| {
        let at = found.indexes.iter().position(|i| i.schema.name == name)?;
        Some(found.indexes.remove(at))
    });
    if removed.is_none() {
        return Err(vm.dom_exception("NotFoundError", "No index has that name."));
    }
    schema_command(vm, handle.txn, Op::DeleteIndex { store, name });
    Ok(Val::undef())
}

fn index<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    handle: Handle,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let Some(&name) = args.first() else {
        return Err(vm.type_error("1 argument required, but only 0 present"));
    };
    let name = vm.string_units(name)?;
    source(vm, handle)?;
    let finished = vm
        .idb
        .transactions
        .get(&handle.txn)
        .is_none_or(Transaction::is_finished);
    if finished {
        return Err(vm.dom_exception("InvalidStateError", "The transaction has finished."));
    }
    let uid = existing(&vm.idb, handle)
        .and_then(|(store, _)| store.indexes.iter().find(|i| i.schema.name == name))
        .map(|index| index.uid);
    match uid {
        Some(uid) => index_handle(vm, this, handle, uid),
        None => Err(vm.dom_exception("NotFoundError", "No index has that name.")),
    }
}

/// Setting `name` on a store or an index.
fn rename<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    handle: Handle,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let value = args.first().copied().unwrap_or_else(Val::undef);
    let to = vm.string_units(value)?;
    require_upgrade(vm, this, handle)?;
    let current = source(vm, handle)?;
    let from = current
        .index
        .clone()
        .unwrap_or_else(|| current.store.clone());
    if from == to {
        return Ok(Val::undef());
    }
    let taken = match handle.index {
        Some(_) => existing(&vm.idb, handle)
            .is_some_and(|(store, _)| store.indexes.iter().any(|i| i.schema.name == to)),
        None => vm
            .idb
            .connections
            .get(&handle.connection)
            .is_some_and(|c| c.stores.iter().any(|s| s.schema.name == to)),
    };
    if taken {
        return Err(vm.dom_exception("ConstraintError", "That name is taken."));
    }
    if let Some(found) = store_of(&mut vm.idb, handle) {
        match handle.index {
            Some(uid) => {
                if let Some(index) = found.indexes.iter_mut().find(|i| i.uid == uid) {
                    index.schema.name.clone_from(&to);
                }
            }
            None => found.schema.name.clone_from(&to),
        }
    }
    let shown = vm.new_string_units(&to)?;
    vm.set_str(this, "\0idb.name", shown, true)?;
    let op = match handle.index {
        Some(_) => Op::RenameIndex {
            store: current.store,
            from,
            to,
        },
        None => Op::RenameStore { from, to },
    };
    schema_command(vm, handle.txn, op);
    Ok(Val::undef())
}

/// A getter of `IDBRecord`.
pub(super) fn record_getter<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let slot = match id {
        N_IDB_RECORD_KEY => "\0idb.recordKey",
        N_IDB_RECORD_PRIMARY_KEY => "\0idb.recordPrimaryKey",
        _ => "\0idb.recordValue",
    };
    let is_record = match this.cell {
        Some(cell) if vm.kind(cell)? == KIND_ORDINARY => vm
            .own_property(this, &crate::exec::PKey::Str(slot.into()))?
            .is_some(),
        _ => false,
    };
    if !is_record {
        return Err(vm.type_error("Illegal invocation"));
    }
    vm.get_str(this, slot)
}
