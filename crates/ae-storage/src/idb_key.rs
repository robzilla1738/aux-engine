#![forbid(unsafe_code)]

//! W3C `IndexedDB` 3.0 keys, order-preserving binary encoding, key paths, and
//! key-generator helpers.
//!
//! Spec: W3C `IndexedDB` 3.0 §2.11 (Keys), §2.12 (Key Paths), §2.13 (Key
//! Generators), §7.1 (Converting a value to a key), §7.2 (Injecting a key into
//! a value).
//!
//! Canonical byte encoding strictly preserves the specification's cross-type
//! order: `Number < Date < String < Binary < Array`.

use std::cmp::Ordering;

use crate::clone::{ArrayEntry, CloneError, Graph, NodeId, ValueNode};
use crate::codec;
use crate::error::StorageError;

/// Maximum value produced by an `IndexedDB` key generator (`2^53`).
///
/// Spec: W3C `IndexedDB` 3.0 §2.13.
pub const MAX_KEY_GENERATOR_VALUE: u64 = 9_007_199_254_740_992;

/// Maximum nesting depth permitted for array keys (guards against stack overflow).
pub const MAX_KEY_DEPTH: usize = 64;

/// Maximum key nodes expanded while converting one value to a key. A shared
/// sub-array can otherwise expand exponentially with depth.
const MAX_KEY_NODES: usize = 1 << 16;

const TAG_NUMBER: u8 = 0x10;
const TAG_DATE: u8 = 0x20;
const TAG_STRING: u8 = 0x30;
const TAG_BINARY: u8 = 0x40;
const TAG_ARRAY: u8 = 0x50;
const ARRAY_END: u8 = 0x00;

/// Validated `IndexedDB` key (`Number < Date < String < Binary < Array`).
///
/// Spec: W3C `IndexedDB` 3.0 §2.11.
#[derive(Debug, Clone)]
pub enum IdbKey {
    /// Finite or infinite IEEE-754 number (never `NaN`; `-0.0` canonicalized to `0.0`).
    Number(f64),
    /// Finite IEEE-754 epoch milliseconds (`-0.0` canonicalized to `0.0`).
    Date(f64),
    /// Exact UTF-16 code-unit sequence (preserves lone surrogates).
    String(Vec<u16>),
    /// Raw byte sequence (`ArrayBuffer` / typed array / `DataView`).
    Binary(Vec<u8>),
    /// Ordered sequence of valid sub-keys.
    Array(Vec<Self>),
}

