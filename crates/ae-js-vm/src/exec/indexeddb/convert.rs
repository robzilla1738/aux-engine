//! JS value conversion for W3C `IndexedDB` 3.0 keys, key paths, key ranges,
//! and structured-clone graphs.
//!
//! Spec: W3C `IndexedDB` 3.0 §2.11 (`keys`), §2.12 (`key paths`), §3.1
//! (`IDBKeyRange`), §7.1 (`convert a value to a key`), and WHATWG HTML §2.7.4
//! (`StructuredSerializeInternal`).

use std::collections::{HashMap, HashSet};

use ae_gc::{ExternalHandle, ExternalTypeTag, Gc};
use ae_storage::{
    ArrayEntry, Graph, IdbKey, IdbKeyPath, IdbKeyRange, MAX_KEY_DEPTH, NodeId, TypedArrayKind,
    ValueNode,
};

use crate::bigint::BigInt;
use crate::buffer::{
    DataBlock, EL_BIGINT64, EL_BIGUINT64, EL_FLOAT32, EL_FLOAT64, EL_INT8, EL_INT16, EL_INT32,
    EL_UINT8, EL_UINT8_CLAMPED, EL_UINT16, EL_UINT32, element_size, is_auto_length,
};
use crate::cell::{
    JsCell, KIND_ARGUMENTS, KIND_ARRAY, KIND_ARRAY_BUFFER, KIND_BIGINT, KIND_BOOL, KIND_DATA_VIEW,
    KIND_DATE, KIND_ERROR, KIND_MAP, KIND_NUMBER, KIND_ORDINARY, KIND_REGEXP, KIND_SET,
    KIND_SHARED_ARRAY_BUFFER, KIND_STRING, KIND_TYPED_ARRAY, MapEntry, Slot,
};
use crate::exec::exec_run::{fail_gc, parse_key, write_slot};
use crate::exec::{Fail, Interp, PKey, Val};

pub(super) const BRAND_KEY_RANGE: &str = "\0idb.brand.range";

/// Throws the `DataError` every unusable key and range reports.
pub(super) fn data_error<'gc>(vm: &mut Interp<'gc>, message: &str) -> Fail<'gc> {
    vm.dom_exception("DataError", message)
}

/// Encodes a key in the order-preserving form the server compares.
pub(super) fn encode_key<'gc>(vm: &mut Interp<'gc>, key: &IdbKey) -> Result<Vec<u8>, Fail<'gc>> {
    key.encode()
        .map_err(|_| data_error(vm, "value is not a valid key"))
}

/// The encoded form of a script value used as a key.
pub(super) fn js_to_encoded_key<'gc>(
    vm: &mut Interp<'gc>,
    val: Val<'gc>,
) -> Result<Vec<u8>, Fail<'gc>> {
    let key = js_to_idb_key(vm, val)?;
    encode_key(vm, &key)
}

/// The script value of an encoded key from the server.
pub(super) fn encoded_key_to_js<'gc>(
    vm: &mut Interp<'gc>,
    bytes: &[u8],
) -> Result<Val<'gc>, Fail<'gc>> {
    let key = IdbKey::decode(bytes)
        .map_err(|_| vm.dom_exception("UnknownError", "corrupt stored key"))?;
    idb_key_to_js(vm, &key)
}

/// Converts a JS value to a validated W3C `IndexedDB` 3.0 [`IdbKey`].
///
/// Spec: W3C `IndexedDB` 3.0 §7.1 ("convert a value to a key").
pub(super) fn js_to_idb_key<'gc>(vm: &mut Interp<'gc>, val: Val<'gc>) -> Result<IdbKey, Fail<'gc>> {
    let mut seen = HashSet::new();
    js_to_idb_key_inner(vm, val, 0, &mut seen)
}

