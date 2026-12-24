//! The database server of one storage service: connections, the queue of
//! opens and deletes per database, and transaction scheduling.
//!
//! Spec: W3C `IndexedDB` 3.0 §2.1.1 (connection queues), §2.7.2 (scheduling),
//! §5.1–§5.3 (opening, upgrading, deleting) and §5.2 (closing).

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use ae_storage_kv::Snapshot;

use crate::service::{StorageBucketKey, StorageService};

use super::catalog::{
    DATABASE_PREFIX, DatabaseMeta, NEXT_DATABASE_KEY, data_prefixes, database_key, database_name,
};
use super::limits::{
    Account, Accounts, IdbLimits, Usage, account_of, event_bytes, handle_of, op_bytes,
};
use super::proto::{Command, Durability, ErrorKind, Event, Mode, Name, Op};
use super::records::{OpResult, backend};
use super::transaction::Transaction;
use super::view::{Overlay, View, under};

/// A client's connection or transaction id.
type Handle = (u64, u64);
/// The database a handle belongs to.
type Place = (StorageBucketKey, Name);

#[derive(Debug, Default)]
struct Connection {
    close_pending: bool,
}

#[derive(Debug)]
enum OpenState {
    Queued,
    /// `versionchange` sent; waiting for the other connections.
    Waiting {
        old_version: u64,
        new_version: Option<u64>,
        unanswered: BTreeSet<Handle>,
        blocked: bool,
    },
    Upgrading,
}

/// A queued `open` or `deleteDatabase`.
#[derive(Debug)]
struct OpenJob {
    client: u64,
    request: u64,
    /// The new connection and upgrade transaction ids; `None` for a delete.
    open: Option<(u64, u64, Option<u64>)>,
    state: OpenState,
}

#[derive(Debug, Default)]
struct Database {
    connections: BTreeMap<Handle, Connection>,
    opens: VecDeque<OpenJob>,
    /// In creation order.
    transactions: Vec<Transaction>,
}

impl Database {
    fn is_idle(&self) -> bool {
        self.connections.is_empty() && self.opens.is_empty() && self.transactions.is_empty()
    }
}

/// Everything the server knows that is not on disk.
#[derive(Debug, Default)]
pub struct IdbServer {
    databases: BTreeMap<Place, Database>,
    connections: BTreeMap<Handle, Place>,
    transactions: BTreeMap<Handle, Place>,
    outboxes: BTreeMap<u64, Vec<Event>>,
    /// Bytes waiting in each outbox.
    outbox_bytes: BTreeMap<u64, usize>,
    /// Pages whose requests wait for their results to be taken.
    stalled: BTreeSet<u64>,
    accounts: Accounts,
}

/// The committed data of a storage key, empty if it has never been written.
fn committed(service: &mut StorageService, key: &StorageBucketKey) -> OpResult<Snapshot> {
    backend(service.idb_snapshot(key))
}

fn load_meta(snapshot: &Snapshot, name: &[u16]) -> OpResult<Option<DatabaseMeta>> {
    let stored = snapshot
        .try_get(&database_key(name))
        .map_err(|_| ErrorKind::Unknown)?;
    stored
        .map(|bytes| backend(super::wire::decode_meta(&bytes)))
        .transpose()
}

impl IdbServer {
    /// Applies `commands` from `client`, which may reach the data of `key` and
    /// nothing else. What they cause is queued for the clients it concerns.
    pub(crate) fn submit(
        &mut self,
        service: &mut StorageService,
        key: &StorageBucketKey,
        client: u64,
        commands: Vec<Command>,
    ) {
        self.accounts.new_batch();
        for command in commands {
            let places = match self.refuse(key, client, &command) {
                Some(unblocked) => unblocked,
                None => self.apply(service, key, client, command),
            };
            for place in places {
                self.drive(service, &place);
            }
        }
    }

