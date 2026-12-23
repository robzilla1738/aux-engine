//! `IDBCursor` and `IDBCursorWithValue`.
//!
//! Spec: W3C `IndexedDB` 3.0 §4.8 (`IDBCursor`). The page keeps the cursor's
//! position and sends it with every step.

use ae_storage::IdbKeyRange;
use ae_storage::idb::{Direction, Op, Seek};

use super::convert::js_to_encoded_key;
use super::events::{cache_get, cache_proto, id_slot, new_request, set_id_slot, set_pending};
use super::install::{KEY_CURSOR_PROTO, KEY_CURSOR_VALUE_PROTO};
use super::store::{
    clone_value, data_request, direction_name, place, require_active, require_writable, serialize,
    unsigned_long,
};
use super::*;
use crate::cell::KIND_ORDINARY;

pub(super) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let arg = |index: usize| args.get(index).copied().unwrap_or_else(Val::undef);
    let cursor = require_cursor(vm, this)?;
    match id {
        N_IDB_CURSOR_SOURCE => vm.get_str(this, "\0idb.source"),
        N_IDB_CURSOR_DIRECTION => vm.get_str(this, "\0idb.direction"),
        N_IDB_CURSOR_KEY => vm.get_str(this, "\0idb.key"),
        N_IDB_CURSOR_PRIMARY_KEY => vm.get_str(this, "\0idb.primaryKey"),
        N_IDB_CURSOR_REQUEST => vm.get_str(this, "\0idb.request"),
        N_IDB_CURSOR_VALUE => vm.get_str(this, "\0idb.value"),
        N_IDB_CURSOR_ADVANCE => advance(vm, cursor, arg(0)),
        N_IDB_CURSOR_CONTINUE => next(vm, cursor, arg(0)),
        N_IDB_CURSOR_CONTINUE_PK => continue_primary_key(vm, cursor, args),
        N_IDB_CURSOR_UPDATE => update(vm, this, cursor, args),
        N_IDB_CURSOR_DELETE => delete(vm, this, cursor),
        _ => Err(host("unknown IndexedDB cursor id")),
    }
}

/// A cursor object's identity.
#[derive(Debug, Clone, Copy)]
struct Id {
    cursor: u64,
    txn: u64,
}

fn require_cursor<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Id, Fail<'gc>> {
    let is_object = match this.cell {
        Some(cell) => vm.kind(cell)? == KIND_ORDINARY,
        None => false,
    };
    if !is_object {
        return Err(vm.type_error("Illegal invocation"));
    }
    Ok(Id {
        cursor: id_slot(vm, this, "\0idb.cursor")?,
        txn: id_slot(vm, this, "\0idb.txn")?,
    })
}

/// `openCursor` and `openKeyCursor`, after their checks.
pub(super) fn open<'gc>(
    vm: &mut Interp<'gc>,
    source_object: Val<'gc>,
    txn: u64,
    source: Source,
    range: IdbKeyRange,
    direction: Direction,
    with_value: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let proto = cache_proto(
        vm,
        if with_value {
            KEY_CURSOR_VALUE_PROTO
        } else {
            KEY_CURSOR_PROTO
        },
    )?;
    let object = vm.new_object()?;
    let cell = object.cell.ok_or_else(|| host("object without a cell"))?;
    vm.scope
        .write_field(cell, |cell| cell.proto(), Some(proto))
        .map_err(crate::exec::exec_run::fail_gc)?;
    let txn_object = super::database::transaction_object(vm, txn)?;
    let (key, request) = new_request(vm, false, source_object, txn_object)?;
    let (cursor, id) = (vm.idb.id(), vm.idb.id());
    set_id_slot(vm, object, "\0idb.cursor", cursor)?;
    set_id_slot(vm, object, "\0idb.txn", txn)?;
    vm.set_str(object, "\0idb.source", source_object, true)?;
    vm.set_str(object, "\0idb.request", request, true)?;
    let name = vm.new_string(direction_name(direction))?;
    vm.set_str(object, "\0idb.direction", name, true)?;
    for slot in ["\0idb.key", "\0idb.primaryKey", "\0idb.value"] {
        vm.set_str(object, slot, Val::undef(), true)?;
    }
    vm.set_str(request, "\0idb.cursorObject", object, true)?;
    vm.idb.cursors.insert(
        cursor,
        Cursor {
            txn,
            request: id,
            request_key: key.clone(),
            source: source.clone(),
            range: range.clone(),
            direction,
            with_value,
            position: None,
            got_value: false,
        },
    );
    vm.idb.requests.insert(
        id,
        Request {
            key,
            kind: RequestKind::Cursor { cursor },
        },
    );
    let op = Op::Iterate {
        source,
        range,
        direction,
        seek: Seek {
            count: 1,
            ..Seek::default()
        },
        values: with_value,
    };
    place(vm, txn, id, op, 0);
    Ok(request)
}