impl IdbKey {
    /// Constructs a validated number key, rejecting `NaN` and normalizing `-0.0`.
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidKeyRange`] when `value` is `NaN`.
    pub fn number(value: f64) -> Result<Self, StorageError> {
        if value.is_nan() {
            return Err(StorageError::InvalidKeyRange);
        }
        Ok(Self::Number(canon_zero(value)))
    }

    /// Constructs a validated date key from epoch milliseconds, rejecting non-finite values.
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidKeyRange`] when `ms` is `NaN` or infinite.
    pub fn date(ms: f64) -> Result<Self, StorageError> {
        if !ms.is_finite() {
            return Err(StorageError::InvalidKeyRange);
        }
        Ok(Self::Date(canon_zero(ms)))
    }

    /// Constructs a string key from a UTF-8 Rust `&str` (encoded as UTF-16 code units).
    #[must_use]
    pub fn text(text: &str) -> Self {
        Self::String(text.encode_utf16().collect())
    }

    /// Constructs a binary key from raw bytes.
    #[must_use]
    pub fn binary(bytes: impl Into<Vec<u8>>) -> Self {
        Self::Binary(bytes.into())
    }

    /// Constructs a validated array key, enforcing [`MAX_KEY_DEPTH`].
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidKeyRange`] when nested deeper than [`MAX_KEY_DEPTH`].
    pub fn array(items: Vec<Self>) -> Result<Self, StorageError> {
        let key = Self::Array(items);
        if key_depth(&key) > MAX_KEY_DEPTH {
            return Err(StorageError::InvalidKeyRange);
        }
        Ok(key)
    }

    /// Constructs the numeric key emitted by an `autoIncrement` key generator.
    ///
    /// # Errors
    /// Returns [`StorageError::Constraint`] if `generated == 0` or exceeds
    /// [`MAX_KEY_GENERATOR_VALUE`].
    pub fn from_generator(generated: u64) -> Result<Self, StorageError> {
        if generated == 0 || generated > MAX_KEY_GENERATOR_VALUE {
            return Err(StorageError::Constraint);
        }
        Ok(Self::Number(exact_generator_f64(generated)))
    }

    /// Validates this key recursively (rejects `NaN`, non-finite dates, excessive depth).
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidKeyRange`] on any invalid component.
    pub fn validate(&self) -> Result<(), StorageError> {
        validate_depth(self, 0)
    }

    /// Encodes this key into canonical bytes whose lexicographic order matches
    /// W3C `IndexedDB` 3.0 §2.11 key comparison order.
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidKeyRange`] if the key is invalid or too deep.
    pub fn encode(&self) -> Result<Vec<u8>, StorageError> {
        let mut out = Vec::new();
        encode_into(self, 0, &mut out)?;
        Ok(out)
    }

    /// Decodes a canonical key produced by [`Self::encode`].
    ///
    /// # Errors
    /// Returns [`StorageError::Corrupt`] if bytes are truncated, malformed, or have trailing data.
    pub fn decode(bytes: &[u8]) -> Result<Self, StorageError> {
        let (key, rest) = decode_from(bytes, 0)?;
        if !rest.is_empty() {
            return Err(StorageError::Corrupt);
        }
        Ok(key)
    }

    /// Compares two keys using the exact W3C `IndexedDB` 3.0 §2.11 ordering.
    #[must_use]
    pub fn spec_cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Number(a), Self::Number(b)) | (Self::Date(a), Self::Date(b)) => cmp_f64(*a, *b),
            (Self::String(a), Self::String(b)) => a.cmp(b),
            (Self::Binary(a), Self::Binary(b)) => a.cmp(b),
            (Self::Array(a), Self::Array(b)) => {
                for (left, right) in a.iter().zip(b.iter()) {
                    let ord = left.spec_cmp(right);
                    if ord != Ordering::Equal {
                        return ord;
                    }
                }
                a.len().cmp(&b.len())
            }
            _ => type_rank(self).cmp(&type_rank(other)),
        }
    }

    /// Updates `current` per W3C `IndexedDB` 3.0 §2.13 when storing an explicit key.
    ///
    /// If `self` is a numeric key `>= current`, the generator advances to
    /// `floor(value) + 1` (clamped at [`MAX_KEY_GENERATOR_VALUE`] + 1).
    #[must_use]
    pub fn advance_generator(&self, current: u64) -> u64 {
        let Self::Number(value) = *self else {
            return current;
        };
        if current > MAX_KEY_GENERATOR_VALUE {
            return current;
        }
        if !value.is_finite() && value.is_sign_positive() {
            return MAX_KEY_GENERATOR_VALUE.saturating_add(1);
        }
        if value < exact_generator_f64(current) {
            return current;
        }
        if value >= exact_generator_f64(MAX_KEY_GENERATOR_VALUE) {
            return MAX_KEY_GENERATOR_VALUE.saturating_add(1);
        }
        let floored = value.floor();
        if floored < 1.0 {
            return current;
        }
        // `floored` is strictly in `[1.0, MAX_KEY_GENERATOR_VALUE as f64)` here.
        let as_u64 = format!("{floored:.0}")
            .parse::<u64>()
            .unwrap_or(MAX_KEY_GENERATOR_VALUE);
        as_u64.saturating_add(1).max(current)
    }
}

impl PartialEq for IdbKey {
    fn eq(&self, other: &Self) -> bool {
        self.spec_cmp(other) == Ordering::Equal
    }
}

impl Eq for IdbKey {}

impl PartialOrd for IdbKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for IdbKey {
    fn cmp(&self, other: &Self) -> Ordering {
        self.spec_cmp(other)
    }
}

/// Validated `IndexedDB` key path (single dotted path, empty identity path, or sequence).
///
/// Spec: W3C `IndexedDB` 3.0 §2.12.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdbKeyPath {
    /// Dot-separated identifier path (`""` yields an empty vec = identity key path).
    Single(Vec<String>),
    /// Non-empty sequence of single key paths, yielding an [`IdbKey::Array`].
    Sequence(Vec<Vec<String>>),
}

impl IdbKeyPath {
    /// Parses and validates a single key path string (empty string is valid).
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidName`] when any segment is not a valid identifier.
    pub fn parse_single(path: &str) -> Result<Self, StorageError> {
        Ok(Self::Single(parse_segments(path)?))
    }

    /// Parses and validates a non-empty sequence of key paths.
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidName`] when `paths` is empty or any entry is invalid.
    pub fn parse_sequence(paths: &[&str]) -> Result<Self, StorageError> {
        if paths.is_empty() {
            return Err(StorageError::InvalidName);
        }
        let mut parsed = Vec::with_capacity(paths.len());
        for path in paths {
            parsed.push(parse_segments(path)?);
        }
        Ok(Self::Sequence(parsed))
    }

    /// Encodes this key path compactly for store/index metadata persistence.
    ///
    /// # Errors
    /// Returns [`StorageError::TooLarge`] when length fields overflow `u32`.
    pub fn encode(&self) -> Result<Vec<u8>, StorageError> {
        let mut out = Vec::new();
        match self {
            Self::Single(segs) => {
                out.push(0);
                encode_segments(&mut out, segs)?;
            }
            Self::Sequence(list) => {
                out.push(1);
                let count = u32::try_from(list.len()).map_err(|_| StorageError::TooLarge)?;
                out.extend_from_slice(&count.to_be_bytes());
                for segs in list {
                    encode_segments(&mut out, segs)?;
                }
            }
        }
        Ok(out)
    }

    /// Decodes a key path produced by [`Self::encode`].
    ///
    /// # Errors
    /// Returns [`StorageError::Corrupt`] on truncated or invalid encodings.
    pub fn decode(bytes: &[u8]) -> Result<(Self, &[u8]), StorageError> {
        let (&tag, mut rest) = bytes.split_first().ok_or(StorageError::Corrupt)?;
        match tag {
            0 => {
                let (segs, tail) = decode_segments(rest)?;
                Ok((Self::Single(segs), tail))
            }
            1 => {
                let (count, tail) = read_u32(rest)?;
                rest = tail;
                let mut list = Vec::with_capacity(usize::try_from(count).unwrap_or(0));
                for _ in 0..count {
                    let (segs, next) = decode_segments(rest)?;
                    list.push(segs);
                    rest = next;
                }
                Ok((Self::Sequence(list), rest))
            }
            _ => Err(StorageError::Corrupt),
        }
    }

    /// Evaluates this key path against a structured-clone `Graph` node.
    ///
    /// Returns `Ok(None)` when any segment is missing (spec: no key yielded).
    /// Returns `Err(StorageError::InvalidKeyRange)` when the found value is not a valid key.
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidKeyRange`] when a resolved property is invalid as a key.
    pub fn evaluate(&self, graph: &Graph, root: NodeId) -> Result<Option<IdbKey>, StorageError> {
        match self {
            Self::Single(segs) => {
                let Some(target) = resolve_segments(graph, root, segs) else {
                    return Ok(None);
                };
                match target {
                    Resolved::Node(node_id) => convert_value_to_key(graph, node_id).map(Some),
                    Resolved::Length(len) => length_to_key(len).map(Some),
                    Resolved::Key(key) => Ok(Some(key)),
                }
            }
            Self::Sequence(paths) => {
                let mut keys = Vec::with_capacity(paths.len());
                for segs in paths {
                    let Some(target) = resolve_segments(graph, root, segs) else {
                        return Ok(None);
                    };
                    let key = match target {
                        Resolved::Node(node_id) => convert_value_to_key(graph, node_id)?,
                        Resolved::Length(len) => length_to_key(len)?,
                        Resolved::Key(key) => key,
                    };
                    keys.push(key);
                }
                IdbKey::array(keys).map(Some)
            }
        }
    }

    /// Evaluates a `multiEntry` index key path, deduplicating and ignoring invalid
    /// array elements per W3C `IndexedDB` 3.0 §2.11.
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidKeyRange`] only when a non-array value is invalid.
    pub fn evaluate_multi_entry(
        &self,
        graph: &Graph,
        root: NodeId,
    ) -> Result<Vec<IdbKey>, StorageError> {
        match self {
            Self::Single(segs) => {
                let Some(target) = resolve_segments(graph, root, segs) else {
                    return Ok(Vec::new());
                };
                match target {
                    Resolved::Node(node_id) => convert_value_to_multi_entry_keys(graph, node_id),
                    Resolved::Length(len) => Ok(vec![length_to_key(len)?]),
                    Resolved::Key(key) => Ok(vec![key]),
                }
            }
            Self::Sequence(_) => match self.evaluate(graph, root)? {
                Some(key) => Ok(vec![key]),
                None => Ok(Vec::new()),
            },
        }
    }

    /// Whether [`Self::inject`] can write a key into `root`: every value on the
    /// way is an object, or is absent and will be created.
    ///
    /// Spec: W3C `IndexedDB` 3.0 §7.2, "check that a key could be injected".
    #[must_use]
    pub fn can_inject(&self, graph: &Graph, root: NodeId) -> bool {
        let Self::Single(segments) = self else {
            return false;
        };
        let Some((_, parents)) = segments.split_last() else {
            return false;
        };
        let mut cursor = root;
        for segment in parents {
            if !is_object_node(graph, cursor) {
                return false;
            }
            match own_property(graph, cursor, segment) {
                Some(child) => cursor = child,
                None => return true,
            }
        }
        is_object_node(graph, cursor)
    }

    /// Injects a generated key into `graph` at `root` along a single non-empty key path.
    ///
    /// Spec: W3C `IndexedDB` 3.0 §7.2 (creates missing intermediate objects).
    ///
    /// # Errors
    /// Returns [`StorageError::DataClone`] if the path is invalid for injection or
    /// traverses a non-object value.
    pub fn inject(
        &self,
        graph: &mut Graph,
        root: NodeId,
        key: &IdbKey,
    ) -> Result<(), StorageError> {
        let Self::Single(segs) = self else {
            return Err(StorageError::DataClone);
        };
        if segs.is_empty() {
            return Err(StorageError::DataClone);
        }
        let key_node = push_key_node(graph, key);
        let mut cursor = root;
        for seg in &segs[..segs.len() - 1] {
            if !is_object_node(graph, cursor) {
                return Err(StorageError::DataClone);
            }
            if let Some(child) = own_property(graph, cursor, seg) {
                cursor = child;
            } else {
                let fresh = graph.push(ValueNode::Object(Vec::new()));
                set_object_prop(graph, cursor, seg, fresh)?;
                cursor = fresh;
            }
        }
        let last = &segs[segs.len() - 1];
        if !is_object_node(graph, cursor) {
            return Err(StorageError::DataClone);
        }
        set_object_prop(graph, cursor, last, key_node)
    }
}

/// Converts a structured-clone `Graph` node to a validated [`IdbKey`].
///
/// Spec: W3C `IndexedDB` 3.0 §7.1 (rejects `NaN`, invalid `Date`, holes, cycles,
/// detached buffers, and non-key types).
///
/// # Errors
/// Returns [`StorageError::InvalidKeyRange`] when `root` is not a valid key.
pub fn convert_value_to_key(graph: &Graph, root: NodeId) -> Result<IdbKey, StorageError> {
    let mut visiting = Vec::new();
    let mut budget = MAX_KEY_NODES;
    convert_node(graph, root, 0, &mut visiting, &mut budget)
}

/// Converts a value for a `multiEntry` index (W3C `IndexedDB` 3.0 §2.11).
///
/// For array values, invalid elements are skipped rather than rejecting the
/// record, and duplicate keys are collapsed in canonical spec order.
///
/// # Errors
/// Returns [`StorageError::InvalidKeyRange`] for non-array invalid values.
pub fn convert_value_to_multi_entry_keys(
    graph: &Graph,
    root: NodeId,
) -> Result<Vec<IdbKey>, StorageError> {
    let Some(ValueNode::Array(entries)) = graph.base(root) else {
        return Ok(vec![convert_value_to_key(graph, root)?]);
    };
    let mut out = Vec::new();
    let mut visiting = vec![root];
    let mut budget = MAX_KEY_NODES;
    for entry in entries {
        let ArrayEntry::Value(child) = entry else {
            continue;
        };
        if let Ok(key) = convert_node(graph, *child, 1, &mut visiting, &mut budget) {
            out.push(key);
        }
    }
    out.sort();
    out.dedup();
    Ok(out)
}

enum Resolved {
    Node(NodeId),
    Length(usize),
    /// A `Blob` or `File` attribute, which has no node of its own.
    Key(IdbKey),
}

fn resolve_segments(graph: &Graph, root: NodeId, segs: &[String]) -> Option<Resolved> {
    if segs.is_empty() {
        return Some(Resolved::Node(root));
    }
    let mut current = root;
    for (idx, seg) in segs.iter().enumerate() {
        let is_last = idx + 1 == segs.len();
        if let Some(child) = own_property(graph, current, seg) {
            current = child;
            continue;
        }
        match graph.base(current)? {
            ValueNode::String(s) | ValueNode::StringObject(s) if is_last && seg == "length" => {
                return Some(Resolved::Length(s.encode_utf16().count()));
            }
            ValueNode::Utf16(units) if is_last && seg == "length" => {
                return Some(Resolved::Length(units.len()));
            }
            ValueNode::Array(items) if is_last && seg == "length" => {
                return Some(Resolved::Length(items.len()));
            }
            ValueNode::Blob { bytes, mime, file } if is_last => {
                return blob_attribute(bytes.len(), mime, file.as_ref(), seg).map(Resolved::Key);
            }
            _ => return None,
        }
    }
    Some(Resolved::Node(current))
}

/// The attributes a key path may read from a `Blob` or `File`.
///
/// Spec: W3C `IndexedDB` 3.0 §7.1 ("evaluate a key path on a value").
fn blob_attribute(
    size: usize,
    mime: &str,
    file: Option<&(String, u64)>,
    name: &str,
) -> Option<IdbKey> {
    match (name, file) {
        ("size", _) => length_to_key(size).ok(),
        ("type", _) => Some(IdbKey::text(mime)),
        ("name", Some((file_name, _))) => Some(IdbKey::text(file_name)),
        ("lastModified", Some((_, bits))) => IdbKey::number(f64::from_bits(*bits)).ok(),
        _ => None,
    }
}

fn convert_node(
    graph: &Graph,
    id: NodeId,
    depth: usize,
    visiting: &mut Vec<NodeId>,
    budget: &mut usize,
) -> Result<IdbKey, StorageError> {
    if depth > MAX_KEY_DEPTH || visiting.contains(&id) || *budget == 0 {
        return Err(StorageError::InvalidKeyRange);
    }
    *budget -= 1;
    let node = graph.get(id).ok_or(StorageError::InvalidKeyRange)?;
    match node {
        ValueNode::Number(bits) | ValueNode::NumberObject(bits) => {
            IdbKey::number(f64::from_bits(*bits))
        }
        ValueNode::Date(bits) => IdbKey::date(f64::from_bits(*bits)),
        ValueNode::String(text) | ValueNode::StringObject(text) => Ok(IdbKey::text(text)),
        ValueNode::Utf16(units) => Ok(IdbKey::String(units.clone())),
        ValueNode::ArrayBuffer { bytes, detached } => {
            if *detached {
                return Err(StorageError::InvalidKeyRange);
            }
            Ok(IdbKey::Binary(bytes.clone()))
        }
        ValueNode::TypedArray {
            buffer,
            byte_offset,
            byte_length,
            ..
        }
        | ValueNode::DataView {
            buffer,
            byte_offset,
            byte_length,
        } => {
            let Some(ValueNode::ArrayBuffer { bytes, detached }) = graph.base(*buffer) else {
                return Err(StorageError::InvalidKeyRange);
            };
            if *detached {
                return Err(StorageError::InvalidKeyRange);
            }
            let start = usize::try_from(*byte_offset).map_err(|_| StorageError::InvalidKeyRange)?;
            let len = usize::try_from(*byte_length).map_err(|_| StorageError::InvalidKeyRange)?;
            let end = start
                .checked_add(len)
                .ok_or(StorageError::InvalidKeyRange)?;
            let slice = bytes.get(start..end).ok_or(StorageError::InvalidKeyRange)?;
            Ok(IdbKey::Binary(slice.to_vec()))
        }
        ValueNode::Expando { base, .. } => convert_node(graph, *base, depth, visiting, budget),
        ValueNode::Array(entries) => {
            visiting.push(id);
            let mut items = Vec::with_capacity(entries.len());
            for entry in entries {
                let ArrayEntry::Value(child) = entry else {
                    visiting.pop();
                    return Err(StorageError::InvalidKeyRange);
                };
                match convert_node(graph, *child, depth + 1, visiting, budget) {
                    Ok(item) => items.push(item),
                    Err(err) => {
                        visiting.pop();
                        return Err(err);
                    }
                }
            }
            visiting.pop();
            Ok(IdbKey::Array(items))
        }
        _ => Err(StorageError::InvalidKeyRange),
    }
}

fn push_key_node(graph: &mut Graph, key: &IdbKey) -> NodeId {
    match key {
        IdbKey::Number(v) => graph.push(ValueNode::Number(canon_zero(*v).to_bits())),
        IdbKey::Date(v) => graph.push(ValueNode::Date(canon_zero(*v).to_bits())),
        IdbKey::String(units) => {
            let text = String::from_utf16_lossy(units);
            graph.push(ValueNode::String(text))
        }
        IdbKey::Binary(bytes) => graph.push(ValueNode::ArrayBuffer {
            bytes: bytes.clone(),
            detached: false,
        }),
        IdbKey::Array(items) => {
            let entries: Vec<ArrayEntry> = items
                .iter()
                .map(|item| ArrayEntry::Value(push_key_node(graph, item)))
                .collect();
            graph.push(ValueNode::Array(entries))
        }
    }
}

/// Whether `id` is an object: what a key can be written into.
fn is_object_node(graph: &Graph, id: NodeId) -> bool {
    !matches!(
        graph.get(id),
        None | Some(
            ValueNode::Undefined
                | ValueNode::Null
                | ValueNode::Boolean(_)
                | ValueNode::Number(_)
                | ValueNode::BigInt(_)
                | ValueNode::String(_)
                | ValueNode::Utf16(_)
        )
    )
}

/// The property `name` that the clone at `id` itself carries.
fn own_property(graph: &Graph, id: NodeId, name: &str) -> Option<NodeId> {
    let (ValueNode::Object(props) | ValueNode::Expando { props, .. }) = graph.get(id)? else {
        return None;
    };
    props
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, child)| *child)
}

fn set_object_prop(
    graph: &mut Graph,
    obj_id: NodeId,
    name: &str,
    value_id: NodeId,
) -> Result<(), StorageError> {
    let corrupt = |error| match error {
        CloneError::DataClone => StorageError::DataClone,
        CloneError::Corrupt => StorageError::Corrupt,
    };
    let mut node = graph.get(obj_id).ok_or(StorageError::DataClone)?.clone();
    // Anything but a plain object keeps what it is, under the added property.
    if !matches!(node, ValueNode::Object(_) | ValueNode::Expando { .. }) {
        node = ValueNode::Expando {
            base: graph.push(node),
            props: Vec::new(),
        };
    }
    let (ValueNode::Object(props) | ValueNode::Expando { props, .. }) = &mut node else {
        return Err(StorageError::DataClone);
    };
    if let Some((_, existing)) = props.iter_mut().find(|(key, _)| key == name) {
        *existing = value_id;
    } else {
        props.push((name.to_owned(), value_id));
    }
    graph.set(obj_id, node).map_err(corrupt)
}

const fn type_rank(key: &IdbKey) -> u8 {
    match key {
        IdbKey::Number(_) => 0,
        IdbKey::Date(_) => 1,
        IdbKey::String(_) => 2,
        IdbKey::Binary(_) => 3,
        IdbKey::Array(_) => 4,
    }
}

#[allow(clippy::cast_precision_loss)]
const fn exact_generator_f64(value: u64) -> f64 {
    // Callers guarantee `value <= MAX_KEY_GENERATOR_VALUE (2^53)`, which is
    // represented exactly in IEEE-754 binary64.
    value as f64
}

fn length_to_key(len: usize) -> Result<IdbKey, StorageError> {
    let exact = u32::try_from(len).map_err(|_| StorageError::TooLarge)?;
    IdbKey::number(f64::from(exact))
}

fn canon_zero(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}

fn cmp_f64(a: f64, b: f64) -> Ordering {
    canon_zero(a).total_cmp(&canon_zero(b))
}

fn key_depth(key: &IdbKey) -> usize {
    match key {
        IdbKey::Array(items) => items.iter().map(key_depth).max().map_or(1, |d| d + 1),
        _ => 0,
    }
}

fn validate_depth(key: &IdbKey, depth: usize) -> Result<(), StorageError> {
    if depth > MAX_KEY_DEPTH {
        return Err(StorageError::InvalidKeyRange);
    }
    match key {
        IdbKey::Number(v) if v.is_nan() => Err(StorageError::InvalidKeyRange),
        IdbKey::Date(v) if !v.is_finite() => Err(StorageError::InvalidKeyRange),
        IdbKey::Array(items) => {
            for item in items {
                validate_depth(item, depth + 1)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn encode_f64_order(v: f64) -> [u8; 8] {
    let bits = canon_zero(v).to_bits();
    let ordered = if (bits >> 63) != 0 {
        !bits
    } else {
        bits ^ (1_u64 << 63)
    };
    ordered.to_be_bytes()
}

fn decode_f64_order(raw: [u8; 8]) -> f64 {
    let ordered = u64::from_be_bytes(raw);
    let bits = if (ordered >> 63) != 0 {
        ordered ^ (1_u64 << 63)
    } else {
        !ordered
    };
    canon_zero(f64::from_bits(bits))
}

fn encode_into(key: &IdbKey, depth: usize, out: &mut Vec<u8>) -> Result<(), StorageError> {
    if depth > MAX_KEY_DEPTH {
        return Err(StorageError::InvalidKeyRange);
    }
    match key {
        IdbKey::Number(v) => {
            if v.is_nan() {
                return Err(StorageError::InvalidKeyRange);
            }
            out.push(TAG_NUMBER);
            out.extend_from_slice(&encode_f64_order(*v));
        }
        IdbKey::Date(v) => {
            if !v.is_finite() {
                return Err(StorageError::InvalidKeyRange);
            }
            out.push(TAG_DATE);
            out.extend_from_slice(&encode_f64_order(*v));
        }
        IdbKey::String(units) => {
            out.push(TAG_STRING);
            let mut raw = Vec::with_capacity(units.len() * 2);
            for unit in units {
                raw.extend_from_slice(&unit.to_be_bytes());
            }
            codec::push_part(out, &raw);
        }
        IdbKey::Binary(bytes) => {
            out.push(TAG_BINARY);
            codec::push_part(out, bytes);
        }
        IdbKey::Array(items) => {
            out.push(TAG_ARRAY);
            for item in items {
                encode_into(item, depth + 1, out)?;
            }
            out.push(ARRAY_END);
        }
    }
    Ok(())
}

fn decode_from(bytes: &[u8], depth: usize) -> Result<(IdbKey, &[u8]), StorageError> {
    if depth > MAX_KEY_DEPTH {
        return Err(StorageError::Corrupt);
    }
    let (&tag, rest) = bytes.split_first().ok_or(StorageError::Corrupt)?;
    match tag {
        TAG_NUMBER => {
            let raw: [u8; 8] = rest
                .get(..8)
                .ok_or(StorageError::Corrupt)?
                .try_into()
                .map_err(|_| StorageError::Corrupt)?;
            let v = decode_f64_order(raw);
            if v.is_nan() {
                return Err(StorageError::Corrupt);
            }
            Ok((IdbKey::Number(v), &rest[8..]))
        }
        TAG_DATE => {
            let raw: [u8; 8] = rest
                .get(..8)
                .ok_or(StorageError::Corrupt)?
                .try_into()
                .map_err(|_| StorageError::Corrupt)?;
            let v = decode_f64_order(raw);
            if !v.is_finite() {
                return Err(StorageError::Corrupt);
            }
            Ok((IdbKey::Date(v), &rest[8..]))
        }
        TAG_STRING => {
            let (raw, used) = codec::read_part(rest).ok_or(StorageError::Corrupt)?;
            let (pairs, rem) = raw.as_chunks::<2>();
            if !rem.is_empty() {
                return Err(StorageError::Corrupt);
            }
            let units = pairs.iter().map(|c| u16::from_be_bytes(*c)).collect();
            Ok((IdbKey::String(units), &rest[used..]))
        }
        TAG_BINARY => {
            let (raw, used) = codec::read_part(rest).ok_or(StorageError::Corrupt)?;
            Ok((IdbKey::Binary(raw), &rest[used..]))
        }
        TAG_ARRAY => {
            let mut items = Vec::new();
            let mut tail = rest;
            loop {
                let Some(&next) = tail.first() else {
                    return Err(StorageError::Corrupt);
                };
                if next == ARRAY_END {
                    return Ok((IdbKey::Array(items), &tail[1..]));
                }
                let (item, after) = decode_from(tail, depth + 1)?;
                items.push(item);
                tail = after;
            }
        }
        _ => Err(StorageError::Corrupt),
    }
}

/// Splits `bytes` after the one encoded key it starts with.
pub(crate) fn split_encoded(bytes: &[u8]) -> Result<(&[u8], &[u8]), StorageError> {
    let (_, rest) = decode_from(bytes, 0)?;
    bytes
        .split_at_checked(bytes.len() - rest.len())
        .ok_or(StorageError::Corrupt)
}

fn parse_segments(path: &str) -> Result<Vec<String>, StorageError> {
    if path.is_empty() {
        return Ok(Vec::new());
    }
    let mut segs = Vec::new();
    for seg in path.split('.') {
        if !is_valid_ident(seg) {
            return Err(StorageError::InvalidName);
        }
        segs.push(seg.to_owned());
    }
    Ok(segs)
}

fn is_valid_ident(seg: &str) -> bool {
    let mut chars = seg.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    // ECMAScript `IdentifierName`, with the Unicode letter and digit classes
    // standing for `ID_Start` and `ID_Continue`.
    let start_ok = first.is_alphabetic() || first == '_' || first == '$';
    start_ok
        && chars.all(|c| c.is_alphanumeric() || matches!(c, '_' | '$' | '\u{200c}' | '\u{200d}'))
}

fn encode_segments(out: &mut Vec<u8>, segs: &[String]) -> Result<(), StorageError> {
    let count = u32::try_from(segs.len()).map_err(|_| StorageError::TooLarge)?;
    out.extend_from_slice(&count.to_be_bytes());
    for seg in segs {
        codec::write_bytes(out, seg.as_bytes())?;
    }
    Ok(())
}

fn decode_segments(bytes: &[u8]) -> Result<(Vec<String>, &[u8]), StorageError> {
    let (count, mut rest) = read_u32(bytes)?;
    let mut segs = Vec::with_capacity(usize::try_from(count).unwrap_or(0));
    for _ in 0..count {
        let (raw, tail) = codec::read_bytes(rest).ok_or(StorageError::Corrupt)?;
        let seg = std::str::from_utf8(raw)
            .map_err(|_| StorageError::Corrupt)?
            .to_owned();
        if !is_valid_ident(&seg) {
            return Err(StorageError::Corrupt);
        }
        segs.push(seg);
        rest = tail;
    }
    Ok((segs, rest))
}

fn read_u32(bytes: &[u8]) -> Result<(u32, &[u8]), StorageError> {
    let raw: [u8; 4] = bytes
        .get(..4)
        .ok_or(StorageError::Corrupt)?
        .try_into()
        .map_err(|_| StorageError::Corrupt)?;
    Ok((u32::from_be_bytes(raw), &bytes[4..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_encoding_preserves_full_w3c_cross_type_order() -> Result<(), StorageError> {
        let ordered = vec![
            IdbKey::number(f64::NEG_INFINITY)?,
            IdbKey::number(-100.5)?,
            IdbKey::number(-1.0)?,
            IdbKey::number(-0.0)?,
            IdbKey::number(0.5)?,
            IdbKey::number(100.0)?,
            IdbKey::number(f64::INFINITY)?,
            IdbKey::date(-1.0)?,
            IdbKey::date(0.0)?,
            IdbKey::date(1_700_000_000_000.0)?,
            IdbKey::text(""),
            IdbKey::String(vec![0x0000]),
            IdbKey::String(vec![0x0000, 0x0000]),
            IdbKey::String(vec![0x0001]),
            IdbKey::text("a"),
            IdbKey::text("b"),
            IdbKey::String(vec![0x00FF]),
            IdbKey::String(vec![0x0100]),
            IdbKey::String(vec![0xD800]), // lone surrogate preserved in UTF-16 order
            IdbKey::binary(vec![]),
            IdbKey::binary(vec![0]),
            IdbKey::binary(vec![0, 0]),
            IdbKey::binary(vec![0, 1]),
            IdbKey::binary(vec![1]),
            IdbKey::array(vec![])?,
            IdbKey::array(vec![IdbKey::number(0.0)?])?,
            IdbKey::array(vec![IdbKey::number(0.0)?, IdbKey::number(0.0)?])?,
            IdbKey::array(vec![IdbKey::text("")])?,
            IdbKey::array(vec![IdbKey::binary(vec![])])?,
            IdbKey::array(vec![IdbKey::array(vec![])?])?,
        ];

        let encoded: Vec<Vec<u8>> = ordered
            .iter()
            .map(IdbKey::encode)
            .collect::<Result<_, _>>()?;
        for (idx, pair) in encoded.windows(2).enumerate() {
            assert!(
                pair[0] < pair[1],
                "encoded bytes out of order at {idx}: {:?} ({:?}) vs {:?} ({:?})",
                ordered[idx],
                pair[0],
                ordered[idx + 1],
                pair[1]
            );
        }
        for pair in ordered.windows(2) {
            assert_eq!(pair[0].spec_cmp(&pair[1]), Ordering::Less);
        }
        for (key, bytes) in ordered.iter().zip(&encoded) {
            assert_eq!(IdbKey::decode(bytes)?, *key);
        }
        assert_eq!(IdbKey::number(-0.0)?, IdbKey::number(0.0)?);
        assert_eq!(
            IdbKey::number(-0.0)?.encode()?,
            IdbKey::number(0.0)?.encode()?
        );
        Ok(())
    }

    #[test]
    fn rejects_invalid_keys_cycles_holes_and_excessive_depth() {
        assert!(matches!(
            IdbKey::number(f64::NAN),
            Err(StorageError::InvalidKeyRange)
        ));
        assert!(matches!(
            IdbKey::date(f64::INFINITY),
            Err(StorageError::InvalidKeyRange)
        ));
        assert!(matches!(
            IdbKey::from_generator(0),
            Err(StorageError::Constraint)
        ));
        assert!(matches!(
            IdbKey::from_generator(MAX_KEY_GENERATOR_VALUE + 1),
            Err(StorageError::Constraint)
        ));
        let mut deep = IdbKey::text("leaf");
        for _ in 0..=MAX_KEY_DEPTH {
            deep = IdbKey::Array(vec![deep]);
        }
        assert!(matches!(deep.encode(), Err(StorageError::InvalidKeyRange)));

        let mut g = Graph::new();
        let hole_arr = g.push(ValueNode::Array(vec![ArrayEntry::Hole]));
        assert!(matches!(
            convert_value_to_key(&g, hole_arr),
            Err(StorageError::InvalidKeyRange)
        ));

        let cyc = g.push(ValueNode::Array(Vec::new()));
        assert!(
            g.set(cyc, ValueNode::Array(vec![ArrayEntry::Value(cyc)]))
                .is_ok()
        );
        assert!(matches!(
            convert_value_to_key(&g, cyc),
            Err(StorageError::InvalidKeyRange)
        ));
    }

    #[test]
    fn key_path_evaluates_injects_and_multi_entry_skips_invalid() -> Result<(), StorageError> {
        let kp = IdbKeyPath::parse_single("user.id")?;
        assert!(IdbKeyPath::parse_single("a..b").is_err());
        assert!(IdbKeyPath::parse_single(".a").is_err());
        assert!(IdbKeyPath::parse_sequence(&[]).is_err());

        let mut g = Graph::new();
        let root = g.push(ValueNode::Object(Vec::new()));
        assert_eq!(kp.evaluate(&g, root)?, None);

        let generated = IdbKey::from_generator(7)?;
        kp.inject(&mut g, root, &generated)?;
        assert_eq!(kp.evaluate(&g, root)?, Some(generated));

        let tags_kp = IdbKeyPath::parse_single("tags")?;
        let good_a = g.push(ValueNode::String("rust".to_owned()));
        let bad_obj = g.push(ValueNode::Object(Vec::new()));
        let good_b = g.push(ValueNode::String("wasm".to_owned()));
        let dup_a = g.push(ValueNode::String("rust".to_owned()));
        let arr = g.push(ValueNode::Array(vec![
            ArrayEntry::Value(good_b),
            ArrayEntry::Value(bad_obj),
            ArrayEntry::Value(good_a),
            ArrayEntry::Hole,
            ArrayEntry::Value(dup_a),
        ]));
        let rec = g.push(ValueNode::Object(vec![("tags".to_owned(), arr)]));
        let keys = tags_kp.evaluate_multi_entry(&g, rec)?;
        assert_eq!(keys, vec![IdbKey::text("rust"), IdbKey::text("wasm")]);
        assert_eq!(IdbKey::number(4.9)?.advance_generator(1), 5);
        assert_eq!(IdbKey::number(2.0)?.advance_generator(5), 5);
        Ok(())
    }
    #[test]
    fn shared_array_values_have_a_bounded_key_expansion() -> Result<(), StorageError> {
        let mut graph = Graph::new();
        let leaf = graph.push(ValueNode::Number(0.0_f64.to_bits()));
        let mut shared = leaf;
        for _ in 0..18 {
            shared = graph.push(ValueNode::Array(vec![
                ArrayEntry::Value(shared),
                ArrayEntry::Value(shared),
            ]));
        }
        let root = graph.push(ValueNode::Object(vec![("v".to_owned(), shared)]));
        let path = IdbKeyPath::parse_single("v")?;
        assert_eq!(
            path.evaluate(&graph, root).err(),
            Some(StorageError::InvalidKeyRange)
        );
        // A normal small array key still converts.
        let mut small = Graph::new();
        let a = small.push(ValueNode::Number(1.0_f64.to_bits()));
        let b = small.push(ValueNode::Number(2.0_f64.to_bits()));
        let arr = small.push(ValueNode::Array(vec![
            ArrayEntry::Value(a),
            ArrayEntry::Value(b),
        ]));
        let root = small.push(ValueNode::Object(vec![("v".to_owned(), arr)]));
        assert_eq!(
            path.evaluate(&small, root)?,
            Some(IdbKey::array(vec![
                IdbKey::number(1.0)?,
                IdbKey::number(2.0)?
            ])?)
        );
        Ok(())
    }
}
