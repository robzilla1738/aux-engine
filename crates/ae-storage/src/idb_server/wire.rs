//! Byte form of [`Command`] and [`Event`] batches, for carrying them between
//! processes. The sender of a command batch is not trusted: every length is
//! checked against the bytes that remain, and nothing is allocated ahead of
//! the data that backs it.

use crate::error::StorageError;
use crate::idb_key::IdbKeyPath;
use crate::idb_range::IdbKeyRange;

use super::catalog::{DatabaseMeta, IndexMeta, StoreMeta};

use super::proto::{
    Command, Direction, Durability, ErrorKind, Event, IndexSchema, Mode, Op, Output, Record,
    Schema, Seek, Source, StoreSchema, Want,
};

type Result<T> = std::result::Result<T, StorageError>;

/// One value with a byte form.
trait Wire: Sized {
    fn put(&self, out: &mut Vec<u8>);
    fn take(input: &mut &[u8]) -> Result<Self>;
}

/// Encodes a batch of commands.
#[must_use]
pub fn encode_commands(commands: &[Command]) -> Vec<u8> {
    encode_batch(commands)
}

/// Decodes a batch of commands.
///
/// # Errors
/// Returns [`StorageError::Corrupt`] for bytes no encoder produced.
pub fn decode_commands(bytes: &[u8]) -> Result<Vec<Command>> {
    decode_batch(bytes)
}

/// Encodes a batch of events.
#[must_use]
pub fn encode_events(events: &[Event]) -> Vec<u8> {
    encode_batch(events)
}

/// Encodes as many of `events`, from the front, as fit in `limit` bytes, and
/// returns how many that was. A result too large to carry at all becomes an
/// `UnknownError` for its request, so it cannot block what follows.
#[must_use]
pub fn encode_events_within(events: &mut [Event], limit: usize) -> (Vec<u8>, usize) {
    let mut body = Vec::new();
    let mut taken = 0_usize;
    for event in events {
        let start = body.len();
        event.put(&mut body);
        if body.len() + 4 > limit {
            body.truncate(start);
            if taken > 0 {
                break;
            }
            if let Event::Done { result, .. } = event {
                *result = Err(ErrorKind::Unknown);
            }
            event.put(&mut body);
        }
        taken += 1;
    }
    let mut out = Vec::with_capacity(4 + body.len());
    put_len(taken, &mut out);
    out.append(&mut body);
    (out, taken)
}

/// Decodes a batch of events.
///
/// # Errors
/// Returns [`StorageError::Corrupt`] for bytes no encoder produced.
pub fn decode_events(bytes: &[u8]) -> Result<Vec<Event>> {
    decode_batch(bytes)
}

/// Encodes a database's metadata for storage.
pub(super) fn encode_meta(meta: &DatabaseMeta) -> Vec<u8> {
    let mut out = Vec::new();
    meta.put(&mut out);
    out
}

/// Decodes stored database metadata.
pub(super) fn decode_meta(mut bytes: &[u8]) -> Result<DatabaseMeta> {
    let meta = DatabaseMeta::take(&mut bytes)?;
    if !bytes.is_empty() {
        return Err(StorageError::Corrupt);
    }
    Ok(meta)
}

fn encode_batch<T: Wire>(items: &[T]) -> Vec<u8> {
    let mut out = Vec::new();
    put_slice(items, &mut out);
    out
}

fn decode_batch<T: Wire>(mut bytes: &[u8]) -> Result<Vec<T>> {
    let items = Vec::<T>::take(&mut bytes)?;
    if !bytes.is_empty() {
        return Err(StorageError::Corrupt);
    }
    Ok(items)
}

fn take_bytes<'a>(input: &mut &'a [u8], len: usize) -> Result<&'a [u8]> {
    let (head, rest) = input.split_at_checked(len).ok_or(StorageError::Corrupt)?;
    *input = rest;
    Ok(head)
}

fn take_array<const N: usize>(input: &mut &[u8]) -> Result<[u8; N]> {
    take_bytes(input, N)?
        .try_into()
        .map_err(|_| StorageError::Corrupt)
}

/// Lengths are written as `u32`; a batch never holds that many of anything.
fn put_len(len: usize, out: &mut Vec<u8>) {
    u32::try_from(len).unwrap_or(u32::MAX).put(out);
}

fn put_slice<T: Wire>(items: &[T], out: &mut Vec<u8>) {
    put_len(items.len(), out);
    for item in items {
        item.put(out);
    }
}

