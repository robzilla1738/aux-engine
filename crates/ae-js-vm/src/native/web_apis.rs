use super::*;

/// One builtin accessor: `{ [[Enumerable]]: false }`, as ECMA-262 requires for
/// the built-in prototypes and constructors that are installed with it.
pub(super) fn def_accessor<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    key: &str,
    id: u32,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    let getter = make_fn(scope, &format!("get {key}"), 0, id, function_proto, false)?;
    def_getter(scope, obj, key, getter)
}

/// One Web IDL attribute with only a getter, enumerable.
///
/// Spec: WHATWG Web IDL §3.7.3: an attribute property is
/// `{ [[Get]]: G, [[Set]]: undefined, [[Enumerable]]: true, [[Configurable]]: true }`.
pub(crate) fn def_dom_attribute<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    key: &str,
    id: u32,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    let getter = make_fn(scope, &format!("get {key}"), 0, id, function_proto, false)?;
    def_dom_attribute_pair(scope, obj, key, Some(getter), None)
}

/// One Web IDL attribute with a getter and optional setter, enumerable.
///
/// Spec: WHATWG Web IDL §3.7.3: an attribute property is
/// `{ [[Get]]: G, [[Set]]: S, [[Enumerable]]: true, [[Configurable]]: true }`.
pub(super) fn def_dom_attribute_pair<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    key: &str,
    getter: Option<Gc<'gc, JsCell>>,
    setter: Option<Gc<'gc, JsCell>>,
) -> Result<(), GcError> {
    def_accessor_pair_key_enumerable(scope, obj, Key::Str(key.into()), getter, setter, true)
}

/// Defines one Web IDL attribute with a getter and optional setter.
///
/// Used by the HTML forms interfaces, whose reflected members are all plain
/// getter/setter pairs (WHATWG HTML §4.10); the accessor functions carry the
/// same `[native code]` shape as [`def_accessor`].
pub(crate) fn def_dom_accessor<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    key: &str,
    getter_id: u32,
    setter_id: Option<u32>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    let getter = make_fn(
        scope,
        &format!("get {key}"),
        0,
        getter_id,
        function_proto,
        false,
    )?;
    let setter = match setter_id {
        Some(id) => Some(make_fn(
            scope,
            &format!("set {key}"),
            1,
            id,
            function_proto,
            false,
        )?),
        None => None,
    };
    def_dom_attribute_pair(scope, obj, key, Some(getter), setter)
}

/// Installs the Web IDL `@@unscopables` record for `[Unscopable]` members.
///
/// Spec: WHATWG Web IDL §3.7.1: when an interface has `[Unscopable]` members,
/// the interface prototype object gets a `@@unscopables` data property
/// `{ [[Writable]]: false, [[Enumerable]]: false, [[Configurable]]: true }`
/// whose value is a null-prototype object with each member name mapped to
/// `true` (writable, enumerable, configurable).
pub(super) fn def_dom_unscopables<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    names: &[&str],
) -> Result<(), GcError> {
    let unscopables = blank(scope, KIND_ORDINARY)?;
    for name in names {
        def_num(
            scope,
            unscopables,
            name,
            value::bool_bits(true),
            true,
            true,
            true,
        )?;
    }
    def_gc_key(
        scope,
        proto,
        Key::Sym(SYM_UNSCOPABLES),
        unscopables,
        false,
        false,
        true,
    )
}

/// Installs the `ParentNode` mixin surface (WHATWG DOM §4.2.5).
pub(super) fn install_parent_node_mixin<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    for (key, id) in [
        ("children", N_DOM_CHILDREN),
        ("firstElementChild", N_DOM_FIRST_ELEMENT_CHILD),
        ("lastElementChild", N_DOM_LAST_ELEMENT_CHILD),
        ("childElementCount", N_DOM_CHILD_ELEMENT_COUNT),
    ] {
        def_dom_attribute(scope, proto, key, id, function_proto)?;
    }
    install_enumerable(
        scope,
        proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "prepend",
                id: N_DOM_PREPEND,
                length: 0,
            },
            Method {
                name: "append",
                id: N_DOM_APPEND,
                length: 0,
            },
            Method {
                name: "replaceChildren",
                id: N_DOM_REPLACE_CHILDREN,
                length: 0,
            },
            Method {
                name: "moveBefore",
                id: N_DOM_MOVE_BEFORE,
                length: 2,
            },
        ],
    )
}

/// Installs the `NonDocumentTypeChildNode` mixin surface (WHATWG DOM §4.2.5).
pub(super) fn install_non_document_type_child_node_mixin<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    for (key, id) in [
        ("previousElementSibling", N_DOM_PREVIOUS_ELEMENT_SIBLING),
        ("nextElementSibling", N_DOM_NEXT_ELEMENT_SIBLING),
    ] {
        def_dom_attribute(scope, proto, key, id, function_proto)?;
    }
    Ok(())
}

/// Installs the `ChildNode` mixin surface (WHATWG DOM §4.2.4).
pub(super) fn install_child_node_mixin<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    install_enumerable(
        scope,
        proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "before",
                id: N_DOM_BEFORE,
                length: 0,
            },
            Method {
                name: "after",
                id: N_DOM_AFTER,
                length: 0,
            },
            Method {
                name: "replaceWith",
                id: N_DOM_REPLACE_WITH,
                length: 0,
            },
            Method {
                name: "remove",
                id: N_DOM_REMOVE,
                length: 0,
            },
        ],
    )
}

