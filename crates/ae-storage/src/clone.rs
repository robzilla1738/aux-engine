//! HTML structured clone.
//!
//! Spec: WHATWG HTML, safe passing of structured data. Primitives copy by
//! value. Objects, arrays, maps, sets, views, and buffers are memoized so a
//! cycle or a shared `ArrayBuffer` stays one object. A detached buffer, a
//! non-transferable value, or a duplicated transfer throws. Transfer detaches
//! the source buffer before the walk, including when a later value cannot be
//! cloned.
//!
//! Symbol keys are not represented. `IndexedDB` structured records are the
//! serialization of this graph.

use std::collections::{HashMap, HashSet};

/// Index of one value in a [`Graph`].
pub type NodeId = u32;

/// Why structured clone rejected a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloneError {
    /// The value is not structured-cloneable, or the transfer list is invalid.
    DataClone,
    /// Bytes are not a structured-clone record.
    Corrupt,
}

/// A value that structured clone always rejects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UncloneableKind {
    /// A function.
    Function,
    /// A symbol.
    Symbol,
    /// A `WeakMap`.
    WeakMap,
    /// A `WeakSet`.
    WeakSet,
    /// A proxy.
    Proxy,
    /// A promise.
    Promise,
    /// A `SharedArrayBuffer`.
    SharedArrayBuffer,
    /// A DOM node.
    DomNode,
}

/// Element type of a cloned typed array.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypedArrayKind {
    /// `Uint8Array`.
    Uint8,
    /// `Uint8ClampedArray`.
    Uint8Clamped,
    /// `Int8Array`.
    Int8,
    /// `Uint16Array`.
    Uint16,
    /// `Int16Array`.
    Int16,
    /// `Uint32Array`.
    Uint32,
    /// `Int32Array`.
    Int32,
    /// `Float32Array`.
    Float32,
    /// `BigUint64Array`.
    BigUint64,
    /// `BigInt64Array`.
    BigInt64,
    /// `Float64Array`.
    Float64,
}

impl TypedArrayKind {
    const fn element_size(self) -> u32 {
        match self {
            Self::Uint8 | Self::Uint8Clamped | Self::Int8 => 1,
            Self::Uint16 | Self::Int16 => 2,
            Self::Uint32 | Self::Int32 | Self::Float32 => 4,
            Self::BigUint64 | Self::BigInt64 | Self::Float64 => 8,
        }
    }

    fn from_tag(tag: u8) -> Option<Self> {
        Some(match tag {
            1 => Self::Uint8,
            2 => Self::Uint8Clamped,
            3 => Self::Int8,
            4 => Self::Uint16,
            5 => Self::Int16,
            6 => Self::Uint32,
            7 => Self::Int32,
            8 => Self::Float32,
            9 => Self::BigUint64,
            10 => Self::BigInt64,
            11 => Self::Float64,
            _ => return None,
        })
    }

    const fn tag(self) -> u8 {
        match self {
            Self::Uint8 => 1,
            Self::Uint8Clamped => 2,
            Self::Int8 => 3,
            Self::Uint16 => 4,
            Self::Int16 => 5,
            Self::Uint32 => 6,
            Self::Int32 => 7,
            Self::Float32 => 8,
            Self::BigUint64 => 9,
            Self::BigInt64 => 10,
            Self::Float64 => 11,
        }
    }
}

/// One array element. A hole is an index with no own property.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArrayEntry {
    /// No own property at this index.
    Hole,
    /// An own property.
    Value(NodeId),
}

/// One structured value. Object identity is the [`NodeId`], not this payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValueNode {
    /// `undefined`.
    Undefined,
    /// `null`.
    Null,
    /// A boolean primitive.
    Boolean(bool),
    /// IEEE-754 bits of a number primitive, including `NaN` and `-0`.
    Number(u64),
    /// Canonical decimal `BigInt` primitive.
    BigInt(String),
    /// A string primitive.
    String(String),
    /// A string primitive with a lone surrogate, as its code units.
    Utf16(Vec<u16>),
    /// A `Boolean` object.
    BooleanObject(bool),
    /// A `Number` object, as IEEE-754 bits.
    NumberObject(u64),
    /// A `BigInt` object.
    BigIntObject(String),
    /// A `String` object.
    StringObject(String),
    /// A `Date` time value, as IEEE-754 bits.
    Date(u64),
    /// A `RegExp`.
    RegExp {
        /// Pattern source.
        source: String,
        /// Flag characters, each at most once.
        flags: String,
    },
    /// An `Error` object. `cause` is cloned when present.
    Error {
        /// `name`.
        name: String,
        /// `message`.
        message: String,
        /// `cause`, when the object has that own property.
        cause: Option<NodeId>,
    },
    /// An `Array`, including holes.
    Array(Vec<ArrayEntry>),
    /// An ordinary object. Keys are own enumerable string keys, in order.
    Object(Vec<(String, NodeId)>),
    /// A `Map`, in insertion order.
    Map(Vec<(NodeId, NodeId)>),
    /// A `Set`, in insertion order.
    Set(Vec<NodeId>),
    /// An object that is not a plain one, with own properties added to it: what
    /// writing a generated key into a `Blob` or a typed array leaves. A
    /// structured clone never makes one.
    Expando {
        /// The object itself.
        base: NodeId,
        /// The added properties.
        props: Vec<(String, NodeId)>,
    },
    /// A `Blob`, or a `File` when `file` is present.
    Blob {
        /// Contents.
        bytes: Vec<u8>,
        /// `type`.
        mime: String,
        /// A `File`'s `name` and `lastModified` (IEEE-754 bits).
        file: Option<(String, u64)>,
    },
    /// An `ArrayBuffer`.
    ArrayBuffer {
        /// Buffer bytes. Empty when detached.
        bytes: Vec<u8>,
        /// The buffer has been detached.
        detached: bool,
    },
    /// A typed array viewing `buffer`.
    TypedArray {
        /// Element type.
        kind: TypedArrayKind,
        /// The viewed buffer.
        buffer: NodeId,
        /// Start of the view, in bytes.
        byte_offset: u32,
        /// Length of the view, in bytes.
        byte_length: u32,
    },
    /// A `DataView`.
    DataView {
        /// The viewed buffer.
        buffer: NodeId,
        /// Start of the view, in bytes.
        byte_offset: u32,
        /// Length of the view, in bytes.
        byte_length: u32,
    },
    /// A value structured clone rejects.
    Uncloneable(UncloneableKind),
}

