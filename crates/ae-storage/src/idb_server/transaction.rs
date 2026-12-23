//! One live transaction: its queued operations and uncommitted writes.
//!
//! Spec: W3C `IndexedDB` 3.0 §2.7 (transactions) and §5.4–§5.5 (commit and
//! abort). Writes stay in the transaction's overlay until commit, so abort is
//! dropping it, and a failed request leaves nothing behind.

use std::collections::VecDeque;

use ae_storage_kv::Snapshot;

use crate::idb_key::IdbKeyPath;

use super::catalog::{DatabaseMeta, IndexMeta, StoreMeta, database_key};
use super::proto::{Durability, ErrorKind, Mode, Name, Op, Output, Source};
use super::read::Walk;
use super::records::{self, OpResult, Target, backend};
use super::view::{Overlay, View};

#[derive(Debug)]
pub(super) struct Transaction {
    pub(super) client: u64,
    pub(super) id: u64,
    pub(super) connection: u64,
    pub(super) mode: Mode,
    pub(super) durability: Durability,
    pub(super) scope: Vec<Name>,
    /// Operations not yet run, with their request ids.
    pub(super) queue: VecDeque<(u64, Op)>,
    pub(super) overlay: Overlay,
    /// Loaded when the transaction starts.
    pub(super) meta: Option<DatabaseMeta>,
    /// Bytes this transaction has been asked to write.
    pub(super) written: u64,
    /// Bytes its queued operations hold.
    pub(super) queued: u64,
    pub(super) commit_requested: bool,
}

impl Transaction {
    pub(super) fn new(client: u64, id: u64, connection: u64, mode: Mode) -> Self {
        Self {
            client,
            id,
            connection,
            mode,
            durability: Durability::Default,
            scope: Vec::new(),
            queue: VecDeque::new(),
            overlay: Overlay::new(),
            meta: None,
            written: 0,
            queued: 0,
            commit_requested: false,
        }
    }

    /// Whether `self` must wait while `earlier` is unfinished.
    pub(super) fn waits_for(&self, earlier: &Self) -> bool {
        if self.mode == Mode::VersionChange || earlier.mode == Mode::VersionChange {
            return true;
        }
        let both_read = self.mode == Mode::ReadOnly && earlier.mode == Mode::ReadOnly;
        !both_read && self.scope.iter().any(|name| earlier.scope.contains(name))
    }

    /// Runs one operation against `committed` plus this transaction's writes.
    pub(super) fn run(&mut self, committed: &Snapshot, name: &[u16], op: Op) -> OpResult<Output> {
        let mode = self.mode;
        let meta = self.meta.as_mut().ok_or(ErrorKind::Unknown)?;
        let mut view = View {
            committed,
            overlay: &mut self.overlay,
        };
        if is_schema_change(&op) {
            if mode != Mode::VersionChange {
                return Err(ErrorKind::InvalidState);
            }
            change_schema(&mut view, meta, op)?;
            view.put(database_key(name), super::wire::encode_meta(meta));
            return Ok(Output::Nothing);
        }
        let store_name = store_of(&op);
        if mode != Mode::VersionChange && !self.scope.iter().any(|one| one == store_name) {
            return Err(ErrorKind::InvalidState);
        }
        if mode == Mode::ReadOnly && writes(&op) {
            return Err(ErrorKind::ReadOnly);
        }
        let store = meta.store(store_name).ok_or(ErrorKind::NotFound)?;
        run_data(
            &mut view,
            Target {
                database: meta.id,
                store,
            },
            op,
        )
    }
}

fn is_schema_change(op: &Op) -> bool {
    matches!(
        op,
        Op::CreateStore { .. }
            | Op::DeleteStore { .. }
            | Op::RenameStore { .. }
            | Op::CreateIndex { .. }
            | Op::DeleteIndex { .. }
            | Op::RenameIndex { .. }
    )
}

fn writes(op: &Op) -> bool {
    matches!(op, Op::Put { .. } | Op::Delete { .. } | Op::Clear { .. })
}

fn store_of(op: &Op) -> &[u16] {
    match op {
        Op::CreateStore { name, .. } | Op::DeleteStore { name } => name,
        Op::RenameStore { from, .. } => from,
        Op::CreateIndex { store, .. }
        | Op::DeleteIndex { store, .. }
        | Op::RenameIndex { store, .. }
        | Op::Put { store, .. }
        | Op::Delete { store, .. }
        | Op::Clear { store } => store,
        Op::Get { source, .. }
        | Op::GetAll { source, .. }
        | Op::Count { source, .. }
        | Op::Iterate { source, .. } => &source.store,
    }
}