/// Installs a batch of reflected HTML attribute accessors on `proto`.
///
/// The native entry points read the attribute or state slot from the
/// accessor function's hidden metadata (`text`, `primitive_id`, `number`), so
/// one native implementation serves every reflected property while each
/// getter/setter function retains its Web IDL `get`/`set` name and length.
pub(super) fn install_reflect_specs<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    specs: &[(&'static str, u32, &'static str, f64, bool)],
) -> Result<(), GcError> {
    for &(name, kind, attr, default, writable) in specs {
        // Existing hand-written reflection (URL-valued `src`, unsigned-long
        // image dimensions, form controls, ...) is richer than generic
        // attribute reflection; never overwrite it.
        if scope.get(proto)?.prop_pos_str(name).is_some() {
            continue;
        }
        let getter = make_fn(
            scope,
            &format!("get {name}"),
            0,
            N_DOM_REFLECT_GET,
            function_proto,
            false,
        )?;
        mutate(scope, getter, |cell, _| {
            cell.set_primitive_id(kind);
            cell.set_number(default);
            cell.assign_text(attr);
        })?;
        let setter = if writable {
            let setter = make_fn(
                scope,
                &format!("set {name}"),
                1,
                N_DOM_REFLECT_SET,
                function_proto,
                false,
            )?;
            mutate(scope, setter, |cell, _| {
                cell.set_primitive_id(kind);
                cell.set_number(default);
                cell.assign_text(attr);
            })?;
            Some(setter)
        } else {
            None
        };
        def_accessor_pair_key_enumerable(
            scope,
            proto,
            Key::Str(name.into()),
            Some(getter),
            setter,
            true,
        )?;
    }
    Ok(())
}

/// Installs one `[SameObject, PutForwards=value] readonly attribute DOMTokenList`
/// reflection: the getter reads the live token set for `attr_name`, and the
/// setter forwards assignment to the content attribute exactly like
/// `DOMTokenList.value = value`.
pub(super) fn def_token_list_reflection<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    name: &str,
    getter_id: u32,
    attr_name: &'static str,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    if scope.get(proto)?.prop_pos_str(name).is_some() {
        return Ok(());
    }
    let getter = make_fn(
        scope,
        &format!("get {name}"),
        0,
        getter_id,
        function_proto,
        false,
    )?;
    let setter = make_fn(
        scope,
        &format!("set {name}"),
        1,
        N_DOM_REFLECT_SET,
        function_proto,
        false,
    )?;
    mutate(scope, setter, |cell, _| {
        cell.set_primitive_id(REFLECT_STRING);
        cell.set_number(0.0);
        cell.assign_text(attr_name);
    })?;
    def_enumerable_accessor_pair(scope, proto, name, Some(getter), Some(setter))
}

pub(crate) fn def_brand<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    name: &str,
) -> Result<(), GcError> {
    let tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_STRING);
        cell.set_extensible(false);
        cell.assign_text(name);
        cell.set_proto(token.field(string_proto));
        cell
    })?;
    def_gc_key(
        scope,
        proto,
        Key::Sym(SYM_TO_STRING_TAG),
        tag,
        false,
        false,
        true,
    )
}

/// Installed URL platform object roots.
pub(crate) struct InstalledWebUrl {
    pub url_proto: Root<JsCell>,
    pub search_params_proto: Root<JsCell>,
    pub base: Root<JsCell>,
}