    /// The events waiting for `client`.
    pub(crate) fn take(&mut self, client: u64) -> Vec<Event> {
        self.outbox_bytes.remove(&client);
        self.outboxes.remove(&client).unwrap_or_default()
    }

    /// Whether events wait for `client`.
    pub(crate) fn has_events(&self, client: u64) -> bool {
        self.outboxes.contains_key(&client)
    }

    /// Runs the requests of `client` that waited for its results to be taken.
    pub(crate) fn resume(&mut self, service: &mut StorageService, client: u64) {
        if !self.stalled.remove(&client) {
            return;
        }
        let waiting: Vec<Place> = self
            .databases
            .iter()
            .filter(|(_, database)| {
                database
                    .transactions
                    .iter()
                    .any(|one| one.client == client && !one.queue.is_empty())
            })
            .map(|(place, _)| place.clone())
            .collect();
        for place in waiting {
            self.drive(service, &place);
        }
    }

    pub(crate) const fn set_limits(&mut self, limits: IdbLimits) {
        self.accounts.limits = limits;
    }

    /// Whether `key` has a live connection, queued open or unfinished
    /// transaction. Such a bucket must not be evicted under another bucket's
    /// commit; the page still holds it.
    pub(crate) fn in_use(&self, key: &StorageBucketKey) -> bool {
        self.databases.iter().any(|(place, database)| {
            &place.0 == key
                && (!database.connections.is_empty()
                    || !database.opens.is_empty()
                    || !database.transactions.is_empty())
        })
    }

    /// Every storage key with a live connection, queued open or unfinished
    /// transaction.
    pub(crate) fn in_use_keys(&self) -> BTreeSet<StorageBucketKey> {
        self.databases
            .iter()
            .filter(|(_, database)| {
                !database.connections.is_empty()
                    || !database.opens.is_empty()
                    || !database.transactions.is_empty()
            })
            .map(|(place, _)| place.0.clone())
            .collect()
    }

    fn emit(&mut self, client: u64, event: Event) {
        *self.outbox_bytes.entry(client).or_default() += event_bytes(&event);
        self.outboxes.entry(client).or_default().push(event);
    }

    /// What the pages of one account make the server hold.
    fn held_by(&self, account: Account) -> Usage {
        let theirs = |client: u64| account_of(client) == account;
        let mut held = Usage::default();
        for database in self.databases.values() {
            for _ in database
                .connections
                .keys()
                .filter(|handle| theirs(handle.0))
            {
                held.add(Usage::handle(0));
            }
            for _ in database.opens.iter().filter(|job| theirs(job.client)) {
                held.add(Usage::handle(0));
            }
            for one in database
                .transactions
                .iter()
                .filter(|one| theirs(one.client))
            {
                held.add(Usage::handle(one.queued.saturating_add(one.written)));
            }
        }
        for (_, bytes) in self
            .outbox_bytes
            .iter()
            .filter(|(client, _)| theirs(**client))
        {
            held.bytes = held.bytes.saturating_add(*bytes as u64);
        }
        held
    }

    fn within_share(&mut self, account: Account, more: Usage) -> bool {
        let mut accounts = std::mem::take(&mut self.accounts);
        let admitted = accounts.admit(account, more, || self.held_by(account));
        self.accounts = accounts;
        admitted
    }

    /// Refuses a command that does not fit the share of its page's account,
    /// with `QuotaExceededError`: the open request fails, or the transaction
    /// aborts and so releases what it held. Returns the databases that may move
    /// now, or `None` for a command to carry out.
    fn refuse(
        &mut self,
        key: &StorageBucketKey,
        client: u64,
        command: &Command,
    ) -> Option<Vec<Place>> {
        let account = account_of(client);
        let error = ErrorKind::QuotaExceeded;
        if let Command::Request { txn, op, .. } = command {
            // A request for a transaction that is gone holds nothing.
            let place = Self::place(&self.transactions, (client, *txn), key)?;
            if self.within_share(account, Usage::request(op)) {
                return None;
            }
            self.abort(&place, (client, *txn), Some(error));
            return Some(vec![place]);
        }
        if self.within_share(account, handle_of(command)?) {
            return None;
        }
        match command {
            Command::Open { request, .. }
            | Command::DeleteDatabase { request, .. }
            | Command::ListDatabases { request } => self.emit(
                client,
                Event::Failed {
                    request: *request,
                    error,
                },
            ),
            Command::Begin { txn, .. } => self.emit_aborted((client, *txn), Some(error)),
            _ => {}
        }
        Some(Vec::new())
    }

