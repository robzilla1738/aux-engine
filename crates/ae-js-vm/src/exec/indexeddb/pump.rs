//! The page's event loop side: ending tasks, delivering what the server sends,
//! and aborting and committing transactions.
//!
//! Spec: W3C `IndexedDB` 3.0 §2.7.1 (transaction lifetime), §5.4 (commit),
//! §5.5 (abort), §5.9 (firing success and error events). Events are delivered
//! in slices so a large transaction never holds a frame.
//!
//! A slice pays for the collector work it causes. Every settled request is a
//! write into an old object, and delivery is native code, which passes no
//! safepoint by itself: left alone, a large transaction's worth of them would
//! be read by one later collection, a pause of tens of milliseconds. So a
//! task that delivered or placed many requests ends with a collection, while
//! there is little to read and copy. The task that placed them is the page's
//! own, which it lengthens; the later ones stay short.

use std::collections::BTreeSet;
use std::time::Instant;

use ae_storage::idb::{ErrorKind, Event, Output, Record, Schema};

use super::convert::{encoded_key_to_js, graph_to_js};
use super::database::{connection_object, new_connection, new_transaction, transaction_object};
use super::events::{
    self, BUBBLING, ERROR, PLAIN, cache_get, fire, fire_version_change, release, set_done,
};
use super::install::KEY_PUMP_FN;
use super::*;
use crate::exec::{CallMode, PKey};

/// How long one delivery task delivers before it yields to other tasks, which
/// leaves room in a 4 ms budget for the collection that follows.
const SLICE: Duration = Duration::from_millis(2);
/// And how many events at most, whatever the clock says.
const SLICE_EVENTS: usize = 1024;
/// A task ends with a collection once this many requests were placed or events
/// delivered since the last one.
const COLLECT_EVENTS: usize = 512;

impl IdbState {
    /// Sends `Commit` once a transaction is inactive with nothing left to
    /// answer.
    pub(super) fn maybe_commit(&mut self, txn: u64) {
        if self.cut {
            return;
        }
        let Some(found) = self.transactions.get_mut(&txn) else {
            return;
        };
        if found.active || found.aborted || found.commit_sent || !found.requests.is_empty() {
            return;
        }
        found.committing = true;
        found.commit_sent = true;
        self.command(Command::Commit { txn }, 0);
    }
}

