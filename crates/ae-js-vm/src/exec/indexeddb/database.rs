//! `IDBDatabase` (a connection) and `IDBTransaction`.
//!
//! Spec: W3C `IndexedDB` 3.0 §4.4 (`IDBDatabase`) and §4.10
//! (`IDBTransaction`).

use std::collections::VecDeque;

use ae_storage::IdbKeyPath;
use ae_storage::idb::Op;

use super::convert::js_to_key_path;
use super::events::{
    BRAND_DB, BRAND_TX, handler_get, handler_set, id_slot, new_target_object, require_target,
    set_id_slot,
};
use super::install::{KEY_DB_PROTO, KEY_TX_PROTO};
use super::store::{store_handle, string_list};
use super::*;
use crate::cell::KIND_DOM_COLLECTION;

pub(super) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let arg = |index: usize| args.get(index).copied().unwrap_or_else(Val::undef);
    let db = &[BRAND_DB];
    let tx = &[BRAND_TX];
    match id {
        N_IDB_DB_NAME | N_IDB_DB_VERSION | N_IDB_DB_STORE_NAMES => database_attribute(vm, id, this),
        N_IDB_DB_CREATE_STORE => create_object_store(vm, this, args),
        N_IDB_DB_DELETE_STORE => delete_object_store(vm, this, args),
        N_IDB_DB_TRANSACTION => transaction(vm, this, args),
        N_IDB_DB_CLOSE => close(vm, this),
        N_IDB_DB_ONABORT_GET => handler_get(vm, this, db, "abort"),
        N_IDB_DB_ONABORT_SET => handler_set(vm, this, db, "abort", arg(0)),
        N_IDB_DB_ONCLOSE_GET => handler_get(vm, this, db, "close"),
        N_IDB_DB_ONCLOSE_SET => handler_set(vm, this, db, "close", arg(0)),
        N_IDB_DB_ONERROR_GET => handler_get(vm, this, db, "error"),
        N_IDB_DB_ONERROR_SET => handler_set(vm, this, db, "error", arg(0)),
        N_IDB_DB_ONVERSIONCHANGE_GET => handler_get(vm, this, db, "versionchange"),
        N_IDB_DB_ONVERSIONCHANGE_SET => handler_set(vm, this, db, "versionchange", arg(0)),
        N_IDB_TX_STORE_NAMES => transaction_store_names(vm, this),
        N_IDB_TX_MODE => transaction_slot(vm, this, "\0idb.mode"),
        N_IDB_TX_DURABILITY => transaction_slot(vm, this, "\0idb.durability"),
        N_IDB_TX_DB => transaction_slot(vm, this, "\0idb.dbObject"),
        N_IDB_TX_ERROR => transaction_slot(vm, this, "\0idb.error"),
        N_IDB_TX_OBJECT_STORE => object_store(vm, this, args),
        N_IDB_TX_COMMIT => commit(vm, this),
        N_IDB_TX_ABORT => abort(vm, this),
        N_IDB_TX_ONABORT_GET => handler_get(vm, this, tx, "abort"),
        N_IDB_TX_ONABORT_SET => handler_set(vm, this, tx, "abort", arg(0)),
        N_IDB_TX_ONCOMPLETE_GET => handler_get(vm, this, tx, "complete"),
        N_IDB_TX_ONCOMPLETE_SET => handler_set(vm, this, tx, "complete", arg(0)),
        N_IDB_TX_ONERROR_GET => handler_get(vm, this, tx, "error"),
        N_IDB_TX_ONERROR_SET => handler_set(vm, this, tx, "error", arg(0)),
        _ => Err(host("unknown IndexedDB database id")),
    }
}

fn require_connection<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
    require_target(vm, this, &[BRAND_DB])?;
    let id = id_slot(vm, this, "\0idb.db")?;
    if vm.idb.connections.contains_key(&id) {
        return Ok(id);
    }
    // The realm moved to another document; its connections went with it.
    Err(vm.dom_exception("InvalidStateError", "The connection is closed."))
}

/// A new `IDBDatabase` for a connection the server has admitted.
pub(super) fn new_connection<'gc>(
    vm: &mut Interp<'gc>,
    id: u64,
    name: Name,
    schema: &ae_storage::idb::Schema,
) -> Result<Val<'gc>, Fail<'gc>> {
    let (key, database) = new_target_object(vm, KEY_DB_PROTO, BRAND_DB)?;
    set_id_slot(vm, database, "\0idb.db", id)?;
    let stores = schema
        .stores
        .iter()
        .map(|store| known_store(&mut vm.idb, store))
        .collect();
    vm.idb.connections.insert(
        id,
        Connection {
            key,
            name,
            version: schema.version,
            stores,
            close_pending: false,
            upgrade: None,
        },
    );
    Ok(database)
}