    /// The database of a handle, provided it belongs to `key`.
    fn place(
        map: &BTreeMap<Handle, Place>,
        handle: Handle,
        key: &StorageBucketKey,
    ) -> Option<Place> {
        map.get(&handle).filter(|place| &place.0 == key).cloned()
    }

    /// Records one command and returns the databases it may have unblocked.
    fn apply(
        &mut self,
        service: &mut StorageService,
        key: &StorageBucketKey,
        client: u64,
        command: Command,
    ) -> Vec<Place> {
        match command {
            Command::Open {
                request,
                connection,
                upgrade,
                name,
                version,
            } => vec![self.queue_open(
                (key.clone(), name),
                client,
                request,
                Some((connection, upgrade, version)),
            )],
            Command::DeleteDatabase { request, name } => {
                vec![self.queue_open((key.clone(), name), client, request, None)]
            }
            Command::ListDatabases { request } => {
                self.list_databases(service, key, client, request);
                Vec::new()
            }
            Command::VersionChangeHandled { connection } => {
                self.answered(key, (client, connection))
            }
            Command::Close { connection } => self.close(key, (client, connection)),
            Command::Begin {
                txn,
                connection,
                scope,
                mode,
                durability,
            } => {
                let mut transaction = Transaction::new(client, txn, connection, mode);
                transaction.scope = scope;
                transaction.durability = durability;
                self.begin(key, transaction)
            }
            Command::Request { txn, request, op } => {
                self.with_transaction(key, (client, txn), |transaction| {
                    transaction.queued = transaction.queued.saturating_add(op_bytes(&op));
                    transaction.queue.push_back((request, op));
                })
            }
            Command::Commit { txn } => self.with_transaction(key, (client, txn), |transaction| {
                transaction.commit_requested = true;
            }),
            Command::Abort { txn } => self.abort_requested(key, (client, txn)),
            Command::Disconnect => self.disconnect(client),
        }
    }

    fn queue_open(
        &mut self,
        place: Place,
        client: u64,
        request: u64,
        open: Option<(u64, u64, Option<u64>)>,
    ) -> Place {
        let database = self.databases.entry(place.clone()).or_default();
        database.opens.push_back(OpenJob {
            client,
            request,
            open,
            state: OpenState::Queued,
        });
        place
    }

    fn list_databases(
        &mut self,
        service: &mut StorageService,
        key: &StorageBucketKey,
        client: u64,
        request: u64,
    ) {
        let listed = committed(service, key).and_then(|snapshot| {
            let mut databases = Vec::new();
            for (slot, bytes) in snapshot.scan(&under(&DATABASE_PREFIX)) {
                let name = database_name(&slot).ok_or(ErrorKind::Unknown)?;
                let meta = backend(super::wire::decode_meta(&bytes))?;
                databases.push((name, meta.version));
            }
            Ok(databases)
        });
        let event = match listed {
            Ok(databases) => Event::Databases { request, databases },
            Err(error) => Event::Failed { request, error },
        };
        self.emit(client, event);
    }

    fn answered(&mut self, key: &StorageBucketKey, connection: Handle) -> Vec<Place> {
        let Some(place) = Self::place(&self.connections, connection, key) else {
            return Vec::new();
        };
        if let Some(job) = self
            .databases
            .get_mut(&place)
            .and_then(|database| database.opens.front_mut())
            && let OpenState::Waiting { unanswered, .. } = &mut job.state
        {
            unanswered.remove(&connection);
        }
        vec![place]
    }