impl<'gc> Interp<'gc> {
    /// Queues a delivery task unless one is waiting.
    fn idb_schedule(&mut self, delay_ms: i64) -> Result<(), Fail<'gc>> {
        if self.idb.pump_scheduled {
            return Ok(());
        }
        if self
            .eval_deadline
            .is_some_and(|deadline| std::time::Instant::now() >= deadline)
        {
            return Ok(());
        }
        let pump = cache_get(self, KEY_PUMP_FN)?;
        self.queue_event_loop_task_after(pump, delay_ms)?;
        self.idb.pump_scheduled = true;
        Ok(())
    }

    /// Arranges for queued commands to be sent and answered.
    pub(super) fn idb_wake(&mut self) -> Result<(), Fail<'gc>> {
        self.idb_schedule(0)
    }

    /// The end of a task and its microtasks: transactions it created become
    /// inactive, and what it queued is sent.
    pub(crate) fn idb_checkpoint(&mut self) -> Result<(), Fail<'gc>> {
        if self.idb.cut {
            self.idb_abort_cut()?;
        }
        if self.idb.fresh.is_empty() && self.idb.outbox.is_empty() {
            return Ok(());
        }
        for txn in std::mem::take(&mut self.idb.fresh) {
            if let Some(found) = self.idb.transactions.get_mut(&txn) {
                found.active = false;
            }
            self.idb.maybe_commit(txn);
        }
        if self.idb.outbox.is_empty() {
            return Ok(());
        }
        self.idb.flush();
        // A zero-delay task queued from inside delivery would run again at
        // once, and rendering would never get a turn.
        if self.idb.delivering {
            return Ok(());
        }
        self.idb_schedule(0)
    }

    /// Collects at the end of a task that placed or delivered many requests.
    /// The caller holds no value the collector cannot see.
    pub(crate) fn idb_collect_after_burst(&mut self) -> Result<(), Fail<'gc>> {
        if self.idb.uncollected >= COLLECT_EVENTS {
            self.idb.uncollected = 0;
            self.safepoint_collect()?;
        }
        Ok(())
    }

    /// Aborts the transactions a cut-short task wrote. The server hears
    /// before any page object is built, so a failure while reporting the
    /// abort cannot leave the writes behind.
    /// A host failure stopped a timer task before it could finish; a pump
    /// task that was not entered may have to be queued again later.
    pub(crate) const fn idb_release_pump(&mut self) {
        self.idb.pump_scheduled = false;
    }

    fn idb_abort_cut(&mut self) -> Result<(), Fail<'gc>> {
        if !self.idb.cut {
            return Ok(());
        }
        self.idb.cut = false;
        let fresh: BTreeSet<u64> = self.idb.fresh.drain(..).collect();
        let victims: Vec<u64> = self
            .idb
            .transactions
            .iter()
            .filter(|(id, found)| {
                (found.active || fresh.contains(id))
                    && !found.aborted
                    && !found.completed
                    && !found.commit_sent
            })
            .map(|(id, _)| *id)
            .collect();
        let victims_empty = victims.is_empty();
        for &txn in &victims {
            self.idb.outbox.push(Command::Abort { txn });
            self.idb.uncollected = self.idb.uncollected.saturating_add(1);
        }
        self.idb.flush();
        let mut error = None;
        for txn in victims {
            let outcome = roll_back(
                self,
                txn,
                Some(("AbortError", "The transaction was aborted.".to_owned())),
            );
            if let Err(fail) = outcome
                && error.is_none()
            {
                error = Some(fail);
            }
            self.idb.inbox.push_back(Incoming::Aborted(txn));
        }
        if !victims_empty
            && let Err(fail) = self.idb_schedule(0)
            && error.is_none()
        {
            error = Some(fail);
        }
        match error {
            Some(fail) => Err(fail),
            None => Ok(()),
        }
    }

    /// Picks up events another page's action produced for this one.
    pub(crate) fn idb_poll(&mut self) -> Result<(), Fail<'gc>> {
        if self
            .eval_deadline
            .is_some_and(|deadline| std::time::Instant::now() >= deadline)
        {
            return Ok(());
        }
        if !self.idb.inbox.is_empty() {
            return self.idb_schedule(0);
        }
        if self.idb.pump_scheduled || !self.idb.listening() {
            return Ok(());
        }
        self.idb.receive(Duration::ZERO);
        if self.idb.inbox.is_empty() {
            return Ok(());
        }
        self.idb_schedule(0)
    }
}

/// The delivery task.
pub(super) fn run<'gc>(vm: &mut Interp<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    vm.idb.pump_scheduled = false;
    vm.idb.delivering = true;
    let delivered = deliver_slice(vm);
    vm.idb.delivering = false;
    vm.idb.uncollected += delivered?;
    // Delivery passes no safepoint of its own; nothing of it is held here.
    vm.safepoint_poll()?;
    if !vm.idb.inbox.is_empty() || vm.idb.awaiting_reply() {
        vm.idb_schedule(1)?;
    }
    Ok(Val::undef())
}

/// Hands out events until the slice is used, waiting within it for replies
/// that are on their way. Returns how many it handed out.
fn deliver_slice<'gc>(vm: &mut Interp<'gc>) -> Result<usize, Fail<'gc>> {
    vm.idb_checkpoint()?;
    vm.idb.receive(Duration::ZERO);
    let started = Instant::now();
    let mut delivered = 0;
    while delivered < SLICE_EVENTS && started.elapsed() < SLICE {
        if vm.idb.inbox.is_empty() {
            if !vm.idb.awaiting_reply() {
                break;
            }
            vm.idb.receive(SLICE.saturating_sub(started.elapsed()));
        }
        let Some(next) = vm.idb.inbox.pop_front() else {
            break;
        };
        // Queued first, so that a task cut short cannot strand the rest.
        if !vm.idb.inbox.is_empty() {
            vm.idb_schedule(1)?;
        }
        let queued = vm.script_tasks;
        match next {
            Incoming::Server(event) => deliver(vm, event)?,
            Incoming::Aborted(txn) => {
                if let Err(fail) = finish_abort(vm, txn) {
                    vm.idb.inbox.push_front(Incoming::Aborted(txn));
                    return Err(fail);
                }
            }
        }
        delivered += 1;
        vm.idb.flush();
        // Each event is a task of its own: what its listeners queued runs
        // before the next one.
        if vm.script_tasks != queued {
            break;
        }
        vm.idb.receive(Duration::ZERO);
    }
    Ok(delivered)
}