/// Installs `URL`, `URLSearchParams`, and the embedder base URL slot.
///
/// Spec: WHATWG URL §6.1–§6.2. Both constructors are ordinary constructible
/// functions with Web IDL attribute accessors on their prototypes; the base
/// URL is a hidden string cell the embedder fills through `Realm::set_url_base`
/// so relative inputs resolve without any host object.
pub(crate) fn install_web_url<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<InstalledWebUrl, GcError> {
    let url_proto = ordinary(scope)?;
    set_proto(scope, url_proto, object_proto)?;
    let url_ctor = ctor(scope, "URL", 1, N_URL, function_proto, url_proto)?;
    for (name, id) in [
        ("canParse", N_URL_CAN_PARSE),
        ("parse", N_URL_PARSE),
        (
            "createObjectURL",
            crate::exec::streams_blob::N_URL_CREATE_OBJECT_URL,
        ),
        (
            "revokeObjectURL",
            crate::exec::streams_blob::N_URL_REVOKE_OBJECT_URL,
        ),
    ] {
        let func = make_fn(scope, name, 1, id, function_proto, false)?;
        // Spec: WHATWG Web IDL §3.7.5: static operations are enumerable data
        // properties of the interface object.
        def_gc(scope, url_ctor, name, func, true, true, true)?;
    }
    install_enumerable(
        scope,
        url_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "toString",
                id: N_URL_TO_STRING,
                length: 0,
            },
            Method {
                name: "toJSON",
                id: N_URL_TO_JSON,
                length: 0,
            },
        ],
    )?;
    let url_attributes: [(&str, u32, Option<u32>); 12] = [
        ("href", N_URL_HREF, Some(N_URL_HREF_SET)),
        ("origin", N_URL_ORIGIN, None),
        ("protocol", N_URL_PROTOCOL, Some(N_URL_PROTOCOL_SET)),
        ("username", N_URL_USERNAME, Some(N_URL_USERNAME_SET)),
        ("password", N_URL_PASSWORD, Some(N_URL_PASSWORD_SET)),
        ("host", N_URL_HOST, Some(N_URL_HOST_SET)),
        ("hostname", N_URL_HOSTNAME, Some(N_URL_HOSTNAME_SET)),
        ("port", N_URL_PORT, Some(N_URL_PORT_SET)),
        ("pathname", N_URL_PATHNAME, Some(N_URL_PATHNAME_SET)),
        ("search", N_URL_SEARCH, Some(N_URL_SEARCH_SET)),
        ("searchParams", N_URL_SEARCH_PARAMS, None),
        ("hash", N_URL_HASH, Some(N_URL_HASH_SET)),
    ];
    for (name, get_id, set_id) in url_attributes {
        let getter = make_fn(
            scope,
            &format!("get {name}"),
            0,
            get_id,
            function_proto,
            false,
        )?;
        let setter = match set_id {
            Some(id) => Some(make_fn(
                scope,
                &format!("set {name}"),
                1,
                id,
                function_proto,
                false,
            )?),
            None => None,
        };
        def_accessor_pair(scope, url_proto, name, Some(getter), setter)?;
    }
    def_brand(scope, url_proto, string_proto, "URL")?;
    def_gc(scope, global, "URL", url_ctor, true, false, true)?;
    // Spec: WHATWG URL §6.1, `[LegacyWindowAlias=webkitURL]`.
    def_gc(scope, global, "webkitURL", url_ctor, true, false, true)?;

    let search_params_proto = ordinary(scope)?;
    set_proto(scope, search_params_proto, object_proto)?;
    let search_params_ctor = ctor(
        scope,
        "URLSearchParams",
        0,
        N_URL_SEARCH_PARAMS_CTOR,
        function_proto,
        search_params_proto,
    )?;
    install_enumerable(
        scope,
        search_params_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "append",
                id: N_URL_PARAMS_APPEND,
                length: 2,
            },
            Method {
                name: "delete",
                id: N_URL_PARAMS_DELETE,
                length: 1,
            },
            Method {
                name: "get",
                id: N_URL_PARAMS_GET,
                length: 1,
            },
            Method {
                name: "getAll",
                id: N_URL_PARAMS_GET_ALL,
                length: 1,
            },
            Method {
                name: "has",
                id: N_URL_PARAMS_HAS,
                length: 1,
            },
            Method {
                name: "set",
                id: N_URL_PARAMS_SET,
                length: 2,
            },
            Method {
                name: "sort",
                id: N_URL_PARAMS_SORT,
                length: 0,
            },
            Method {
                name: "toString",
                id: N_URL_PARAMS_TO_STRING,
                length: 0,
            },
            Method {
                name: "forEach",
                id: N_URL_PARAMS_FOR_EACH,
                length: 1,
            },
            Method {
                name: "keys",
                id: N_URL_PARAMS_KEYS,
                length: 0,
            },
            Method {
                name: "values",
                id: N_URL_PARAMS_VALUES,
                length: 0,
            },
        ],
    )?;
    let entries = make_fn(
        scope,
        "entries",
        0,
        N_URL_PARAMS_ENTRIES,
        function_proto,
        false,
    )?;
    def_gc(
        scope,
        search_params_proto,
        "entries",
        entries,
        true,
        true,
        true,
    )?;
    def_sym(scope, search_params_proto, SYM_ITERATOR, entries)?;
    def_dom_attribute(
        scope,
        search_params_proto,
        "size",
        N_URL_PARAMS_SIZE,
        function_proto,
    )?;
    def_brand(scope, search_params_proto, string_proto, "URLSearchParams")?;
    def_gc(
        scope,
        global,
        "URLSearchParams",
        search_params_ctor,
        true,
        false,
        true,
    )?;

    let base = blank(scope, KIND_STRING)?;
    set_proto(scope, base, string_proto)?;
    Ok(InstalledWebUrl {
        url_proto: scope.root(url_proto)?,
        search_params_proto: scope.root(search_params_proto)?,
        base: scope.root(base)?,
    })
}

/// Installed `queueMicrotask`/`performance` roots.
pub(crate) struct InstalledPerformance {
    pub object: Root<JsCell>,
    pub timing: Root<JsCell>,
    pub last_error: Root<JsCell>,
}

fn install_performance_timing<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    use crate::exec::perf_api::{N_PERF_TIMING_CONSTRUCT, N_PERF_TIMING_TO_JSON, TIMING_FIELDS};

    let timing_proto = ordinary(scope)?;
    set_proto(scope, timing_proto, object_proto)?;
    let timing_ctor = ctor(
        scope,
        "PerformanceTiming",
        0,
        N_PERF_TIMING_CONSTRUCT,
        function_proto,
        timing_proto,
    )?;
    def_gc(
        scope,
        global,
        "PerformanceTiming",
        timing_ctor,
        true,
        false,
        true,
    )?;
    install(
        scope,
        timing_proto,
        object_proto,
        string_proto,
        function_proto,
        &[Method {
            name: "toJSON",
            id: N_PERF_TIMING_TO_JSON,
            length: 0,
        }],
    )?;
    def_brand(scope, timing_proto, string_proto, "PerformanceTiming")?;

    let timing = ordinary(scope)?;
    set_proto(scope, timing, timing_proto)?;
    let zero_bits = value::float_bits(0.0);
    for &field in TIMING_FIELDS {
        def_num(scope, timing, field, zero_bits, true, true, true)?;
    }
    Ok(timing)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn install_channel_messaging<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    cache: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    event_target_proto: Gc<'gc, JsCell>,
    event_target_ctor: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    use crate::exec::messaging::{
        N_MSG_CHANNEL_CTOR, N_MSG_PORT_CLOSE, N_MSG_PORT_CTOR, N_MSG_PORT_DELIVER,
        N_MSG_PORT_ONMESSAGE_GET, N_MSG_PORT_ONMESSAGE_SET, N_MSG_PORT_POST_MESSAGE,
        N_MSG_PORT_START,
    };

    let port_proto = ordinary(scope)?;
    set_proto(scope, port_proto, event_target_proto)?;
    def_brand(scope, port_proto, string_proto, "MessagePort")?;
    install(
        scope,
        port_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "postMessage",
                id: N_MSG_PORT_POST_MESSAGE,
                length: 1,
            },
            Method {
                name: "start",
                id: N_MSG_PORT_START,
                length: 0,
            },
            Method {
                name: "close",
                id: N_MSG_PORT_CLOSE,
                length: 0,
            },
        ],
    )?;
    def_dom_accessor(
        scope,
        port_proto,
        "onmessage",
        N_MSG_PORT_ONMESSAGE_GET,
        Some(N_MSG_PORT_ONMESSAGE_SET),
        function_proto,
    )?;
    let port_ctor = def_interface(
        scope,
        "MessagePort",
        port_proto,
        function_proto,
        Some(event_target_ctor),
    )?;
    let _ = ctor(
        scope,
        "MessagePort",
        0,
        N_MSG_PORT_CTOR,
        function_proto,
        port_proto,
    )?;
    def_gc(
        scope,
        cache,
        "messagePort.proto",
        port_proto,
        false,
        false,
        false,
    )?;
    def_gc(scope, global, "MessagePort", port_ctor, true, false, true)?;

    let deliver = make_fn(
        scope,
        "deliver",
        2,
        N_MSG_PORT_DELIVER,
        function_proto,
        false,
    )?;
    def_gc(
        scope,
        cache,
        "messagePort.deliver",
        deliver,
        false,
        false,
        false,
    )?;

    let channel_proto = ordinary(scope)?;
    set_proto(scope, channel_proto, object_proto)?;
    def_brand(scope, channel_proto, string_proto, "MessageChannel")?;
    for (name, id) in [
        ("port1", crate::exec::messaging::N_MSG_CHANNEL_PORT1),
        ("port2", crate::exec::messaging::N_MSG_CHANNEL_PORT2),
    ] {
        def_dom_attribute(scope, channel_proto, name, id, function_proto)?;
    }
    let channel_ctor = def_constructible_interface(
        scope,
        "MessageChannel",
        0,
        N_MSG_CHANNEL_CTOR,
        channel_proto,
        function_proto,
        None,
    )?;
    def_gc(
        scope,
        cache,
        "messageChannel.proto",
        channel_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        global,
        "MessageChannel",
        channel_ctor,
        true,
        false,
        true,
    )?;
    Ok(())
}