    fn close(&mut self, key: &StorageBucketKey, connection: Handle) -> Vec<Place> {
        let Some(place) = Self::place(&self.connections, connection, key) else {
            return Vec::new();
        };
        if let Some(found) = self
            .databases
            .get_mut(&place)
            .and_then(|database| database.connections.get_mut(&connection))
        {
            found.close_pending = true;
        }
        vec![place]
    }

    fn begin(&mut self, key: &StorageBucketKey, transaction: Transaction) -> Vec<Place> {
        let handle = (transaction.client, transaction.id);
        let connection = (transaction.client, transaction.connection);
        let place = Self::place(&self.connections, connection, key);
        let database = place
            .as_ref()
            .and_then(|place| self.databases.get_mut(place));
        match (place.clone(), database) {
            (Some(place), Some(database))
                if transaction.mode != Mode::VersionChange
                    && !self.transactions.contains_key(&handle) =>
            {
                database.transactions.push(transaction);
                self.transactions.insert(handle, place.clone());
                vec![place]
            }
            _ => {
                self.emit_aborted(handle, Some(ErrorKind::Unknown));
                Vec::new()
            }
        }
    }

    fn emit_aborted(&mut self, (client, txn): Handle, error: Option<ErrorKind>) {
        self.emit(client, Event::Aborted { txn, error });
    }

    /// Applies `change` to a live transaction. A transaction the server no
    /// longer has was rolled back, which the client must hear.
    fn with_transaction(
        &mut self,
        key: &StorageBucketKey,
        handle: Handle,
        change: impl FnOnce(&mut Transaction),
    ) -> Vec<Place> {
        let place = Self::place(&self.transactions, handle, key);
        let found = place.as_ref().and_then(|place| {
            self.databases
                .get_mut(place)?
                .transactions
                .iter_mut()
                .find(|transaction| (transaction.client, transaction.id) == handle)
        });
        if let Some(transaction) = found {
            change(transaction);
            return place.into_iter().collect();
        }
        self.emit_aborted(handle, Some(ErrorKind::Unknown));
        Vec::new()
    }

    fn abort_requested(&mut self, key: &StorageBucketKey, handle: Handle) -> Vec<Place> {
        let Some(place) = Self::place(&self.transactions, handle, key) else {
            return Vec::new();
        };
        self.abort(&place, handle, None);
        vec![place]
    }

    /// Takes a transaction out of its database.
    fn remove_transaction(&mut self, place: &Place, handle: Handle) -> Option<Transaction> {
        self.transactions.remove(&handle);
        let transactions = &mut self.databases.get_mut(place)?.transactions;
        let at = transactions
            .iter()
            .position(|transaction| (transaction.client, transaction.id) == handle)?;
        Some(transactions.remove(at))
    }

    /// Rolls a transaction back and tells its client.
    fn abort(&mut self, place: &Place, handle: Handle, error: Option<ErrorKind>) {
        let Some(transaction) = self.remove_transaction(place, handle) else {
            return;
        };
        self.emit_aborted(handle, error);
        if transaction.mode == Mode::VersionChange {
            self.finish_upgrade(place, None);
        }
    }

    /// Settles the open request whose upgrade transaction ended.
    fn finish_upgrade(&mut self, place: &Place, committed: Option<&DatabaseMeta>) {
        let Some(database) = self.databases.get_mut(place) else {
            return;
        };
        let Some(job) = database.opens.pop_front() else {
            return;
        };
        let Some((connection, ..)) = job.open else {
            return;
        };
        let handle = (job.client, connection);
        let closed = database
            .connections
            .get(&handle)
            .is_none_or(|found| found.close_pending);
        let event = match committed {
            Some(meta) if !closed => Event::Opened {
                request: job.request,
                schema: meta.schema(),
            },
            _ => {
                database.connections.remove(&handle);
                self.connections.remove(&handle);
                Event::Failed {
                    request: job.request,
                    error: ErrorKind::Abort,
                }
            }
        };
        self.emit(job.client, event);
    }