/// An object graph. Edges are [`NodeId`]s.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Graph {
    nodes: Vec<ValueNode>,
}

impl Graph {
    /// An empty graph.
    #[must_use]
    pub fn new() -> Self {
        Self { nodes: Vec::new() }
    }

    /// Appends `node` and returns its id.
    pub fn push(&mut self, node: ValueNode) -> NodeId {
        let id = u32::try_from(self.nodes.len()).unwrap_or(u32::MAX);
        self.nodes.push(node);
        id
    }

    /// The value at `id`.
    #[must_use]
    pub fn get(&self, id: NodeId) -> Option<&ValueNode> {
        self.nodes.get(usize::try_from(id).ok()?)
    }

    /// The object at `id` without the properties added to it.
    #[must_use]
    pub fn base(&self, id: NodeId) -> Option<&ValueNode> {
        match self.get(id)? {
            ValueNode::Expando { base, .. } => self.get(*base),
            node => Some(node),
        }
    }

    fn get_mut(&mut self, id: NodeId) -> Option<&mut ValueNode> {
        self.nodes.get_mut(usize::try_from(id).ok()?)
    }

    /// Replaces the value at `id`.
    ///
    /// # Errors
    /// Returns [`CloneError::DataClone`] when `id` is not in the graph.
    pub fn set(&mut self, id: NodeId, node: ValueNode) -> Result<(), CloneError> {
        let slot = self
            .nodes
            .get_mut(usize::try_from(id).map_err(|_| CloneError::DataClone)?)
            .ok_or(CloneError::DataClone)?;
        *slot = node;
        Ok(())
    }
}

/// Clones `root` from `source`.
///
/// `transfer` moves those `ArrayBuffer`s into the clone and detaches them on
/// `source`. Validation of the transfer list happens before any buffer is detached.
///
/// # Errors
/// Returns [`CloneError::DataClone`] when the value or transfer list cannot be cloned.
pub fn structured_clone(
    source: &mut Graph,
    root: NodeId,
    transfer: &[NodeId],
) -> Result<(Graph, NodeId), CloneError> {
    let mut seen = HashSet::new();
    let mut moved = Vec::new();
    for id in transfer {
        if !seen.insert(*id) {
            return Err(CloneError::DataClone);
        }
        match source.get(*id) {
            Some(ValueNode::ArrayBuffer {
                detached: false,
                bytes,
            }) => moved.push((*id, bytes.clone())),
            _ => return Err(CloneError::DataClone),
        }
    }
    for id in &seen {
        if let Some(node) = source.get_mut(*id) {
            *node = ValueNode::ArrayBuffer {
                bytes: Vec::new(),
                detached: true,
            };
        }
    }
    let mut output = Graph::new();
    let mut transferred = HashMap::new();
    for (id, bytes) in moved {
        let cloned = output.push(ValueNode::ArrayBuffer {
            bytes,
            detached: false,
        });
        transferred.insert(id, cloned);
    }
    let mut cloner = Cloner {
        source,
        output,
        memory: HashMap::new(),
        transferred,
    };
    let cloned_root = cloner.clone_id(root)?;
    Ok((cloner.output, cloned_root))
}

struct Cloner<'a> {
    source: &'a Graph,
    output: Graph,
    memory: HashMap<NodeId, NodeId>,
    transferred: HashMap<NodeId, NodeId>,
}