/// Installs `queueMicrotask`, the `Performance` interface, and the realm's one
/// `performance` object.
///
/// Spec: WHATWG HTML §8.1.5.3 (`queueMicrotask`) and §8.6 (`Performance`).
/// `Performance` exposes methods but no constructor, so the interface object
/// only carries its prototype and the "Illegal constructor" native. The object
/// is allocated once per realm and kept in a hidden root so `[SameObject]`
/// identity survives every eval; the clock behind it is host state that lives
/// outside the heap (see `exec::perf_api::PerformanceClock`). The one-element
/// `last_error` array retains an exception thrown by a queued callback, the
/// same way `web.dom.lastError` retains a listener exception.
pub(super) fn install_performance<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    array_proto: Gc<'gc, JsCell>,
) -> Result<InstalledPerformance, GcError> {
    use crate::exec::perf_api::{
        N_PERF_CONSTRUCT, N_PERF_GET_ENTRIES, N_PERF_NOOP, N_PERF_NOW, N_PERF_TIME_ORIGIN,
        N_PERF_TIMING, N_QUEUE_MICROTASK, N_REPORT_ERROR,
    };

    let proto = ordinary(scope)?;
    set_proto(scope, proto, object_proto)?;
    let ctor = ctor(
        scope,
        "Performance",
        0,
        N_PERF_CONSTRUCT,
        function_proto,
        proto,
    )?;
    def_gc(scope, global, "Performance", ctor, true, false, true)?;
    install_enumerable(
        scope,
        proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "now",
                id: N_PERF_NOW,
                length: 0,
            },
            Method {
                name: "getEntries",
                id: N_PERF_GET_ENTRIES,
                length: 0,
            },
            Method {
                name: "getEntriesByType",
                id: N_PERF_GET_ENTRIES,
                length: 1,
            },
            Method {
                name: "getEntriesByName",
                id: N_PERF_GET_ENTRIES,
                length: 1,
            },
            Method {
                name: "mark",
                id: N_PERF_NOOP,
                length: 1,
            },
            Method {
                name: "measure",
                id: N_PERF_NOOP,
                length: 1,
            },
            Method {
                name: "clearMarks",
                id: N_PERF_NOOP,
                length: 0,
            },
            Method {
                name: "clearMeasures",
                id: N_PERF_NOOP,
                length: 0,
            },
        ],
    )?;
    def_dom_attribute(
        scope,
        proto,
        "timeOrigin",
        N_PERF_TIME_ORIGIN,
        function_proto,
    )?;
    def_dom_attribute(scope, proto, "timing", N_PERF_TIMING, function_proto)?;
    def_brand(scope, proto, string_proto, "Performance")?;

    let timing =
        install_performance_timing(scope, global, object_proto, string_proto, function_proto)?;

    let object = ordinary(scope)?;
    set_proto(scope, object, proto)?;
    // `[Replaceable] readonly attribute` on `Window`, which Web IDL installs as
    // a writable, enumerable, configurable data property.
    def_gc(scope, global, "performance", object, true, true, true)?;

    let queue = make_fn(
        scope,
        "queueMicrotask",
        1,
        N_QUEUE_MICROTASK,
        function_proto,
        false,
    )?;
    def_gc(scope, global, "queueMicrotask", queue, true, true, true)?;

    let report = make_fn(
        scope,
        "reportError",
        1,
        N_REPORT_ERROR,
        function_proto,
        false,
    )?;
    def_gc(scope, global, "reportError", report, true, true, true)?;

    let last_error = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ARRAY);
        cell.set_proto(token.field(array_proto));
        cell
    })?;
    Ok(InstalledPerformance {
        object: scope.root(object)?,
        timing: scope.root(timing)?,
        last_error: scope.root(last_error)?,
    })
}

/// Hidden `console` tables installed with the namespace object.
pub(crate) struct InstalledConsole {
    /// `console.count` counter table (Console Standard §2.4).
    pub counters: Root<JsCell>,
    /// `console.time` start table (Console Standard §2.6).
    pub timers: Root<JsCell>,
}