impl Wire for u8 {
    fn put(&self, out: &mut Vec<u8>) {
        out.push(*self);
    }
    fn take(input: &mut &[u8]) -> Result<Self> {
        take_array::<1>(input).map(|[byte]| byte)
    }
}

impl Wire for u16 {
    fn put(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.to_le_bytes());
    }
    fn take(input: &mut &[u8]) -> Result<Self> {
        take_array(input).map(Self::from_le_bytes)
    }
}

impl Wire for u32 {
    fn put(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.to_le_bytes());
    }
    fn take(input: &mut &[u8]) -> Result<Self> {
        take_array(input).map(Self::from_le_bytes)
    }
}

impl Wire for u64 {
    fn put(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.to_le_bytes());
    }
    fn take(input: &mut &[u8]) -> Result<Self> {
        take_array(input).map(Self::from_le_bytes)
    }
}

impl Wire for bool {
    fn put(&self, out: &mut Vec<u8>) {
        out.push(u8::from(*self));
    }
    fn take(input: &mut &[u8]) -> Result<Self> {
        match u8::take(input)? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(StorageError::Corrupt),
        }
    }
}

impl<T: Wire> Wire for Vec<T> {
    fn put(&self, out: &mut Vec<u8>) {
        put_slice(self, out);
    }
    fn take(input: &mut &[u8]) -> Result<Self> {
        let len = u32::take(input)?;
        // Every element takes at least one byte, so a false count fails before
        // the vector grows past the input.
        let mut items = Vec::new();
        for _ in 0..len {
            items.push(T::take(input)?);
        }
        Ok(items)
    }
}

impl<T: Wire> Wire for Option<T> {
    fn put(&self, out: &mut Vec<u8>) {
        self.is_some().put(out);
        if let Some(value) = self {
            value.put(out);
        }
    }
    fn take(input: &mut &[u8]) -> Result<Self> {
        if bool::take(input)? {
            T::take(input).map(Some)
        } else {
            Ok(None)
        }
    }
}

impl<A: Wire, B: Wire> Wire for (A, B) {
    fn put(&self, out: &mut Vec<u8>) {
        self.0.put(out);
        self.1.put(out);
    }
    fn take(input: &mut &[u8]) -> Result<Self> {
        Ok((A::take(input)?, B::take(input)?))
    }
}

impl Wire for IdbKeyPath {
    fn put(&self, out: &mut Vec<u8>) {
        let (sequence, paths) = match self {
            Self::Single(segments) => (false, std::slice::from_ref(segments)),
            Self::Sequence(paths) => (true, paths.as_slice()),
        };
        sequence.put(out);
        put_len(paths.len(), out);
        for segments in paths {
            put_len(segments.len(), out);
            for segment in segments {
                put_len(segment.len(), out);
                out.extend_from_slice(segment.as_bytes());
            }
        }
    }
    fn take(input: &mut &[u8]) -> Result<Self> {
        let sequence = bool::take(input)?;
        let mut paths = Vec::new();
        for _ in 0..u32::take(input)? {
            let mut segments = Vec::new();
            for _ in 0..u32::take(input)? {
                let len = u32::take(input)? as usize;
                let text = std::str::from_utf8(take_bytes(input, len)?)
                    .map_err(|_| StorageError::Corrupt)?;
                segments.push(text.to_owned());
            }
            paths.push(segments);
        }
        if sequence {
            return Ok(Self::Sequence(paths));
        }
        let mut paths = paths.into_iter();
        match (paths.next(), paths.next()) {
            (Some(segments), None) => Ok(Self::Single(segments)),
            _ => Err(StorageError::Corrupt),
        }
    }
}

impl Wire for IdbKeyRange {
    fn put(&self, out: &mut Vec<u8>) {
        self.lower().map(<[u8]>::to_vec).put(out);
        self.upper().map(<[u8]>::to_vec).put(out);
        self.lower_open().put(out);
        self.upper_open().put(out);
    }
    fn take(input: &mut &[u8]) -> Result<Self> {
        let lower = <Option<Vec<u8>> as Wire>::take(input)?;
        let upper = <Option<Vec<u8>> as Wire>::take(input)?;
        let lower_open = bool::take(input)?;
        let upper_open = bool::take(input)?;
        Ok(match (lower, upper) {
            (Some(lower), Some(upper)) => Self::bound(lower, upper, lower_open, upper_open)?,
            (Some(lower), None) => Self::lower_bound(lower, lower_open),
            (None, Some(upper)) => Self::upper_bound(upper, upper_open),
            (None, None) => Self::all(),
        })
    }
}