fn js_to_idb_key_inner<'gc>(
    vm: &mut Interp<'gc>,
    val: Val<'gc>,
    depth: usize,
    seen: &mut HashSet<u32>,
) -> Result<IdbKey, Fail<'gc>> {
    if depth > MAX_KEY_DEPTH {
        return Err(vm.dom_exception("DataError", "key exceeds maximum nesting depth"));
    }
    if let Some(num) = vm.as_number(val) {
        return IdbKey::number(num).map_err(|_| data_error(vm, "NaN is not a valid key"));
    }
    if let Some(units) = vm.primitive_string_units(val)? {
        return Ok(IdbKey::String(units));
    }
    let Some(cell) = val.cell else {
        return Err(vm.dom_exception("DataError", "value is not a valid IndexedDB key"));
    };
    match vm.kind(cell)? {
        KIND_DATE => {
            let ms = vm.scope.get(cell).map_err(fail_gc)?.number();
            IdbKey::date(ms).map_err(|_| data_error(vm, "an invalid Date is not a valid key"))
        }
        KIND_ARRAY_BUFFER => {
            let bytes = read_array_buffer_bytes(vm, cell)?;
            Ok(IdbKey::binary(bytes))
        }
        KIND_TYPED_ARRAY | KIND_DATA_VIEW => {
            let bytes = read_view_bytes(vm, cell)?;
            Ok(IdbKey::binary(bytes))
        }
        KIND_SHARED_ARRAY_BUFFER => Err(vm.dom_exception(
            "DataError",
            "SharedArrayBuffer is not a valid IndexedDB key",
        )),
        KIND_ARRAY => {
            let raw = cell.compressed().raw();
            if !seen.insert(raw) {
                return Err(vm.dom_exception("DataError", "cyclic array is not a valid key"));
            }
            let len_f64 = vm.scope.get(cell).map_err(fail_gc)?.length();
            let len = f64_to_usize(len_f64)
                .ok_or_else(|| vm.dom_exception("DataError", "array key length exceeds limit"))?;
            let mut items = Vec::with_capacity(len.min(1024));
            for i in 0..len {
                let key =
                    u32::try_from(i).map_or_else(|_| PKey::Str(i.to_string().into()), PKey::Index);
                if vm.own_property(val, &key)?.is_none() {
                    seen.remove(&raw);
                    return Err(vm.dom_exception("DataError", "sparse array is not a valid key"));
                }
                let item_val = vm.get(val, key, val)?;
                match js_to_idb_key_inner(vm, item_val, depth + 1, seen) {
                    Ok(item) => items.push(item),
                    Err(fail) => {
                        seen.remove(&raw);
                        return Err(fail);
                    }
                }
            }
            seen.remove(&raw);
            IdbKey::array(items).map_err(|_| data_error(vm, "array key is nested too deeply"))
        }
        _ => Err(vm.dom_exception("DataError", "value is not a valid IndexedDB key")),
    }
}

/// Converts a validated [`IdbKey`] back to a JS value.
pub(super) fn idb_key_to_js<'gc>(
    vm: &mut Interp<'gc>,
    key: &IdbKey,
) -> Result<Val<'gc>, Fail<'gc>> {
    match key {
        IdbKey::Number(num) => Ok(Val::number(*num)),
        IdbKey::Date(ms) => {
            let proto = vm.date_proto;
            let time = *ms;
            let cell = vm.alloc_with(|token| {
                let mut c = JsCell::blank(KIND_DATE);
                c.set_proto(token.field(proto));
                c.set_number(time);
                c
            })?;
            Ok(Val::from_cell(cell))
        }
        IdbKey::String(units) => vm.new_string_units(units),
        IdbKey::Binary(bytes) => {
            let buf = vm.alloc_buffer(
                u64::try_from(bytes.len()).unwrap_or(u64::MAX),
                None,
                Some(bytes.clone()),
            )?;
            Ok(Val::from_cell(buf))
        }
        IdbKey::Array(items) => {
            let arr = vm.new_array()?;
            for (idx, item) in items.iter().enumerate() {
                let elem = idb_key_to_js(vm, item)?;
                let key = u32::try_from(idx)
                    .map_or_else(|_| PKey::Str(idx.to_string().into()), PKey::Index);
                vm.create_data_property_or_throw(arr, &key, elem)?;
            }
            Ok(arr)
        }
    }
}

/// Converts an optional JS `keyPath` argument (`null`/`undefined`/string/sequence).
pub(super) fn js_to_key_path<'gc>(
    vm: &mut Interp<'gc>,
    val: Val<'gc>,
) -> Result<Option<IdbKeyPath>, Fail<'gc>> {
    if vm.is_nullish(val) {
        return Ok(None);
    }
    if let Some(cell) = val.cell
        && vm.kind(cell)? == KIND_ARRAY
    {
        let len_f64 = vm.scope.get(cell).map_err(fail_gc)?.length();
        let len = f64_to_usize(len_f64)
            .ok_or_else(|| vm.dom_exception("SyntaxError", "invalid keyPath sequence"))?;
        let mut owned = Vec::with_capacity(len);
        for i in 0..len {
            let k = u32::try_from(i).map_or_else(|_| PKey::Str(i.to_string().into()), PKey::Index);
            let item = vm.get(val, k, val)?;
            owned.push(vm.to_string(item)?);
        }
        let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
        let path = IdbKeyPath::parse_sequence(&refs)
            .map_err(|_| vm.dom_exception("SyntaxError", "invalid keyPath sequence"))?;
        return Ok(Some(path));
    }
    let text = vm.to_string(val)?;
    let path = IdbKeyPath::parse_single(&text)
        .map_err(|_| vm.dom_exception("SyntaxError", "invalid keyPath"))?;
    Ok(Some(path))
}