fn exception<'gc>(vm: &mut Interp<'gc>, name: &str, message: &str) -> Result<Val<'gc>, Fail<'gc>> {
    vm.dom_exception_value(name, message)
}

fn failure<'gc>(vm: &mut Interp<'gc>, error: ErrorKind) -> Result<Val<'gc>, Fail<'gc>> {
    let message = match error {
        ErrorKind::Constraint => "A constraint of the object store or an index was not met.",
        ErrorKind::Version => "The requested version is lower than the existing version.",
        ErrorKind::Abort => "The transaction was aborted.",
        ErrorKind::QuotaExceeded => "The storage quota was exceeded.",
        ErrorKind::Unknown => "The storage backend failed.",
        ErrorKind::Data
        | ErrorKind::DataClone
        | ErrorKind::InvalidState
        | ErrorKind::NotFound
        | ErrorKind::ReadOnly => "The operation could not be performed.",
    };
    exception(vm, error.name(), message)
}

/// Rolls a transaction back on the page. Its events follow as a task.
pub(super) fn abort_transaction<'gc>(
    vm: &mut Interp<'gc>,
    txn: u64,
    error: Option<(&'static str, String)>,
) -> Result<(), Fail<'gc>> {
    if roll_back(vm, txn, error)? {
        vm.idb.command(Command::Abort { txn }, 0);
        vm.idb.inbox.push_back(Incoming::Aborted(txn));
    }
    Ok(())
}

/// The synchronous part of an abort: the transaction takes no more requests and
/// an upgrade's schema changes are undone. Returns whether it was live.
fn roll_back<'gc>(
    vm: &mut Interp<'gc>,
    txn: u64,
    error: Option<(&'static str, String)>,
) -> Result<bool, Fail<'gc>> {
    let Some(found) = vm.idb.transactions.get_mut(&txn) else {
        return Ok(false);
    };
    if found.aborted {
        return Ok(false);
    }
    found.aborted = true;
    found.active = false;
    found.error.clone_from(&error);
    if let Some(upgrade) = &found.upgrade
        && let Some(connection) = vm.idb.connections.get_mut(&found.connection)
    {
        connection.version = upgrade.old_version;
        connection.stores.clone_from(&upgrade.old_stores);
        connection.close_pending = true;
    }
    if let Some((name, message)) = error {
        let object = transaction_object(vm, txn)?;
        let value = exception(vm, name, &message)?;
        vm.set_str(object, "\0idb.error", value, true)?;
    }
    Ok(true)
}

/// The keys of a transaction's path: itself, then its connection.
fn transaction_path(vm: &Interp<'_>, txn: u64) -> Option<(String, String)> {
    let found = vm.idb.transactions.get(&txn)?;
    let connection = vm.idb.connections.get(&found.connection)?;
    Some((found.key.clone(), connection.key.clone()))
}

/// Fails every unsettled request, then fires `abort`.
fn finish_abort<'gc>(vm: &mut Interp<'gc>, txn: u64) -> Result<(), Fail<'gc>> {
    let Some((key, database)) = transaction_path(vm, txn) else {
        return Ok(());
    };
    while let Some(id) = vm
        .idb
        .transactions
        .get_mut(&txn)
        .and_then(|found| found.requests.pop_front())
    {
        let Some(request) = vm.idb.requests.remove(&id) else {
            continue;
        };
        let object = cache_get(vm, &request.key)?;
        let error = failure(vm, ErrorKind::Abort)?;
        set_done(vm, object, Val::undef(), error)?;
        let path = [request.key.clone(), key.clone(), database.clone()];
        fire(vm, "error", ERROR, &path)?;
        release(vm, &request.key)?;
    }
    // Listeners of `abort` see a database with no upgrade running.
    dissociate_upgrade(vm, txn);
    fire(vm, "abort", BUBBLING, &[key, database])?;
    retire(vm, txn)
}