/// Field-less enums travel as their position in the listed order.
macro_rules! wire_tags {
    ($type:ty: $($variant:ident),+) => {
        impl Wire for $type {
            fn put(&self, out: &mut Vec<u8>) {
                let all = [$(Self::$variant),+];
                let tag = all.iter().position(|one| one == self).unwrap_or(all.len());
                u8::try_from(tag).unwrap_or(u8::MAX).put(out);
            }
            fn take(input: &mut &[u8]) -> Result<Self> {
                let all = [$(Self::$variant),+];
                all.get(usize::from(u8::take(input)?))
                    .copied()
                    .ok_or(StorageError::Corrupt)
            }
        }
    };
}

wire_tags!(Mode: ReadOnly, ReadWrite, VersionChange);
wire_tags!(Durability: Default, Strict, Relaxed);
wire_tags!(Direction: Next, NextUnique, Prev, PrevUnique);
wire_tags!(Want: Values, Keys, Records);
wire_tags!(ErrorKind: Constraint, Data, DataClone, InvalidState, NotFound, ReadOnly, Version,
    QuotaExceeded, Abort, Unknown);

/// Structs travel as their fields in the listed order.
macro_rules! wire_struct {
    ($type:ident: $($field:ident),+) => {
        impl Wire for $type {
            fn put(&self, out: &mut Vec<u8>) {
                $(self.$field.put(out);)+
            }
            fn take(input: &mut &[u8]) -> Result<Self> {
                Ok(Self { $($field: Wire::take(input)?),+ })
            }
        }
    };
}

wire_struct!(Source: store, index);
wire_struct!(Seek: after, key, primary_key, count);
wire_struct!(Record: key, primary_key, value);
wire_struct!(IndexSchema: name, key_path, unique, multi_entry);
wire_struct!(StoreSchema: name, key_path, auto_increment, indexes);
wire_struct!(Schema: version, stores);
wire_struct!(IndexMeta: id, name, key_path, unique, multi_entry);
wire_struct!(StoreMeta: id, next_index, name, key_path, auto_increment, indexes);
wire_struct!(DatabaseMeta: id, next_store, version, stores);

/// Enums with fields travel as a tag byte and then the fields.
macro_rules! wire_enum {
    ($type:ident: $($tag:literal => $variant:ident { $($field:ident),* }),+ $(,)?) => {
        impl Wire for $type {
            fn put(&self, out: &mut Vec<u8>) {
                match self {
                    $(Self::$variant { $($field),* } => {
                        out.push($tag);
                        $($field.put(out);)*
                    })+
                }
            }
            fn take(input: &mut &[u8]) -> Result<Self> {
                match u8::take(input)? {
                    $($tag => Ok(Self::$variant { $($field: Wire::take(input)?),* }),)+
                    _ => Err(StorageError::Corrupt),
                }
            }
        }
    };
}

wire_enum!(Op:
    0 => CreateStore { name, key_path, auto_increment },
    1 => DeleteStore { name },
    2 => RenameStore { from, to },
    3 => CreateIndex { store, name, key_path, unique, multi_entry },
    4 => DeleteIndex { store, name },
    5 => RenameIndex { store, from, to },
    6 => Put { store, value, key, overwrite },
    7 => Delete { store, range },
    8 => Clear { store },
    9 => Get { source, range, keys_only },
    10 => GetAll { source, range, limit, direction, want },
    11 => Count { source, range },
    12 => Iterate { source, range, direction, seek, values },
);

wire_enum!(Command:
    0 => Open { request, connection, upgrade, name, version },
    1 => DeleteDatabase { request, name },
    2 => ListDatabases { request },
    3 => VersionChangeHandled { connection },
    4 => Close { connection },
    5 => Begin { txn, connection, scope, mode, durability },
    6 => Request { txn, request, op },
    7 => Commit { txn },
    8 => Abort { txn },
    9 => Disconnect {},
);

wire_enum!(Event:
    0 => UpgradeNeeded { request, old_version, schema },
    1 => Opened { request, schema },
    2 => Deleted { request, old_version },
    3 => Databases { request, databases },
    4 => Failed { request, error },
    5 => VersionChange { connection, old_version, new_version },
    6 => Blocked { request, old_version, new_version },
    7 => Done { txn, request, result },
    8 => Committed { txn },
    9 => Aborted { txn, error },
    10 => Lost {},
);