/// Converts an [`IdbKeyPath`] to its JS value (`null`, string, or array of strings).
pub(super) fn key_path_to_js<'gc>(
    vm: &mut Interp<'gc>,
    path: Option<&IdbKeyPath>,
) -> Result<Val<'gc>, Fail<'gc>> {
    match path {
        None => Ok(Val::null()),
        Some(IdbKeyPath::Single(segs)) => vm.new_string(&segs.join(".")),
        Some(IdbKeyPath::Sequence(items)) => {
            let arr = vm.new_array()?;
            for (i, segs) in items.iter().enumerate() {
                let s = vm.new_string(&segs.join("."))?;
                let k =
                    u32::try_from(i).map_or_else(|_| PKey::Str(i.to_string().into()), PKey::Index);
                vm.create_data_property_or_throw(arr, &k, s)?;
            }
            Ok(arr)
        }
    }
}

/// Converts a JS `query` argument to an [`IdbKeyRange`] (`undefined`/`null` -> all).
pub(super) fn js_to_key_range<'gc>(
    vm: &mut Interp<'gc>,
    val: Val<'gc>,
) -> Result<IdbKeyRange, Fail<'gc>> {
    if vm.is_nullish(val) {
        return Ok(IdbKeyRange::all());
    }
    if let Some(range) = extract_key_range(vm, val)? {
        return Ok(range);
    }
    js_to_encoded_key(vm, val).map(IdbKeyRange::only)
}

/// Extracts an [`IdbKeyRange`] if `val` is a branded `IDBKeyRange` instance.
pub(super) fn extract_key_range<'gc>(
    vm: &mut Interp<'gc>,
    val: Val<'gc>,
) -> Result<Option<IdbKeyRange>, Fail<'gc>> {
    let Some(cell) = val.cell else {
        return Ok(None);
    };
    if vm.kind(cell)? != KIND_ORDINARY {
        return Ok(None);
    }
    let brand = vm.get_str(val, BRAND_KEY_RANGE)?;
    if vm.is_undefined(brand) || !vm.to_boolean(brand)? {
        return Ok(None);
    }
    let lower_val = vm.get_str(val, "\0idb.lower")?;
    let upper_val = vm.get_str(val, "\0idb.upper")?;
    let lo_val = vm.get_str(val, "\0idb.lowerOpen")?;
    let lower_open = vm.to_boolean(lo_val)?;
    let uo_val = vm.get_str(val, "\0idb.upperOpen")?;
    let upper_open = vm.to_boolean(uo_val)?;
    let lower = if vm.is_undefined(lower_val) {
        None
    } else {
        Some(js_to_encoded_key(vm, lower_val)?)
    };
    let upper = if vm.is_undefined(upper_val) {
        None
    } else {
        Some(js_to_encoded_key(vm, upper_val)?)
    };
    Ok(match (lower, upper) {
        (None, None) => Some(IdbKeyRange::all()),
        (Some(l), None) => Some(IdbKeyRange::lower_bound(l, lower_open)),
        (None, Some(u)) => Some(IdbKeyRange::upper_bound(u, upper_open)),
        (Some(l), Some(u)) => Some(
            IdbKeyRange::bound(l, u, lower_open, upper_open)
                .map_err(|_| data_error(vm, "the lower bound is above the upper bound"))?,
        ),
    })
}

/// Serializes a JS value into an [`ae_storage::Graph`].
///
/// Spec: WHATWG HTML §2.7.4 (`StructuredSerializeInternal`).
pub(super) fn js_to_graph<'gc>(
    vm: &mut Interp<'gc>,
    val: Val<'gc>,
) -> Result<(Graph, NodeId), Fail<'gc>> {
    let mut graph = Graph::new();
    let mut memo = HashMap::new();
    let root = serialize_val(vm, val, &mut graph, &mut memo)?;
    Ok((graph, root))
}