/// The connection stops reporting `txn` as its upgrade transaction.
fn dissociate_upgrade(vm: &mut Interp<'_>, txn: u64) {
    if let Some(found) = vm.idb.transactions.get(&txn)
        && found.upgrade.is_some()
        && let Some(connection) = vm.idb.connections.get_mut(&found.connection)
    {
        connection.upgrade = None;
    }
}

/// Forgets a finished transaction.
fn retire<'gc>(vm: &mut Interp<'gc>, txn: u64) -> Result<(), Fail<'gc>> {
    let cursors: Vec<u64> = vm
        .idb
        .cursors
        .iter()
        .filter(|(_, cursor)| cursor.txn == txn)
        .map(|(id, _)| *id)
        .collect();
    for id in cursors {
        if let Some(cursor) = vm.idb.cursors.remove(&id) {
            release(vm, &cursor.request_key)?;
        }
    }
    let Some(found) = vm.idb.transactions.remove(&txn) else {
        return Ok(());
    };
    if let Some(upgrade) = found.upgrade {
        let names = vm
            .idb
            .connections
            .get(&found.connection)
            .map(|c| c.stores.iter().map(|s| s.schema.name.clone()).collect())
            .unwrap_or_default();
        let object = cache_get(vm, &found.key)?;
        let names = super::store::string_list(vm, names)?;
        vm.set_str(object, "\0idb.scope", names, true)?;
        if let Some(connection) = vm.idb.connections.get_mut(&found.connection) {
            connection.upgrade = None;
        }
        // The open request is no longer inside the upgrade.
        if let Some(request) = vm.idb.requests.get(&upgrade.request) {
            let object = cache_get(vm, &request.key.clone())?;
            vm.set_str(object, "\0idb.tx", Val::null(), true)?;
        }
    }
    release(vm, &found.key)
}

/// The server is gone with everything it held for this page: what was waiting
/// fails, and the connections close.
///
/// Spec: W3C `IndexedDB` 3.0 §5.2 (close a connection, forced).
fn lost<'gc>(vm: &mut Interp<'gc>) -> Result<(), Fail<'gc>> {
    // Taken before any listener runs: what a listener starts goes to the new
    // server and is not lost.
    let transactions: Vec<u64> = vm.idb.transactions.keys().copied().collect();
    let waiting: Vec<u64> = vm
        .idb
        .requests
        .iter()
        .filter(|(_, request)| {
            matches!(
                request.kind,
                RequestKind::Open { .. } | RequestKind::Delete | RequestKind::Databases
            )
        })
        .map(|(id, _)| *id)
        .collect();
    let open: Vec<String> = vm
        .idb
        .connections
        .values_mut()
        .filter(|connection| !connection.close_pending)
        .map(|connection| {
            connection.close_pending = true;
            connection.key.clone()
        })
        .collect();
    for txn in transactions {
        let error = Some(("UnknownError", "The storage process was lost.".to_owned()));
        if roll_back(vm, txn, error)? {
            finish_abort(vm, txn)?;
        }
    }
    for request in waiting {
        failed(vm, request, ErrorKind::Unknown)?;
    }
    for key in open {
        fire(vm, "close", PLAIN, &[key])?;
    }
    Ok(())
}

fn deliver<'gc>(vm: &mut Interp<'gc>, event: Event) -> Result<(), Fail<'gc>> {
    match event {
        Event::Lost => lost(vm),
        Event::Done {
            txn,
            request,
            result,
        } => settle(vm, txn, request, result),
        Event::Committed { txn } => complete(vm, txn),
        Event::Aborted { txn, error } => {
            // The server rolled it back; the page has not heard yet.
            let error = error.map(|kind| (kind.name(), "The transaction failed.".to_owned()));
            let _ = roll_back(vm, txn, error)?;
            if vm.idb.transactions.contains_key(&txn) {
                finish_abort(vm, txn)?;
            }
            Ok(())
        }
        Event::UpgradeNeeded {
            request,
            old_version,
            schema,
        } => upgrade_needed(vm, request, old_version, &schema),
        Event::Opened { request, schema } => opened(vm, request, &schema),
        Event::Deleted {
            request,
            old_version,
        } => deleted(vm, request, old_version),
        Event::Databases { request, databases } => listed(vm, request, &databases),
        Event::Failed { request, error } => failed(vm, request, error),
        Event::VersionChange {
            connection,
            old_version,
            new_version,
        } => version_change(vm, connection, old_version, new_version),
        Event::Blocked {
            request,
            old_version,
            new_version,
        } => {
            if let Some(key) = vm.idb.requests.get(&request).map(|r| r.key.clone()) {
                fire_version_change(vm, "blocked", &[key], old_version, new_version)?;
            }
            Ok(())
        }
    }
}