impl Cloner<'_> {
    fn clone_id(&mut self, id: NodeId) -> Result<NodeId, CloneError> {
        if let Some(cloned) = self.memory.get(&id) {
            return Ok(*cloned);
        }
        if let Some(cloned) = self.transferred.get(&id).copied() {
            self.memory.insert(id, cloned);
            return Ok(cloned);
        }
        let node = self.source.get(id).ok_or(CloneError::DataClone)?.clone();
        if let ValueNode::BigInt(value) = &node {
            require_bigint(value)?;
        }
        if !is_object(&node) {
            return Ok(self.output.push(node));
        }
        let placeholder = self.output.push(ValueNode::Null);
        self.memory.insert(id, placeholder);
        let filled = self.fill(node)?;
        self.output.set(placeholder, filled)?;
        Ok(placeholder)
    }

    fn fill(&mut self, node: ValueNode) -> Result<ValueNode, CloneError> {
        Ok(match node {
            ValueNode::BooleanObject(value) => ValueNode::BooleanObject(value),
            ValueNode::NumberObject(bits) => ValueNode::NumberObject(bits),
            ValueNode::BigIntObject(value) => {
                require_bigint(&value)?;
                ValueNode::BigIntObject(value)
            }
            ValueNode::StringObject(value) => ValueNode::StringObject(value),
            ValueNode::Date(bits) => ValueNode::Date(bits),
            ValueNode::RegExp { source, flags } => {
                require_flags(&flags)?;
                ValueNode::RegExp { source, flags }
            }
            ValueNode::Error {
                name,
                message,
                cause,
            } => ValueNode::Error {
                name,
                message,
                cause: cause.map(|cause| self.clone_id(cause)).transpose()?,
            },
            ValueNode::Array(entries) => self.clone_array(entries)?,
            ValueNode::Object(properties) => self.clone_object(properties)?,
            ValueNode::Map(entries) => self.clone_map(entries)?,
            ValueNode::Set(values) => self.clone_set(values)?,
            ValueNode::Blob { bytes, mime, file } => ValueNode::Blob { bytes, mime, file },
            ValueNode::ArrayBuffer { bytes, detached } => {
                if detached {
                    return Err(CloneError::DataClone);
                }
                ValueNode::ArrayBuffer {
                    bytes,
                    detached: false,
                }
            }
            ValueNode::TypedArray {
                kind,
                buffer,
                byte_offset,
                byte_length,
            } => {
                let buffer = self.clone_id(buffer)?;
                require_view(
                    &self.output,
                    buffer,
                    byte_offset,
                    byte_length,
                    kind.element_size(),
                )?;
                ValueNode::TypedArray {
                    kind,
                    buffer,
                    byte_offset,
                    byte_length,
                }
            }
            ValueNode::DataView {
                buffer,
                byte_offset,
                byte_length,
            } => {
                let buffer = self.clone_id(buffer)?;
                require_view(&self.output, buffer, byte_offset, byte_length, 1)?;
                ValueNode::DataView {
                    buffer,
                    byte_offset,
                    byte_length,
                }
            }
            _ => return Err(CloneError::DataClone),
        })
    }

    fn clone_array(&mut self, entries: Vec<ArrayEntry>) -> Result<ValueNode, CloneError> {
        let mut cloned = Vec::with_capacity(entries.len());
        for entry in entries {
            cloned.push(match entry {
                ArrayEntry::Hole => ArrayEntry::Hole,
                ArrayEntry::Value(value) => ArrayEntry::Value(self.clone_id(value)?),
            });
        }
        Ok(ValueNode::Array(cloned))
    }

    fn clone_object(&mut self, properties: Vec<(String, NodeId)>) -> Result<ValueNode, CloneError> {
        let mut cloned = Vec::with_capacity(properties.len());
        for (key, value) in properties {
            cloned.push((key, self.clone_id(value)?));
        }
        Ok(ValueNode::Object(cloned))
    }

    fn clone_map(&mut self, entries: Vec<(NodeId, NodeId)>) -> Result<ValueNode, CloneError> {
        let mut cloned = Vec::with_capacity(entries.len());
        for (key, value) in entries {
            cloned.push((self.clone_id(key)?, self.clone_id(value)?));
        }
        Ok(ValueNode::Map(cloned))
    }

    fn clone_set(&mut self, values: Vec<NodeId>) -> Result<ValueNode, CloneError> {
        let mut cloned = Vec::with_capacity(values.len());
        for value in values {
            cloned.push(self.clone_id(value)?);
        }
        Ok(ValueNode::Set(cloned))
    }
}

fn is_object(node: &ValueNode) -> bool {
    !matches!(
        node,
        ValueNode::Undefined
            | ValueNode::Null
            | ValueNode::Boolean(_)
            | ValueNode::Number(_)
            | ValueNode::BigInt(_)
            | ValueNode::String(_)
            | ValueNode::Utf16(_)
    )
}

fn require_bigint(value: &str) -> Result<(), CloneError> {
    let digits = value.strip_prefix('-').unwrap_or(value);
    let canonical = !digits.is_empty()
        && digits.bytes().all(|byte| byte.is_ascii_digit())
        && (digits.len() == 1 || !digits.starts_with('0'))
        && value != "-0";
    if canonical {
        Ok(())
    } else {
        Err(CloneError::DataClone)
    }
}

fn require_flags(flags: &str) -> Result<(), CloneError> {
    let mut seen = [false; 8];
    for flag in flags.chars() {
        let index = match flag {
            'd' => 0,
            'g' => 1,
            'i' => 2,
            'm' => 3,
            's' => 4,
            'u' => 5,
            'v' => 6,
            'y' => 7,
            _ => return Err(CloneError::DataClone),
        };
        if seen[index] {
            return Err(CloneError::DataClone);
        }
        seen[index] = true;
    }
    Ok(())
}

fn require_view(
    graph: &Graph,
    buffer: NodeId,
    byte_offset: u32,
    byte_length: u32,
    element_size: u32,
) -> Result<(), CloneError> {
    let Some(ValueNode::ArrayBuffer {
        bytes,
        detached: false,
    }) = graph.base(buffer)
    else {
        return Err(CloneError::DataClone);
    };
    let end = byte_offset
        .checked_add(byte_length)
        .ok_or(CloneError::DataClone)?;
    if u32::try_from(bytes.len()).map_err(|_| CloneError::DataClone)? < end {
        return Err(CloneError::DataClone);
    }
    if !byte_offset.is_multiple_of(element_size) || !byte_length.is_multiple_of(element_size) {
        return Err(CloneError::DataClone);
    }
    Ok(())
}

const VERSION: u8 = 1;
const UNDEFINED: u8 = 1;
const NULL: u8 = 2;
const BOOLEAN: u8 = 3;
const NUMBER: u8 = 4;
const BIGINT: u8 = 5;
const STRING: u8 = 6;
const BOOLEAN_OBJECT: u8 = 7;
const NUMBER_OBJECT: u8 = 8;
const BIGINT_OBJECT: u8 = 9;
const STRING_OBJECT: u8 = 10;
const DATE: u8 = 11;
const REGEXP: u8 = 12;
const ERROR: u8 = 13;
const ARRAY: u8 = 14;
const OBJECT: u8 = 15;
const MAP: u8 = 16;
const SET: u8 = 17;
const ARRAY_BUFFER: u8 = 18;
const TYPED_ARRAY: u8 = 19;
const DATA_VIEW: u8 = 20;
const BACKREF: u8 = 21;
const HOLE: u8 = 22;
const BLOB: u8 = 23;
const UTF16: u8 = 24;
const EXPANDO: u8 = 25;