/// Installs the `console` namespace object on the global.
///
/// Spec: Console Standard §1–§2 and Web IDL §3.7.4. The namespace is one
/// ordinary object with method functions that ignore `this`; there is no
/// interface object and no constructor. The counter and timer tables are
/// ordinary objects kept in hidden roots, so they survive collections, stay
/// invisible to script, and live on the realm rather than on the delivery sink.
///
/// Output never reaches a standard stream: [`crate::Realm::install_console`]
/// decides which host receives the records, and with no host they are dropped.
pub(crate) fn install_console<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<InstalledConsole, GcError> {
    // Console Standard §2.1: the namespace object's `[[Prototype]]` is a
    // dedicated namespace prototype object with no own keys, whose own
    // `[[Prototype]]` is `%Object.prototype%`; the operations are members of
    // that prototype, not of the namespace object.
    let console_proto = ordinary(scope)?;
    set_proto(scope, console_proto, object_proto)?;
    let console = ordinary(scope)?;
    set_proto(scope, console, console_proto)?;
    for method in [
        Method {
            name: "log",
            id: N_CONSOLE_LOG,
            length: 0,
        },
        Method {
            name: "info",
            id: N_CONSOLE_INFO,
            length: 0,
        },
        Method {
            name: "warn",
            id: N_CONSOLE_WARN,
            length: 0,
        },
        Method {
            name: "error",
            id: N_CONSOLE_ERROR,
            length: 0,
        },
        Method {
            name: "debug",
            id: N_CONSOLE_DEBUG,
            length: 0,
        },
        Method {
            name: "assert",
            id: N_CONSOLE_ASSERT,
            length: 0,
        },
        Method {
            name: "count",
            id: N_CONSOLE_COUNT,
            length: 0,
        },
        Method {
            name: "countReset",
            id: N_CONSOLE_COUNT_RESET,
            length: 0,
        },
        Method {
            name: "time",
            id: N_CONSOLE_TIME,
            length: 0,
        },
        Method {
            name: "timeLog",
            id: N_CONSOLE_TIME_LOG,
            length: 0,
        },
        Method {
            name: "timeEnd",
            id: N_CONSOLE_TIME_END,
            length: 0,
        },
        Method {
            name: "trace",
            id: N_CONSOLE_TRACE,
            length: 0,
        },
    ] {
        // Web IDL §3.7.5: a namespace operation is writable, enumerable, and
        // configurable.
        let func = make_fn(
            scope,
            method.name,
            method.length,
            method.id,
            function_proto,
            false,
        )?;
        def_gc(scope, console, method.name, func, true, true, true)?;
    }
    // Web IDL §3.7.4: the namespace member on the global is writable and
    // configurable but not enumerable, like `document`.
    def_gc(scope, global, "console", console, true, false, true)?;
    let counters = ordinary(scope)?;
    set_proto(scope, counters, object_proto)?;
    let timers = ordinary(scope)?;
    set_proto(scope, timers, object_proto)?;
    Ok(InstalledConsole {
        counters: scope.root(counters)?,
        timers: scope.root(timers)?,
    })
}

/// Installed Web Storage object roots.
pub(crate) struct InstalledWebStorage {
    pub local: Root<JsCell>,
    pub session: Root<JsCell>,
}

/// Installs the web-facing `Storage` interface and the two `Window` getters.
///
/// Spec: WHATWG HTML §12.2.1–3 and Web IDL §3.7/§3.9. Objects are allocated
/// once and kept in hidden roots. The visible global properties are accessors
/// so the host can apply lazy holder and opaque-origin semantics every time a
/// `Window` getter runs while still returning the same object.
pub(crate) fn install_web_storage(scope: &mut GcScope<'_>) -> Result<InstalledWebStorage, GcError> {
    let global = scope.handle_from_named_root::<JsCell>("global")?;
    let object_proto = scope.handle_from_named_root::<JsCell>("object.proto")?;
    let string_proto = scope.handle_from_named_root::<JsCell>("string.proto")?;
    let function_proto = scope.handle_from_named_root::<JsCell>("function.proto")?;

    let storage_proto = ordinary(scope)?;
    set_proto(scope, storage_proto, object_proto)?;
    let storage_ctor = ctor(
        scope,
        "Storage",
        0,
        N_STORAGE,
        function_proto,
        storage_proto,
    )?;
    install_enumerable(
        scope,
        storage_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "key",
                id: N_STORAGE_KEY,
                length: 1,
            },
            Method {
                name: "getItem",
                id: N_STORAGE_GET,
                length: 1,
            },
            Method {
                name: "setItem",
                id: N_STORAGE_SET,
                length: 2,
            },
            Method {
                name: "removeItem",
                id: N_STORAGE_REMOVE,
                length: 1,
            },
            Method {
                name: "clear",
                id: N_STORAGE_CLEAR,
                length: 0,
            },
        ],
    )?;
    def_dom_attribute(
        scope,
        storage_proto,
        "length",
        N_STORAGE_LENGTH,
        function_proto,
    )?;
    def_brand(scope, storage_proto, string_proto, "Storage")?;
    def_gc(scope, global, "Storage", storage_ctor, true, false, true)?;

    let local = blank(scope, KIND_WEB_STORAGE)?;
    set_proto(scope, local, storage_proto)?;
    mutate(scope, local, |cell, _| cell.set_primitive_id(1))?;
    let session = blank(scope, KIND_WEB_STORAGE)?;
    set_proto(scope, session, storage_proto)?;
    mutate(scope, session, |cell, _| cell.set_primitive_id(2))?;
    def_window_storage_getter(scope, global, "localStorage", 1, function_proto)?;
    def_window_storage_getter(scope, global, "sessionStorage", 2, function_proto)?;
    Ok(InstalledWebStorage {
        local: scope.root(local)?,
        session: scope.root(session)?,
    })
}