    fn disconnect(&mut self, client: u64) -> Vec<Place> {
        let mut touched = BTreeSet::new();
        for (place, database) in &mut self.databases {
            let before = (
                database.connections.len(),
                database.opens.len(),
                database.transactions.len(),
            );
            let upgrading = database
                .opens
                .front()
                .is_some_and(|job| job.client == client);
            database.connections.retain(|handle, _| handle.0 != client);
            database.opens.retain(|job| job.client != client);
            database.transactions.retain(|one| one.client != client);
            let after = (
                database.connections.len(),
                database.opens.len(),
                database.transactions.len(),
            );
            if before != after || upgrading {
                touched.insert(place.clone());
            }
        }
        self.connections.retain(|handle, _| handle.0 != client);
        self.transactions.retain(|handle, _| handle.0 != client);
        self.outboxes.remove(&client);
        self.outbox_bytes.remove(&client);
        self.stalled.remove(&client);
        touched.into_iter().collect()
    }

    /// Moves one database forward until nothing more can happen.
    fn drive(&mut self, service: &mut StorageService, place: &Place) {
        loop {
            self.drop_closed(place);
            if !self.drive_open(service, place) && !self.drive_transactions(service, place) {
                break;
            }
        }
        if self.databases.get(place).is_some_and(Database::is_idle) {
            self.databases.remove(place);
        }
    }

    /// Forgets connections whose `close()` has nothing left to wait for.
    fn drop_closed(&mut self, place: &Place) {
        let Some(database) = self.databases.get_mut(place) else {
            return;
        };
        let transactions = &database.transactions;
        let upgrading = database
            .opens
            .front()
            .filter(|job| matches!(job.state, OpenState::Upgrading))
            .and_then(|job| Some((job.client, job.open?.0)));
        let gone: Vec<Handle> = database
            .connections
            .iter()
            .filter(|(handle, connection)| {
                connection.close_pending
                    && upgrading != Some(**handle)
                    && !transactions
                        .iter()
                        .any(|one| (one.client, one.connection) == **handle)
            })
            .map(|(handle, _)| *handle)
            .collect();
        for handle in gone {
            database.connections.remove(&handle);
            self.connections.remove(&handle);
        }
    }

    /// Advances the open or delete at the head of the queue. Returns whether
    /// anything changed.
    fn drive_open(&mut self, service: &mut StorageService, place: &Place) -> bool {
        let Some(job) = self
            .databases
            .get(place)
            .and_then(|database| database.opens.front())
        else {
            return false;
        };
        let (client, request) = (job.client, job.request);
        let outcome = match &job.state {
            OpenState::Queued => self.start_open(service, place),
            OpenState::Waiting { .. } => self.continue_open(service, place),
            OpenState::Upgrading => return false,
        };
        match outcome {
            Ok(changed) => changed,
            Err(error) => {
                if let Some(database) = self.databases.get_mut(place) {
                    database.opens.pop_front();
                }
                self.emit(client, Event::Failed { request, error });
                true
            }
        }
    }

    fn finish_job(&mut self, place: &Place, event: Event) {
        if let Some(job) = self
            .databases
            .get_mut(place)
            .and_then(|database| database.opens.pop_front())
        {
            self.emit(job.client, event);
        }
    }