#[allow(clippy::too_many_lines)]
fn serialize_val<'gc>(
    vm: &mut Interp<'gc>,
    val: Val<'gc>,
    graph: &mut Graph,
    memo: &mut HashMap<u32, NodeId>,
) -> Result<NodeId, Fail<'gc>> {
    vm.check_stack()?;
    if vm.is_undefined(val) {
        return Ok(graph.push(ValueNode::Undefined));
    }
    if vm.is_null(val) {
        return Ok(graph.push(ValueNode::Null));
    }
    if let Some(b) = vm.as_bool(val) {
        return Ok(graph.push(ValueNode::Boolean(b)));
    }
    if let Some(n) = vm.as_number(val) {
        return Ok(graph.push(ValueNode::Number(n.to_bits())));
    }
    if let Some(units) = vm.primitive_string_units(val)? {
        return Ok(graph.push(match String::from_utf16(&units) {
            Ok(text) => ValueNode::String(text),
            Err(_) => ValueNode::Utf16(units),
        }));
    }
    if vm.symbol_id(val).is_some() {
        return Err(vm.dom_exception("DataCloneError", "A Symbol is not serializable"));
    }
    if let Some(bi_id) = vm.bigint_id(val) {
        let bi_idx = usize::try_from(bi_id)
            .map_err(|_| vm.dom_exception("DataCloneError", "invalid BigInt"))?;
        let Some(bi) = vm.bigints.get(bi_idx) else {
            return Err(vm.dom_exception("DataCloneError", "invalid BigInt"));
        };
        let text = bi.to_string_radix10();
        return Ok(graph.push(ValueNode::BigInt(text)));
    }
    let Some(cell) = val.cell else {
        return Err(vm.dom_exception("DataCloneError", "value is not serializable"));
    };
    let raw = cell.compressed().raw();
    if let Some(&existing) = memo.get(&raw) {
        return Ok(existing);
    }
    if vm.is_blob_value(val)? {
        let id = blob_node(vm, val, graph)?;
        memo.insert(raw, id);
        return Ok(id);
    }
    match vm.kind(cell)? {
        KIND_ORDINARY | KIND_ARGUMENTS => {
            let id = graph.push(ValueNode::Object(Vec::new()));
            memo.insert(raw, id);
            let mut props = Vec::new();
            for key_str in vm.own_keys(val, true)? {
                let pkey = parse_key(&key_str);
                if vm.own_property(val, &pkey)?.is_none() {
                    continue;
                }
                let prop_val = vm.get(val, pkey, val)?;
                let child = serialize_val(vm, prop_val, graph, memo)?;
                props.push((key_str, child));
            }
            graph
                .set(id, ValueNode::Object(props))
                .map_err(|_| vm.dom_exception("DataCloneError", "failed to store object"))?;
            Ok(id)
        }
        KIND_ARRAY => {
            let id = graph.push(ValueNode::Array(Vec::new()));
            memo.insert(raw, id);
            let len_f64 = vm.scope.get(cell).map_err(fail_gc)?.length();
            let len = f64_to_usize(len_f64)
                .ok_or_else(|| vm.dom_exception("DataCloneError", "array too large"))?;
            let mut entries = Vec::with_capacity(len.min(1024));
            for i in 0..len {
                let pkey =
                    u32::try_from(i).map_or_else(|_| PKey::Str(i.to_string().into()), PKey::Index);
                if vm.own_property(val, &pkey)?.is_none() {
                    entries.push(ArrayEntry::Hole);
                } else {
                    let elem = vm.get(val, pkey, val)?;
                    let child = serialize_val(vm, elem, graph, memo)?;
                    entries.push(ArrayEntry::Value(child));
                }
            }
            graph
                .set(id, ValueNode::Array(entries))
                .map_err(|_| vm.dom_exception("DataCloneError", "failed to store array"))?;
            Ok(id)
        }
        KIND_DATE => {
            let ms = vm.scope.get(cell).map_err(fail_gc)?.number();
            let id = graph.push(ValueNode::Date(ms.to_bits()));
            memo.insert(raw, id);
            Ok(id)
        }
        KIND_REGEXP => {
            let (source, flags) = {
                let obj = vm.scope.get(cell).map_err(fail_gc)?;
                (obj.text().to_owned(), obj.flags_str().to_owned())
            };
            let id = graph.push(ValueNode::RegExp { source, flags });
            memo.insert(raw, id);
            Ok(id)
        }
        KIND_STRING => {
            let text = vm.scope.get(cell).map_err(fail_gc)?.text().to_owned();
            let id = graph.push(ValueNode::StringObject(text));
            memo.insert(raw, id);
            Ok(id)
        }
        KIND_NUMBER => {
            let n = vm.scope.get(cell).map_err(fail_gc)?.number();
            let id = graph.push(ValueNode::NumberObject(n.to_bits()));
            memo.insert(raw, id);
            Ok(id)
        }
        KIND_BOOL => {
            let b = vm.scope.get(cell).map_err(fail_gc)?.number() != 0.0;
            let id = graph.push(ValueNode::BooleanObject(b));
            memo.insert(raw, id);
            Ok(id)
        }
        KIND_BIGINT => {
            let bi_id = vm.scope.get(cell).map_err(fail_gc)?.primitive_id() as usize;
            let Some(bi) = vm.bigints.get(bi_id) else {
                return Err(vm.dom_exception("DataCloneError", "invalid BigInt object"));
            };
            let text = bi.to_string_radix10();
            let id = graph.push(ValueNode::BigIntObject(text));
            memo.insert(raw, id);
            Ok(id)
        }
        KIND_ERROR => {
            let name_val = vm.get_str(val, "name")?;
            let name = if vm.is_undefined(name_val) {
                "Error".to_owned()
            } else {
                vm.to_string(name_val)?
            };
            let msg_val = vm.get_str(val, "message")?;
            let message = if vm.is_undefined(msg_val) {
                String::new()
            } else {
                vm.to_string(msg_val)?
            };
            let id = graph.push(ValueNode::Error {
                name: name.clone(),
                message: message.clone(),
                cause: None,
            });
            memo.insert(raw, id);
            let cause = if vm.own_property(val, &PKey::Str("cause".into()))?.is_some() {
                let c = vm.get_str(val, "cause")?;
                Some(serialize_val(vm, c, graph, memo)?)
            } else {
                None
            };
            graph
                .set(
                    id,
                    ValueNode::Error {
                        name,
                        message,
                        cause,
                    },
                )
                .map_err(|_| vm.dom_exception("DataCloneError", "failed to store error"))?;
            Ok(id)
        }
        KIND_MAP => {
            let id = graph.push(ValueNode::Map(Vec::new()));
            memo.insert(raw, id);
            let count = vm.scope.get(cell).map_err(fail_gc)?.entries_slice().len();
            let mut entries = Vec::new();
            for i in 0..count {
                if vm.scope.get(cell).map_err(fail_gc)?.entries_slice()[i].empty {
                    continue;
                }
                let k = vm.map_slot(cell, i, true)?;
                let v = vm.map_slot(cell, i, false)?;
                entries.push((
                    serialize_val(vm, k, graph, memo)?,
                    serialize_val(vm, v, graph, memo)?,
                ));
            }
            graph
                .set(id, ValueNode::Map(entries))
                .map_err(|_| vm.dom_exception("DataCloneError", "failed to store map"))?;
            Ok(id)
        }
        KIND_SET => {
            let id = graph.push(ValueNode::Set(Vec::new()));
            memo.insert(raw, id);
            let count = vm.scope.get(cell).map_err(fail_gc)?.entries_slice().len();
            let mut items = Vec::new();
            for i in 0..count {
                if vm.scope.get(cell).map_err(fail_gc)?.entries_slice()[i].empty {
                    continue;
                }
                let m = vm.map_slot(cell, i, true)?;
                items.push(serialize_val(vm, m, graph, memo)?);
            }
            graph
                .set(id, ValueNode::Set(items))
                .map_err(|_| vm.dom_exception("DataCloneError", "failed to store set"))?;
            Ok(id)
        }
        KIND_ARRAY_BUFFER => {
            if vm.is_detached(cell)? {
                return Err(vm.dom_exception("DataCloneError", "ArrayBuffer is detached"));
            }
            let bytes = read_array_buffer_bytes(vm, cell)?;
            let id = graph.push(ValueNode::ArrayBuffer {
                bytes,
                detached: false,
            });
            memo.insert(raw, id);
            Ok(id)
        }
        KIND_TYPED_ARRAY | KIND_DATA_VIEW => {
            let kind = vm.kind(cell)?;
            let (el_kind, offset, stored) = {
                let obj = vm.scope.get(cell).map_err(fail_gc)?;
                (obj.primitive_id(), obj.number(), obj.length())
            };
            let buf = vm
                .scope
                .read_field(cell, |o| o.target())
                .map_err(fail_gc)?
                .ok_or_else(|| vm.dom_exception("DataCloneError", "view has no buffer"))?;
            if vm.is_detached(buf)? {
                return Err(vm.dom_exception("DataCloneError", "ArrayBuffer is detached"));
            }
            let buf_bytes = read_array_buffer_bytes(vm, buf)?;
            let buf_len = u64::try_from(buf_bytes.len()).unwrap_or(u64::MAX);
            let width = if kind == KIND_DATA_VIEW {
                1_u64
            } else {
                u64::try_from(element_size(el_kind)).unwrap_or(1)
            };
            let byte_offset = f64_to_u64(offset);
            let byte_length = if is_auto_length(stored) {
                buf_len.saturating_sub(byte_offset)
            } else {
                f64_to_u64(stored).saturating_mul(width)
            };
            let buf_id = serialize_val(vm, Val::from_cell(buf), graph, memo)?;
            let bo = u32::try_from(byte_offset)
                .map_err(|_| vm.dom_exception("DataCloneError", "view offset overflow"))?;
            let bl = u32::try_from(byte_length)
                .map_err(|_| vm.dom_exception("DataCloneError", "view length overflow"))?;
            let node = if kind == KIND_DATA_VIEW {
                ValueNode::DataView {
                    buffer: buf_id,
                    byte_offset: bo,
                    byte_length: bl,
                }
            } else {
                ValueNode::TypedArray {
                    kind: vm_el_to_storage(el_kind).ok_or_else(|| {
                        vm.dom_exception("DataCloneError", "unsupported typed array kind")
                    })?,
                    buffer: buf_id,
                    byte_offset: bo,
                    byte_length: bl,
                }
            };
            let id = graph.push(node);
            memo.insert(raw, id);
            Ok(id)
        }
        KIND_SHARED_ARRAY_BUFFER => {
            Err(vm.dom_exception("DataCloneError", "SharedArrayBuffer is not serializable"))
        }
        _ => Err(vm.dom_exception("DataCloneError", "Object is not serializable")),
    }
}