/// Installs the `TextEncoder` and `TextDecoder` interface objects
/// (WHATWG Encoding §7) on the realm global and returns both constructors.
pub(super) fn install_text_codec<'gc>(
    scope: &mut GcScope<'gc>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(Gc<'gc, JsCell>, Gc<'gc, JsCell>), GcError> {
    // WHATWG Encoding §7.3–§7.4: `TextEncoder.prototype` carries the
    // `encoding` getter plus `encode` and `encodeInto`.
    let encoder_proto = ordinary(scope)?;
    set_proto(scope, encoder_proto, object_proto)?;
    let encoder_ctor = def_constructible_interface(
        scope,
        "TextEncoder",
        0,
        N_TEXT_ENCODER_CTOR,
        encoder_proto,
        function_proto,
        None,
    )?;
    def_dom_attribute(
        scope,
        encoder_proto,
        "encoding",
        N_TEXT_ENCODER_ENCODING,
        function_proto,
    )?;
    install_enumerable(
        scope,
        encoder_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "encode",
                id: N_TEXT_ENCODER_ENCODE,
                length: 1,
            },
            Method {
                name: "encodeInto",
                id: N_TEXT_ENCODER_ENCODE_INTO,
                length: 2,
            },
        ],
    )?;
    def_brand(scope, encoder_proto, string_proto, "TextEncoder")?;

    // WHATWG Encoding §7.1–§7.2: `TextDecoder.prototype` carries the three
    // `TextDecoderCommon`/`TextDecoder` attributes and `decode`.
    let decoder_proto = ordinary(scope)?;
    set_proto(scope, decoder_proto, object_proto)?;
    let decoder_ctor = def_constructible_interface(
        scope,
        "TextDecoder",
        0,
        N_TEXT_DECODER_CTOR,
        decoder_proto,
        function_proto,
        None,
    )?;
    for (name, id) in [
        ("encoding", N_TEXT_DECODER_ENCODING),
        ("fatal", N_TEXT_DECODER_FATAL),
        ("ignoreBOM", N_TEXT_DECODER_IGNORE_BOM),
    ] {
        def_dom_attribute(scope, decoder_proto, name, id, function_proto)?;
    }
    install_enumerable(
        scope,
        decoder_proto,
        object_proto,
        string_proto,
        function_proto,
        &[Method {
            name: "decode",
            id: N_TEXT_DECODER_DECODE,
            length: 0,
        }],
    )?;
    def_brand(scope, decoder_proto, string_proto, "TextDecoder")?;

    Ok((encoder_ctor, decoder_ctor))
}

/// A Web IDL interface object (WHATWG Web IDL §3.7.1).
///
/// The function object always throws `TypeError: Illegal constructor` when
/// called or constructed, because every platform object is created by the host.
/// `prototype` is the existing wrapper prototype and has exactly the Web IDL
/// attributes; `constructor` on the prototype points back at the interface
/// object. A child interface inherits its parent interface object so static
/// members resolve through the chain.
pub(crate) fn def_interface<'gc>(
    scope: &mut GcScope<'gc>,
    name: &str,
    proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    parent: Option<Gc<'gc, JsCell>>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let ctor = make_fn(scope, name, 0, N_DOM_ILLEGAL_CTOR, function_proto, true)?;
    if let Some(parent) = parent {
        set_proto(scope, ctor, parent)?;
    }
    def_gc(scope, ctor, "prototype", proto, false, false, false)?;
    def_gc(scope, proto, "constructor", ctor, true, false, true)?;
    Ok(ctor)
}

/// A constructible Web IDL interface object (WHATWG Web IDL §3.7.1).
///
/// Same property attributes as [`def_interface`], but the function is
/// constructable: its native creates the platform object. `prototype` is the
/// existing wrapper prototype, and `prototype.constructor` points back here.
pub(crate) fn def_constructible_interface<'gc>(
    scope: &mut GcScope<'gc>,
    name: &str,
    length: u32,
    id: u32,
    proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    parent: Option<Gc<'gc, JsCell>>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let ctor = make_fn(scope, name, length, id, function_proto, true)?;
    if let Some(parent) = parent {
        set_proto(scope, ctor, parent)?;
    }
    def_gc(scope, ctor, "prototype", proto, false, false, false)?;
    def_gc(scope, proto, "constructor", ctor, true, false, true)?;
    Ok(ctor)
}

/// Installs `CanvasRenderingContext2D` (WHATWG HTML, the `canvas` element).
///
/// The interface object is not constructible. `getContext("2d")` is the only
/// constructor. The returned prototype is stashed on the DOM cache so each
/// context object can share it.
pub(super) type CanvasProtos<'gc> = (Gc<'gc, JsCell>, Gc<'gc, JsCell>, Gc<'gc, JsCell>);