fn walk<'a>(target: Target<'a>, source: &Source) -> OpResult<Walk<'a>> {
    let index = match &source.index {
        Some(name) => Some(
            target
                .store
                .indexes
                .iter()
                .find(|index| &index.name == name)
                .ok_or(ErrorKind::NotFound)?,
        ),
        None => None,
    };
    Ok(Walk { target, index })
}

fn run_data(view: &mut View<'_>, target: Target<'_>, op: Op) -> OpResult<Output> {
    match op {
        Op::Put {
            value,
            key,
            overwrite,
            ..
        } => records::put(view, target, value, key, overwrite),
        Op::Delete { range, .. } => records::delete(view, target, &range),
        Op::Clear { .. } => records::clear(view, target),
        Op::Get {
            source,
            range,
            keys_only,
        } => walk(target, &source)?.get(view, &range, keys_only),
        Op::GetAll {
            source,
            range,
            limit,
            direction,
            want,
        } => walk(target, &source)?.get_all(view, &range, limit, direction, want),
        Op::Count { source, range } => walk(target, &source)?.count(view, &range),
        Op::Iterate {
            source,
            range,
            direction,
            seek,
            values,
        } => walk(target, &source)?.iterate(view, &range, direction, &seek, values),
        _ => Err(ErrorKind::InvalidState),
    }
}

fn store_mut<'a>(meta: &'a mut DatabaseMeta, name: &[u16]) -> OpResult<&'a mut StoreMeta> {
    meta.store_mut(name).ok_or(ErrorKind::NotFound)
}

fn change_schema(view: &mut View<'_>, meta: &mut DatabaseMeta, op: Op) -> OpResult<()> {
    match op {
        Op::CreateStore {
            name,
            key_path,
            auto_increment,
        } => create_store(meta, name, key_path, auto_increment),
        Op::DeleteStore { name } => delete_store(view, meta, &name),
        Op::RenameStore { from, to } => {
            if from != to && meta.store(&to).is_some() {
                return Err(ErrorKind::Constraint);
            }
            store_mut(meta, &from)?.name = to;
            Ok(())
        }
        Op::CreateIndex {
            store,
            name,
            key_path,
            unique,
            multi_entry,
        } => {
            let database = meta.id;
            let found = store_mut(meta, &store)?;
            if found.indexes.iter().any(|index| index.name == name) {
                return Err(ErrorKind::Constraint);
            }
            let index = IndexMeta {
                id: found.next_index,
                name,
                key_path,
                unique,
                multi_entry,
            };
            found.next_index = following(found.next_index)?;
            found.indexes.push(index.clone());
            let target = Target {
                database,
                store: found,
            };
            records::populate(view, target, &index)
        }
        Op::DeleteIndex { store, name } => {
            let database = meta.id;
            let found = store_mut(meta, &store)?;
            let at = found
                .indexes
                .iter()
                .position(|index| index.name == name)
                .ok_or(ErrorKind::NotFound)?;
            let index = found.indexes.remove(at);
            let target = Target {
                database,
                store: found,
            };
            records::drop_index(view, target, index.id)
        }
        Op::RenameIndex { store, from, to } => {
            let found = store_mut(meta, &store)?;
            if from != to && found.indexes.iter().any(|index| index.name == to) {
                return Err(ErrorKind::Constraint);
            }
            found
                .indexes
                .iter_mut()
                .find(|index| index.name == from)
                .ok_or(ErrorKind::NotFound)?
                .name = to;
            Ok(())
        }
        _ => Err(ErrorKind::InvalidState),
    }
}

/// The next store or index number; numbers are never reused.
fn following(number: u32) -> OpResult<u32> {
    number.checked_add(1).ok_or(ErrorKind::Unknown)
}

fn create_store(
    meta: &mut DatabaseMeta,
    name: Name,
    key_path: Option<IdbKeyPath>,
    auto_increment: bool,
) -> OpResult<()> {
    if meta.store(&name).is_some() {
        return Err(ErrorKind::Constraint);
    }
    meta.stores.push(StoreMeta {
        id: meta.next_store,
        next_index: 0,
        name,
        key_path,
        auto_increment,
        indexes: Vec::new(),
    });
    meta.next_store = following(meta.next_store)?;
    Ok(())
}

fn delete_store(view: &mut View<'_>, meta: &mut DatabaseMeta, name: &[u16]) -> OpResult<()> {
    let at = meta
        .stores
        .iter()
        .position(|store| store.name == name)
        .ok_or(ErrorKind::NotFound)?;
    let store = meta.stores.remove(at);
    let target = Target {
        database: meta.id,
        store: &store,
    };
    records::clear(view, target)?;
    backend(view.remove_under(&super::catalog::generator_key(meta.id, store.id)))
}