impl Wire for Output {
    fn put(&self, out: &mut Vec<u8>) {
        match self {
            Self::Nothing => out.push(0),
            Self::Key(key) => tagged(1, key, out),
            Self::Value(value) => tagged(2, value, out),
            Self::Values(values) => tagged(3, values, out),
            Self::Keys(keys) => tagged(4, keys, out),
            Self::Records(records) => tagged(5, records, out),
            Self::Count(count) => tagged(6, count, out),
            Self::Cursor(record) => tagged(7, record, out),
        }
    }
    fn take(input: &mut &[u8]) -> Result<Self> {
        Ok(match u8::take(input)? {
            0 => Self::Nothing,
            1 => Self::Key(Wire::take(input)?),
            2 => Self::Value(Wire::take(input)?),
            3 => Self::Values(Wire::take(input)?),
            4 => Self::Keys(Wire::take(input)?),
            5 => Self::Records(Wire::take(input)?),
            6 => Self::Count(Wire::take(input)?),
            7 => Self::Cursor(Wire::take(input)?),
            _ => return Err(StorageError::Corrupt),
        })
    }
}

/// Writes a tag byte followed by a value.
fn tagged<T: Wire>(tag: u8, value: &T, out: &mut Vec<u8>) {
    out.push(tag);
    value.put(out);
}

impl Wire for std::result::Result<Output, ErrorKind> {
    fn put(&self, out: &mut Vec<u8>) {
        match self {
            Ok(output) => tagged(0, output, out),
            Err(error) => tagged(1, error, out),
        }
    }
    fn take(input: &mut &[u8]) -> Result<Self> {
        match u8::take(input)? {
            0 => Output::take(input).map(Ok),
            1 => ErrorKind::take(input).map(Err),
            _ => Err(StorageError::Corrupt),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::proto::Name;
    use super::*;

    fn name(text: &str) -> Name {
        text.encode_utf16().collect()
    }

    #[test]
    fn batches_round_trip_and_damaged_bytes_are_refused() -> Result<()> {
        let commands = vec![
            Command::Open {
                request: 1,
                connection: 2,
                upgrade: 3,
                name: vec![0xD800, 0],
                version: Some(7),
            },
            Command::Request {
                txn: 3,
                request: 4,
                op: Op::Iterate {
                    source: Source {
                        store: name("s"),
                        index: Some(name("i")),
                    },
                    range: IdbKeyRange::bound(vec![1], vec![2], true, false)?,
                    direction: Direction::PrevUnique,
                    seek: Seek {
                        after: Some((vec![1], vec![2])),
                        key: None,
                        primary_key: None,
                        count: 1,
                    },
                    values: true,
                },
            },
            Command::Disconnect {},
        ];
        let events = vec![
            Event::Done {
                txn: 1,
                request: 2,
                result: Ok(Output::Records(vec![Record {
                    key: vec![1],
                    primary_key: vec![2],
                    value: vec![3; 100_000],
                }])),
            },
            Event::Opened {
                request: 1,
                schema: Schema {
                    version: 2,
                    stores: vec![StoreSchema {
                        name: name("s"),
                        key_path: Some(IdbKeyPath::parse_sequence(&["a.b", "c"])?),
                        auto_increment: true,
                        indexes: Vec::new(),
                    }],
                },
            },
        ];
        let bytes = encode_commands(&commands);
        assert_eq!(decode_commands(&bytes)?, commands);
        assert_eq!(decode_events(&encode_events(&events))?, events);
        for end in 0..bytes.len() {
            assert!(decode_commands(&bytes[..end]).is_err(), "prefix {end}");
        }
        assert!(decode_commands(&u32::MAX.to_le_bytes()).is_err());

        // A result too large to carry shrinks to an error, and what follows
        // it still goes out.
        let error = Event::Done {
            txn: 1,
            request: 2,
            result: Err(ErrorKind::Unknown),
        };
        let mut waiting = events.clone();
        let (small, taken) = encode_events_within(&mut waiting, 1_000);
        assert_eq!(taken, 2);
        assert_eq!(
            decode_events(&small)?,
            vec![error.clone(), events[1].clone()]
        );
        let mut waiting = events.clone();
        let (alone, taken) = encode_events_within(&mut waiting, 30);
        assert_eq!(taken, 1);
        assert_eq!(decode_events(&alone)?, vec![error]);
        let (both, taken) = encode_events_within(&mut events.clone(), 1 << 20);
        assert_eq!(taken, 2);
        assert_eq!(decode_events(&both)?, events);
        Ok(())
    }
}