/// What the checks of a cursor method need to know.
struct Standing {
    direction: Direction,
    indexed: bool,
    key_only: bool,
    position: Option<(Vec<u8>, Vec<u8>)>,
    source: Source,
}

fn deleted<'gc>(vm: &mut Interp<'gc>) -> Fail<'gc> {
    vm.dom_exception(
        "InvalidStateError",
        "The cursor's source or store has been deleted.",
    )
}

fn without_value<'gc>(vm: &mut Interp<'gc>) -> Fail<'gc> {
    vm.dom_exception("InvalidStateError", "The cursor is not on a value.")
}

/// The cursor, provided its transaction is active, it may write if asked to,
/// and its source still exists. `got_value` is checked by the caller.
fn usable<'gc>(vm: &mut Interp<'gc>, id: Id, writes: bool) -> Result<Standing, Fail<'gc>> {
    require_active(vm, id.txn)?;
    if writes {
        require_writable(vm, id.txn)?;
    }
    let Some(cursor) = vm.idb.cursors.get(&id.cursor) else {
        return Err(without_value(vm));
    };
    let standing = Standing {
        direction: cursor.direction,
        indexed: cursor.source.index.is_some(),
        key_only: !cursor.with_value,
        position: cursor.position.clone().filter(|_| cursor.got_value),
        source: cursor.source.clone(),
    };
    let exists = vm
        .idb
        .transactions
        .get(&id.txn)
        .and_then(|txn| vm.idb.connections.get(&txn.connection))
        .and_then(|c| {
            c.stores
                .iter()
                .find(|s| s.schema.name == standing.source.store)
        })
        .is_some_and(|store| {
            standing
                .source
                .index
                .as_ref()
                .is_none_or(|name| store.indexes.iter().any(|i| &i.schema.name == name))
        });
    if !exists {
        return Err(deleted(vm));
    }
    Ok(standing)
}

/// Queues the cursor's request again for the next step.
fn step<'gc>(vm: &mut Interp<'gc>, id: Id, seek: Seek) -> Result<Val<'gc>, Fail<'gc>> {
    let Some(cursor) = vm.idb.cursors.get_mut(&id.cursor) else {
        return Err(without_value(vm));
    };
    cursor.got_value = false;
    let (request, key) = (cursor.request, cursor.request_key.clone());
    let op = Op::Iterate {
        source: cursor.source.clone(),
        range: cursor.range.clone(),
        direction: cursor.direction,
        seek,
        values: cursor.with_value,
    };
    let object = cache_get(vm, &key)?;
    set_pending(vm, object)?;
    vm.idb.requests.insert(
        request,
        Request {
            key,
            kind: RequestKind::Cursor { cursor: id.cursor },
        },
    );
    place(vm, id.txn, request, op, 0);
    Ok(Val::undef())
}

fn advance<'gc>(vm: &mut Interp<'gc>, id: Id, count: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let count = unsigned_long(vm, count)?;
    if count == 0 {
        return Err(vm.type_error("The count must not be zero."));
    }
    let standing = usable(vm, id, false)?;
    let Some(after) = standing.position else {
        return Err(without_value(vm));
    };
    step(
        vm,
        id,
        Seek {
            after: Some(after),
            count,
            ..Seek::default()
        },
    )
}