    /// Decides what the head request needs: nothing, or every other
    /// connection out of the way.
    fn start_open(&mut self, service: &mut StorageService, place: &Place) -> OpResult<bool> {
        let snapshot = committed(service, &place.0)?;
        let meta = load_meta(&snapshot, &place.1)?;
        let Some(job) = self
            .databases
            .get(place)
            .and_then(|database| database.opens.front())
        else {
            return Ok(false);
        };
        let request = job.request;
        let current = meta.as_ref().map_or(0, |meta| meta.version);
        let new_version = match job.open {
            None if meta.is_none() => {
                self.finish_job(
                    place,
                    Event::Deleted {
                        request,
                        old_version: 0,
                    },
                );
                return Ok(true);
            }
            None => None,
            Some((connection, _, version)) => {
                let wanted = version.unwrap_or_else(|| current.max(1));
                if wanted < current {
                    return Err(ErrorKind::Version);
                }
                if let Some(meta) = meta.as_ref().filter(|_| wanted == current) {
                    let handle = (job.client, connection);
                    self.connect(place, handle);
                    self.finish_job(
                        place,
                        Event::Opened {
                            request,
                            schema: meta.schema(),
                        },
                    );
                    return Ok(true);
                }
                Some(wanted)
            }
        };
        self.send_version_change(place, current, new_version);
        Ok(true)
    }

    fn connect(&mut self, place: &Place, handle: Handle) {
        if let Some(database) = self.databases.get_mut(place) {
            database.connections.insert(handle, Connection::default());
            self.connections.insert(handle, place.clone());
        }
    }

    fn send_version_change(&mut self, place: &Place, old_version: u64, new_version: Option<u64>) {
        let Some(database) = self.databases.get_mut(place) else {
            return;
        };
        let open: BTreeSet<Handle> = database
            .connections
            .iter()
            .filter(|(_, connection)| !connection.close_pending)
            .map(|(handle, _)| *handle)
            .collect();
        if let Some(job) = database.opens.front_mut() {
            job.state = OpenState::Waiting {
                old_version,
                new_version,
                unanswered: open.clone(),
                blocked: false,
            };
        }
        for (client, connection) in open {
            self.emit(
                client,
                Event::VersionChange {
                    connection,
                    old_version,
                    new_version,
                },
            );
        }
    }

    /// Reports `blocked` once every connection has answered, and upgrades or
    /// deletes once none is left.
    fn continue_open(&mut self, service: &mut StorageService, place: &Place) -> OpResult<bool> {
        let Some(database) = self.databases.get_mut(place) else {
            return Ok(false);
        };
        let connections = &database.connections;
        let Some(job) = database.opens.front_mut() else {
            return Ok(false);
        };
        let (client, request) = (job.client, job.request);
        let OpenState::Waiting {
            old_version,
            new_version,
            unanswered,
            blocked,
        } = &mut job.state
        else {
            return Ok(false);
        };
        unanswered.retain(|handle| connections.contains_key(handle));
        if !unanswered.is_empty() {
            return Ok(false);
        }
        let (old_version, new_version) = (*old_version, *new_version);
        if !connections.is_empty() {
            if *blocked || connections.values().all(|one| one.close_pending) {
                return Ok(false);
            }
            *blocked = true;
            self.emit(
                client,
                Event::Blocked {
                    request,
                    old_version,
                    new_version,
                },
            );
            return Ok(true);
        }
        if let Some(version) = new_version {
            self.upgrade(service, place, version)?;
        } else {
            delete(service, place)?;
            self.finish_job(
                place,
                Event::Deleted {
                    request,
                    old_version,
                },
            );
        }
        Ok(true)
    }

