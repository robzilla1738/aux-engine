use super::*;

pub(crate) fn bootstrap(scope: &mut GcScope<'_>) -> Result<Boot, GcError> {
    let object_proto = ordinary(scope)?;
    let function_proto = blank(scope, KIND_FUNCTION)?;
    let array_proto = blank(scope, KIND_ARRAY)?;
    // Spec: ECMA-262 §22.1.3 `%String.prototype%` is a String exotic object
    // (`derived = true`), never a primitive string, even if frozen by script.
    let string_proto = scope.alloc_with(|_| {
        let mut cell = JsCell::blank(KIND_STRING);
        cell.derived = true;
        cell
    })?;
    let number_proto = blank(scope, KIND_NUMBER)?;
    let boolean_proto = blank(scope, KIND_BOOL)?;
    let error_proto = blank(scope, KIND_ERROR)?;
    let type_error_proto = blank(scope, KIND_ERROR)?;
    let reference_error_proto = blank(scope, KIND_ERROR)?;
    let syntax_error_proto = blank(scope, KIND_ERROR)?;
    let range_error_proto = blank(scope, KIND_ERROR)?;
    let eval_error_proto = blank(scope, KIND_ERROR)?;
    let uri_error_proto = blank(scope, KIND_ERROR)?;
    let aggregate_error_proto = blank(scope, KIND_ERROR)?;
    let suppressed_error_proto = blank(scope, KIND_ERROR)?;
    // `%RegExp.prototype%` is an ordinary object: it carries none of the
    // RegExp internal slots, so `exec` on it is a brand failure and its
    // `Object.prototype.toString` tag is "Object" (ECMA-262 §22.2.6).
    let regexp_proto = ordinary(scope)?;
    let iter_proto = ordinary(scope)?;

    set_proto(scope, function_proto, object_proto)?;
    for proto in [
        array_proto,
        string_proto,
        number_proto,
        boolean_proto,
        error_proto,
        regexp_proto,
        iter_proto,
    ] {
        set_proto(scope, proto, object_proto)?;
    }
    for proto in [
        type_error_proto,
        reference_error_proto,
        syntax_error_proto,
        range_error_proto,
        eval_error_proto,
        uri_error_proto,
        aggregate_error_proto,
        suppressed_error_proto,
    ] {
        set_proto(scope, proto, error_proto)?;
    }
    mutate(scope, function_proto, |cell, _| {
        cell.native_id = N_NOP;
        cell.name = String::new();
        cell.length = 0.0;
    })?;
    // Spec: ECMA-262 §20.2.3. `%Function.prototype%` is itself a built-in
    // function object, so it carries the ordinary function `length` and `name`
    // own properties that other functions inherit after configurable own copies
    // are deleted.
    def_num(
        scope,
        function_proto,
        "length",
        value::float_bits(0.0),
        false,
        false,
        true,
    )?;
    let empty_name = blank(scope, KIND_STRING)?;
    mutate(scope, empty_name, |cell, token| {
        // Cell-backed primitive strings brand as non-extensible — without
        // the bit the value reads as a String wrapper object instead of the
        // empty primitive the specification installs here.
        cell.extensible = false;
        cell.proto = token.field(string_proto);
    })?;
    def_gc(
        scope,
        function_proto,
        "name",
        empty_name,
        false,
        false,
        true,
    )?;

    let object_ctor = ctor(scope, "Object", 1, N_OBJECT, function_proto, object_proto)?;
    let function_ctor = ctor(
        scope,
        "Function",
        1,
        N_FUNCTION,
        function_proto,
        function_proto,
    )?;
    let (async_function_proto, async_function_ctor) =
        install_async_function_intrinsics(scope, function_proto, function_ctor, string_proto)?;
    let generator_intrinsics = install_generator_intrinsics(
        scope,
        object_proto,
        function_proto,
        function_ctor,
        string_proto,
    )?;
    let generator_proto = generator_intrinsics.proto;
    let generator_function_proto = generator_intrinsics.fn_proto;
    let generator_function_ctor = generator_intrinsics.ctor;
    let iterator_proto = generator_intrinsics.iterator_proto;
    // Spec chain (ECMA-262 §23.1.3): %ArrayIteratorPrototype% — and every
    // other builtin iterator prototype — sits below %IteratorPrototype%, so
    // the helper methods reach every iterator in the system.
    set_proto(scope, iter_proto, iterator_proto)?;
    let iterator_intrinsics =
        install_iterator_intrinsics(scope, iterator_proto, function_proto, string_proto)?;
    let async_gen = install_async_generator_intrinsics(
        scope,
        function_proto,
        function_ctor,
        iterator_proto,
        string_proto,
    )?;
    let async_generator_proto = async_gen.proto;
    let async_generator_function_proto = async_gen.fn_proto;
    let async_generator_function_ctor = async_gen.ctor;
    let array_ctor = ctor(scope, "Array", 1, N_ARRAY, function_proto, array_proto)?;
    let string_ctor = ctor(scope, "String", 1, N_STRING, function_proto, string_proto)?;
    let number_ctor = ctor(scope, "Number", 1, N_NUMBER, function_proto, number_proto)?;
    // Spec: ECMA-262 §21.1.2 (Number constructor constants). They are
    // non-writable, non-enumerable, and non-configurable.
    for (name, number) in [
        ("EPSILON", f64::EPSILON),
        ("MAX_SAFE_INTEGER", 9_007_199_254_740_991.0),
        ("MAX_VALUE", f64::MAX),
        ("MIN_SAFE_INTEGER", -9_007_199_254_740_991.0),
        ("MIN_VALUE", f64::from_bits(1)),
        ("NEGATIVE_INFINITY", f64::NEG_INFINITY),
        ("NaN", f64::NAN),
        ("POSITIVE_INFINITY", f64::INFINITY),
    ] {
        def_num(
            scope,
            number_ctor,
            name,
            value::float_bits(number),
            false,
            false,
            false,
        )?;
    }
    install(
        scope,
        number_ctor,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "isFinite",
                id: N_NUM_IS_FINITE,
                length: 1,
            },
            Method {
                name: "isNaN",
                id: N_NUM_IS_NAN,
                length: 1,
            },
            Method {
                name: "isInteger",
                id: N_NUM_IS_INTEGER,
                length: 1,
            },
            Method {
                name: "isSafeInteger",
                id: N_NUM_IS_SAFE_INTEGER,
                length: 1,
            },
        ],
    )?;
    let boolean_ctor = ctor(
        scope,
        "Boolean",
        1,
        N_BOOLEAN,
        function_proto,
        boolean_proto,
    )?;
    let error_ctor = ctor(scope, "Error", 1, N_ERROR, function_proto, error_proto)?;
    let is_error = make_fn(scope, "isError", 1, N_ERROR_IS_ERROR, function_proto, false)?;
    def_gc(scope, error_ctor, "isError", is_error, true, false, true)?;
    // Error stack accessor proposal: `Error.prototype.stack` is an
    // inherited accessor pair — the getter answers the implementation-defined
    // trace for branded error instances and undefined elsewhere; the setter
    // accepts only primitive strings and shadows with an own data property.
    let stack_getter = make_fn(
        scope,
        "get stack",
        0,
        N_ERR_STACK_GET,
        function_proto,
        false,
    )?;
    let stack_setter = make_fn(
        scope,
        "set stack",
        1,
        N_ERR_STACK_SET,
        function_proto,
        false,
    )?;
    def_builtin_accessor_pair(
        scope,
        error_proto,
        "stack",
        Some(stack_getter),
        Some(stack_setter),
    )?;

    // %ThrowTypeError% (ECMA-262 §10.2.4): one anonymous intrinsic whose only
    // behavior is throwing. It backs the legacy `caller`/`arguments` poison
    // pills on %Function.prototype% — strict and non-strict functions alike
    // inherit the throwing accessors (ECMA-262 §20.2.5). Bootstrap runs once
    // per realm, so each realm owns a distinct function object and a TypeError
    // it throws is branded with its own realm.
    let throw_type_error = make_fn(scope, "", 0, N_THROW_TYPE_ERROR, function_proto, false)?;
    mutate(scope, throw_type_error, |cell, _| {
        // ECMA-262 §10.2.4: %ThrowTypeError% is frozen at the intrinsic
        // level — non-extensible with non-configurable length and name.
        cell.extensible = false;
        for prop in &mut cell.props {
            if let Key::Str(text) = &prop.key {
                if text == "length" || text == "name" {
                    prop.configurable = false;
                }
            }
        }
    })?;
    for key in ["caller", "arguments"] {
        def_builtin_accessor_pair(
            scope,
            function_proto,
            key,
            Some(throw_type_error),
            Some(throw_type_error),
        )?;
    }
    let type_error_ctor = ctor(
        scope,
        "TypeError",
        1,
        N_TYPE_ERROR,
        error_ctor,
        type_error_proto,
    )?;
    let reference_error_ctor = ctor(
        scope,
        "ReferenceError",
        1,
        N_REF_ERROR,
        error_ctor,
        reference_error_proto,
    )?;
    let syntax_error_ctor = ctor(
        scope,
        "SyntaxError",
        1,
        N_SYNTAX_ERROR,
        error_ctor,
        syntax_error_proto,
    )?;
    let range_error_ctor = ctor(
        scope,
        "RangeError",
        1,
        N_RANGE_ERROR,
        error_ctor,
        range_error_proto,
    )?;
    let eval_error_ctor = ctor(
        scope,
        "EvalError",
        1,
        N_EVAL_ERROR,
        error_ctor,
        eval_error_proto,
    )?;
    let uri_error_ctor = ctor(
        scope,
        "URIError",
        1,
        N_URI_ERROR,
        error_ctor,
        uri_error_proto,
    )?;
    let aggregate_error_ctor = ctor(
        scope,
        "AggregateError",
        2,
        N_AGGREGATE_ERROR,
        error_ctor,
        aggregate_error_proto,
    )?;
    let suppressed_error_ctor = ctor(
        scope,
        "SuppressedError",
        3,
        N_SUPPRESSED_ERROR,
        error_ctor,
        suppressed_error_proto,
    )?;
    for (key, id) in [
        ("flags", N_RE_G_FLAGS),
        ("source", N_RE_G_SOURCE),
        ("global", N_RE_G_GLOBAL),
        ("ignoreCase", N_RE_G_IGNORECASE),
        ("multiline", N_RE_G_MULTILINE),
        ("sticky", N_RE_G_STICKY),
        ("unicode", N_RE_G_UNICODE),
        ("unicodeSets", N_RE_G_UNICODESETS),
        ("dotAll", N_RE_G_DOTALL),
        ("hasIndices", N_RE_G_HASINDICES),
    ] {
        def_accessor(scope, regexp_proto, key, id, function_proto)?;
    }
    for (sym, name, id, length) in [
        (SYM_MATCH, "[Symbol.match]", N_RE_SYM_MATCH, 1),
        (SYM_SEARCH, "[Symbol.search]", N_RE_SYM_SEARCH, 1),
        (SYM_REPLACE, "[Symbol.replace]", N_RE_SYM_REPLACE, 2),
        (SYM_SPLIT, "[Symbol.split]", N_RE_SYM_SPLIT, 2),
        (SYM_MATCH_ALL, "[Symbol.matchAll]", N_RE_SYM_MATCHALL, 1),
    ] {
        let f = make_fn(scope, name, length, id, function_proto, false)?;
        def_sym(scope, regexp_proto, sym, f)?;
    }
    let regexp_ctor = ctor(scope, "RegExp", 2, N_REGEXP, function_proto, regexp_proto)?;
    // The legacy statics are accessor pairs on the constructor itself —
    // `input`/`$_` share the input slot, the `$&`/`$+`/`$``/`$'` aliases share
    // the derived slots, and `$1`..`$9` read the capture slots (§B.2.4).
    for (names, slot) in [
        (vec!["input", "$_"], 9u32),
        (vec!["lastMatch", "$&"], 10),
        (vec!["lastParen", "$+"], 11),
        (vec!["leftContext", "$`"], 12),
        (vec!["rightContext", "$'"], 13),
    ] {
        for key in names {
            let getter = make_fn(
                scope,
                &format!("get {key}"),
                0,
                N_RE_STATIC_GET + slot,
                function_proto,
                false,
            )?;
            // `input`/`$_` keep their legacy setter — it rewrites the stored
            // input text — while the derived statics are getter-only.
            let setter = if slot == 9 {
                Some(make_fn(
                    scope,
                    &format!("set {key}"),
                    1,
                    N_RE_STATIC_SET + slot,
                    function_proto,
                    false,
                )?)
            } else {
                None
            };
            def_builtin_accessor_pair(scope, regexp_ctor, key, Some(getter), setter)?;
        }
    }
    for index in 0..9u32 {
        let key = format!("${}", index + 1);
        let getter = make_fn(
            scope,
            &format!("get {key}"),
            0,
            N_RE_STATIC_GET + index,
            function_proto,
            false,
        )?;
        def_builtin_accessor_pair(scope, regexp_ctor, &key, Some(getter), None)?;
    }
    let regexp_escape = make_fn(scope, "escape", 1, N_REGEXP_ESCAPE, function_proto, false)?;
    def_gc(
        scope,
        regexp_ctor,
        "escape",
        regexp_escape,
        true,
        false,
        true,
    )?;
    // IsConstructor(Symbol) is true even though its construct algorithm
    // always throws — class heritage validation depends on the distinction
    // (ECMA-262 §20.4.1.1, §15.7.14).
    let symbol_ctor = make_fn(scope, "Symbol", 0, N_SYMBOL, function_proto, true)?;
    let bigint_ctor = make_bigint_ctor(scope, function_proto)?;
    let bigint_proto = install_bigint_prototype(
        scope,
        bigint_ctor,
        object_proto,
        string_proto,
        function_proto,
    )?;
    let symbol_proto = install_symbol_prototype(
        scope,
        symbol_ctor,
        object_proto,
        string_proto,
        function_proto,
    )?;

    install(
        scope,
        function_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "call",
                id: N_FN_CALL,
                length: 1,
            },
            Method {
                name: "apply",
                id: N_FN_APPLY,
                length: 2,
            },
            Method {
                name: "bind",
                id: N_FN_BIND,
                length: 1,
            },
            Method {
                name: "toString",
                id: N_FN_TO_STRING,
                length: 0,
            },
        ],
    )?;
    // %Function.prototype[@@hasInstance]% (ECMA-262 §20.2.3.5) is the one
    // function-prototype member the specification freezes entirely —
    // non-writable, non-enumerable, and non-configurable alike.
    let has_instance_fn = make_fn(
        scope,
        "[Symbol.hasInstance]",
        1,
        N_FN_HAS_INSTANCE,
        function_proto,
        false,
    )?;
    def_gc_key(
        scope,
        function_proto,
        Key::Sym(SYM_HAS_INSTANCE),
        has_instance_fn,
        false,
        false,
        false,
    )?;
    install(
        scope,
        object_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "toString",
                id: N_OBJ_TO_STRING,
                length: 0,
            },
            Method {
                name: "valueOf",
                id: N_OBJ_VALUE_OF,
                length: 0,
            },
            Method {
                name: "hasOwnProperty",
                id: N_HAS_OWN_PROP,
                length: 1,
            },
            Method {
                name: "isPrototypeOf",
                id: N_OBJ_IS_PROTO_OF,
                length: 1,
            },
            Method {
                name: "propertyIsEnumerable",
                id: N_OBJ_PROP_IS_ENUM,
                length: 1,
            },
            Method {
                name: "toLocaleString",
                id: N_OBJ_TO_LOCALE_STRING,
                length: 0,
            },
            Method {
                name: "__defineGetter__",
                id: N_OBJ_DEFINE_GETTER,
                length: 2,
            },
            Method {
                name: "__defineSetter__",
                id: N_OBJ_DEFINE_SETTER,
                length: 2,
            },
            Method {
                name: "__lookupGetter__",
                id: N_OBJ_LOOKUP_GETTER,
                length: 1,
            },
            Method {
                name: "__lookupSetter__",
                id: N_OBJ_LOOKUP_SETTER,
                length: 1,
            },
        ],
    )?;
    // Spec: ECMA-262 §20.1.3.8. This legacy accessor is non-enumerable
    // and configurable, with distinct intrinsic getter and setter functions.
    let proto_getter = make_fn(
        scope,
        "get __proto__",
        0,
        N_OBJ_PROTO_GET,
        function_proto,
        false,
    )?;
    let proto_setter = make_fn(
        scope,
        "set __proto__",
        1,
        N_OBJ_PROTO_SET,
        function_proto,
        false,
    )?;
    def_builtin_accessor_pair(
        scope,
        object_proto,
        "__proto__",
        Some(proto_getter),
        Some(proto_setter),
    )?;
    install(
        scope,
        array_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "toString",
                id: N_ARR_TO_STRING,
                length: 0,
            },
            Method {
                name: "push",
                id: N_ARR_PUSH,
                length: 1,
            },
            Method {
                name: "pop",
                id: N_ARR_POP,
                length: 0,
            },
            Method {
                name: "shift",
                id: N_ARR_SHIFT,
                length: 0,
            },
            Method {
                name: "unshift",
                id: N_ARR_UNSHIFT,
                length: 1,
            },
            Method {
                name: "join",
                id: N_ARR_JOIN,
                length: 1,
            },
            Method {
                name: "toLocaleString",
                id: N_ARR_TO_LOCALE_STRING,
                length: 0,
            },
            Method {
                name: "map",
                id: N_ARR_MAP,
                length: 1,
            },
            Method {
                name: "filter",
                id: N_ARR_FILTER,
                length: 1,
            },
            Method {
                name: "reduce",
                id: N_ARR_REDUCE,
                length: 1,
            },
            Method {
                name: "forEach",
                id: N_ARR_FOREACH,
                length: 1,
            },
            Method {
                name: "slice",
                id: N_ARR_SLICE,
                length: 2,
            },
            Method {
                name: "indexOf",
                id: N_ARR_INDEX_OF,
                length: 1,
            },
            Method {
                name: "includes",
                id: N_ARR_INCLUDES,
                length: 1,
            },
            Method {
                name: "concat",
                id: N_ARR_CONCAT,
                length: 1,
            },
            Method {
                name: "find",
                id: N_ARR_FIND,
                length: 1,
            },
            Method {
                name: "reduceRight",
                id: N_ARR_REDUCE_RIGHT,
                length: 1,
            },
            Method {
                name: "lastIndexOf",
                id: N_ARR_LAST_INDEX_OF,
                length: 1,
            },
            Method {
                name: "findLast",
                id: N_ARR_FIND_LAST,
                length: 1,
            },
            Method {
                name: "findLastIndex",
                id: N_ARR_FIND_LAST_INDEX,
                length: 1,
            },
            Method {
                name: "reverse",
                id: N_ARR_REVERSE,
                length: 0,
            },
            Method {
                name: "fill",
                id: N_ARR_FILL,
                length: 1,
            },
            Method {
                name: "copyWithin",
                id: N_ARR_COPY_WITHIN,
                length: 2,
            },
            Method {
                name: "splice",
                id: N_ARR_SPLICE,
                length: 2,
            },
            Method {
                name: "sort",
                id: N_ARR_SORT,
                length: 1,
            },
            Method {
                name: "with",
                id: N_ARR_WITH,
                length: 2,
            },
            Method {
                name: "toReversed",
                id: N_ARR_TO_REVERSED,
                length: 0,
            },
            Method {
                name: "toSorted",
                id: N_ARR_TO_SORTED,
                length: 1,
            },
            Method {
                name: "toSpliced",
                id: N_ARR_TO_SPLICED,
                length: 2,
            },
            Method {
                name: "keys",
                id: N_ARR_KEYS,
                length: 0,
            },
            Method {
                name: "entries",
                id: N_ARR_ENTRIES,
                length: 0,
            },
            Method {
                name: "findIndex",
                id: N_ARR_FIND_INDEX,
                length: 1,
            },
            Method {
                name: "some",
                id: N_ARR_SOME,
                length: 1,
            },
            Method {
                name: "every",
                id: N_ARR_EVERY,
                length: 1,
            },
            Method {
                name: "at",
                id: N_ARR_AT,
                length: 1,
            },
            Method {
                name: "flat",
                id: N_ARR_FLAT,
                length: 0,
            },
            Method {
                name: "flatMap",
                id: N_ARR_FLAT_MAP,
                length: 1,
            },
        ],
    )?;
    let array_iter = make_fn(scope, "values", 0, N_ARR_ITER, function_proto, false)?;
    def_gc(scope, array_proto, "values", array_iter, true, false, true)?;
    // ECMA-262 §23.1.3.34: the values method and the @@iterator property are
    // the same function object — arguments objects borrow it as their own
    // iterator, so identity is observable across every surface.
    def_sym(scope, array_proto, SYM_ITERATOR, array_iter)?;
    // ECMA-262 §23.1.3.1: the @@unscopables record is a null-prototype object
    // whose true-valued entries hide the named methods in `with` blocks.
    let unscopables = blank(scope, KIND_ORDINARY)?;
    for key in [
        "at",
        "copyWithin",
        "entries",
        "fill",
        "find",
        "findIndex",
        "findLast",
        "findLastIndex",
        "flat",
        "flatMap",
        "includes",
        "keys",
        "toReversed",
        "toSorted",
        "toSpliced",
        "values",
    ] {
        def_num(
            scope,
            unscopables,
            key,
            value::bool_bits(true),
            true,
            true,
            true,
        )?;
    }
    // §23.1.3.32: { [[Writable]]: false, [[Enumerable]]: false,
    // [[Configurable]]: true }.
    def_gc_key(
        scope,
        array_proto,
        Key::Sym(SYM_UNSCOPABLES),
        unscopables,
        false,
        false,
        true,
    )?;
    install(
        scope,
        string_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "charAt",
                id: N_STR_CHAR_AT,
                length: 1,
            },
            Method {
                name: "charCodeAt",
                id: N_STR_CHAR_CODE_AT,
                length: 1,
            },
            Method {
                name: "slice",
                id: N_STR_SLICE,
                length: 2,
            },
            Method {
                name: "substring",
                id: N_STR_SUBSTRING,
                length: 2,
            },
            Method {
                name: "substr",
                id: N_STR_SUBSTR,
                length: 2,
            },
            Method {
                name: "anchor",
                id: N_STR_ANCHOR,
                length: 1,
            },
            Method {
                name: "big",
                id: N_STR_BIG,
                length: 0,
            },
            Method {
                name: "blink",
                id: N_STR_BLINK,
                length: 0,
            },
            Method {
                name: "bold",
                id: N_STR_BOLD,
                length: 0,
            },
            Method {
                name: "fixed",
                id: N_STR_FIXED,
                length: 0,
            },
            Method {
                name: "fontcolor",
                id: N_STR_FONTCOLOR,
                length: 1,
            },
            Method {
                name: "fontsize",
                id: N_STR_FONTSIZE,
                length: 1,
            },
            Method {
                name: "italics",
                id: N_STR_ITALICS,
                length: 0,
            },
            Method {
                name: "link",
                id: N_STR_LINK,
                length: 1,
            },
            Method {
                name: "small",
                id: N_STR_SMALL,
                length: 0,
            },
            Method {
                name: "strike",
                id: N_STR_STRIKE,
                length: 0,
            },
            Method {
                name: "sub",
                id: N_STR_SUB,
                length: 0,
            },
            Method {
                name: "sup",
                id: N_STR_SUP,
                length: 0,
            },
            Method {
                name: "indexOf",
                id: N_STR_INDEX_OF,
                length: 1,
            },
            Method {
                name: "concat",
                id: N_STR_CONCAT,
                length: 1,
            },
            Method {
                name: "lastIndexOf",
                id: N_STR_LAST_INDEX_OF,
                length: 1,
            },
            Method {
                name: "includes",
                id: N_STR_INCLUDES,
                length: 1,
            },
            Method {
                name: "split",
                id: N_STR_SPLIT,
                length: 2,
            },
            Method {
                name: "toLowerCase",
                id: N_STR_LOWER,
                length: 0,
            },
            Method {
                name: "toLocaleLowerCase",
                id: N_STR_LOCALE_LOWER,
                length: 0,
            },
            Method {
                name: "toUpperCase",
                id: N_STR_UPPER,
                length: 0,
            },
            Method {
                name: "toLocaleUpperCase",
                id: N_STR_LOCALE_UPPER,
                length: 0,
            },
            Method {
                name: "trim",
                id: N_STR_TRIM,
                length: 0,
            },
            Method {
                name: "at",
                id: N_STR_AT,
                length: 1,
            },
            Method {
                name: "match",
                id: N_STR_MATCH,
                length: 1,
            },
            Method {
                name: "matchAll",
                id: N_STR_MATCHALL,
                length: 1,
            },
            Method {
                name: "search",
                id: N_STR_SEARCH,
                length: 1,
            },
            Method {
                name: "replace",
                id: N_STR_REPLACE,
                length: 2,
            },
            Method {
                name: "replaceAll",
                id: N_STR_REPLACE_ALL,
                length: 2,
            },
            Method {
                name: "normalize",
                id: N_STR_NORMALIZE,
                length: 0,
            },
            Method {
                name: "isWellFormed",
                id: N_STR_IS_WELL_FORMED,
                length: 0,
            },
            Method {
                name: "toWellFormed",
                id: N_STR_TO_WELL_FORMED,
                length: 0,
            },
            Method {
                name: "startsWith",
                id: N_STR_STARTS,
                length: 1,
            },
            Method {
                name: "endsWith",
                id: N_STR_ENDS,
                length: 1,
            },
            Method {
                name: "toString",
                id: N_STR_TO_STRING,
                length: 0,
            },
            Method {
                name: "valueOf",
                id: N_STR_VALUE_OF,
                length: 0,
            },
        ],
    )?;
    let string_iter = make_fn(
        scope,
        "[Symbol.iterator]",
        0,
        N_STR_ITER,
        function_proto,
        false,
    )?;
    def_sym(scope, string_proto, SYM_ITERATOR, string_iter)?;
    // Annex B.2.3.3: `trimLeft`/`trimRight` are the *same function objects* as
    // `trimStart`/`trimEnd`, so both names install from one creation each.
    let trim_start = make_fn(
        scope,
        "trimStart",
        0,
        N_STR_TRIM_START,
        function_proto,
        false,
    )?;
    def_gc(
        scope,
        string_proto,
        "trimStart",
        trim_start,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        string_proto,
        "trimLeft",
        trim_start,
        true,
        false,
        true,
    )?;
    let trim_end = make_fn(scope, "trimEnd", 0, N_STR_TRIM_END, function_proto, false)?;
    def_gc(scope, string_proto, "trimEnd", trim_end, true, false, true)?;
    let repeat = make_fn(scope, "repeat", 1, N_STR_REPEAT, function_proto, false)?;
    def_gc(scope, string_proto, "repeat", repeat, true, false, true)?;
    let cpa = make_fn(
        scope,
        "codePointAt",
        1,
        N_STR_CODE_POINT_AT,
        function_proto,
        false,
    )?;
    def_gc(scope, string_proto, "codePointAt", cpa, true, false, true)?;
    let locale_compare = make_fn(
        scope,
        "localeCompare",
        1,
        N_STR_LOCALE_COMPARE,
        function_proto,
        false,
    )?;
    def_gc(
        scope,
        string_proto,
        "localeCompare",
        locale_compare,
        true,
        false,
        true,
    )?;
    let pad_start = make_fn(scope, "padStart", 1, N_STR_PAD_START, function_proto, false)?;
    def_gc(
        scope,
        string_proto,
        "padStart",
        pad_start,
        true,
        false,
        true,
    )?;
    let pad_end = make_fn(scope, "padEnd", 1, N_STR_PAD_END, function_proto, false)?;
    def_gc(scope, string_proto, "padEnd", pad_end, true, false, true)?;
    def_gc(
        scope,
        string_proto,
        "trimRight",
        trim_end,
        true,
        false,
        true,
    )?;
    install(
        scope,
        number_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "toString",
                id: N_NUM_TO_STRING,
                length: 1,
            },
            Method {
                name: "toLocaleString",
                id: N_NUM_TO_LOCALE_STRING,
                length: 0,
            },
            Method {
                name: "valueOf",
                id: N_NUM_VALUE_OF,
                length: 0,
            },
            Method {
                name: "toFixed",
                id: N_NUM_TO_FIXED,
                length: 1,
            },
            Method {
                name: "toExponential",
                id: N_NUM_TO_EXPONENTIAL,
                length: 1,
            },
            Method {
                name: "toPrecision",
                id: N_NUM_TO_PRECISION,
                length: 1,
            },
        ],
    )?;
    install(
        scope,
        boolean_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "toString",
                id: N_BOOL_TO_STRING,
                length: 0,
            },
            Method {
                name: "valueOf",
                id: N_BOOL_VALUE_OF,
                length: 0,
            },
        ],
    )?;
    install(
        scope,
        regexp_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "test",
                id: N_RE_TEST,
                length: 1,
            },
            Method {
                name: "exec",
                id: N_RE_EXEC,
                length: 1,
            },
            Method {
                name: "toString",
                id: N_RE_TO_STRING,
                length: 0,
            },
            Method {
                name: "compile",
                id: N_RE_COMPILE,
                length: 2,
            },
        ],
    )?;
    install(
        scope,
        error_proto,
        object_proto,
        string_proto,
        function_proto,
        &[Method {
            name: "toString",
            id: N_ERR_TO_STRING,
            length: 0,
        }],
    )?;
    def_str(
        scope,
        error_proto,
        string_proto,
        "name",
        "Error",
        true,
        false,
        true,
    )?;
    def_str(
        scope,
        error_proto,
        string_proto,
        "message",
        "",
        true,
        false,
        true,
    )?;
    def_str(
        scope,
        type_error_proto,
        string_proto,
        "name",
        "TypeError",
        true,
        false,
        true,
    )?;
    def_str(
        scope,
        type_error_proto,
        string_proto,
        "message",
        "",
        true,
        false,
        true,
    )?;
    def_str(
        scope,
        reference_error_proto,
        string_proto,
        "name",
        "ReferenceError",
        true,
        false,
        true,
    )?;
    def_str(
        scope,
        reference_error_proto,
        string_proto,
        "message",
        "",
        true,
        false,
        true,
    )?;
    def_str(
        scope,
        syntax_error_proto,
        string_proto,
        "name",
        "SyntaxError",
        true,
        false,
        true,
    )?;
    def_str(
        scope,
        syntax_error_proto,
        string_proto,
        "message",
        "",
        true,
        false,
        true,
    )?;
    def_str(
        scope,
        range_error_proto,
        string_proto,
        "name",
        "RangeError",
        true,
        false,
        true,
    )?;
    def_str(
        scope,
        range_error_proto,
        string_proto,
        "message",
        "",
        true,
        false,
        true,
    )?;
    def_str(
        scope,
        eval_error_proto,
        string_proto,
        "name",
        "EvalError",
        true,
        false,
        true,
    )?;
    def_str(
        scope,
        eval_error_proto,
        string_proto,
        "message",
        "",
        true,
        false,
        true,
    )?;
    def_str(
        scope,
        uri_error_proto,
        string_proto,
        "name",
        "URIError",
        true,
        false,
        true,
    )?;
    def_str(
        scope,
        uri_error_proto,
        string_proto,
        "message",
        "",
        true,
        false,
        true,
    )?;
    // Spec: ECMA-262 §20.5.7.3.2–3. Writable, non-enumerable, configurable.
    def_str(
        scope,
        aggregate_error_proto,
        string_proto,
        "name",
        "AggregateError",
        true,
        false,
        true,
    )?;
    def_str(
        scope,
        suppressed_error_proto,
        string_proto,
        "name",
        "SuppressedError",
        true,
        false,
        true,
    )?;
    def_str(
        scope,
        suppressed_error_proto,
        string_proto,
        "message",
        "",
        true,
        false,
        true,
    )?;
    def_str(
        scope,
        aggregate_error_proto,
        string_proto,
        "message",
        "",
        true,
        false,
        true,
    )?;
    let next = make_fn(scope, "next", 0, N_ITER_NEXT, function_proto, false)?;
    def_gc(scope, iter_proto, "next", next, true, false, true)?;
    let iter_self = make_fn(
        scope,
        "[Symbol.iterator]",
        0,
        N_ITER_SELF,
        function_proto,
        false,
    )?;
    def_sym(scope, iter_proto, SYM_ITERATOR, iter_self)?;
    let arr_iter_tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(crate::cell::KIND_STRING);
        cell.extensible = false;
        "Array Iterator".clone_into(&mut cell.text);
        cell.proto = token.field(string_proto);
        cell
    })?;
    def_gc_key(
        scope,
        iter_proto,
        Key::Sym(SYM_TO_STRING_TAG),
        arr_iter_tag,
        false,
        false,
        true,
    )?;

    install(
        scope,
        object_ctor,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "keys",
                id: N_OBJ_KEYS,
                length: 1,
            },
            Method {
                name: "groupBy",
                id: N_OBJ_GROUP_BY,
                length: 2,
            },
            Method {
                name: "assign",
                id: N_OBJ_ASSIGN,
                length: 2,
            },
            Method {
                name: "getPrototypeOf",
                id: N_OBJ_GET_PROTO,
                length: 1,
            },
            Method {
                name: "setPrototypeOf",
                id: N_OBJ_SET_PROTO,
                length: 2,
            },
            Method {
                name: "defineProperty",
                id: N_OBJ_DEFINE,
                length: 3,
            },
            Method {
                name: "defineProperties",
                id: N_OBJ_DEFINE_PROPERTIES,
                length: 2,
            },
            Method {
                name: "entries",
                id: N_OBJ_ENTRIES,
                length: 1,
            },
            Method {
                name: "fromEntries",
                id: N_OBJ_FROM_ENTRIES,
                length: 1,
            },
            Method {
                name: "values",
                id: N_OBJ_VALUES,
                length: 1,
            },
            Method {
                name: "getOwnPropertyDescriptors",
                id: N_OBJ_GET_OWN_DESCS,
                length: 1,
            },
            Method {
                name: "is",
                id: N_OBJ_IS,
                length: 2,
            },
            Method {
                name: "create",
                id: N_OBJ_CREATE,
                length: 2,
            },
            Method {
                name: "preventExtensions",
                id: N_OBJ_PREVENT,
                length: 1,
            },
            Method {
                name: "freeze",
                id: N_OBJ_FREEZE,
                length: 1,
            },
            Method {
                name: "isFrozen",
                id: N_OBJ_IS_FROZEN,
                length: 1,
            },
            Method {
                name: "seal",
                id: N_OBJ_SEAL,
                length: 1,
            },
            Method {
                name: "isSealed",
                id: N_OBJ_IS_SEALED,
                length: 1,
            },
            Method {
                name: "isExtensible",
                id: N_OBJ_IS_EXT,
                length: 1,
            },
            Method {
                name: "hasOwn",
                id: N_OBJ_HAS_OWN,
                length: 2,
            },
            Method {
                name: "getOwnPropertyDescriptor",
                id: N_OBJ_GET_OWN_DESC,
                length: 2,
            },
            Method {
                name: "getOwnPropertyNames",
                id: N_OBJ_GET_OWN_NAMES,
                length: 1,
            },
            Method {
                name: "getOwnPropertySymbols",
                id: N_OBJ_GET_OWN_SYMBOLS,
                length: 1,
            },
        ],
    )?;
    let is_array = make_fn(scope, "isArray", 1, N_ARR_IS_ARRAY, function_proto, false)?;
    def_gc(scope, array_ctor, "isArray", is_array, true, false, true)?;
    let from_async = make_fn(
        scope,
        "fromAsync",
        1,
        N_ARRAY_FROM_ASYNC,
        function_proto,
        false,
    )?;
    def_gc(
        scope,
        array_ctor,
        "fromAsync",
        from_async,
        true,
        false,
        true,
    )?;
    let from = make_fn(scope, "from", 1, N_ARR_FROM, function_proto, false)?;
    def_gc(scope, array_ctor, "from", from, true, false, true)?;
    let of = make_fn(scope, "of", 0, N_ARR_OF, function_proto, false)?;
    def_gc(scope, array_ctor, "of", of, true, false, true)?;
    let from_code_point = make_fn(
        scope,
        "fromCodePoint",
        1,
        N_STR_FROM_CODE_POINT,
        function_proto,
        false,
    )?;
    def_gc(
        scope,
        string_ctor,
        "fromCodePoint",
        from_code_point,
        true,
        false,
        true,
    )?;
    let from_char_code = make_fn(
        scope,
        "fromCharCode",
        1,
        N_STR_FROM_CHAR_CODE,
        function_proto,
        false,
    )?;
    def_gc(
        scope,
        string_ctor,
        "fromCharCode",
        from_char_code,
        true,
        false,
        true,
    )?;
    let str_raw_fn = make_fn(scope, "raw", 1, N_STR_RAW, function_proto, false)?;
    def_gc(scope, string_ctor, "raw", str_raw_fn, true, false, true)?;
    let sym_for = make_fn(scope, "for", 1, N_SYM_FOR, function_proto, false)?;
    let sym_key = make_fn(scope, "keyFor", 1, N_SYM_KEY_FOR, function_proto, false)?;
    def_gc(scope, symbol_ctor, "for", sym_for, true, false, true)?;
    def_gc(scope, symbol_ctor, "keyFor", sym_key, true, false, true)?;
    def_num(
        scope,
        symbol_ctor,
        "iterator",
        value::symbol_bits(SYM_ITERATOR),
        false,
        false,
        false,
    )?;
    def_num(
        scope,
        symbol_ctor,
        "unscopables",
        value::symbol_bits(SYM_UNSCOPABLES),
        false,
        false,
        false,
    )?;
    def_num(
        scope,
        symbol_ctor,
        "toPrimitive",
        value::symbol_bits(SYM_TO_PRIMITIVE),
        false,
        false,
        false,
    )?;
    def_num(
        scope,
        symbol_ctor,
        "toStringTag",
        value::symbol_bits(SYM_TO_STRING_TAG),
        false,
        false,
        false,
    )?;
    def_num(
        scope,
        symbol_ctor,
        "species",
        value::symbol_bits(SYM_SPECIES),
        false,
        false,
        false,
    )?;
    for (name, symbol) in [
        ("hasInstance", SYM_HAS_INSTANCE),
        ("isConcatSpreadable", SYM_IS_CONCAT_SPREADABLE),
        ("match", SYM_MATCH),
        ("matchAll", SYM_MATCH_ALL),
        ("replace", SYM_REPLACE),
        ("search", SYM_SEARCH),
        ("split", SYM_SPLIT),
        ("asyncIterator", SYM_ASYNC_ITERATOR),
        ("dispose", SYM_DISPOSE),
        ("asyncDispose", SYM_ASYNC_DISPOSE),
    ] {
        def_num(
            scope,
            symbol_ctor,
            name,
            value::symbol_bits(symbol),
            false,
            false,
            false,
        )?;
    }

    let math = ordinary(scope)?;
    let math_tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(crate::cell::KIND_STRING);
        cell.extensible = false;
        "Math".clone_into(&mut cell.text);
        cell.proto = token.field(string_proto);
        cell
    })?;
    def_gc_key(
        scope,
        math,
        Key::Sym(SYM_TO_STRING_TAG),
        math_tag,
        false,
        false,
        true,
    )?;
    set_proto(scope, math, object_proto)?;
    install(
        scope,
        math,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "abs",
                id: N_MATH_ABS,
                length: 1,
            },
            Method {
                name: "floor",
                id: N_MATH_FLOOR,
                length: 1,
            },
            Method {
                name: "ceil",
                id: N_MATH_CEIL,
                length: 1,
            },
            Method {
                name: "round",
                id: N_MATH_ROUND,
                length: 1,
            },
            Method {
                name: "min",
                id: N_MATH_MIN,
                length: 2,
            },
            Method {
                name: "max",
                id: N_MATH_MAX,
                length: 2,
            },
            Method {
                name: "pow",
                id: N_MATH_POW,
                length: 2,
            },
            Method {
                name: "sqrt",
                id: N_MATH_SQRT,
                length: 1,
            },
            Method {
                name: "random",
                id: N_MATH_RANDOM,
                length: 0,
            },
            Method {
                name: "sin",
                id: N_MATH_SIN,
                length: 1,
            },
            Method {
                name: "cos",
                id: N_MATH_COS,
                length: 1,
            },
            Method {
                name: "tan",
                id: N_MATH_TAN,
                length: 1,
            },
            Method {
                name: "asin",
                id: N_MATH_ASIN,
                length: 1,
            },
            Method {
                name: "acos",
                id: N_MATH_ACOS,
                length: 1,
            },
            Method {
                name: "atan",
                id: N_MATH_ATAN,
                length: 1,
            },
            Method {
                name: "atan2",
                id: N_MATH_ATAN2,
                length: 2,
            },
            Method {
                name: "exp",
                id: N_MATH_EXP,
                length: 1,
            },
            Method {
                name: "log",
                id: N_MATH_LOG,
                length: 1,
            },
            Method {
                name: "log2",
                id: N_MATH_LOG2,
                length: 1,
            },
            Method {
                name: "log10",
                id: N_MATH_LOG10,
                length: 1,
            },
            Method {
                name: "log1p",
                id: N_MATH_LOG1P,
                length: 1,
            },
            Method {
                name: "expm1",
                id: N_MATH_EXPM1,
                length: 1,
            },
            Method {
                name: "cbrt",
                id: N_MATH_CBRT,
                length: 1,
            },
            Method {
                name: "hypot",
                id: N_MATH_HYPOT,
                length: 2,
            },
            Method {
                name: "sumPrecise",
                id: N_MATH_SUM_PRECISE,
                length: 1,
            },
            Method {
                name: "sign",
                id: N_MATH_SIGN,
                length: 1,
            },
            Method {
                name: "trunc",
                id: N_MATH_TRUNC,
                length: 1,
            },
            Method {
                name: "clz32",
                id: N_MATH_CLZ32,
                length: 1,
            },
            Method {
                name: "imul",
                id: N_MATH_IMUL,
                length: 2,
            },
            Method {
                name: "fround",
                id: N_MATH_FROUND,
                length: 1,
            },
            Method {
                name: "f16round",
                id: N_MATH_F16ROUND,
                length: 1,
            },
            Method {
                name: "sinh",
                id: N_MATH_SINH,
                length: 1,
            },
            Method {
                name: "cosh",
                id: N_MATH_COSH,
                length: 1,
            },
            Method {
                name: "tanh",
                id: N_MATH_TANH,
                length: 1,
            },
            Method {
                name: "asinh",
                id: N_MATH_ASINH,
                length: 1,
            },
            Method {
                name: "acosh",
                id: N_MATH_ACOSH,
                length: 1,
            },
            Method {
                name: "atanh",
                id: N_MATH_ATANH,
                length: 1,
            },
        ],
    )?;
    def_num(
        scope,
        math,
        "PI",
        value::float_bits(std::f64::consts::PI),
        false,
        false,
        false,
    )?;
    def_num(
        scope,
        math,
        "E",
        value::float_bits(std::f64::consts::E),
        false,
        false,
        false,
    )?;
    for (name, constant) in [
        ("LN2", std::f64::consts::LN_2),
        ("LN10", std::f64::consts::LN_10),
        ("LOG2E", std::f64::consts::LOG2_E),
        ("LOG10E", std::f64::consts::LOG10_E),
        ("SQRT1_2", std::f64::consts::FRAC_1_SQRT_2),
        ("SQRT2", std::f64::consts::SQRT_2),
    ] {
        def_num(
            scope,
            math,
            name,
            value::float_bits(constant),
            false,
            false,
            false,
        )?;
    }
    let reflect = ordinary(scope)?;
    set_proto(scope, reflect, object_proto)?;
    install(
        scope,
        reflect,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "apply",
                id: N_REFLECT_APPLY,
                length: 3,
            },
            Method {
                name: "construct",
                id: N_REFLECT_CONSTRUCT,
                length: 2,
            },
            Method {
                name: "defineProperty",
                id: N_REFLECT_DEFINE_PROPERTY,
                length: 3,
            },
            Method {
                name: "deleteProperty",
                id: N_REFLECT_DELETE_PROPERTY,
                length: 2,
            },
            Method {
                name: "get",
                id: N_REFLECT_GET,
                length: 2,
            },
            Method {
                name: "getOwnPropertyDescriptor",
                id: N_REFLECT_GET_OWN_DESC,
                length: 2,
            },
            Method {
                name: "getPrototypeOf",
                id: N_REFLECT_GET_PROTO,
                length: 1,
            },
            Method {
                name: "has",
                id: N_REFLECT_HAS,
                length: 2,
            },
            Method {
                name: "isExtensible",
                id: N_REFLECT_IS_EXTENSIBLE,
                length: 1,
            },
            Method {
                name: "ownKeys",
                id: N_REFLECT_OWN_KEYS,
                length: 1,
            },
            Method {
                name: "preventExtensions",
                id: N_REFLECT_PREVENT_EXTENSIONS,
                length: 1,
            },
            Method {
                name: "set",
                id: N_REFLECT_SET,
                length: 3,
            },
            Method {
                name: "setPrototypeOf",
                id: N_REFLECT_SET_PROTO,
                length: 2,
            },
        ],
    )?;
    let reflect_tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_STRING);
        cell.extensible = false;
        "Reflect".clone_into(&mut cell.text);
        cell.proto = token.field(string_proto);
        cell
    })?;
    def_gc_key(
        scope,
        reflect,
        Key::Sym(SYM_TO_STRING_TAG),
        reflect_tag,
        false,
        false,
        true,
    )?;

    let json = ordinary(scope)?;
    set_proto(scope, json, object_proto)?;
    let json_tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(crate::cell::KIND_STRING);
        cell.extensible = false;
        "JSON".clone_into(&mut cell.text);
        cell.proto = token.field(string_proto);
        cell
    })?;
    def_gc_key(
        scope,
        json,
        Key::Sym(SYM_TO_STRING_TAG),
        json_tag,
        false,
        false,
        true,
    )?;
    install(
        scope,
        json,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "parse",
                id: N_JSON_PARSE,
                length: 2,
            },
            Method {
                name: "stringify",
                id: N_JSON_STRINGIFY,
                length: 3,
            },
            Method {
                name: "rawJSON",
                id: N_JSON_RAW_JSON,
                length: 1,
            },
            Method {
                name: "isRawJSON",
                id: N_JSON_IS_RAW_JSON,
                length: 1,
            },
        ],
    )?;

    let map_proto = ordinary(scope)?;
    set_proto(scope, map_proto, object_proto)?;
    let map_ctor = install_map(scope, map_proto, string_proto, function_proto)?;
    let map_group_by = make_fn(scope, "groupBy", 2, N_MAP_GROUP_BY, function_proto, false)?;
    def_gc(scope, map_ctor, "groupBy", map_group_by, true, false, true)?;
    let set_prototype = ordinary(scope)?;
    set_proto(scope, set_prototype, object_proto)?;
    let set_ctor = install_set(scope, set_prototype, string_proto, function_proto)?;
    let weak_map_proto = ordinary(scope)?;
    set_proto(scope, weak_map_proto, object_proto)?;
    let weak_map_ctor = install_weak_map(scope, weak_map_proto, string_proto, function_proto)?;
    let weak_set_proto = ordinary(scope)?;
    set_proto(scope, weak_set_proto, object_proto)?;
    let weak_set_ctor = install_weak_set(scope, weak_set_proto, string_proto, function_proto)?;
    let weak_ref_proto = ordinary(scope)?;
    set_proto(scope, weak_ref_proto, object_proto)?;
    let weak_ref_ctor = install_weak_ref(scope, weak_ref_proto, string_proto, function_proto)?;
    let final_reg_proto = ordinary(scope)?;
    set_proto(scope, final_reg_proto, object_proto)?;
    let final_reg_ctor = install_final_reg(scope, final_reg_proto, string_proto, function_proto)?;
    let disposable_proto = ordinary(scope)?;
    set_proto(scope, disposable_proto, object_proto)?;
    let disposable_ctor =
        install_disposable_stack(scope, disposable_proto, string_proto, function_proto)?;
    let async_disposable_proto = ordinary(scope)?;
    set_proto(scope, async_disposable_proto, object_proto)?;
    let async_disposable_ctor = install_async_disposable_stack(
        scope,
        async_disposable_proto,
        string_proto,
        function_proto,
    )?;
    let buffers = install_buffers(scope, object_proto, string_proto, function_proto)?;
    let (promise_proto, promise_ctor) =
        install_promise(scope, object_proto, string_proto, function_proto)?;
    let (date_proto, date_ctor) = install_date(scope, object_proto, string_proto, function_proto)?;
    let symbol_keys = blank(scope, KIND_ARRAY)?;

    // The test262 host object — ECMA-262 does not define it; the test262
    // harness contract requires detachArrayBuffer at minimum (INTERPRETING.md).
    let host_262 = ordinary(scope)?;
    set_proto(scope, host_262, object_proto)?;
    let detach = make_fn(
        scope,
        "detachArrayBuffer",
        1,
        N_262_DETACH,
        function_proto,
        false,
    )?;
    def_gc(
        scope,
        host_262,
        "detachArrayBuffer",
        detach,
        true,
        false,
        true,
    )?;
    // test262 host contract: `createRealm` bootstraps a fresh independent
    // intrinsic set inside the shared heap. Installed during bootstrap so
    // child realms can themselves create nested realms.
    let create_realm = make_fn(
        scope,
        "createRealm",
        0,
        N_262_CREATE_REALM,
        function_proto,
        false,
    )?;
    def_gc(
        scope,
        host_262,
        "createRealm",
        create_realm,
        true,
        false,
        true,
    )?;
    // test262 host contract: `evalScript` evaluates source as a classic
    // script in the current realm — the indirect-eval semantics already
    // implement exactly that instantiation path.
    let eval_script = make_fn(
        scope,
        "evalScript",
        1,
        N_262_EVAL_SCRIPT,
        function_proto,
        false,
    )?;
    def_gc(
        scope,
        host_262,
        "evalScript",
        eval_script,
        true,
        false,
        true,
    )?;

    // %ShadowRealm% (ShadowRealm proposal): one constructor/prototype pair per
    // realm intrinsic set. The prototype methods are plain natives; the
    // boundary itself is enforced by the VM (wrapped functions below).
    let shadow_realm_ctor =
        install_shadow_realm(scope, object_proto, function_proto, string_proto)?;

    // test262 host contract: the [[IsHTMLDDA]] object emulates `document.all`
    // for the annex-B emulation tests — an ordinary object in every respect
    // except the three typeof/equality/truthiness behaviors its kind carries.
    let htmldda = blank(scope, crate::cell::KIND_HTMLDDA)?;
    set_proto(scope, htmldda, object_proto)?;
    def_gc(scope, host_262, "IsHTMLDDA", htmldda, true, false, true)?;

    // %AbstractModuleSource% (ECMA-262 source phase). The constructor throws.
    // The @@toStringTag getter returns undefined unless `this` has
    // [[ModuleSourceClassName]] (`KIND_MODULE_SOURCE`).
    let module_source_proto = ordinary(scope)?;
    set_proto(scope, module_source_proto, object_proto)?;
    let module_source_ctor = ctor(
        scope,
        "AbstractModuleSource",
        0,
        N_ABSTRACT_MODULE_SOURCE,
        function_proto,
        module_source_proto,
    )?;
    let module_source_tag = make_fn(
        scope,
        "get [Symbol.toStringTag]",
        0,
        N_MODULE_SOURCE_TAG,
        function_proto,
        false,
    )?;
    def_accessor_pair_key(
        scope,
        module_source_proto,
        Key::Sym(SYM_TO_STRING_TAG),
        Some(module_source_tag),
        None,
    )?;
    def_gc(
        scope,
        host_262,
        "AbstractModuleSource",
        module_source_ctor,
        true,
        false,
        true,
    )?;

    // %Proxy% (ECMA-262 §28.2.1) — a constructor with no prototype object:
    // proxy instances derive every behavior from their target through the
    // trap machinery rather than inheriting from a shared prototype.
    let proxy_ctor_cell = make_fn(scope, "Proxy", 2, N_PROXY, function_proto, true)?;
    let proxy_revocable_fn = make_fn(
        scope,
        "revocable",
        2,
        N_PROXY_REVOCABLE,
        function_proto,
        false,
    )?;
    def_gc(
        scope,
        proxy_ctor_cell,
        "revocable",
        proxy_revocable_fn,
        true,
        false,
        true,
    )?;

    let global = ordinary(scope)?;
    set_proto(scope, global, object_proto)?;
    // Cross-realm brand identity for the RegExp prototype accessors: each
    // realm marks its `%RegExp.prototype%` with the realm-global on the unused
    // `target` edge, so a getter invoked on another realm's prototype is a
    // brand failure rather than a silent slot read
    // (ECMA-262 §22.2.6.5/§22.2.6.13). `%Function.prototype%` carries the same
    // mark because every callable inherits through it — the GetFunctionRealm
    // fallback for a builtin that has no explicit realm capture.
    mutate(scope, regexp_proto, |cell, token| {
        cell.target = token.field(global);
    })?;
    mutate(scope, function_proto, |cell, token| {
        cell.target = token.field(global);
    })?;
    // %ThrowTypeError% belongs to this realm: the TypeError it raises binds
    // this realm's %TypeError.prototype%, and arguments objects created by
    // this realm's functions share this one accessor pair (ECMA-262 §10.2.4).
    mutate(scope, throw_type_error, |cell, token| {
        cell.realm = token.field(global);
    })?;
    // Spec: ECMA-402 §8 — the `Intl` namespace and its service constructors.
    let intl = crate::intl::install(
        scope,
        object_proto,
        function_proto,
        string_proto,
        iterator_proto,
    )?;
    // Spec: WHATWG Encoding §7 — `TextEncoder`/`TextDecoder` are exposed on
    // every global scope and need no host services.
    let (text_encoder_ctor, text_decoder_ctor) =
        install_text_codec(scope, object_proto, string_proto, function_proto)?;
    // Spec: WebAssembly JS API §2 — the `WebAssembly` namespace over `ae-wasm`.
    let wasm = crate::exec::wasm_api::install(
        scope,
        object_proto,
        function_proto,
        string_proto,
        error_proto,
        error_ctor,
    )?;
    let globals: &[(&str, Gc<'_, JsCell>)] = &[
        ("$262", host_262),
        ("Object", object_ctor),
        ("Function", function_ctor),
        ("Array", array_ctor),
        ("Iterator", iterator_intrinsics.ctor),
        ("String", string_ctor),
        ("Number", number_ctor),
        ("Boolean", boolean_ctor),
        ("Error", error_ctor),
        ("TypeError", type_error_ctor),
        ("ReferenceError", reference_error_ctor),
        ("SyntaxError", syntax_error_ctor),
        ("RangeError", range_error_ctor),
        ("EvalError", eval_error_ctor),
        ("URIError", uri_error_ctor),
        ("AggregateError", aggregate_error_ctor),
        ("SuppressedError", suppressed_error_ctor),
        ("RegExp", regexp_ctor),
        ("Symbol", symbol_ctor),
        ("BigInt", bigint_ctor),
        ("Map", map_ctor),
        ("Set", set_ctor),
        ("WeakMap", weak_map_ctor),
        ("WeakSet", weak_set_ctor),
        ("WeakRef", weak_ref_ctor),
        ("FinalizationRegistry", final_reg_ctor),
        ("DisposableStack", disposable_ctor),
        ("AsyncDisposableStack", async_disposable_ctor),
        ("ArrayBuffer", buffers.array_buffer_ctor),
        ("SharedArrayBuffer", buffers.shared_array_buffer_ctor),
        ("Atomics", buffers.atomics),
        ("DataView", buffers.data_view_ctor),
        ("Promise", promise_ctor),
        ("Date", date_ctor),
        ("Math", math),
        ("JSON", json),
        ("Reflect", reflect),
        ("Proxy", proxy_ctor_cell),
        ("Intl", intl),
        ("TextEncoder", text_encoder_ctor),
        ("TextDecoder", text_decoder_ctor),
        ("WebAssembly", wasm),
        ("ShadowRealm", shadow_realm_ctor),
    ];
    for (name, cell) in globals {
        def_gc(scope, global, name, *cell, true, false, true)?;
    }
    for (element, ctor) in crate::buffer::ELEMENTS.iter().zip(buffers.typed_ctors) {
        def_gc(scope, global, element.name, ctor, true, false, true)?;
    }
    // Spec: ECMA-262 §19.2.4.2 et al. — each of these constructors owns a
    // configurable `get [Symbol.species]` accessor returning its receiver. The
    // shared getter native is receiver-generic, so one implementation serves
    // every constructor.
    for species_ctor in [
        array_ctor,
        regexp_ctor,
        map_ctor,
        set_ctor,
        buffers.array_buffer_ctor,
        buffers.shared_array_buffer_ctor,
    ] {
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
            species_ctor,
            Key::Sym(SYM_SPECIES),
            Some(species_getter),
            None,
        )?;
    }
    for method in [
        Method {
            name: "parseInt",
            id: N_PARSE_INT,
            length: 2,
        },
        Method {
            name: "parseFloat",
            id: N_PARSE_FLOAT,
            length: 1,
        },
        Method {
            name: "isNaN",
            id: N_IS_NAN,
            length: 1,
        },
        Method {
            name: "isFinite",
            id: N_IS_FINITE,
            length: 1,
        },
        Method {
            name: "escape",
            id: N_ESCAPE,
            length: 1,
        },
        Method {
            name: "unescape",
            id: N_UNESCAPE,
            length: 1,
        },
        Method {
            name: "encodeURI",
            id: N_ENCODE_URI,
            length: 1,
        },
        Method {
            name: "decodeURI",
            id: N_DECODE_URI,
            length: 1,
        },
        Method {
            name: "encodeURIComponent",
            id: N_ENCODE_URI_COMPONENT,
            length: 1,
        },
        Method {
            name: "decodeURIComponent",
            id: N_DECODE_URI_COMPONENT,
            length: 1,
        },
        Method {
            name: "eval",
            id: N_EVAL,
            length: 1,
        },
        Method {
            name: "structuredClone",
            id: N_STRUCTURED_CLONE,
            length: 1,
        },
        // Spec: WHATWG HTML, "Animation frames" — `Window` members, so they are
        // global properties of this realm's window.
        Method {
            name: "requestAnimationFrame",
            id: N_RAF_REQUEST,
            length: 1,
        },
        Method {
            name: "cancelAnimationFrame",
            id: N_RAF_CANCEL,
            length: 1,
        },
    ] {
        let func = make_fn(
            scope,
            method.name,
            method.length,
            method.id,
            function_proto,
            false,
        )?;
        let enumerable = matches!(
            method.name,
            "structuredClone" | "requestAnimationFrame" | "cancelAnimationFrame"
        );
        def_gc(scope, global, method.name, func, true, enumerable, true)?;
        // ECMA-262 §20.1.2.12-13: Number.parseInt/parseFloat ARE the global
        // functions — the same object installed in both places.
        if method.name == "parseInt" || method.name == "parseFloat" {
            def_gc(scope, number_ctor, method.name, func, true, false, true)?;
        }
    }
    // Spec: WHATWG HTML, "Animation frames": the callback list is `Window`
    // state, so it is created with the realm global and is available before a
    // document exists. The root keeps it alive across evaluation epochs.
    let animation_frames = crate::exec::install_animation_frames(scope, array_proto)?;
    def_gc(scope, global, "globalThis", global, true, false, true)?;
    def_num(
        scope,
        global,
        "undefined",
        value::undef(),
        false,
        false,
        false,
    )?;
    def_num(
        scope,
        global,
        "NaN",
        value::float_bits(f64::NAN),
        false,
        false,
        false,
    )?;
    def_num(
        scope,
        global,
        "Infinity",
        value::float_bits(f64::INFINITY),
        false,
        false,
        false,
    )?;

    install_temporal(
        scope,
        global,
        object_proto,
        string_proto,
        function_proto,
        date_proto,
    )?;

    // Spec: WHATWG HTML §8.1.5.3 (`queueMicrotask`) and §8.6 (`Performance`).
    // Both are part of the base Web IDL surface, so they exist in every realm
    // rather than only when an embedder installs a platform host.
    let performance = install_performance(
        scope,
        global,
        object_proto,
        string_proto,
        function_proto,
        array_proto,
    )?;
    // Spec: Web Cryptography API Level 2 §10 and §14. `crypto.getRandomValues`,
    // `crypto.randomUUID`, and `crypto.subtle` digest plus HMAC import/sign/verify.
    crate::exec::subtle_crypto::install(scope, global, object_proto, function_proto, string_proto)?;
    // Spec: WHATWG HTML §8.6 (`WindowOrWorkerGlobalScope` timers). Timers are
    // deterministic by construction: the host owns the clock and pumps
    // `Realm::run_due_timers`, so the queue starts empty at clock 0 with the
    // next id at 1. One rooted array holds every record, which keeps the queue
    // alive across the per-evaluation interpreter epoch and across a realm
    // snapshot (the root travels with the heap image).
    let timers = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ARRAY);
        cell.proto = token.field(array_proto);
        cell
    })?;
    def_num(
        scope,
        timers,
        "now",
        value::float_bits(0.0),
        true,
        false,
        false,
    )?;
    def_num(
        scope,
        timers,
        "next",
        value::float_bits(1.0),
        true,
        false,
        false,
    )?;
    // W3C Cooperative Scheduling of Background Tasks §4–§5:
    // `requestIdleCallback`, `cancelIdleCallback`, and `IdleDeadline`.
    let idle_queue = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ARRAY);
        cell.proto = token.field(array_proto);
        cell
    })?;
    def_num(
        scope,
        idle_queue,
        "next",
        value::float_bits(1.0),
        true,
        false,
        false,
    )?;
    def_gc(
        scope,
        timers,
        crate::exec::timers::IDLE_QUEUE_KEY,
        idle_queue,
        true,
        false,
        false,
    )?;
    let idle_deadline_proto = ordinary(scope)?;
    set_proto(scope, idle_deadline_proto, object_proto)?;
    def_accessor(
        scope,
        idle_deadline_proto,
        "didTimeout",
        N_IDLE_DEADLINE_DID_TIMEOUT,
        function_proto,
    )?;
    install(
        scope,
        idle_deadline_proto,
        object_proto,
        string_proto,
        function_proto,
        &[Method {
            name: "timeRemaining",
            id: N_IDLE_DEADLINE_TIME_REMAINING,
            length: 0,
        }],
    )?;
    def_brand(scope, idle_deadline_proto, string_proto, "IdleDeadline")?;
    let idle_deadline_ctor = def_interface(
        scope,
        "IdleDeadline",
        idle_deadline_proto,
        function_proto,
        None,
    )?;
    def_gc(
        scope,
        global,
        "IdleDeadline",
        idle_deadline_ctor,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        timers,
        crate::exec::timers::IDLE_PROTO_KEY,
        idle_deadline_proto,
        true,
        false,
        false,
    )?;
    for method in [
        Method {
            name: "setTimeout",
            id: N_SET_TIMEOUT,
            length: 1,
        },
        Method {
            name: "clearTimeout",
            id: N_CLEAR_TIMEOUT,
            length: 1,
        },
        Method {
            name: "setInterval",
            id: N_SET_INTERVAL,
            length: 1,
        },
        Method {
            name: "clearInterval",
            id: N_CLEAR_INTERVAL,
            length: 1,
        },
        Method {
            name: "requestIdleCallback",
            id: N_REQUEST_IDLE_CALLBACK,
            length: 1,
        },
        Method {
            name: "cancelIdleCallback",
            id: N_CANCEL_IDLE_CALLBACK,
            length: 1,
        },
    ] {
        let func = make_fn(
            scope,
            method.name,
            method.length,
            method.id,
            function_proto,
            false,
        )?;
        def_gc(scope, global, method.name, func, true, true, true)?;
    }

    let lexical = blank(scope, KIND_ENV)?;

    // `URL` and `URLSearchParams` are installable-independent platform objects
    // (WHATWG URL §6.1–§6.2): no host is consulted, so every realm gets them.
    let installed_url = install_web_url(scope, global, object_proto, string_proto, function_proto)?;

    // Realm capture for the constructor inventory: every function installed
    // as a global property is a constructable or callable builtin of this
    // realm, so its cell carries the realm-global for GetFunctionRealm-driven
    // prototype fallback and Function-constructor realm propagation
    // (ECMA-262 §7.3.24, §10.1.10).
    let ctor_indices: Vec<usize> = scope
        .get(global)?
        .props
        .iter()
        .enumerate()
        .filter(|(_, prop)| !prop.accessor)
        .map(|(index, _)| index)
        .collect();
    fn stamp_realm<'gc>(
        scope: &mut GcScope<'gc>,
        target: Gc<'gc, JsCell>,
        global: Gc<'gc, JsCell>,
    ) -> Result<(), GcError> {
        if scope.get(target)?.kind == KIND_FUNCTION {
            scope.mutate_cell(target, |cell, token| {
                cell.realm = token.field(global);
            })?;
        }
        Ok(())
    }
    for index in ctor_indices {
        let Some(target) = scope.read_field(global, |cell| &cell.props[index].value.edge)? else {
            continue;
        };
        if scope.get(target)?.kind != KIND_FUNCTION {
            continue;
        }
        stamp_realm(scope, target, global)?;
        // Prototype methods and statics run in the constructor's realm too:
        // `other.Function.prototype.apply` raising a TypeError must brand the
        // other realm's intrinsic. One property level covers the builtin
        // surface without walking user-installable structure.
        let mut nested: Vec<Gc<'_, JsCell>> = Vec::new();
        let proto_slot = scope.get(target)?.props.iter().position(|prop| {
            matches!(&prop.key, Key::Str(name) if name == "prototype") && !prop.accessor
        });
        if let Some(proto_index) = proto_slot {
            if let Some(proto_obj) =
                scope.read_field(target, |cell| &cell.props[proto_index].value.edge)?
            {
                nested.push(proto_obj);
            }
        }
        nested.push(target);
        for owner in nested {
            let member_indices: Vec<usize> = scope
                .get(owner)?
                .props
                .iter()
                .enumerate()
                .filter(|(_, prop)| !prop.accessor)
                .map(|(index, _)| index)
                .collect();
            for member_index in member_indices {
                if let Some(member) =
                    scope.read_field(owner, |cell| &cell.props[member_index].value.edge)?
                {
                    stamp_realm(scope, member, global)?;
                }
            }
        }
    }

    // `eval`'s captured environment is this realm's lexical env, so a
    // cross-realm call can restore both the global and the lexical root.
    let eval_slot =
        scope.get(global)?.props.iter().position(|prop| {
            matches!(&prop.key, Key::Str(name) if name == "eval") && !prop.accessor
        });
    if let Some(slot) = eval_slot
        && let Some(eval_fn) = scope.read_field(global, |cell| &cell.props[slot].value.edge)?
    {
        scope.mutate_cell(eval_fn, |cell, token| {
            cell.env = token.field(lexical);
        })?;
    }

    // `%TypedArray%.prototype.toString` is the very same function object as
    // `Array.prototype.toString` — the strictness typed arrays need arrives
    // through their own `join` override, which the shared generic delegates
    // to (ECMA-262 §23.2.3.31, §23.1.3.30).
    let to_string_slot = scope
        .get(array_proto)?
        .props
        .iter()
        .position(|prop| matches!(&prop.key, Key::Str(name) if name == "toString"));
    if let Some(slot) = to_string_slot {
        if let Some(shared) = scope.read_field(array_proto, |cell| &cell.props[slot].value.edge)? {
            def_gc(
                scope,
                buffers.typed_array_proto,
                "toString",
                shared,
                true,
                false,
                true,
            )?;
        }
    }
    // Spec: Console Standard §1. The namespace object is part of every realm;
    // this realm has no sink until `Realm::install_console` attaches one.
    let console = install_console(scope, global, object_proto, function_proto)?;
    let boot = Boot {
        global: scope.root(global)?,
        lexical: scope.root(lexical)?,
        object_proto: scope.root(object_proto)?,
        function_proto: scope.root(function_proto)?,
        async_function_proto: scope.root(async_function_proto)?,
        generator_proto: scope.root(generator_proto)?,
        iterator_helper_proto: scope.root(iterator_intrinsics.helper_proto)?,
        generator_function_proto: scope.root(generator_function_proto)?,
        generator_function_ctor: scope.root(generator_function_ctor)?,
        iterator_proto: scope.root(iterator_proto)?,
        async_generator_proto: scope.root(async_generator_proto)?,
        async_generator_function_proto: scope.root(async_generator_function_proto)?,
        async_generator_function_ctor: scope.root(async_generator_function_ctor)?,
        async_function_ctor: scope.root(async_function_ctor)?,
        array_proto: scope.root(array_proto)?,
        string_proto: scope.root(string_proto)?,
        number_proto: scope.root(number_proto)?,
        boolean_proto: scope.root(boolean_proto)?,
        symbol_proto: scope.root(symbol_proto)?,
        bigint_proto: scope.root(bigint_proto)?,
        error_proto: scope.root(error_proto)?,
        type_error_proto: scope.root(type_error_proto)?,
        reference_error_proto: scope.root(reference_error_proto)?,
        syntax_error_proto: scope.root(syntax_error_proto)?,
        range_error_proto: scope.root(range_error_proto)?,
        eval_error_proto: scope.root(eval_error_proto)?,
        uri_error_proto: scope.root(uri_error_proto)?,
        regexp_proto: scope.root(regexp_proto)?,
        iter_proto: scope.root(iter_proto)?,
        map_proto: scope.root(map_proto)?,
        set_proto: scope.root(set_prototype)?,
        weak_map_proto: scope.root(weak_map_proto)?,
        weak_ref_proto: scope.root(weak_ref_proto)?,
        disposable_proto: scope.root(disposable_proto)?,
        async_disposable_proto: scope.root(async_disposable_proto)?,
        final_reg_proto: scope.root(final_reg_proto)?,
        weak_set_proto: scope.root(weak_set_proto)?,
        array_buffer_proto: scope.root(buffers.array_buffer_proto)?,
        shared_array_buffer_proto: scope.root(buffers.shared_array_buffer_proto)?,
        data_view_proto: scope.root(buffers.data_view_proto)?,
        promise_proto: scope.root(promise_proto)?,
        date_proto: scope.root(date_proto)?,
        promise_ctor: scope.root(promise_ctor)?,
        error_ctor: scope.root(error_ctor)?,
        object_ctor: scope.root(object_ctor)?,
        aggregate_error_proto: scope.root(aggregate_error_proto)?,
        suppressed_error_proto: scope.root(suppressed_error_proto)?,
        typed_array_proto: scope.root(buffers.typed_array_proto)?,
        typed_protos: rooted_typed_protos(scope, buffers.typed_protos)?,
        symbol_keys: scope.root(symbol_keys)?,
        url_proto: installed_url.url_proto,
        url_search_params_proto: installed_url.search_params_proto,
        url_base: installed_url.base,
        performance: performance.object,
        performance_timing: performance.timing,
        performance_last_error: performance.last_error,
        console_counters: console.counters,
        console_timers: console.timers,
        timers: scope.root(timers)?,
        animation_frames: scope.root(animation_frames)?,
    };
    // A realm's canonical intrinsic table: `$262.createRealm` eval and every
    // realm-relative intrinsic lookup (GetFunctionRealm twins) read the same
    // slots. The table hangs off the realm-global's `target` edge, which the
    // global marks as itself through `realm`, so a marker can be validated
    // without trusting an arbitrary `target` reference.
    let mut handles = intrinsic_slot_handles(scope, &boot)?;
    handles.push(array_iter);
    let slots = ordinary(scope)?;
    for (index, handle) in handles.iter().enumerate() {
        def_gc(
            scope,
            slots,
            &index.to_string(),
            *handle,
            false,
            false,
            false,
        )?;
    }
    mutate(scope, global, |cell, token| {
        cell.target = token.field(slots);
        cell.realm = token.field(global);
    })?;
    Ok(boot)
}