fn not_ahead<'gc>(vm: &mut Interp<'gc>) -> Fail<'gc> {
    vm.dom_exception(
        "DataError",
        "The key is not ahead of the cursor in its direction.",
    )
}

/// `continue`.
fn next<'gc>(vm: &mut Interp<'gc>, id: Id, key: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let standing = usable(vm, id, false)?;
    let Some(after) = standing.position else {
        return Err(without_value(vm));
    };
    let target = if vm.is_undefined(key) {
        None
    } else {
        let target = js_to_encoded_key(vm, key)?;
        let ahead = if standing.direction.is_reverse() {
            target < after.0
        } else {
            target > after.0
        };
        if !ahead {
            return Err(not_ahead(vm));
        }
        Some(target)
    };
    step(
        vm,
        id,
        Seek {
            after: Some(after),
            key: target,
            primary_key: None,
            count: 1,
        },
    )
}

fn continue_primary_key<'gc>(
    vm: &mut Interp<'gc>,
    id: Id,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let (Some(&key), Some(&primary)) = (args.first(), args.get(1)) else {
        return Err(vm.type_error("2 arguments required"));
    };
    let standing = usable(vm, id, false)?;
    if !standing.indexed || standing.direction.is_unique() {
        return Err(vm.dom_exception(
            "InvalidAccessError",
            "continuePrimaryKey needs an index cursor with direction next or prev.",
        ));
    }
    let Some(after) = standing.position else {
        return Err(without_value(vm));
    };
    let key = js_to_encoded_key(vm, key)?;
    let primary = js_to_encoded_key(vm, primary)?;
    let target = (&key, &primary);
    let at = (&after.0, &after.1);
    let ahead = if standing.direction.is_reverse() {
        target < at
    } else {
        target > at
    };
    if !ahead {
        return Err(not_ahead(vm));
    }
    step(
        vm,
        id,
        Seek {
            after: Some(after),
            key: Some(key),
            primary_key: Some(primary),
            count: 1,
        },
    )
}

/// The primary key `update` and `delete` act on.
fn current<'gc>(vm: &mut Interp<'gc>, standing: &Standing) -> Result<Vec<u8>, Fail<'gc>> {
    match &standing.position {
        Some((_, primary)) if !standing.key_only => Ok(primary.clone()),
        _ => Err(without_value(vm)),
    }
}

fn update<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    id: Id,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let Some(&value) = args.first() else {
        return Err(vm.type_error("1 argument required, but only 0 present"));
    };
    let standing = usable(vm, id, true)?;
    let primary = current(vm, &standing)?;
    let key_path = vm
        .idb
        .transactions
        .get(&id.txn)
        .and_then(|txn| vm.idb.connections.get(&txn.connection))
        .and_then(|c| {
            c.stores
                .iter()
                .find(|s| s.schema.name == standing.source.store)
        })
        .and_then(|store| store.schema.key_path.clone());
    let (graph, root) = clone_value(vm, id.txn, value)?;
    let key = if let Some(path) = key_path {
        let own = path
            .evaluate(&graph, root)
            .ok()
            .flatten()
            .and_then(|key| key.encode().ok());
        if own.as_ref() != Some(&primary) {
            return Err(vm.dom_exception(
                "DataError",
                "The value's key differs from the cursor's primary key.",
            ));
        }
        None
    } else {
        Some(primary)
    };
    let value = serialize(vm, &graph, root)?;
    let bytes = value.len();
    let op = Op::Put {
        store: standing.source.store,
        value,
        key,
        overwrite: true,
    };
    data_request(vm, this, id.txn, op, bytes)
}

fn delete<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>, id: Id) -> Result<Val<'gc>, Fail<'gc>> {
    let standing = usable(vm, id, true)?;
    let primary = current(vm, &standing)?;
    let op = Op::Delete {
        store: standing.source.store,
        range: IdbKeyRange::only(primary),
    };
    data_request(vm, this, id.txn, op, 0)
}