    fn upgrade(
        &mut self,
        service: &mut StorageService,
        place: &Place,
        version: u64,
    ) -> OpResult<()> {
        let snapshot = committed(service, &place.0)?;
        let Some(job) = self
            .databases
            .get(place)
            .and_then(|database| database.opens.front())
        else {
            return Ok(());
        };
        let (client, request) = (job.client, job.request);
        let Some((connection, id, _)) = job.open else {
            return Ok(());
        };
        if self.transactions.contains_key(&(client, id)) {
            return Err(ErrorKind::Unknown);
        }
        let mut transaction = Transaction::new(client, id, connection, Mode::VersionChange);
        let existing = load_meta(&snapshot, &place.1)?;
        let is_new = existing.is_none();
        let mut meta = existing.unwrap_or_default();
        let old_version = meta.version;
        meta.version = version;
        if is_new {
            meta.id = allocate_database(service, &place.0)?;
        }
        let mut view = View {
            committed: &snapshot,
            overlay: &mut transaction.overlay,
        };
        view.put(database_key(&place.1), super::wire::encode_meta(&meta));
        let schema = meta.schema();
        transaction.meta = Some(meta);
        self.connect(place, (client, connection));
        self.transactions.insert((client, id), place.clone());
        if let Some(database) = self.databases.get_mut(place) {
            if let Some(job) = database.opens.front_mut() {
                job.state = OpenState::Upgrading;
            }
            database.transactions.push(transaction);
        }
        self.emit(
            client,
            Event::UpgradeNeeded {
                request,
                old_version,
                schema,
            },
        );
        Ok(())
    }

    /// Runs the queued operations of every transaction allowed to run, and
    /// commits one that is finished. Returns whether one finished.
    fn drive_transactions(&mut self, service: &mut StorageService, place: &Place) -> bool {
        let Some(database) = self.databases.get(place) else {
            return false;
        };
        // Transactions are in creation order. Keep the scopes of earlier
        // unfinished transactions in sets so readiness is one pass over them,
        // not a scan of every pair.
        let mut all_scopes: BTreeSet<&[u16]> = BTreeSet::new();
        let mut writer_scopes: BTreeSet<&[u16]> = BTreeSet::new();
        let mut earlier_any = false;
        let mut earlier_version = false;
        let mut ready = Vec::new();
        for one in &database.transactions {
            let ready_now = if one.mode == Mode::VersionChange {
                !earlier_any
            } else if earlier_version {
                false
            } else if one.mode == Mode::ReadOnly {
                !one.scope
                    .iter()
                    .any(|name| writer_scopes.contains(name.as_slice()))
            } else {
                !one.scope
                    .iter()
                    .any(|name| all_scopes.contains(name.as_slice()))
            };
            if ready_now {
                ready.push((one.client, one.id));
            }
            earlier_any = true;
            if one.mode == Mode::VersionChange {
                earlier_version = true;
            }
            for name in &one.scope {
                all_scopes.insert(name.as_slice());
                if one.mode != Mode::ReadOnly {
                    writer_scopes.insert(name.as_slice());
                }
            }
        }
        let mut ended = false;
        for handle in ready {
            let present = self.databases.get(place).is_some_and(|database| {
                database
                    .transactions
                    .iter()
                    .any(|one| (one.client, one.id) == handle)
            });
            if present && self.drive_one(service, place, handle) {
                ended = true;
            }
        }
        ended
    }

    /// Returns whether the transaction ended.
    fn drive_one(&mut self, service: &mut StorageService, place: &Place, handle: Handle) -> bool {
        match self.run_queue(service, place, handle) {
            Ok(false) => false,
            Ok(true) => {
                self.commit(service, place, handle);
                true
            }
            Err(error) => {
                self.abort(place, handle, Some(error));
                true
            }
        }
    }