/// Serializes `root` for an `IndexedDB` record.
///
/// # Errors
/// Returns [`CloneError::DataClone`] when the graph cannot be cloned.
pub fn serialize(graph: &Graph, root: NodeId) -> Result<Vec<u8>, CloneError> {
    let mut out = vec![VERSION];
    let mut seen = HashMap::new();
    let mut next = 0u32;
    write_value(&mut out, graph, root, &mut seen, &mut next)?;
    Ok(out)
}

/// Reads a record produced by [`serialize`].
///
/// # Errors
/// Returns [`CloneError::Corrupt`] when `bytes` is not that record.
pub fn deserialize(bytes: &[u8]) -> Result<(Graph, NodeId), CloneError> {
    if bytes.first() != Some(&VERSION) {
        return Err(CloneError::Corrupt);
    }
    let mut cursor = Cursor { bytes, index: 1 };
    let mut graph = Graph::new();
    let mut objects = Vec::new();
    let root = read_value(&mut cursor, &mut graph, &mut objects)?;
    if cursor.index != cursor.bytes.len() {
        return Err(CloneError::Corrupt);
    }
    Ok((graph, root))
}

struct Cursor<'a> {
    bytes: &'a [u8],
    index: usize,
}

fn write_value(
    out: &mut Vec<u8>,
    graph: &Graph,
    id: NodeId,
    seen: &mut HashMap<NodeId, u32>,
    next: &mut u32,
) -> Result<(), CloneError> {
    if ae_base::stack::exhausted() {
        return Err(CloneError::DataClone);
    }
    let node = graph.get(id).ok_or(CloneError::DataClone)?;
    if !is_object(node) {
        return write_primitive(out, node);
    }
    if let Some(index) = seen.get(&id) {
        out.push(BACKREF);
        write_u32(out, *index);
        return Ok(());
    }
    let index = *next;
    *next = next.checked_add(1).ok_or(CloneError::DataClone)?;
    seen.insert(id, index);
    match node.clone() {
        ValueNode::BooleanObject(value) => {
            out.push(BOOLEAN_OBJECT);
            out.push(u8::from(value));
        }
        ValueNode::NumberObject(bits) => {
            out.push(NUMBER_OBJECT);
            write_u64(out, bits);
        }
        ValueNode::BigIntObject(value) => {
            require_bigint(&value)?;
            out.push(BIGINT_OBJECT);
            write_text(out, &value)?;
        }
        ValueNode::StringObject(value) => {
            out.push(STRING_OBJECT);
            write_text(out, &value)?;
        }
        ValueNode::Date(bits) => {
            out.push(DATE);
            write_u64(out, bits);
        }
        ValueNode::RegExp { source, flags } => {
            require_flags(&flags)?;
            out.push(REGEXP);
            write_text(out, &source)?;
            write_text(out, &flags)?;
        }
        ValueNode::Error {
            name,
            message,
            cause,
        } => write_error(out, graph, [&name, &message], cause, seen, next)?,
        ValueNode::Array(entries) => write_array(out, graph, &entries, seen, next)?,
        ValueNode::Object(properties) => write_object(out, graph, &properties, seen, next)?,
        ValueNode::Map(entries) => write_map(out, graph, &entries, seen, next)?,
        ValueNode::Set(values) => write_set(out, graph, &values, seen, next)?,
        ValueNode::Expando { base, props } => {
            out.push(EXPANDO);
            write_value(out, graph, base, seen, next)?;
            write_properties(out, graph, &props, seen, next)?;
        }
        ValueNode::Blob { bytes, mime, file } => write_blob(out, &bytes, &mime, file.as_ref())?,
        ValueNode::ArrayBuffer { bytes, detached } => {
            if detached {
                return Err(CloneError::DataClone);
            }
            out.push(ARRAY_BUFFER);
            write_bytes(out, &bytes)?;
        }
        ValueNode::TypedArray {
            kind,
            buffer,
            byte_offset,
            byte_length,
        } => {
            out.push(TYPED_ARRAY);
            out.push(kind.tag());
            write_u32(out, byte_offset);
            write_u32(out, byte_length);
            write_value(out, graph, buffer, seen, next)?;
            require_view(graph, buffer, byte_offset, byte_length, kind.element_size())?;
        }
        ValueNode::DataView {
            buffer,
            byte_offset,
            byte_length,
        } => {
            out.push(DATA_VIEW);
            write_u32(out, byte_offset);
            write_u32(out, byte_length);
            write_value(out, graph, buffer, seen, next)?;
            require_view(graph, buffer, byte_offset, byte_length, 1)?;
        }
        _ => return Err(CloneError::DataClone),
    }
    Ok(())
}

fn write_error(
    out: &mut Vec<u8>,
    graph: &Graph,
    name_and_message: [&str; 2],
    cause: Option<NodeId>,
    seen: &mut HashMap<NodeId, u32>,
    next: &mut u32,
) -> Result<(), CloneError> {
    out.push(ERROR);
    for text in name_and_message {
        write_text(out, text)?;
    }
    out.push(u8::from(cause.is_some()));
    match cause {
        None => Ok(()),
        Some(cause) => write_value(out, graph, cause, seen, next),
    }
}