/// One `IDBRecord` of `getAllRecords`.
fn record_object<'gc>(vm: &mut Interp<'gc>, record: &Record) -> Result<Val<'gc>, Fail<'gc>> {
    let proto = events::cache_proto(vm, super::install::KEY_RECORD_PROTO)?;
    let object = vm.new_object()?;
    if let Some(cell) = object.cell {
        vm.scope
            .write_field(cell, |cell| cell.proto(), Some(proto))
            .map_err(crate::exec::exec_run::fail_gc)?;
    }
    let key = encoded_key_to_js(vm, &record.key)?;
    vm.set_str(object, "\0idb.recordKey", key, true)?;
    let primary = encoded_key_to_js(vm, &record.primary_key)?;
    vm.set_str(object, "\0idb.recordPrimaryKey", primary, true)?;
    let value = stored_value(vm, &record.value)?;
    vm.set_str(object, "\0idb.recordValue", value, true)?;
    Ok(object)
}

fn stored_value<'gc>(vm: &mut Interp<'gc>, bytes: &[u8]) -> Result<Val<'gc>, Fail<'gc>> {
    let (graph, root) = ae_storage::deserialize(bytes)
        .map_err(|_| vm.dom_exception("UnknownError", "corrupt stored value"))?;
    graph_to_js(vm, &graph, root)
}

fn array_of<'gc, T>(
    vm: &mut Interp<'gc>,
    items: &[T],
    mut convert: impl FnMut(&mut Interp<'gc>, &T) -> Result<Val<'gc>, Fail<'gc>>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let array = vm.new_array()?;
    for (index, item) in items.iter().enumerate() {
        let value = convert(vm, item)?;
        let key =
            u32::try_from(index).map_or_else(|_| PKey::Str(index.to_string().into()), PKey::Index);
        vm.create_data_property_or_throw(array, &key, value)?;
    }
    Ok(array)
}

/// Moves a cursor object to the record the server found, or past the end.
fn cursor_result<'gc>(
    vm: &mut Interp<'gc>,
    id: u64,
    request: Val<'gc>,
    record: Option<Record>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let object = vm.get_str(request, "\0idb.cursorObject")?;
    let Some(record) = record else {
        for slot in ["\0idb.key", "\0idb.primaryKey", "\0idb.value"] {
            vm.set_str(object, slot, Val::undef(), true)?;
        }
        return Ok(Val::null());
    };
    let key = encoded_key_to_js(vm, &record.key)?;
    vm.set_str(object, "\0idb.key", key, true)?;
    let primary = encoded_key_to_js(vm, &record.primary_key)?;
    vm.set_str(object, "\0idb.primaryKey", primary, true)?;
    let with_value = vm.idb.cursors.get(&id).is_some_and(|c| c.with_value);
    if with_value {
        let value = stored_value(vm, &record.value)?;
        vm.set_str(object, "\0idb.value", value, true)?;
    }
    if let Some(cursor) = vm.idb.cursors.get_mut(&id) {
        cursor.position = Some((record.key, record.primary_key));
        cursor.got_value = true;
    }
    Ok(object)
}

fn result_value<'gc>(
    vm: &mut Interp<'gc>,
    kind: &RequestKind,
    request: Val<'gc>,
    output: Output,
) -> Result<Val<'gc>, Fail<'gc>> {
    match output {
        Output::Nothing => Ok(Val::undef()),
        Output::Key(key) => encoded_key_to_js(vm, &key),
        Output::Value(bytes) => stored_value(vm, &bytes),
        Output::Values(values) => array_of(vm, &values, |vm, bytes| stored_value(vm, bytes)),
        Output::Keys(keys) => array_of(vm, &keys, |vm, key| encoded_key_to_js(vm, key)),
        Output::Records(records) => array_of(vm, &records, record_object),
        Output::Count(count) => Ok(events::number_value(count)),
        Output::Cursor(record) => match kind {
            RequestKind::Cursor { cursor } => cursor_result(vm, *cursor, request, record),
            _ => Err(host("cursor result for another kind of request")),
        },
    }
}