fn known_store(state: &mut IdbState, schema: &StoreSchema) -> Store {
    Store {
        uid: state.id(),
        indexes: schema
            .indexes
            .iter()
            .map(|index| Index {
                uid: state.id(),
                schema: index.clone(),
            })
            .collect(),
        schema: StoreSchema {
            indexes: Vec::new(),
            ..schema.clone()
        },
    }
}

fn database_attribute<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let connection = require_connection(vm, this)?;
    let Some(found) = vm.idb.connections.get(&connection) else {
        return Err(host("IndexedDB connection vanished"));
    };
    match id {
        N_IDB_DB_NAME => {
            let name = found.name.clone();
            vm.new_string_units(&name)
        }
        N_IDB_DB_VERSION => Ok(events::number_value(found.version)),
        _ => {
            let names = found.stores.iter().map(|s| s.schema.name.clone()).collect();
            string_list(vm, names)
        }
    }
}

/// The connection's upgrade transaction, which schema changes need.
fn upgrade_of<'gc>(vm: &mut Interp<'gc>, connection: u64) -> Result<u64, Fail<'gc>> {
    let upgrade = vm
        .idb
        .connections
        .get(&connection)
        .and_then(|found| found.upgrade);
    let Some(txn) = upgrade else {
        return Err(vm.dom_exception(
            "InvalidStateError",
            "The database is not running an upgrade transaction.",
        ));
    };
    super::store::require_active(vm, txn)?;
    Ok(txn)
}

fn create_object_store<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let connection = require_connection(vm, this)?;
    let Some(&name) = args.first() else {
        return Err(vm.type_error("1 argument required, but only 0 present"));
    };
    let name = vm.string_units(name)?;
    let mut auto_increment = false;
    let mut key_path_value = Val::undef();
    if let Some(&options) = args.get(1)
        && !vm.is_nullish(options)
    {
        if !vm.is_object(options)? {
            return Err(vm.type_error("createObjectStore options must be an object"));
        }
        let value = vm.get_str(options, "autoIncrement")?;
        auto_increment = vm.to_boolean(value)?;
        key_path_value = vm.get_str(options, "keyPath")?;
    }
    let txn = upgrade_of(vm, connection)?;
    let key_path = js_to_key_path(vm, key_path_value)?;
    let exists = vm
        .idb
        .connections
        .get(&connection)
        .is_some_and(|found| found.stores.iter().any(|s| s.schema.name == name));
    if exists {
        return Err(vm.dom_exception("ConstraintError", "An object store of that name exists."));
    }
    let unusable = match &key_path {
        Some(IdbKeyPath::Single(segments)) => segments.is_empty(),
        Some(IdbKeyPath::Sequence(_)) => true,
        None => false,
    };
    if auto_increment && unusable {
        return Err(vm.dom_exception(
            "InvalidAccessError",
            "A key generator needs a single, non-empty key path.",
        ));
    }
    let schema = StoreSchema {
        name: name.clone(),
        key_path: key_path.clone(),
        auto_increment,
        indexes: Vec::new(),
    };
    let store = known_store(&mut vm.idb, &schema);
    let uid = store.uid;
    if let Some(found) = vm.idb.connections.get_mut(&connection) {
        found.stores.push(store);
    }
    vm.idb.command(
        Command::Request {
            txn,
            request: 0,
            op: Op::CreateStore {
                name,
                key_path,
                auto_increment,
            },
        },
        0,
    );
    let txn_object = transaction_object(vm, txn)?;
    store_handle(vm, txn, txn_object, uid)
}

fn delete_object_store<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let connection = require_connection(vm, this)?;
    let Some(&name) = args.first() else {
        return Err(vm.type_error("1 argument required, but only 0 present"));
    };
    let name = vm.string_units(name)?;
    let txn = upgrade_of(vm, connection)?;
    let removed = vm.idb.connections.get_mut(&connection).and_then(|found| {
        let at = found.stores.iter().position(|s| s.schema.name == name)?;
        Some(found.stores.remove(at))
    });
    if removed.is_none() {
        return Err(vm.dom_exception("NotFoundError", "No object store has that name."));
    }
    vm.idb.command(
        Command::Request {
            txn,
            request: 0,
            op: Op::DeleteStore { name },
        },
        0,
    );
    Ok(Val::undef())
}