fn write_blob(
    out: &mut Vec<u8>,
    bytes: &[u8],
    mime: &str,
    file: Option<&(String, u64)>,
) -> Result<(), CloneError> {
    out.push(BLOB);
    write_bytes(out, bytes)?;
    write_text(out, mime)?;
    out.push(u8::from(file.is_some()));
    if let Some((name, last_modified)) = file {
        write_text(out, name)?;
        write_u64(out, *last_modified);
    }
    Ok(())
}

fn read_units(cursor: &mut Cursor<'_>) -> Result<Vec<u16>, CloneError> {
    let bytes = cursor.blob()?;
    let (pairs, odd) = bytes.as_chunks::<2>();
    if !odd.is_empty() {
        return Err(CloneError::Corrupt);
    }
    Ok(pairs.iter().map(|pair| u16::from_le_bytes(*pair)).collect())
}

fn read_blob(cursor: &mut Cursor<'_>) -> Result<ValueNode, CloneError> {
    let bytes = cursor.blob()?;
    let mime = cursor.text()?;
    let file = match cursor.byte()? {
        0 => None,
        1 => Some((cursor.text()?, cursor.u64()?)),
        _ => return Err(CloneError::Corrupt),
    };
    Ok(ValueNode::Blob { bytes, mime, file })
}

fn write_array(
    out: &mut Vec<u8>,
    graph: &Graph,
    entries: &[ArrayEntry],
    seen: &mut HashMap<NodeId, u32>,
    next: &mut u32,
) -> Result<(), CloneError> {
    out.push(ARRAY);
    write_u32(
        out,
        u32::try_from(entries.len()).map_err(|_| CloneError::DataClone)?,
    );
    for entry in entries {
        match entry {
            ArrayEntry::Hole => out.push(HOLE),
            ArrayEntry::Value(value) => {
                out.push(1);
                write_value(out, graph, *value, seen, next)?;
            }
        }
    }
    Ok(())
}

fn write_object(
    out: &mut Vec<u8>,
    graph: &Graph,
    properties: &[(String, NodeId)],
    seen: &mut HashMap<NodeId, u32>,
    next: &mut u32,
) -> Result<(), CloneError> {
    out.push(OBJECT);
    write_properties(out, graph, properties, seen, next)
}

fn write_properties(
    out: &mut Vec<u8>,
    graph: &Graph,
    properties: &[(String, NodeId)],
    seen: &mut HashMap<NodeId, u32>,
    next: &mut u32,
) -> Result<(), CloneError> {
    write_u32(
        out,
        u32::try_from(properties.len()).map_err(|_| CloneError::DataClone)?,
    );
    for (key, value) in properties {
        write_text(out, key)?;
        write_value(out, graph, *value, seen, next)?;
    }
    Ok(())
}

fn write_map(
    out: &mut Vec<u8>,
    graph: &Graph,
    entries: &[(NodeId, NodeId)],
    seen: &mut HashMap<NodeId, u32>,
    next: &mut u32,
) -> Result<(), CloneError> {
    out.push(MAP);
    write_u32(
        out,
        u32::try_from(entries.len()).map_err(|_| CloneError::DataClone)?,
    );
    for (key, value) in entries {
        write_value(out, graph, *key, seen, next)?;
        write_value(out, graph, *value, seen, next)?;
    }
    Ok(())
}

fn write_set(
    out: &mut Vec<u8>,
    graph: &Graph,
    values: &[NodeId],
    seen: &mut HashMap<NodeId, u32>,
    next: &mut u32,
) -> Result<(), CloneError> {
    out.push(SET);
    write_u32(
        out,
        u32::try_from(values.len()).map_err(|_| CloneError::DataClone)?,
    );
    for value in values {
        write_value(out, graph, *value, seen, next)?;
    }
    Ok(())
}

fn write_primitive(out: &mut Vec<u8>, node: &ValueNode) -> Result<(), CloneError> {
    match node {
        ValueNode::Undefined => out.push(UNDEFINED),
        ValueNode::Null => out.push(NULL),
        ValueNode::Boolean(value) => {
            out.push(BOOLEAN);
            out.push(u8::from(*value));
        }
        ValueNode::Number(bits) => {
            out.push(NUMBER);
            write_u64(out, *bits);
        }
        ValueNode::BigInt(value) => {
            require_bigint(value)?;
            out.push(BIGINT);
            write_text(out, value)?;
        }
        ValueNode::String(value) => {
            out.push(STRING);
            write_text(out, value)?;
        }
        ValueNode::Utf16(units) => {
            out.push(UTF16);
            let bytes: Vec<u8> = units.iter().flat_map(|unit| unit.to_le_bytes()).collect();
            write_bytes(out, &bytes)?;
        }
        _ => return Err(CloneError::DataClone),
    }
    Ok(())
}