fn blob_node<'gc>(
    vm: &mut Interp<'gc>,
    val: Val<'gc>,
    graph: &mut Graph,
) -> Result<NodeId, Fail<'gc>> {
    let (bytes, mime) = vm.blob_bytes_and_type(val)?;
    let file = if vm.is_file_value(val)? {
        let name = vm.get_str(val, "\0name")?;
        let name = vm.to_string(name)?;
        let modified = vm.get_str(val, "\0lastModified")?;
        Some((name, vm.to_number(modified)?.to_bits()))
    } else {
        None
    };
    Ok(graph.push(ValueNode::Blob { bytes, mime, file }))
}

/// Deserializes an [`ae_storage::Graph`] back into live JS values.
pub(super) fn graph_to_js<'gc>(
    vm: &mut Interp<'gc>,
    graph: &Graph,
    root: NodeId,
) -> Result<Val<'gc>, Fail<'gc>> {
    let mut memo = HashMap::new();
    deserialize_node(vm, graph, root, &mut memo)
}

#[allow(clippy::too_many_lines)]
fn deserialize_node<'gc>(
    vm: &mut Interp<'gc>,
    graph: &Graph,
    id: NodeId,
    memo: &mut HashMap<NodeId, Val<'gc>>,
) -> Result<Val<'gc>, Fail<'gc>> {
    vm.check_stack()?;
    if let Some(&cached) = memo.get(&id) {
        return Ok(cached);
    }
    let node = graph
        .get(id)
        .ok_or_else(|| vm.dom_exception("UnknownError", "corrupt structured clone graph"))?;
    match node {
        ValueNode::Undefined => Ok(Val::undef()),
        ValueNode::Null => Ok(Val::null()),
        ValueNode::Boolean(b) => Ok(Val::bool(*b)),
        ValueNode::Number(bits) => Ok(Val::number(f64::from_bits(*bits))),
        ValueNode::String(s) => vm.new_string(s),
        ValueNode::Utf16(units) => vm.new_string_units(units),
        ValueNode::BigInt(text) => {
            let bi = BigInt::parse_string(text)
                .ok_or_else(|| vm.dom_exception("UnknownError", "corrupt BigInt"))?;
            Ok(vm.new_bigint(bi))
        }
        ValueNode::StringObject(s) => {
            let v = vm.new_string_box(s)?;
            memo.insert(id, v);
            Ok(v)
        }
        ValueNode::NumberObject(bits) => {
            let v = vm.new_number_box(f64::from_bits(*bits))?;
            memo.insert(id, v);
            Ok(v)
        }
        ValueNode::BooleanObject(b) => {
            let v = vm.new_bool_box(*b)?;
            memo.insert(id, v);
            Ok(v)
        }
        ValueNode::BigIntObject(text) => {
            let bi = BigInt::parse_string(text)
                .ok_or_else(|| vm.dom_exception("UnknownError", "corrupt BigInt object"))?;
            let bi_val = vm.new_bigint(bi);
            let bi_id = vm.bigint_id(bi_val).unwrap_or(0);
            let proto = vm.bigint_proto;
            let cell = vm.alloc_with(|token| {
                let mut c = JsCell::blank(KIND_BIGINT);
                c.set_proto(token.field(proto));
                c.set_primitive_id(bi_id);
                c
            })?;
            let v = Val::from_cell(cell);
            memo.insert(id, v);
            Ok(v)
        }
        ValueNode::Date(bits) => {
            let proto = vm.date_proto;
            let time = f64::from_bits(*bits);
            let cell = vm.alloc_with(|token| {
                let mut c = JsCell::blank(KIND_DATE);
                c.set_proto(token.field(proto));
                c.set_number(time);
                c
            })?;
            let v = Val::from_cell(cell);
            memo.insert(id, v);
            Ok(v)
        }
        ValueNode::RegExp { source, flags } => {
            let v = vm.new_regexp(source, flags)?;
            memo.insert(id, v);
            Ok(v)
        }
        ValueNode::Error {
            name,
            message,
            cause,
        } => {
            let proto = match name.as_str() {
                "EvalError" => vm.eval_error_proto,
                "RangeError" => vm.range_error_proto,
                "ReferenceError" => vm.reference_error_proto,
                "SyntaxError" => vm.syntax_error_proto,
                "TypeError" => vm.type_error_proto,
                "URIError" => vm.uri_error_proto,
                _ => vm.error_proto,
            };
            let v = vm.make_error(proto, name, message)?;
            memo.insert(id, v);
            if let (Some(cause_id), Some(cell)) = (*cause, v.cell) {
                let cv = deserialize_node(vm, graph, cause_id, memo)?;
                vm.def_val(cell, &PKey::Str("cause".into()), cv, true, false, true)?;
            }
            Ok(v)
        }
        ValueNode::Array(entries) => {
            let arr = vm.new_array()?;
            #[allow(clippy::cast_precision_loss)]
            vm.set_length(arr, entries.len() as f64)?;
            memo.insert(id, arr);
            for (idx, entry) in entries.iter().enumerate() {
                if let ArrayEntry::Value(child_id) = entry {
                    let elem = deserialize_node(vm, graph, *child_id, memo)?;
                    let pkey = u32::try_from(idx)
                        .map_or_else(|_| PKey::Str(idx.to_string().into()), PKey::Index);
                    vm.create_data_property_or_throw(arr, &pkey, elem)?;
                }
            }
            Ok(arr)
        }
        ValueNode::Object(props) => {
            let obj = vm.new_object()?;
            memo.insert(id, obj);
            for (key, child_id) in props {
                let val = deserialize_node(vm, graph, *child_id, memo)?;
                vm.create_data_property_or_throw(obj, &parse_key(key), val)?;
            }
            Ok(obj)
        }
        ValueNode::Map(entries) => {
            let out = vm.new_map()?;
            memo.insert(id, out);
            if let Some(out_cell) = out.cell {
                for (k_id, v_id) in entries {
                    let k = deserialize_node(vm, graph, *k_id, memo)?;
                    let v = deserialize_node(vm, graph, *v_id, memo)?;
                    vm.scope
                        .mutate_cell(out_cell, |object, token| {
                            let mut entry = MapEntry {
                                key: Slot::undef(),
                                value: Slot::undef(),
                                empty: false,
                            };
                            write_slot(token, &mut entry.key, k);
                            write_slot(token, &mut entry.value, v);
                            object.extra_mut().entries_mut().push(entry);
                        })
                        .map_err(fail_gc)?;
                }
            }
            Ok(out)
        }
        ValueNode::Set(items) => {
            let out = vm.new_set()?;
            memo.insert(id, out);
            if let Some(out_cell) = out.cell {
                for m_id in items {
                    let m = deserialize_node(vm, graph, *m_id, memo)?;
                    vm.scope
                        .mutate_cell(out_cell, |object, token| {
                            let mut entry = MapEntry {
                                key: Slot::undef(),
                                value: Slot::undef(),
                                empty: false,
                            };
                            write_slot(token, &mut entry.key, m);
                            object.extra_mut().entries_mut().push(entry);
                        })
                        .map_err(fail_gc)?;
                }
            }
            Ok(out)
        }
        ValueNode::Expando { base, props } => {
            let value = deserialize_node(vm, graph, *base, memo)?;
            memo.insert(id, value);
            for (key, child_id) in props {
                let property = deserialize_node(vm, graph, *child_id, memo)?;
                vm.create_data_property_or_throw(value, &parse_key(key), property)?;
            }
            Ok(value)
        }
        ValueNode::Blob { bytes, mime, file } => {
            let value = match file {
                Some((name, modified)) => {
                    vm.alloc_file_object(bytes.clone(), name, mime, f64::from_bits(*modified))?
                }
                None => vm.alloc_blob_object(bytes.clone(), mime)?,
            };
            memo.insert(id, value);
            Ok(value)
        }
        ValueNode::ArrayBuffer { bytes, .. } => {
            let cell = vm.alloc_buffer(
                u64::try_from(bytes.len()).unwrap_or(u64::MAX),
                None,
                Some(bytes.clone()),
            )?;
            let v = Val::from_cell(cell);
            memo.insert(id, v);
            Ok(v)
        }
        ValueNode::TypedArray {
            kind,
            buffer,
            byte_offset,
            byte_length,
        } => {
            let buf_val = deserialize_node(vm, graph, *buffer, memo)?;
            let buf_cell = buf_val
                .cell
                .ok_or_else(|| vm.dom_exception("UnknownError", "corrupt typed array buffer"))?;
            let el = storage_el_to_vm(*kind);
            let width = u32::try_from(element_size(el)).unwrap_or(1).max(1);
            let count = byte_length / width;
            let v = vm.make_typed(
                el,
                buf_cell,
                u64::from(*byte_offset),
                f64::from(count),
                Val::undef(),
            )?;
            memo.insert(id, v);
            Ok(v)
        }
        ValueNode::DataView {
            buffer,
            byte_offset,
            byte_length,
        } => {
            let buf_val = deserialize_node(vm, graph, *buffer, memo)?;
            let buf_cell = buf_val
                .cell
                .ok_or_else(|| vm.dom_exception("UnknownError", "corrupt DataView buffer"))?;
            let proto = vm.data_view_proto;
            let cell = vm.alloc_with(|token| {
                let mut c = JsCell::blank(KIND_DATA_VIEW);
                c.set_proto(token.field(proto));
                c.set_number(f64::from(*byte_offset));
                c.set_length(f64::from(*byte_length));
                c.set_target(token.field(buf_cell));
                c
            })?;
            let v = Val::from_cell(cell);
            memo.insert(id, v);
            Ok(v)
        }
        ValueNode::Uncloneable(_) => {
            Err(vm.dom_exception("DataCloneError", "uncloneable value in storage"))
        }
    }
}