/// A request of a live transaction got its answer.
fn settle<'gc>(
    vm: &mut Interp<'gc>,
    txn: u64,
    id: u64,
    result: Result<Output, ErrorKind>,
) -> Result<(), Fail<'gc>> {
    let Some((key, database)) = transaction_path(vm, txn) else {
        return Ok(());
    };
    let Some(found) = vm.idb.transactions.get_mut(&txn) else {
        return Ok(());
    };
    if found.aborted {
        return Ok(());
    }
    // Results come back in the order the requests were placed.
    if found.requests.front() == Some(&id) {
        found.requests.pop_front();
    } else {
        found.requests.retain(|one| *one != id);
    }
    let Some(request) = vm.idb.requests.remove(&id) else {
        return Ok(());
    };
    let object = cache_get(vm, &request.key)?;
    let failed = result.as_ref().err().copied();
    match result {
        Ok(output) => {
            let value = result_value(vm, &request.kind, object, output)?;
            set_done(vm, object, value, Val::null())?;
        }
        Err(error) => {
            let error = failure(vm, error)?;
            set_done(vm, object, Val::undef(), error)?;
        }
    }
    set_active(vm, txn, true);
    let path = [request.key.clone(), key, database];
    let dispatched = match failed {
        None => fire(vm, "success", PLAIN, &path)?,
        Some(_) => fire(vm, "error", ERROR, &path)?,
    };
    set_active(vm, txn, false);
    let committing = vm
        .idb
        .transactions
        .get(&txn)
        .is_some_and(|found| found.committing);
    if dispatched.threw && !committing {
        let message = "A request listener threw an exception.".to_owned();
        abort_transaction(vm, txn, Some(("AbortError", message)))?;
    } else if let Some(error) = failed
        && dispatched.not_canceled
    {
        let message = "A request failed.".to_owned();
        abort_transaction(vm, txn, Some((error.name(), message)))?;
    } else {
        vm.idb.maybe_commit(txn);
    }
    // A cursor keeps its request until its transaction ends.
    if !matches!(request.kind, RequestKind::Cursor { .. }) {
        release(vm, &request.key)?;
    }
    Ok(())
}

fn set_active(vm: &mut Interp<'_>, txn: u64, active: bool) {
    if let Some(found) = vm.idb.transactions.get_mut(&txn)
        && !found.aborted
        && !found.committing
    {
        found.active = active;
    }
}

fn complete<'gc>(vm: &mut Interp<'gc>, txn: u64) -> Result<(), Fail<'gc>> {
    let Some((key, database)) = transaction_path(vm, txn) else {
        return Ok(());
    };
    if let Some(found) = vm.idb.transactions.get_mut(&txn) {
        found.completed = true;
    }
    dissociate_upgrade(vm, txn);
    fire(vm, "complete", PLAIN, &[key, database])?;
    retire(vm, txn)
}

fn upgrade_needed<'gc>(
    vm: &mut Interp<'gc>,
    id: u64,
    old_version: u64,
    schema: &Schema,
) -> Result<(), Fail<'gc>> {
    let Some(request) = vm.idb.requests.get(&id) else {
        return Ok(());
    };
    let key = request.key.clone();
    let RequestKind::Open {
        connection,
        upgrade,
        name,
    } = &request.kind
    else {
        return Ok(());
    };
    let (connection, txn, name) = (*connection, *upgrade, name.clone());
    let database = new_connection(vm, connection, name, schema)?;
    let scope = schema.stores.iter().map(|s| s.name.clone()).collect();
    let transaction = new_transaction(
        vm,
        txn,
        connection,
        Mode::VersionChange,
        Durability::Default,
        scope,
    )?;
    let old_stores = vm
        .idb
        .connections
        .get_mut(&connection)
        .map(|found| {
            found.upgrade = Some(txn);
            found.stores.clone()
        })
        .unwrap_or_default();
    if let Some(found) = vm.idb.transactions.get_mut(&txn) {
        found.upgrade = Some(Upgrade {
            old_version,
            old_stores,
            request: id,
        });
    }
    let object = cache_get(vm, &key)?;
    set_done(vm, object, database, Val::null())?;
    vm.set_str(object, "\0idb.tx", transaction, true)?;
    let dispatched = fire_version_change(
        vm,
        "upgradeneeded",
        &[key],
        old_version,
        Some(schema.version),
    )?;
    set_active(vm, txn, false);
    if dispatched.threw {
        let message = "The upgradeneeded listener threw an exception.".to_owned();
        abort_transaction(vm, txn, Some(("AbortError", message)))?;
    } else {
        vm.idb.maybe_commit(txn);
    }
    Ok(())
}