    /// Runs what is queued. Returns whether the transaction is ready to commit,
    /// or the error that must abort it.
    fn run_queue(
        &mut self,
        service: &mut StorageService,
        place: &Place,
        handle: Handle,
    ) -> OpResult<bool> {
        let quota = service.total_quota();
        let backlog = self.outbox_bytes.get(&handle.0).copied().unwrap_or(0);
        let backlog_limit = self.accounts.limits.result_backlog;
        let Some(transaction) = self.databases.get_mut(place).and_then(|database| {
            database
                .transactions
                .iter_mut()
                .find(|one| (one.client, one.id) == handle)
        }) else {
            return Ok(false);
        };
        if transaction.queue.is_empty() {
            return Ok(transaction.commit_requested);
        }
        let snapshot = committed(service, &place.0)?;
        if transaction.meta.is_none() {
            let meta = load_meta(&snapshot, &place.1)?;
            transaction.meta = Some(meta.ok_or(ErrorKind::Unknown)?);
        }
        let mut done = Vec::new();
        let mut failed = None;
        let mut untaken = backlog;
        let mut stalled = false;
        while let Some((request, op)) = transaction.queue.pop_front() {
            // At least one request runs once the outbox is empty.
            if untaken > 0 && untaken >= backlog_limit {
                transaction.queue.push_front((request, op));
                stalled = true;
                break;
            }
            transaction.queued = transaction.queued.saturating_sub(op_bytes(&op));
            if let Op::Put { value, .. } = &op {
                // An unbounded overlay must not outgrow what could ever commit.
                transaction.written = transaction.written.saturating_add(value.len() as u64);
                if transaction.written > quota {
                    failed = Some(ErrorKind::QuotaExceeded);
                    break;
                }
            }
            let result = transaction.run(&snapshot, &place.1, op);
            match (request, result) {
                (0, Err(error)) => {
                    failed = Some(error);
                    break;
                }
                (0, Ok(_)) => {}
                (request, result) => {
                    let event = Event::Done {
                        txn: handle.1,
                        request,
                        result,
                    };
                    untaken += event_bytes(&event);
                    done.push(event);
                }
            }
        }
        let commit = transaction.commit_requested && !stalled;
        if stalled {
            self.stalled.insert(handle.0);
        }
        for event in done {
            self.emit(handle.0, event);
        }
        failed.map_or(Ok(commit), Err)
    }

    /// Makes a transaction's writes permanent, then says so.
    fn commit(&mut self, service: &mut StorageService, place: &Place, handle: Handle) {
        let Some(mut transaction) = self.remove_transaction(place, handle) else {
            return;
        };
        let overlay = std::mem::take(&mut transaction.overlay);
        let strict = transaction.durability == Durability::Strict;
        let stored = if overlay.is_empty() {
            Ok(())
        } else {
            backend(service.idb_commit(&place.0, overlay, strict))
        };
        let upgrade = transaction.mode == Mode::VersionChange;
        match stored {
            Ok(()) => {
                self.emit(handle.0, Event::Committed { txn: handle.1 });
                if upgrade {
                    self.finish_upgrade(place, transaction.meta.as_ref());
                }
            }
            Err(error) => {
                self.emit_aborted(handle, Some(error));
                if upgrade {
                    self.finish_upgrade(place, None);
                }
            }
        }
    }
}

/// A number for a new database, stored before it is used: upgrades of other
/// databases run alongside, and two databases must never share one.
fn allocate_database(service: &mut StorageService, key: &StorageBucketKey) -> OpResult<u32> {
    let next = match committed(service, key)?
        .try_get(&NEXT_DATABASE_KEY)
        .map_err(|_| ErrorKind::Unknown)?
    {
        Some(bytes) => u32::from_be_bytes(bytes.try_into().map_err(|_| ErrorKind::Unknown)?),
        None => 1,
    };
    let following = next.checked_add(1).ok_or(ErrorKind::Unknown)?;
    let counter = (
        NEXT_DATABASE_KEY.to_vec(),
        Some(following.to_be_bytes().to_vec()),
    );
    backend(service.idb_commit(key, [counter].into(), false))?;
    Ok(next)
}

fn delete(service: &mut StorageService, place: &Place) -> OpResult<()> {
    let snapshot = committed(service, &place.0)?;
    let Some(meta) = load_meta(&snapshot, &place.1)? else {
        return Ok(());
    };
    let mut overlay = Overlay::new();
    let mut view = View {
        committed: &snapshot,
        overlay: &mut overlay,
    };
    view.remove(database_key(&place.1));
    for prefix in data_prefixes(meta.id) {
        backend(view.remove_under(&prefix))?;
    }
    backend(service.idb_commit(&place.0, overlay, false))?;
    backend(service.idb_compact(&place.0))
}
