//! How much the server holds in memory for the pages of one untrusted process.
//!
//! A page number carries its process in the upper half. Process `0` is the
//! embedder itself; each of its pages is bounded on its own.

use std::collections::{BTreeMap, BTreeSet};

use super::proto::{Command, Event, Op, Output, Record};

/// Bounds on what one renderer process can make the server hold. An honest page
/// stays far below them: they exist so that a hostile process cannot exhaust the
/// server every other page shares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdbLimits {
    /// Bytes of queued requests, uncommitted writes and untaken results.
    pub held_bytes: u64,
    /// Open connections, live transactions and queued opens.
    pub handles: u64,
    /// Bytes of results one page leaves untaken before its further requests
    /// wait. Nothing is lost: they run as the results are taken.
    pub result_backlog: usize,
}

impl Default for IdbLimits {
    fn default() -> Self {
        Self {
            held_bytes: 1024 * 1024 * 1024,
            handles: 1 << 20,
            result_backlog: 64 * 1024 * 1024,
        }
    }
}

/// What one request, transaction, connection or open costs beyond its data.
const ITEM_BYTES: u64 = 256;

/// What a process holds, or what a command would add to it.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct Usage {
    pub(super) bytes: u64,
    pub(super) handles: u64,
}

impl Usage {
    /// A connection, transaction or queued open holding `bytes` of data.
    pub(super) const fn handle(bytes: u64) -> Self {
        Self {
            bytes: ITEM_BYTES.saturating_add(bytes),
            handles: 1,
        }
    }

    /// A queued request.
    pub(super) fn request(op: &Op) -> Self {
        Self {
            bytes: op_bytes(op),
            handles: 0,
        }
    }

    pub(super) const fn add(&mut self, other: Self) {
        self.bytes = self.bytes.saturating_add(other.bytes);
        self.handles = self.handles.saturating_add(other.handles);
    }

    const fn within(mut self, more: Self, limits: IdbLimits) -> bool {
        self.add(more);
        self.bytes <= limits.held_bytes && self.handles <= limits.handles
    }
}

/// What one admission is counted against: a renderer process, or one page of
/// the embedder (whose page numbers have no process tag).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Account {
    Process(u64),
    Page(u64),
}

/// The account a page number belongs to.
pub(super) const fn account_of(client: u64) -> Account {
    match client >> 32 {
        0 => Account::Page(client),
        process => Account::Process(process),
    }
}

/// Bytes a queued operation holds.
pub(super) fn op_bytes(op: &Op) -> u64 {
    let data = match op {
        Op::Put { value, .. } => value.len(),
        _ => 0,
    };
    ITEM_BYTES.saturating_add(data as u64)
}

/// The handle a command asks the server to keep, if it asks for one.
pub(super) fn handle_of(command: &Command) -> Option<Usage> {
    let names = match command {
        Command::Open { name, .. } | Command::DeleteDatabase { name, .. } => name.len(),
        Command::ListDatabases { .. } => 0,
        Command::Begin { scope, .. } => scope.iter().map(Vec::len).sum(),
        _ => return None,
    };
    Some(Usage::handle(names as u64 * 2))
}

fn record_bytes(record: &Record) -> usize {
    record.key.len() + record.primary_key.len() + record.value.len()
}

/// Bytes an event holds while its page has not taken it.
pub(super) fn event_bytes(event: &Event) -> usize {
    let result = match event {
        Event::Done {
            result: Ok(output), ..
        } => match output {
            Output::Key(bytes) | Output::Value(bytes) => bytes.len(),
            Output::Values(all) | Output::Keys(all) => all.iter().map(Vec::len).sum(),
            Output::Records(all) => all.iter().map(record_bytes).sum(),
            Output::Cursor(record) => record.as_ref().map_or(0, record_bytes),
            Output::Nothing | Output::Count(_) => 0,
        },
        _ => 0,
    };
    result + 64
}

/// The running account of every bounded process.
#[derive(Debug, Default)]
pub(super) struct Accounts {
    pub(super) limits: IdbLimits,
    /// At least what each account holds: what was admitted since it was last
    /// counted.
    running: BTreeMap<Account, Usage>,
    /// Refused in this batch: no point counting again before the next one.
    refused: BTreeSet<Account>,
}

impl Accounts {
    pub(super) fn new_batch(&mut self) {
        self.refused.clear();
    }

    /// Whether `process` may add `more`. `held` counts what it really holds,
    /// and is only asked when the running account would not allow it.
    pub(super) fn admit(
        &mut self,
        account: Account,
        more: Usage,
        held: impl FnOnce() -> Usage,
    ) -> bool {
        if self.refused.contains(&account) {
            return false;
        }
        let running = self.running.entry(account).or_default();
        if !running.within(more, self.limits) {
            *running = held();
            if !running.within(more, self.limits) {
                self.refused.insert(account);
                return false;
            }
        }
        running.add(more);
        true
    }
}