fn read_value(
    cursor: &mut Cursor<'_>,
    graph: &mut Graph,
    objects: &mut Vec<NodeId>,
) -> Result<NodeId, CloneError> {
    // The bytes decide the nesting: stop before the stack does.
    if ae_base::stack::exhausted() {
        return Err(CloneError::Corrupt);
    }
    let tag = cursor.byte()?;
    if tag == BACKREF {
        let index = usize::try_from(cursor.u32()?).map_err(|_| CloneError::Corrupt)?;
        return objects.get(index).copied().ok_or(CloneError::Corrupt);
    }
    if tag == HOLE {
        return Err(CloneError::Corrupt);
    }
    let primitive = match tag {
        UNDEFINED => Some(ValueNode::Undefined),
        NULL => Some(ValueNode::Null),
        BOOLEAN => Some(ValueNode::Boolean(cursor.byte()? == 1)),
        NUMBER => Some(ValueNode::Number(cursor.u64()?)),
        BIGINT => {
            let value = cursor.text()?;
            require_bigint(&value)?;
            Some(ValueNode::BigInt(value))
        }
        STRING => Some(ValueNode::String(cursor.text()?)),
        UTF16 => Some(ValueNode::Utf16(read_units(cursor)?)),
        _ => None,
    };
    if let Some(node) = primitive {
        return Ok(graph.push(node));
    }
    let id = graph.push(ValueNode::Null);
    objects.push(id);
    let node = match tag {
        BOOLEAN_OBJECT => ValueNode::BooleanObject(cursor.byte()? == 1),
        NUMBER_OBJECT => ValueNode::NumberObject(cursor.u64()?),
        BIGINT_OBJECT => {
            let value = cursor.text()?;
            require_bigint(&value)?;
            ValueNode::BigIntObject(value)
        }
        STRING_OBJECT => ValueNode::StringObject(cursor.text()?),
        DATE => ValueNode::Date(cursor.u64()?),
        REGEXP => {
            let source = cursor.text()?;
            let flags = cursor.text()?;
            require_flags(&flags)?;
            ValueNode::RegExp { source, flags }
        }
        ERROR => {
            let name = cursor.text()?;
            let message = cursor.text()?;
            let cause = match cursor.byte()? {
                0 => None,
                1 => Some(read_value(cursor, graph, objects)?),
                _ => return Err(CloneError::Corrupt),
            };
            ValueNode::Error {
                name,
                message,
                cause,
            }
        }
        ARRAY | OBJECT | MAP | SET => read_collection(tag, cursor, graph, objects)?,
        EXPANDO => read_expando(cursor, graph, objects)?,
        BLOB => read_blob(cursor)?,
        ARRAY_BUFFER => {
            let bytes = cursor.blob()?;
            ValueNode::ArrayBuffer {
                bytes,
                detached: false,
            }
        }
        TYPED_ARRAY => {
            let kind = TypedArrayKind::from_tag(cursor.byte()?).ok_or(CloneError::Corrupt)?;
            let byte_offset = cursor.u32()?;
            let byte_length = cursor.u32()?;
            let buffer = read_value(cursor, graph, objects)?;
            require_view(graph, buffer, byte_offset, byte_length, kind.element_size())
                .map_err(|_| CloneError::Corrupt)?;
            ValueNode::TypedArray {
                kind,
                buffer,
                byte_offset,
                byte_length,
            }
        }
        DATA_VIEW => {
            let byte_offset = cursor.u32()?;
            let byte_length = cursor.u32()?;
            let buffer = read_value(cursor, graph, objects)?;
            require_view(graph, buffer, byte_offset, byte_length, 1)
                .map_err(|_| CloneError::Corrupt)?;
            ValueNode::DataView {
                buffer,
                byte_offset,
                byte_length,
            }
        }
        _ => return Err(CloneError::Corrupt),
    };
    graph.set(id, node)?;
    Ok(id)
}

fn read_properties(
    len: u32,
    cursor: &mut Cursor<'_>,
    graph: &mut Graph,
    objects: &mut Vec<NodeId>,
) -> Result<Vec<(String, NodeId)>, CloneError> {
    let mut properties = Vec::new();
    for _ in 0..len {
        properties.push((cursor.text()?, read_value(cursor, graph, objects)?));
    }
    Ok(properties)
}

fn read_expando(
    cursor: &mut Cursor<'_>,
    graph: &mut Graph,
    objects: &mut Vec<NodeId>,
) -> Result<ValueNode, CloneError> {
    let base = read_value(cursor, graph, objects)?;
    // Properties go onto an object, and only once.
    if !graph.get(base).is_some_and(is_object)
        || matches!(graph.get(base), Some(ValueNode::Expando { .. }))
    {
        return Err(CloneError::Corrupt);
    }
    let len = cursor.u32()?;
    Ok(ValueNode::Expando {
        base,
        props: read_properties(len, cursor, graph, objects)?,
    })
}

fn read_collection(
    tag: u8,
    cursor: &mut Cursor<'_>,
    graph: &mut Graph,
    objects: &mut Vec<NodeId>,
) -> Result<ValueNode, CloneError> {
    let len = cursor.u32()?;
    Ok(match tag {
        ARRAY => {
            let mut entries = Vec::new();
            for _ in 0..len {
                match cursor.byte()? {
                    HOLE => entries.push(ArrayEntry::Hole),
                    1 => entries.push(ArrayEntry::Value(read_value(cursor, graph, objects)?)),
                    _ => return Err(CloneError::Corrupt),
                }
            }
            ValueNode::Array(entries)
        }
        OBJECT => ValueNode::Object(read_properties(len, cursor, graph, objects)?),
        MAP => {
            let mut entries = Vec::new();
            for _ in 0..len {
                let key = read_value(cursor, graph, objects)?;
                entries.push((key, read_value(cursor, graph, objects)?));
            }
            ValueNode::Map(entries)
        }
        SET => {
            let mut values = Vec::new();
            for _ in 0..len {
                values.push(read_value(cursor, graph, objects)?);
            }
            ValueNode::Set(values)
        }
        _ => return Err(CloneError::Corrupt),
    })
}