/// `DOMString or sequence<DOMString>`.
fn store_names<'gc>(vm: &mut Interp<'gc>, value: Val<'gc>) -> Result<Vec<Name>, Fail<'gc>> {
    if !vm.is_object(value)? {
        return Ok(vec![vm.string_units(value)?]);
    }
    let method = vm.get(
        value,
        crate::exec::PKey::Sym(crate::native::SYM_ITERATOR),
        value,
    )?;
    if !vm.is_callable(method)? {
        return Ok(vec![vm.string_units(value)?]);
    }
    let iterator = vm.get_iterator(value)?;
    let next = vm.get_str(iterator, "next")?;
    let mut names = Vec::new();
    loop {
        let step = vm.call_value(next, iterator, &[], crate::exec::CallMode::Call)?;
        if !vm.is_object(step)? {
            return Err(vm.type_error("Iterator result is not an object"));
        }
        let done = vm.get_str(step, "done")?;
        if vm.to_boolean(done)? {
            return Ok(names);
        }
        let item = vm.get_str(step, "value")?;
        names.push(vm.string_units(item)?);
    }
}

fn parse_enum<'gc, T: Copy>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
    choices: &[(&str, T)],
    default: T,
) -> Result<T, Fail<'gc>> {
    if vm.is_undefined(value) {
        return Ok(default);
    }
    let text = vm.to_string(value)?;
    match choices.iter().find(|(name, _)| *name == text) {
        Some(&(_, choice)) => Ok(choice),
        None => Err(vm.type_error(&format!("'{text}' is not a valid value"))),
    }
}

const MODES: [(&str, Mode); 3] = [
    ("readonly", Mode::ReadOnly),
    ("readwrite", Mode::ReadWrite),
    ("versionchange", Mode::VersionChange),
];

const DURABILITIES: [(&str, Durability); 3] = [
    ("default", Durability::Default),
    ("strict", Durability::Strict),
    ("relaxed", Durability::Relaxed),
];

fn mode_name(mode: Mode) -> &'static str {
    MODES
        .iter()
        .find(|(_, m)| *m == mode)
        .map_or("", |(n, _)| n)
}

fn durability_name(durability: Durability) -> &'static str {
    DURABILITIES
        .iter()
        .find(|(_, d)| *d == durability)
        .map_or("", |(n, _)| n)
}

fn transaction<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let connection = require_connection(vm, this)?;
    let Some(&names) = args.first() else {
        return Err(vm.type_error("1 argument required, but only 0 present"));
    };
    let mut scope = store_names(vm, names)?;
    let mode = args.get(1).copied().unwrap_or_else(Val::undef);
    let mode = parse_enum(vm, mode, &MODES, Mode::ReadOnly)?;
    let mut durability = Durability::Default;
    if let Some(&options) = args.get(2)
        && !vm.is_nullish(options)
    {
        if !vm.is_object(options)? {
            return Err(vm.type_error("transaction options must be an object"));
        }
        let value = vm.get_str(options, "durability")?;
        durability = parse_enum(vm, value, &DURABILITIES, Durability::Default)?;
    }
    let Some(found) = vm.idb.connections.get(&connection) else {
        return Err(host("IndexedDB connection vanished"));
    };
    if found.upgrade.is_some() || found.close_pending {
        return Err(vm.dom_exception(
            "InvalidStateError",
            "A transaction cannot start on this connection now.",
        ));
    }
    scope.sort_unstable();
    scope.dedup();
    let known = scope
        .iter()
        .all(|name| found.stores.iter().any(|s| &s.schema.name == name));
    if !known {
        return Err(vm.dom_exception("NotFoundError", "No object store has that name."));
    }
    if scope.is_empty() {
        return Err(vm.dom_exception("InvalidAccessError", "The scope must not be empty."));
    }
    if mode == Mode::VersionChange {
        return Err(vm.type_error("'versionchange' cannot be requested"));
    }
    let id = vm.idb.id();
    let object = new_transaction(vm, id, connection, mode, durability, scope.clone())?;
    vm.idb.fresh.push(id);
    vm.idb.command(
        Command::Begin {
            txn: id,
            connection,
            scope,
            mode,
            durability,
        },
        0,
    );
    vm.idb_wake()?;
    Ok(object)
}

