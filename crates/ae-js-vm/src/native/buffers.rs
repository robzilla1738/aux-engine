use super::*;

pub(super) struct BufferInstall<'gc> {
    pub(super) array_buffer_proto: Gc<'gc, JsCell>,
    pub(super) shared_array_buffer_proto: Gc<'gc, JsCell>,
    pub(super) shared_array_buffer_ctor: Gc<'gc, JsCell>,
    pub(super) atomics: Gc<'gc, JsCell>,
    pub(super) array_buffer_ctor: Gc<'gc, JsCell>,
    pub(super) data_view_proto: Gc<'gc, JsCell>,
    pub(super) data_view_ctor: Gc<'gc, JsCell>,
    pub(super) typed_array_proto: Gc<'gc, JsCell>,
    pub(super) typed_protos: [Gc<'gc, JsCell>; 12],
    pub(super) typed_ctors: [Gc<'gc, JsCell>; 12],
}

struct TypedKindTables<'gc> {
    protos: [Gc<'gc, JsCell>; 12],
    ctors: [Gc<'gc, JsCell>; 12],
}

pub(super) fn rooted_typed_protos<'gc>(
    scope: &mut GcScope<'gc>,
    protos: [Gc<'gc, JsCell>; 12],
) -> Result<[Root<JsCell>; 12], GcError> {
    Ok([
        scope.root(protos[0])?,
        scope.root(protos[1])?,
        scope.root(protos[2])?,
        scope.root(protos[3])?,
        scope.root(protos[4])?,
        scope.root(protos[5])?,
        scope.root(protos[6])?,
        scope.root(protos[7])?,
        scope.root(protos[8])?,
        scope.root(protos[9])?,
        scope.root(protos[10])?,
        scope.root(protos[11])?,
    ])
}

/// Spec: ECMA-262 §23.2, §25.1, and §25.3.
/// `map`, `filter`, `reduce`, `reduceRight`, `sort`, `find`, `findIndex`,
/// `findLast`, `findLastIndex`, `some`, `every`, `from`, `of`, `copyWithin`,
/// `lastIndexOf`, `toReversed`, `toSorted`, and `with` are installed.
/// `@@species` is absent, so `map`, `filter`, `slice`, and `subarray` use the
/// receiver's constructor. `toReversed`, `toSorted`, and `with` use the same
/// element type. `SharedArrayBuffer` and `Atomics` are not installed.
pub(super) fn install_buffers<'gc>(
    scope: &mut GcScope<'gc>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<BufferInstall<'gc>, GcError> {
    let array_buffer_proto = ordinary(scope)?;
    set_proto(scope, array_buffer_proto, object_proto)?;
    let array_buffer_ctor = ctor(
        scope,
        "ArrayBuffer",
        1,
        N_ARRAY_BUFFER,
        function_proto,
        array_buffer_proto,
    )?;
    let is_view = make_fn(
        scope,
        "isView",
        1,
        N_ARRAY_BUFFER_IS_VIEW,
        function_proto,
        false,
    )?;
    def_gc(
        scope,
        array_buffer_ctor,
        "isView",
        is_view,
        true,
        false,
        true,
    )?;
    install(
        scope,
        array_buffer_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "slice",
                id: N_AB_SLICE,
                length: 2,
            },
            Method {
                name: "resize",
                id: N_AB_RESIZE,
                length: 1,
            },
            Method {
                name: "transfer",
                id: N_AB_TRANSFER,
                length: 0,
            },
            Method {
                name: "transferToFixedLength",
                id: N_AB_TRANSFER_FIXED,
                length: 0,
            },
            Method {
                name: "sliceToImmutable",
                id: N_AB_SLICE_IMMUTABLE,
                length: 2,
            },
            Method {
                name: "transferToImmutable",
                id: N_AB_TRANSFER_IMMUTABLE,
                length: 0,
            },
        ],
    )?;
    def_accessor(
        scope,
        array_buffer_proto,
        "byteLength",
        N_AB_BYTE_LENGTH,
        function_proto,
    )?;
    def_accessor(
        scope,
        array_buffer_proto,
        "maxByteLength",
        N_AB_MAX_BYTE_LENGTH,
        function_proto,
    )?;
    def_accessor(
        scope,
        array_buffer_proto,
        "resizable",
        N_AB_RESIZABLE,
        function_proto,
    )?;
    def_accessor(
        scope,
        array_buffer_proto,
        "detached",
        N_AB_DETACHED,
        function_proto,
    )?;
    def_accessor(
        scope,
        array_buffer_proto,
        "immutable",
        N_AB_IMMUTABLE,
        function_proto,
    )?;
    def_brand(scope, array_buffer_proto, string_proto, "ArrayBuffer")?;

    let typed_array_proto = ordinary(scope)?;
    set_proto(scope, typed_array_proto, object_proto)?;
    install(
        scope,
        typed_array_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "at",
                id: N_TA_AT,
                length: 1,
            },
            Method {
                name: "set",
                id: N_TA_SET,
                length: 1,
            },
            Method {
                name: "subarray",
                id: N_TA_SUBARRAY,
                length: 2,
            },
            Method {
                name: "slice",
                id: N_TA_SLICE,
                length: 2,
            },
            Method {
                name: "fill",
                id: N_TA_FILL,
                length: 1,
            },
            Method {
                name: "join",
                id: N_TA_JOIN,
                length: 1,
            },
            Method {
                name: "toLocaleString",
                id: N_TA_LOCALE_STR,
                length: 0,
            },
            Method {
                name: "reverse",
                id: N_TA_REVERSE,
                length: 0,
            },
            Method {
                name: "indexOf",
                id: N_TA_INDEX_OF,
                length: 1,
            },
            Method {
                name: "includes",
                id: N_TA_INCLUDES,
                length: 1,
            },
            Method {
                name: "forEach",
                id: N_TA_FOR_EACH,
                length: 1,
            },
            Method {
                name: "keys",
                id: N_TA_KEYS,
                length: 0,
            },
            Method {
                name: "entries",
                id: N_TA_ENTRIES,
                length: 0,
            },
            Method {
                name: "map",
                id: N_TA_MAP,
                length: 1,
            },
            Method {
                name: "filter",
                id: N_TA_FILTER,
                length: 1,
            },
            Method {
                name: "reduce",
                id: N_TA_REDUCE,
                length: 1,
            },
            Method {
                name: "reduceRight",
                id: N_TA_REDUCE_RIGHT,
                length: 1,
            },
            Method {
                name: "sort",
                id: N_TA_SORT,
                length: 1,
            },
            Method {
                name: "find",
                id: N_TA_FIND,
                length: 1,
            },
            Method {
                name: "findIndex",
                id: N_TA_FIND_INDEX,
                length: 1,
            },
            Method {
                name: "some",
                id: N_TA_SOME,
                length: 1,
            },
            Method {
                name: "every",
                id: N_TA_EVERY,
                length: 1,
            },
            Method {
                name: "copyWithin",
                id: N_TA_COPY_WITHIN,
                length: 2,
            },
            Method {
                name: "findLast",
                id: N_TA_FIND_LAST,
                length: 1,
            },
            Method {
                name: "findLastIndex",
                id: N_TA_FIND_LAST_INDEX,
                length: 1,
            },
            Method {
                name: "lastIndexOf",
                id: N_TA_LAST_INDEX_OF,
                length: 1,
            },
            Method {
                name: "toReversed",
                id: N_TA_TO_REVERSED,
                length: 0,
            },
            Method {
                name: "toSorted",
                id: N_TA_TO_SORTED,
                length: 1,
            },
            Method {
                name: "with",
                id: N_TA_WITH,
                length: 2,
            },
        ],
    )?;
    let values = make_fn(scope, "values", 0, N_TA_VALUES, function_proto, false)?;
    def_gc(
        scope,
        typed_array_proto,
        "values",
        values,
        true,
        false,
        true,
    )?;
    def_sym(scope, typed_array_proto, SYM_ITERATOR, values)?;
    def_accessor(
        scope,
        typed_array_proto,
        "buffer",
        N_TA_BUFFER,
        function_proto,
    )?;
    def_accessor(
        scope,
        typed_array_proto,
        "byteLength",
        N_TA_BYTE_LENGTH,
        function_proto,
    )?;
    def_accessor(
        scope,
        typed_array_proto,
        "byteOffset",
        N_TA_BYTE_OFFSET,
        function_proto,
    )?;
    def_accessor(
        scope,
        typed_array_proto,
        "length",
        N_TA_LENGTH,
        function_proto,
    )?;
    let kinds = install_typed_kinds(scope, typed_array_proto, string_proto, function_proto)?;

    let data_view_proto = ordinary(scope)?;
    set_proto(scope, data_view_proto, object_proto)?;
    let data_view_ctor = ctor(
        scope,
        "DataView",
        1,
        N_DATA_VIEW,
        function_proto,
        data_view_proto,
    )?;
    install_data_view_ops(scope, data_view_proto, function_proto)?;
    def_accessor(
        scope,
        data_view_proto,
        "buffer",
        N_DV_BUFFER,
        function_proto,
    )?;
    def_accessor(
        scope,
        data_view_proto,
        "byteLength",
        N_DV_BYTE_LENGTH,
        function_proto,
    )?;
    def_accessor(
        scope,
        data_view_proto,
        "byteOffset",
        N_DV_BYTE_OFFSET,
        function_proto,
    )?;
    def_brand(scope, data_view_proto, string_proto, "DataView")?;

    // SharedArrayBuffer (ECMA-262 §25.2): fixed-length shared blocks with
    // their own prototype chain — detach and transfer do not apply.
    let shared_array_buffer_proto = ordinary(scope)?;
    set_proto(scope, shared_array_buffer_proto, object_proto)?;
    let shared_array_buffer_ctor = ctor(
        scope,
        "SharedArrayBuffer",
        1,
        N_SAB_CTOR,
        function_proto,
        shared_array_buffer_proto,
    )?;
    def_accessor(
        scope,
        shared_array_buffer_proto,
        "byteLength",
        N_SAB_BYTE_LENGTH,
        function_proto,
    )?;
    def_accessor(
        scope,
        shared_array_buffer_proto,
        "maxByteLength",
        N_SAB_MAX_BYTE_LENGTH,
        function_proto,
    )?;
    def_accessor(
        scope,
        shared_array_buffer_proto,
        "growable",
        N_SAB_GROWABLE,
        function_proto,
    )?;
    install(
        scope,
        shared_array_buffer_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "slice",
                id: N_SAB_SLICE,
                length: 2,
            },
            Method {
                name: "grow",
                id: N_SAB_GROW,
                length: 1,
            },
        ],
    )?;
    def_brand(
        scope,
        shared_array_buffer_proto,
        string_proto,
        "SharedArrayBuffer",
    )?;

    // Atomics (ECMA-262 §25.4): a plain namespace object like Math.
    let atomics = ordinary(scope)?;
    set_proto(scope, atomics, object_proto)?;
    install(
        scope,
        atomics,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "load",
                id: N_ATOMICS_LOAD,
                length: 2,
            },
            Method {
                name: "store",
                id: N_ATOMICS_STORE,
                length: 3,
            },
            Method {
                name: "add",
                id: N_ATOMICS_ADD,
                length: 3,
            },
            Method {
                name: "sub",
                id: N_ATOMICS_SUB,
                length: 3,
            },
            Method {
                name: "and",
                id: N_ATOMICS_AND,
                length: 3,
            },
            Method {
                name: "or",
                id: N_ATOMICS_OR,
                length: 3,
            },
            Method {
                name: "xor",
                id: N_ATOMICS_XOR,
                length: 3,
            },
            Method {
                name: "exchange",
                id: N_ATOMICS_EXCHANGE,
                length: 3,
            },
            Method {
                name: "compareExchange",
                id: N_ATOMICS_COMPARE_EXCHANGE,
                length: 4,
            },
            Method {
                name: "isLockFree",
                id: N_ATOMICS_IS_LOCK_FREE,
                length: 1,
            },
            Method {
                name: "wait",
                id: N_ATOMICS_WAIT,
                length: 4,
            },
            Method {
                name: "notify",
                id: N_ATOMICS_NOTIFY,
                length: 3,
            },
            Method {
                name: "waitAsync",
                id: N_ATOMICS_WAIT_ASYNC,
                length: 4,
            },
            Method {
                name: "pause",
                id: N_ATOMICS_PAUSE,
                length: 0,
            },
        ],
    )?;
    def_brand(scope, atomics, string_proto, "Atomics")?;

    Ok(BufferInstall {
        array_buffer_proto,
        shared_array_buffer_proto,
        shared_array_buffer_ctor,
        atomics,
        array_buffer_ctor,
        data_view_proto,
        data_view_ctor,
        typed_array_proto,
        typed_protos: kinds.protos,
        typed_ctors: kinds.ctors,
    })
}