fn read_array_buffer_bytes<'gc>(
    vm: &mut Interp<'gc>,
    cell: Gc<'gc, JsCell>,
) -> Result<Vec<u8>, Fail<'gc>> {
    let handle = vm.scope.get(cell).map_err(fail_gc)?.primitive_id();
    if handle == 0 {
        return Err(vm.dom_exception("DataError", "ArrayBuffer is detached"));
    }
    let store = vm
        .scope
        .external::<DataBlock>(
            ExternalHandle::from_raw(handle),
            ExternalTypeTag::BACKING_STORE,
        )
        .map_err(fail_gc)?;
    Ok(store.with_bytes(<[u8]>::to_vec))
}

fn read_view_bytes<'gc>(vm: &mut Interp<'gc>, cell: Gc<'gc, JsCell>) -> Result<Vec<u8>, Fail<'gc>> {
    let kind = vm.kind(cell)?;
    let (el_kind, offset, stored) = {
        let obj = vm.scope.get(cell).map_err(fail_gc)?;
        (obj.primitive_id(), obj.number(), obj.length())
    };
    let buf = vm
        .scope
        .read_field(cell, |o| o.target())
        .map_err(fail_gc)?
        .ok_or_else(|| vm.dom_exception("DataError", "ArrayBufferView has no buffer"))?;
    let bytes = read_array_buffer_bytes(vm, buf)?;
    let start = f64_to_usize(offset).unwrap_or(bytes.len()).min(bytes.len());
    let width = if kind == KIND_DATA_VIEW {
        1
    } else {
        element_size(el_kind)
    };
    let end = if is_auto_length(stored) {
        bytes.len()
    } else {
        let count = f64_to_usize(stored).unwrap_or(0);
        start
            .saturating_add(count.saturating_mul(width))
            .min(bytes.len())
    };
    Ok(bytes.get(start..end).unwrap_or(&[]).to_vec())
}