pub(super) fn install_canvas_context<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<CanvasProtos<'gc>, GcError> {
    use crate::exec::canvas2d::*;
    let proto = ordinary(scope)?;
    set_proto(scope, proto, object_proto)?;
    crate::exec::canvas2d::install_context_members(
        scope,
        proto,
        "CanvasRenderingContext2D",
        object_proto,
        string_proto,
        function_proto,
    )?;
    def_brand(scope, proto, string_proto, "CanvasRenderingContext2D")?;
    let ctor = def_interface(
        scope,
        "CanvasRenderingContext2D",
        proto,
        function_proto,
        None,
    )?;
    def_gc(
        scope,
        global,
        "CanvasRenderingContext2D",
        ctor,
        true,
        false,
        true,
    )?;
    let image_data_proto = ordinary(scope)?;
    set_proto(scope, image_data_proto, object_proto)?;
    def_brand(scope, image_data_proto, string_proto, "ImageData")?;
    let image_data_ctor = def_constructible_interface(
        scope,
        "ImageData",
        2,
        N_IMAGE_DATA_CTOR,
        image_data_proto,
        function_proto,
        None,
    )?;
    def_gc(
        scope,
        global,
        "ImageData",
        image_data_ctor,
        true,
        false,
        true,
    )?;
    let path2d_proto = ordinary(scope)?;
    set_proto(scope, path2d_proto, object_proto)?;
    def_brand(scope, path2d_proto, string_proto, "Path2D")?;
    install_enumerable(
        scope,
        path2d_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "addPath",
                id: N_PATH2D_ADD_PATH,
                length: 1,
            },
            Method {
                name: "closePath",
                id: N_CANVAS_CLOSE_PATH,
                length: 0,
            },
            Method {
                name: "moveTo",
                id: N_CANVAS_MOVE_TO,
                length: 2,
            },
            Method {
                name: "lineTo",
                id: N_CANVAS_LINE_TO,
                length: 2,
            },
            Method {
                name: "quadraticCurveTo",
                id: N_CANVAS_QUAD_TO,
                length: 4,
            },
            Method {
                name: "bezierCurveTo",
                id: N_CANVAS_BEZIER_TO,
                length: 6,
            },
            Method {
                name: "arc",
                id: N_CANVAS_ARC,
                length: 5,
            },
            Method {
                name: "arcTo",
                id: N_CANVAS_ARC_TO,
                length: 5,
            },
            Method {
                name: "ellipse",
                id: N_CANVAS_ELLIPSE,
                length: 7,
            },
            Method {
                name: "rect",
                id: N_CANVAS_RECT,
                length: 4,
            },
            Method {
                name: "roundRect",
                id: N_CANVAS_ROUND_RECT,
                length: 4,
            },
        ],
    )?;
    let path2d_ctor = def_constructible_interface(
        scope,
        "Path2D",
        0,
        N_PATH2D_CTOR,
        path2d_proto,
        function_proto,
        None,
    )?;
    def_gc(scope, global, "Path2D", path2d_ctor, true, false, true)?;
    Ok((proto, image_data_proto, path2d_proto))
}

/// Installs `CSSStyleDeclaration` (CSSOM §2.1).
///
/// The interface object is not constructible. Named CSS properties are not
/// installed here: the interpreter serves them from the live `style` attribute.
/// `cssFloat` is an interface member because the CSS property `float` is not a
/// valid IDL identifier.
pub(super) fn install_css_style_declaration<'gc>(
    scope: &mut GcScope<'gc>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(Gc<'gc, JsCell>, Gc<'gc, JsCell>), GcError> {
    let style_proto = ordinary(scope)?;
    set_proto(scope, style_proto, object_proto)?;
    def_dom_accessor(
        scope,
        style_proto,
        "cssText",
        N_STYLE_CSS_TEXT,
        Some(N_STYLE_CSS_TEXT_SET),
        function_proto,
    )?;
    def_dom_attribute(scope, style_proto, "length", N_STYLE_LENGTH, function_proto)?;
    def_dom_attribute(
        scope,
        style_proto,
        "parentRule",
        N_STYLE_PARENT_RULE,
        function_proto,
    )?;
    def_dom_accessor(
        scope,
        style_proto,
        "cssFloat",
        N_STYLE_CSS_FLOAT,
        Some(N_STYLE_CSS_FLOAT_SET),
        function_proto,
    )?;
    install_enumerable(
        scope,
        style_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "item",
                id: N_STYLE_ITEM,
                length: 1,
            },
            Method {
                name: "getPropertyValue",
                id: N_STYLE_GET_PROPERTY_VALUE,
                length: 1,
            },
            Method {
                name: "getPropertyPriority",
                id: N_STYLE_GET_PROPERTY_PRIORITY,
                length: 1,
            },
            Method {
                name: "setProperty",
                id: N_STYLE_SET_PROPERTY,
                length: 2,
            },
            Method {
                name: "removeProperty",
                id: N_STYLE_REMOVE_PROPERTY,
                length: 1,
            },
        ],
    )?;
    def_brand(scope, style_proto, string_proto, "CSSStyleDeclaration")?;
    let style_ctor = def_interface(
        scope,
        "CSSStyleDeclaration",
        style_proto,
        function_proto,
        None,
    )?;
    Ok((style_proto, style_ctor))
}

/// Installs `DOMException` (WHATWG Web IDL §4.4) and returns its prototype.
///
/// The prototype inherits `Error.prototype`, so `instanceof Error` and the
/// inherited `stack` accessor keep working. Instances created by
/// [`crate::exec::Interp::dom_exception_value`] and by the constructor are
/// branded error cells whose `name`/`message` slots feed the three accessors;
/// the 25 legacy codes are constants on both the interface object and the
/// prototype.
pub(super) fn install_dom_exception<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    error_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let proto = ordinary(scope)?;
    set_proto(scope, proto, error_proto)?;
    for (key, id) in [
        ("name", N_DOM_EXCEPTION_NAME),
        ("message", N_DOM_EXCEPTION_MESSAGE),
        ("code", N_DOM_EXCEPTION_CODE),
    ] {
        def_dom_attribute(scope, proto, key, id, function_proto)?;
    }
    def_brand(scope, proto, string_proto, "DOMException")?;
    let ctor = def_constructible_interface(
        scope,
        "DOMException",
        0,
        N_DOM_EXCEPTION,
        proto,
        function_proto,
        None,
    )?;
    for (name, code) in DOM_EXCEPTION_CONSTANTS {
        let bits = value::float_bits(f64::from(code));
        // Spec: WHATWG Web IDL §3.7.1: interface constants are enumerable.
        def_num(scope, ctor, name, bits, false, true, false)?;
        def_num(scope, proto, name, bits, false, true, false)?;
    }
    def_gc(scope, global, "DOMException", ctor, true, false, true)?;
    Ok(proto)
}