impl Cursor<'_> {
    fn byte(&mut self) -> Result<u8, CloneError> {
        let byte = *self.bytes.get(self.index).ok_or(CloneError::Corrupt)?;
        self.index += 1;
        Ok(byte)
    }

    fn u32(&mut self) -> Result<u32, CloneError> {
        let bytes = self.take(4)?;
        Ok(u32::from_be_bytes(
            bytes.try_into().map_err(|_| CloneError::Corrupt)?,
        ))
    }

    fn u64(&mut self) -> Result<u64, CloneError> {
        let bytes = self.take(8)?;
        Ok(u64::from_be_bytes(
            bytes.try_into().map_err(|_| CloneError::Corrupt)?,
        ))
    }

    fn text(&mut self) -> Result<String, CloneError> {
        let bytes = self.blob()?;
        String::from_utf8(bytes).map_err(|_| CloneError::Corrupt)
    }

    fn blob(&mut self) -> Result<Vec<u8>, CloneError> {
        let len = usize::try_from(self.u32()?).map_err(|_| CloneError::Corrupt)?;
        Ok(self.take(len)?.to_vec())
    }

    fn take(&mut self, len: usize) -> Result<&[u8], CloneError> {
        let end = self.index.checked_add(len).ok_or(CloneError::Corrupt)?;
        let bytes = self.bytes.get(self.index..end).ok_or(CloneError::Corrupt)?;
        self.index = end;
        Ok(bytes)
    }
}

fn write_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn write_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn write_text(out: &mut Vec<u8>, value: &str) -> Result<(), CloneError> {
    write_bytes(out, value.as_bytes())
}