const fn vm_el_to_storage(kind: u32) -> Option<TypedArrayKind> {
    Some(match kind {
        EL_INT8 => TypedArrayKind::Int8,
        EL_UINT8 => TypedArrayKind::Uint8,
        EL_UINT8_CLAMPED => TypedArrayKind::Uint8Clamped,
        EL_INT16 => TypedArrayKind::Int16,
        EL_UINT16 => TypedArrayKind::Uint16,
        EL_INT32 => TypedArrayKind::Int32,
        EL_UINT32 => TypedArrayKind::Uint32,
        EL_FLOAT32 => TypedArrayKind::Float32,
        EL_FLOAT64 => TypedArrayKind::Float64,
        EL_BIGINT64 => TypedArrayKind::BigInt64,
        EL_BIGUINT64 => TypedArrayKind::BigUint64,
        _ => return None,
    })
}

const fn storage_el_to_vm(kind: TypedArrayKind) -> u32 {
    match kind {
        TypedArrayKind::Int8 => EL_INT8,
        TypedArrayKind::Uint8 => EL_UINT8,
        TypedArrayKind::Uint8Clamped => EL_UINT8_CLAMPED,
        TypedArrayKind::Int16 => EL_INT16,
        TypedArrayKind::Uint16 => EL_UINT16,
        TypedArrayKind::Int32 => EL_INT32,
        TypedArrayKind::Uint32 => EL_UINT32,
        TypedArrayKind::Float32 => EL_FLOAT32,
        TypedArrayKind::Float64 => EL_FLOAT64,
        TypedArrayKind::BigInt64 => EL_BIGINT64,
        TypedArrayKind::BigUint64 => EL_BIGUINT64,
    }
}

fn f64_to_u64(v: f64) -> u64 {
    if v.is_nan() || v <= 0.0 {
        0
    } else {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let out = v as u64;
        out
    }
}

fn f64_to_usize(v: f64) -> Option<usize> {
    if !v.is_finite() || v < 0.0 || v.fract() != 0.0 {
        return None;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let n = v as u64;
    usize::try_from(n).ok()
}