fn install_typed_kinds<'gc>(
    scope: &mut GcScope<'gc>,
    typed_proto: Gc<'gc, JsCell>,
    _string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<TypedKindTables<'gc>, GcError> {
    let mut protos: [Option<Gc<'gc, JsCell>>; 12] = std::array::from_fn(|_| None);
    let mut ctors: [Option<Gc<'gc, JsCell>>; 12] = std::array::from_fn(|_| None);
    // Spec: ECMA-262 §23.2.5 — %TypedArray% is the shared abstract constructor:
    // the concrete constructors inherit from it, it carries the static from/of
    // and its `prototype` is the shared %TypedArray%.prototype. Constructing it
    // directly throws (the abstract native rejects every call).
    let abstract_ctor = ctor(
        scope,
        "TypedArray",
        0,
        N_TA_ABSTRACT,
        function_proto,
        typed_proto,
    )?;
    let from = make_fn(scope, "from", 1, N_TA_FROM, function_proto, false)?;
    let of_fn = make_fn(scope, "of", 0, N_TA_OF, function_proto, false)?;
    def_gc(scope, abstract_ctor, "from", from, true, false, true)?;
    def_gc(scope, abstract_ctor, "of", of_fn, true, false, true)?;
    {
        let species_getter = make_fn(
            scope,
            "get [Symbol.species]",
            0,
            N_PROMISE_SPECIES,
            function_proto,
            false,
        )?;
        def_accessor_pair_key(
            scope,
            abstract_ctor,
            Key::Sym(SYM_SPECIES),
            Some(species_getter),
            None,
        )?;
    }
    def_num(
        scope,
        abstract_ctor,
        "BYTES_PER_ELEMENT",
        0,
        false,
        false,
        false,
    )?;
    for element in crate::buffer::ELEMENTS {
        let proto = ordinary(scope)?;
        set_proto(scope, proto, typed_proto)?;
        let ctor = ctor(scope, element.name, 3, N_TYPED_ARRAY, abstract_ctor, proto)?;
        mutate(scope, ctor, |cell, _| cell.set_primitive_id(element.kind))?;
        let bits = value::float_bits(f64::from(element.size));
        def_num(scope, ctor, "BYTES_PER_ELEMENT", bits, false, false, false)?;
        def_num(scope, proto, "BYTES_PER_ELEMENT", bits, false, false, false)?;

        if element.name == "Uint8Array" {
            // The base64/hex proposal methods are Uint8Array-specific:
            // static decoders on the constructor, instance encoders and
            // in-place decoders on the prototype.
            for (name, id, length) in [
                ("fromBase64", N_U8_FROM_BASE64, 1u32),
                ("fromHex", N_U8_FROM_HEX, 1),
            ] {
                let f = make_fn(scope, name, length, id, function_proto, false)?;
                def_gc(scope, ctor, name, f, true, false, true)?;
            }
            for (name, id, length) in [
                ("toBase64", N_U8_TO_BASE64, 0u32),
                ("toHex", N_U8_TO_HEX, 0),
                ("setFromBase64", N_U8_SET_FROM_BASE64, 1),
                ("setFromHex", N_U8_SET_FROM_HEX, 1),
            ] {
                let f = make_fn(scope, name, length, id, function_proto, false)?;
                def_gc(scope, proto, name, f, true, false, true)?;
            }
        }
        let index = element.kind as usize;
        let proto_slot = protos.get_mut(index).ok_or(GcError::InvalidConfiguration(
            "typed array element kind is outside 0..11",
        ))?;
        *proto_slot = Some(proto);
        let ctor_slot = ctors.get_mut(index).ok_or(GcError::InvalidConfiguration(
            "typed array element kind is outside 0..11",
        ))?;
        *ctor_slot = Some(ctor);
    }
    // %TypedArray%.prototype[@@toStringTag] is one shared accessor whose
    // getter derives the tag from the receiver's element kind — the kind
    // prototypes carry no own brand (ECMA-262 §23.2.3.31).
    let tag_getter = make_fn(
        scope,
        "get [Symbol.toStringTag]",
        0,
        N_TA_TAG_GET,
        function_proto,
        false,
    )?;
    def_accessor_pair_key(
        scope,
        typed_proto,
        Key::Sym(SYM_TO_STRING_TAG),
        Some(tag_getter),
        None,
    )?;
    Ok(TypedKindTables {
        protos: filled_table(protos, "each element kind has a prototype")?,
        ctors: filled_table(ctors, "each element kind has a constructor")?,
    })
}

fn filled_table<T, const N: usize>(
    slots: [Option<T>; N],
    message: &'static str,
) -> Result<[T; N], GcError> {
    let filled = slots
        .into_iter()
        .collect::<Option<Vec<T>>>()
        .ok_or(GcError::InvalidConfiguration(message))?;
    filled
        .try_into()
        .map_err(|_| GcError::InvalidConfiguration(message))
}

fn install_data_view_ops<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    const OPS: &[(&str, u32)] = &[
        ("Int8", crate::buffer::EL_INT8),
        ("Uint8", crate::buffer::EL_UINT8),
        ("Int16", crate::buffer::EL_INT16),
        ("Uint16", crate::buffer::EL_UINT16),
        ("Int32", crate::buffer::EL_INT32),
        ("Uint32", crate::buffer::EL_UINT32),
        ("Float16", crate::buffer::EL_FLOAT16),
        ("Float32", crate::buffer::EL_FLOAT32),
        ("Float64", crate::buffer::EL_FLOAT64),
        ("BigInt64", crate::buffer::EL_BIGINT64),
        ("BigUint64", crate::buffer::EL_BIGUINT64),
    ];
    for (name, kind) in OPS {
        let get_name = format!("get{name}");
        let set_name = format!("set{name}");
        let getter = make_fn(scope, &get_name, 1, N_DV_GET, function_proto, false)?;
        mutate(scope, getter, |cell, _| cell.set_primitive_id(*kind))?;
        def_gc(scope, proto, &get_name, getter, true, false, true)?;
        let setter = make_fn(scope, &set_name, 2, N_DV_SET, function_proto, false)?;
        mutate(scope, setter, |cell, _| cell.set_primitive_id(*kind))?;
        def_gc(scope, proto, &set_name, setter, true, false, true)?;
    }
    Ok(())
}