fn write_bytes(out: &mut Vec<u8>, bytes: &[u8]) -> Result<(), CloneError> {
    let len = u32::try_from(bytes.len()).map_err(|_| CloneError::DataClone)?;
    write_u32(out, len);
    out.extend_from_slice(bytes);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        ArrayEntry, CloneError, Graph, TypedArrayKind, UncloneableKind, ValueNode, deserialize,
        serialize, structured_clone,
    };

    #[test]
    fn a_key_written_into_a_viewed_buffer_leaves_the_view_readable()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut graph = Graph::new();
        let buffer = graph.push(ValueNode::ArrayBuffer {
            bytes: vec![7, 8],
            detached: false,
        });
        let view = graph.push(ValueNode::TypedArray {
            kind: TypedArrayKind::Uint8,
            buffer,
            byte_offset: 0,
            byte_length: 2,
        });
        let root = graph.push(ValueNode::Object(vec![
            ("b".to_owned(), buffer),
            ("v".to_owned(), view),
        ]));
        let path = crate::IdbKeyPath::parse_single("b.id")?;
        assert!(path.can_inject(&graph, root));
        path.inject(&mut graph, root, &crate::IdbKey::number(1.0)?)?;
        let bytes = serialize(&graph, root).map_err(|error| format!("{error:?}"))?;
        let (read, root) = deserialize(&bytes).map_err(|error| format!("{error:?}"))?;
        assert_eq!(
            path.evaluate(&read, root)?,
            Some(crate::IdbKey::number(1.0)?)
        );
        // Only an object takes properties, and only once.
        let forged = [super::VERSION, super::EXPANDO, super::NULL, 0, 0, 0, 0];
        assert_eq!(deserialize(&forged), Err(CloneError::Corrupt));
        Ok(())
    }

    #[test]
    fn nesting_deeper_than_the_stack_is_refused_not_overflowed() {
        // Each level is one array holding the next.
        let mut bytes = vec![super::VERSION];
        for _ in 0..1_000_000 {
            bytes.push(super::ARRAY);
            bytes.extend_from_slice(&1_u32.to_le_bytes());
            bytes.push(1);
        }
        bytes.push(super::NULL);
        assert_eq!(deserialize(&bytes), Err(CloneError::Corrupt));
    }

    fn bits(value: f64) -> u64 {
        value.to_bits()
    }

    fn same(left: &Graph, left_id: u32, right: &Graph, right_id: u32) -> bool {
        fn walk(
            left: &Graph,
            left_id: u32,
            right: &Graph,
            right_id: u32,
            seen: &mut Vec<(u32, u32)>,
        ) -> bool {
            if let Some((_, paired)) = seen.iter().find(|(id, _)| *id == left_id) {
                return *paired == right_id;
            }
            seen.push((left_id, right_id));
            match (left.get(left_id), right.get(right_id)) {
                (Some(ValueNode::Array(a)), Some(ValueNode::Array(b))) => {
                    a.len() == b.len()
                        && a.iter().zip(b).all(|(left_entry, right_entry)| {
                            match (left_entry, right_entry) {
                                (ArrayEntry::Hole, ArrayEntry::Hole) => true,
                                (ArrayEntry::Value(left_value), ArrayEntry::Value(right_value)) => {
                                    walk(left, *left_value, right, *right_value, seen)
                                }
                                _ => false,
                            }
                        })
                }
                (Some(ValueNode::Object(a)), Some(ValueNode::Object(b))) => {
                    a.len() == b.len()
                        && a.iter().zip(b).all(
                            |((left_key, left_value), (right_key, right_value))| {
                                left_key == right_key
                                    && walk(left, *left_value, right, *right_value, seen)
                            },
                        )
                }
                (
                    Some(ValueNode::TypedArray {
                        kind: left_kind,
                        buffer: left_buffer,
                        byte_offset: left_offset,
                        byte_length: left_length,
                    }),
                    Some(ValueNode::TypedArray {
                        kind: right_kind,
                        buffer: right_buffer,
                        byte_offset: right_offset,
                        byte_length: right_length,
                    }),
                ) => {
                    left_kind == right_kind
                        && left_offset == right_offset
                        && left_length == right_length
                        && walk(left, *left_buffer, right, *right_buffer, seen)
                }
                (Some(left_node), Some(right_node)) => left_node == right_node,
                _ => false,
            }
        }
        walk(left, left_id, right, right_id, &mut Vec::new())
    }

    #[test]
    fn primitives_keep_negative_zero_nan_and_bigint() -> Result<(), CloneError> {
        let mut graph = Graph::new();
        let root = graph.push(ValueNode::Number(bits(-0.0)));
        let (cloned, cloned_root) = structured_clone(&mut graph, root, &[])?;
        assert_eq!(
            cloned.get(cloned_root),
            Some(&ValueNode::Number(bits(-0.0)))
        );
        let nan = f64::from_bits(0x7ff8_0000_0000_1234);
        let mut graph = Graph::new();
        let root = graph.push(ValueNode::Number(nan.to_bits()));
        let bytes = serialize(&graph, root)?;
        let (decoded, decoded_root) = deserialize(&bytes)?;
        assert_eq!(
            decoded.get(decoded_root),
            Some(&ValueNode::Number(nan.to_bits()))
        );
        let mut graph = Graph::new();
        let root = graph.push(ValueNode::BigInt("-12".to_owned()));
        assert!(serialize(&graph, root).is_ok());
        let bad = graph.push(ValueNode::BigInt("-0".to_owned()));
        assert_eq!(serialize(&graph, bad), Err(CloneError::DataClone));
        Ok(())
    }

    #[test]
    fn cycles_shared_buffers_transfer_and_rejection() -> Result<(), CloneError> {
        let mut graph = Graph::new();
        let object = graph.push(ValueNode::Object(Vec::new()));
        graph.set(object, ValueNode::Object(vec![("self".to_owned(), object)]))?;
        let (cloned, cloned_root) = structured_clone(&mut graph, object, &[])?;
        let Some(ValueNode::Object(properties)) = cloned.get(cloned_root) else {
            return Err(CloneError::DataClone);
        };
        assert_eq!(properties[0].1, cloned_root);

        let mut graph = Graph::new();
        let buffer = graph.push(ValueNode::ArrayBuffer {
            bytes: vec![1, 2, 3, 4],
            detached: false,
        });
        let first = graph.push(ValueNode::TypedArray {
            kind: TypedArrayKind::Uint8,
            buffer,
            byte_offset: 0,
            byte_length: 4,
        });
        let second = graph.push(ValueNode::TypedArray {
            kind: TypedArrayKind::Uint8,
            buffer,
            byte_offset: 1,
            byte_length: 2,
        });
        let root = graph.push(ValueNode::Array(vec![
            ArrayEntry::Value(first),
            ArrayEntry::Hole,
            ArrayEntry::Value(second),
        ]));
        let bytes = serialize(&graph, root)?;
        let (decoded, decoded_root) = deserialize(&bytes)?;
        assert!(same(&graph, root, &decoded, decoded_root));
        let (cloned, cloned_root) = structured_clone(&mut graph, root, &[])?;
        let Some(ValueNode::Array(entries)) = cloned.get(cloned_root) else {
            return Err(CloneError::DataClone);
        };
        let ArrayEntry::Value(left) = entries[0] else {
            return Err(CloneError::DataClone);
        };
        let ArrayEntry::Value(right) = entries[2] else {
            return Err(CloneError::DataClone);
        };
        let Some(ValueNode::TypedArray {
            buffer: left_buffer,
            ..
        }) = cloned.get(left)
        else {
            return Err(CloneError::DataClone);
        };
        let Some(ValueNode::TypedArray {
            buffer: right_buffer,
            ..
        }) = cloned.get(right)
        else {
            return Err(CloneError::DataClone);
        };
        assert_eq!(left_buffer, right_buffer);
        Ok(())
    }

    #[test]
    fn transfer_detaches_the_source_and_rejects_duplicates() -> Result<(), CloneError> {
        let mut graph = Graph::new();
        let buffer = graph.push(ValueNode::ArrayBuffer {
            bytes: vec![1, 2, 3, 4],
            detached: false,
        });
        let (mut moved, moved_root) = structured_clone(&mut graph, buffer, &[buffer])?;
        assert_eq!(
            graph.get(buffer),
            Some(&ValueNode::ArrayBuffer {
                bytes: Vec::new(),
                detached: true
            })
        );
        assert_eq!(
            moved.get(moved_root),
            Some(&ValueNode::ArrayBuffer {
                bytes: vec![1, 2, 3, 4],
                detached: false
            })
        );
        assert_eq!(
            structured_clone(&mut graph, buffer, &[]),
            Err(CloneError::DataClone)
        );
        assert_eq!(
            structured_clone(&mut moved, moved_root, &[moved_root, moved_root]),
            Err(CloneError::DataClone)
        );
        assert!(matches!(
            moved.get(moved_root),
            Some(ValueNode::ArrayBuffer {
                detached: false,
                ..
            })
        ));

        let mut graph = Graph::new();
        let buffer = graph.push(ValueNode::ArrayBuffer {
            bytes: vec![9],
            detached: false,
        });
        let bad = graph.push(ValueNode::Uncloneable(UncloneableKind::Function));
        let root = graph.push(ValueNode::Array(vec![
            ArrayEntry::Value(buffer),
            ArrayEntry::Value(bad),
        ]));
        assert_eq!(
            structured_clone(&mut graph, root, &[buffer]),
            Err(CloneError::DataClone)
        );
        assert_eq!(
            graph.get(buffer),
            Some(&ValueNode::ArrayBuffer {
                bytes: Vec::new(),
                detached: true
            })
        );
        let mut graph = Graph::new();
        let regexp = graph.push(ValueNode::RegExp {
            source: "a".to_owned(),
            flags: "gg".to_owned(),
        });
        assert_eq!(serialize(&graph, regexp), Err(CloneError::DataClone));
        Ok(())
    }
}