fn opened<'gc>(vm: &mut Interp<'gc>, id: u64, schema: &Schema) -> Result<(), Fail<'gc>> {
    let Some(request) = vm.idb.requests.remove(&id) else {
        return Ok(());
    };
    let RequestKind::Open {
        connection, name, ..
    } = request.kind
    else {
        return Ok(());
    };
    let database = if vm.idb.connections.contains_key(&connection) {
        connection_object(vm, connection)?
    } else {
        new_connection(vm, connection, name, schema)?
    };
    let object = cache_get(vm, &request.key)?;
    set_done(vm, object, database, Val::null())?;
    vm.set_str(object, "\0idb.tx", Val::null(), true)?;
    fire(vm, "success", PLAIN, std::slice::from_ref(&request.key))?;
    release(vm, &request.key)
}

fn deleted<'gc>(vm: &mut Interp<'gc>, id: u64, old_version: u64) -> Result<(), Fail<'gc>> {
    let Some(request) = vm.idb.requests.remove(&id) else {
        return Ok(());
    };
    let object = cache_get(vm, &request.key)?;
    set_done(vm, object, Val::undef(), Val::null())?;
    let path = std::slice::from_ref(&request.key);
    fire_version_change(vm, "success", path, old_version, None)?;
    release(vm, &request.key)
}

fn listed<'gc>(vm: &mut Interp<'gc>, id: u64, databases: &[(Name, u64)]) -> Result<(), Fail<'gc>> {
    let Some(request) = vm.idb.requests.remove(&id) else {
        return Ok(());
    };
    let list = array_of(vm, databases, |vm, (name, version)| {
        let entry = vm.new_object()?;
        let name = vm.new_string_units(name)?;
        vm.set_str(entry, "name", name, true)?;
        vm.set_str(entry, "version", events::number_value(*version), true)?;
        Ok(entry)
    })?;
    settle_promise(vm, &request.key, "resolve", list)
}

fn settle_promise<'gc>(
    vm: &mut Interp<'gc>,
    key: &str,
    function: &str,
    value: Val<'gc>,
) -> Result<(), Fail<'gc>> {
    let capability = cache_get(vm, key)?;
    let function = vm.get_str(capability, function)?;
    vm.call_value(function, Val::undef(), &[value], CallMode::Call)?;
    release(vm, key)?;
    vm.drain_microtasks()
}

fn failed<'gc>(vm: &mut Interp<'gc>, id: u64, error: ErrorKind) -> Result<(), Fail<'gc>> {
    let Some(request) = vm.idb.requests.remove(&id) else {
        return Ok(());
    };
    let value = failure(vm, error)?;
    if matches!(request.kind, RequestKind::Databases) {
        return settle_promise(vm, &request.key, "reject", value);
    }
    if let RequestKind::Open { connection, .. } = request.kind
        && let Some(found) = vm.idb.connections.get_mut(&connection)
    {
        found.close_pending = true;
    }
    let object = cache_get(vm, &request.key)?;
    set_done(vm, object, Val::undef(), value)?;
    vm.set_str(object, "\0idb.tx", Val::null(), true)?;
    fire(vm, "error", ERROR, std::slice::from_ref(&request.key))?;
    release(vm, &request.key)
}

fn version_change<'gc>(
    vm: &mut Interp<'gc>,
    connection: u64,
    old_version: u64,
    new_version: Option<u64>,
) -> Result<(), Fail<'gc>> {
    let open = vm
        .idb
        .connections
        .get(&connection)
        .filter(|found| !found.close_pending)
        .map(|found| found.key.clone());
    if let Some(key) = open {
        fire_version_change(vm, "versionchange", &[key], old_version, new_version)?;
    }
    vm.idb
        .command(Command::VersionChangeHandled { connection }, 0);
    Ok(())
}