/// Installs `AbortController` / `AbortSignal` (WHATWG DOM §3.2–§3.3).
///
/// The prototypes are reachable from the two interface objects on the global,
/// so they need no named root of their own. The interface objects carry the
/// hidden edges the interpreter reads back: `AbortController.target` is its
/// prototype, `AbortController.prototype.target` is `AbortSignal.prototype`,
/// and `AbortSignal.prototype.home` is the realm `Event` prototype the abort
/// event is minted from.
pub(super) fn install_abort<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    event_proto: Gc<'gc, JsCell>,
    event_target_proto: Gc<'gc, JsCell>,
    event_target_ctor: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    let signal_proto = ordinary(scope)?;
    set_proto(scope, signal_proto, event_target_proto)?;
    for (key, id) in [
        ("aborted", N_ABORT_SIGNAL_ABORTED),
        ("reason", N_ABORT_SIGNAL_REASON),
    ] {
        def_dom_attribute(scope, signal_proto, key, id, function_proto)?;
    }
    let onabort_getter = make_fn(
        scope,
        "get onabort",
        0,
        N_ABORT_SIGNAL_ONABORT,
        function_proto,
        false,
    )?;
    let onabort_setter = make_fn(
        scope,
        "set onabort",
        1,
        N_ABORT_SIGNAL_ONABORT_SET,
        function_proto,
        false,
    )?;
    def_dom_attribute_pair(
        scope,
        signal_proto,
        "onabort",
        Some(onabort_getter),
        Some(onabort_setter),
    )?;
    install_enumerable(
        scope,
        signal_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "throwIfAborted",
                id: N_ABORT_SIGNAL_THROW_IF_ABORTED,
                length: 0,
            },
            Method {
                name: "addEventListener",
                id: N_ABORT_ADD_LISTENER,
                length: 2,
            },
            Method {
                name: "removeEventListener",
                id: N_ABORT_REMOVE_LISTENER,
                length: 2,
            },
            Method {
                name: "dispatchEvent",
                id: N_ABORT_DISPATCH_EVENT,
                length: 1,
            },
        ],
    )?;
    def_brand(scope, signal_proto, string_proto, "AbortSignal")?;
    mutate(scope, signal_proto, |cell, token| {
        cell.set_home(token.field(event_proto));
    })?;

    let signal_ctor = make_fn(
        scope,
        "AbortSignal",
        0,
        N_ABORT_SIGNAL_ILLEGAL_CTOR,
        function_proto,
        true,
    )?;
    set_proto(scope, signal_ctor, event_target_ctor)?;
    def_gc(
        scope,
        signal_ctor,
        "prototype",
        signal_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        signal_proto,
        "constructor",
        signal_ctor,
        true,
        false,
        true,
    )?;
    mutate(scope, signal_ctor, |cell, token| {
        cell.set_target(token.field(signal_proto));
    })?;
    // Static members carry the signal prototype on their own hidden `target`
    // edge: a static runs with the interface object as `this`, but the spec
    // method is the intrinsic, not the receiver, so the prototype must not
    // depend on how the method was reached.
    for (name, length, id) in [
        ("abort", 0, N_ABORT_SIGNAL_ABORT_STATIC),
        ("any", 1, N_ABORT_SIGNAL_ANY),
        ("timeout", 1, N_ABORT_SIGNAL_TIMEOUT),
    ] {
        let function = make_fn(scope, name, length, id, function_proto, false)?;
        mutate(scope, function, |cell, token| {
            cell.set_target(token.field(signal_proto));
        })?;
        // Spec: WHATWG Web IDL §3.7.5: static operations are enumerable.
        def_gc(scope, signal_ctor, name, function, true, true, true)?;
    }

    let controller_proto = ordinary(scope)?;
    set_proto(scope, controller_proto, object_proto)?;
    def_dom_attribute(
        scope,
        controller_proto,
        "signal",
        N_ABORT_CONTROLLER_SIGNAL,
        function_proto,
    )?;
    install_enumerable(
        scope,
        controller_proto,
        object_proto,
        string_proto,
        function_proto,
        &[Method {
            name: "abort",
            id: N_ABORT_CONTROLLER_ABORT,
            length: 0,
        }],
    )?;
    def_brand(scope, controller_proto, string_proto, "AbortController")?;
    mutate(scope, controller_proto, |cell, token| {
        cell.set_target(token.field(signal_proto));
    })?;
    let controller_ctor = make_fn(
        scope,
        "AbortController",
        0,
        N_ABORT_CONTROLLER_CTOR,
        function_proto,
        true,
    )?;
    def_gc(
        scope,
        controller_ctor,
        "prototype",
        controller_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        controller_proto,
        "constructor",
        controller_ctor,
        true,
        false,
        true,
    )?;
    mutate(scope, controller_ctor, |cell, token| {
        cell.set_target(token.field(controller_proto));
    })?;

    def_gc(scope, global, "AbortSignal", signal_ctor, true, false, true)?;
    def_gc(
        scope,
        global,
        "AbortController",
        controller_ctor,
        true,
        false,
        true,
    )?;
    Ok(())
}

fn def_window_storage_getter<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    key: &str,
    area: u32,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    let getter = make_fn(
        scope,
        &format!("get {key}"),
        0,
        N_WINDOW_STORAGE,
        function_proto,
        false,
    )?;
    mutate(scope, getter, |cell, _| cell.set_primitive_id(area))?;
    // Spec: WHATWG Web IDL §3.7.3: a Window attribute is an enumerable own
    // accessor on the global object.
    def_accessor_pair(scope, global, key, Some(getter), None)
}