/// The script object and record of one transaction, active from the start.
pub(super) fn new_transaction<'gc>(
    vm: &mut Interp<'gc>,
    id: u64,
    connection: u64,
    mode: Mode,
    durability: Durability,
    scope: Vec<Name>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let database = connection_object(vm, connection)?;
    let (key, object) = new_target_object(vm, KEY_TX_PROTO, BRAND_TX)?;
    set_id_slot(vm, object, "\0idb.txn", id)?;
    set_id_slot(vm, object, "\0idb.conn", connection)?;
    vm.set_str(object, "\0idb.dbObject", database, true)?;
    let mode_value = vm.new_string(mode_name(mode))?;
    vm.set_str(object, "\0idb.mode", mode_value, true)?;
    let durability_value = vm.new_string(durability_name(durability))?;
    vm.set_str(object, "\0idb.durability", durability_value, true)?;
    vm.set_str(object, "\0idb.error", Val::null(), true)?;
    let names = string_list(vm, scope.clone())?;
    vm.set_str(object, "\0idb.scope", names, true)?;
    let handles = vm.new_object()?;
    vm.set_str(object, "\0idb.handles", handles, true)?;
    vm.idb.transactions.insert(
        id,
        Transaction {
            key,
            connection,
            mode,
            scope,
            active: true,
            aborted: false,
            committing: false,
            commit_sent: false,
            requests: VecDeque::new(),
            error: None,
            upgrade: None,
        },
    );
    Ok(object)
}

pub(super) fn connection_object<'gc>(
    vm: &mut Interp<'gc>,
    connection: u64,
) -> Result<Val<'gc>, Fail<'gc>> {
    let key = vm
        .idb
        .connections
        .get(&connection)
        .map(|found| found.key.clone())
        .ok_or_else(|| host("IndexedDB connection vanished"))?;
    events::cache_get(vm, &key)
}

pub(super) fn transaction_object<'gc>(
    vm: &mut Interp<'gc>,
    txn: u64,
) -> Result<Val<'gc>, Fail<'gc>> {
    let key = vm
        .idb
        .transactions
        .get(&txn)
        .map(|found| found.key.clone())
        .ok_or_else(|| host("IndexedDB transaction vanished"))?;
    events::cache_get(vm, &key)
}

fn close<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let connection = require_connection(vm, this)?;
    if let Some(found) = vm.idb.connections.get_mut(&connection)
        && !found.close_pending
    {
        found.close_pending = true;
        vm.idb.command(Command::Close { connection }, 0);
        vm.idb_wake()?;
    }
    Ok(Val::undef())
}

fn require_transaction<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
    require_target(vm, this, &[BRAND_TX])?;
    id_slot(vm, this, "\0idb.txn")
}

fn transaction_slot<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    slot: &str,
) -> Result<Val<'gc>, Fail<'gc>> {
    require_transaction(vm, this)?;
    vm.get_str(this, slot)
}

fn transaction_store_names<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let txn = require_transaction(vm, this)?;
    // An upgrade's scope is whatever stores the connection has at the moment.
    let upgrading = vm
        .idb
        .transactions
        .get(&txn)
        .filter(|found| found.mode == Mode::VersionChange)
        .and_then(|found| vm.idb.connections.get(&found.connection))
        .map(|found| found.stores.iter().map(|s| s.schema.name.clone()).collect());
    if let Some(names) = upgrading {
        return string_list(vm, names);
    }
    let list = vm.get_str(this, "\0idb.scope")?;
    debug_assert!(
        list.cell
            .is_some_and(|cell| vm.kind(cell).is_ok_and(|kind| kind == KIND_DOM_COLLECTION))
    );
    Ok(list)
}

fn object_store<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let txn = require_transaction(vm, this)?;
    let Some(&name) = args.first() else {
        return Err(vm.type_error("1 argument required, but only 0 present"));
    };
    let name = vm.string_units(name)?;
    let Some(found) = vm.idb.transactions.get(&txn) else {
        return Err(vm.dom_exception("InvalidStateError", "The transaction has finished."));
    };
    let upgrade = found.mode == Mode::VersionChange;
    let uid = vm
        .idb
        .connections
        .get(&found.connection)
        .filter(|_| upgrade || found.scope.contains(&name))
        .and_then(|connection| connection.stores.iter().find(|s| s.schema.name == name))
        .map(|store| store.uid);
    match uid {
        Some(uid) => store_handle(vm, txn, this, uid),
        None => Err(vm.dom_exception("NotFoundError", "No object store has that name.")),
    }
}

fn commit<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let txn = require_transaction(vm, this)?;
    match vm.idb.transactions.get_mut(&txn) {
        Some(found) if found.active && !found.aborted && !found.committing => {
            found.active = false;
            found.committing = true;
            vm.idb.maybe_commit(txn);
            vm.idb_wake()?;
            Ok(Val::undef())
        }
        _ => Err(vm.dom_exception("InvalidStateError", "The transaction cannot be committed.")),
    }
}

fn abort<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let txn = require_transaction(vm, this)?;
    let open = vm
        .idb
        .transactions
        .get(&txn)
        .is_some_and(|found| !found.aborted && !found.committing);
    if !open {
        return Err(vm.dom_exception("InvalidStateError", "The transaction has finished."));
    }
    super::pump::abort_transaction(vm, txn, None)?;
    vm.idb_wake()?;
    Ok(Val::undef())
}
