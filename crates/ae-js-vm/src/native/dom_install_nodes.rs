use super::*;

pub(super) struct DomNodesPart<'gc> {
    pub(super) global: Gc<'gc, JsCell>,
    pub(super) object_proto: Gc<'gc, JsCell>,
    pub(super) string_proto: Gc<'gc, JsCell>,
    pub(super) function_proto: Gc<'gc, JsCell>,
    pub(super) error_proto: Gc<'gc, JsCell>,
    pub(super) node_proto: Gc<'gc, JsCell>,
    pub(super) node_ctor: Gc<'gc, JsCell>,
    pub(super) element_proto: Gc<'gc, JsCell>,
    pub(super) element_ctor: Gc<'gc, JsCell>,
    pub(super) html_element_proto: Gc<'gc, JsCell>,
    pub(super) html_element_ctor: Gc<'gc, JsCell>,
    pub(super) html_div_proto: Gc<'gc, JsCell>,
    pub(super) html_div_ctor: Gc<'gc, JsCell>,
    pub(super) html_span_proto: Gc<'gc, JsCell>,
    pub(super) html_span_ctor: Gc<'gc, JsCell>,
    pub(super) html_unknown_proto: Gc<'gc, JsCell>,
    pub(super) html_unknown_ctor: Gc<'gc, JsCell>,
    pub(super) html_interface_protos: Vec<Gc<'gc, JsCell>>,
    pub(super) html_interfaces: Vec<(&'static str, Root<JsCell>)>,
    pub(super) html_interface_ctors: Vec<Option<Gc<'gc, JsCell>>>,
    pub(super) canvas_context_proto: Option<CanvasProtos<'gc>>,
    pub(super) document_proto: Gc<'gc, JsCell>,
    pub(super) document_ctor: Gc<'gc, JsCell>,
    pub(super) fragment_proto: Gc<'gc, JsCell>,
    pub(super) fragment_ctor: Gc<'gc, JsCell>,
    pub(super) shadow_root_proto: Gc<'gc, JsCell>,
    pub(super) shadow_root_ctor: Gc<'gc, JsCell>,
    pub(super) character_data_proto: Gc<'gc, JsCell>,
    pub(super) character_data_ctor: Gc<'gc, JsCell>,
    pub(super) text_proto: Gc<'gc, JsCell>,
    pub(super) text_ctor: Gc<'gc, JsCell>,
    pub(super) cdata_section_proto: Gc<'gc, JsCell>,
    pub(super) cdata_section_ctor: Gc<'gc, JsCell>,
    pub(super) comment_proto: Gc<'gc, JsCell>,
    pub(super) comment_ctor: Gc<'gc, JsCell>,
    pub(super) pi_proto: Gc<'gc, JsCell>,
    pub(super) pi_ctor: Gc<'gc, JsCell>,
    pub(super) doctype_proto: Gc<'gc, JsCell>,
    pub(super) doctype_ctor: Gc<'gc, JsCell>,
    pub(super) token_list_proto: Gc<'gc, JsCell>,
    pub(super) array_values: Option<Gc<'gc, JsCell>>,
    pub(super) rect_list_proto: Gc<'gc, JsCell>,
    pub(super) rect_list_ctor: Gc<'gc, JsCell>,
    pub(super) token_list_ctor: Gc<'gc, JsCell>,
    pub(super) implementation_proto: Gc<'gc, JsCell>,
    pub(super) implementation_ctor: Gc<'gc, JsCell>,
    pub(super) implementation: Gc<'gc, JsCell>,
    pub(super) selection_ctor: Gc<'gc, JsCell>,
    pub(super) abstract_range_ctor: Gc<'gc, JsCell>,
    pub(super) node_range_ctor: Gc<'gc, JsCell>,
    pub(super) range_proto: Gc<'gc, JsCell>,
    pub(super) range_ctor: Gc<'gc, JsCell>,
    pub(super) range_cache: Gc<'gc, JsCell>,
    pub(super) static_range_proto: Gc<'gc, JsCell>,
    pub(super) static_range_ctor: Gc<'gc, JsCell>,
    pub(super) node_iterator_proto: Gc<'gc, JsCell>,
    pub(super) node_iterator_ctor: Gc<'gc, JsCell>,
}

pub(super) fn install_dom_nodes<'gc>(
    scope: &mut GcScope<'gc>,
    document_handle: u64,
) -> Result<DomNodesPart<'gc>, GcError> {
    let global = scope.handle_from_named_root::<JsCell>("global")?;
    let object_proto = scope.handle_from_named_root::<JsCell>("object.proto")?;
    let string_proto = scope.handle_from_named_root::<JsCell>("string.proto")?;
    let function_proto = scope.handle_from_named_root::<JsCell>("function.proto")?;
    let error_proto = scope.handle_from_named_root::<JsCell>("error.proto")?;

    let node_proto = ordinary(scope)?;
    set_proto(scope, node_proto, object_proto)?;
    // Web IDL §3.7.1: `Node` is an interface object. Its prototype is the
    // existing wrapper prototype; only the host creates instances, so both
    // `Node()` and `new Node()` throw "Illegal constructor".
    def_brand(scope, node_proto, string_proto, "Node")?;
    let node_ctor = def_interface(scope, "Node", node_proto, function_proto, None)?;
    // The WebIDL constants live on both the interface object and its prototype
    // (WHATWG DOM §4.4).
    for (name, value) in [
        ("ELEMENT_NODE", 1.0),
        ("ATTRIBUTE_NODE", 2.0),
        ("TEXT_NODE", 3.0),
        ("CDATA_SECTION_NODE", 4.0),
        ("ENTITY_REFERENCE_NODE", 5.0),
        ("ENTITY_NODE", 6.0),
        ("PROCESSING_INSTRUCTION_NODE", 7.0),
        ("COMMENT_NODE", 8.0),
        ("DOCUMENT_NODE", 9.0),
        ("DOCUMENT_TYPE_NODE", 10.0),
        ("DOCUMENT_FRAGMENT_NODE", 11.0),
        ("NOTATION_NODE", 12.0),
        ("DOCUMENT_POSITION_DISCONNECTED", 1.0),
        ("DOCUMENT_POSITION_PRECEDING", 2.0),
        ("DOCUMENT_POSITION_FOLLOWING", 4.0),
        ("DOCUMENT_POSITION_CONTAINS", 8.0),
        ("DOCUMENT_POSITION_CONTAINED_BY", 16.0),
        ("DOCUMENT_POSITION_IMPLEMENTATION_SPECIFIC", 32.0),
    ] {
        let bits = value::float_bits(value);
        def_num(scope, node_ctor, name, bits, false, true, false)?;
        def_num(scope, node_proto, name, bits, false, true, false)?;
    }
    install_enumerable(
        scope,
        node_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "appendChild",
                id: N_DOM_APPEND_CHILD,
                length: 1,
            },
            Method {
                name: "removeChild",
                id: N_DOM_REMOVE_CHILD,
                length: 1,
            },
            Method {
                name: "insertBefore",
                id: N_DOM_INSERT_BEFORE,
                length: 2,
            },
            Method {
                name: "replaceChild",
                id: N_DOM_REPLACE_CHILD,
                length: 2,
            },
            Method {
                name: "cloneNode",
                id: N_DOM_CLONE_NODE,
                length: 0,
            },
            // WHATWG DOM §4.4: `getRootNode(options)` walks to the tree root and,
            // with `composed`, crosses shadow boundaries through the root's host.
            Method {
                name: "getRootNode",
                id: N_DOM_GET_ROOT_NODE,
                length: 0,
            },
            Method {
                name: "contains",
                id: N_DOM_CONTAINS,
                length: 1,
            },
            Method {
                name: "compareDocumentPosition",
                id: N_DOM_COMPARE_DOCUMENT_POSITION,
                length: 1,
            },
            Method {
                name: "hasChildNodes",
                id: N_DOM_HAS_CHILD_NODES,
                length: 0,
            },
            Method {
                name: "isSameNode",
                id: N_DOM_IS_SAME_NODE,
                length: 1,
            },
            Method {
                name: "isEqualNode",
                id: N_DOM_IS_EQUAL_NODE,
                length: 1,
            },
            Method {
                name: "lookupPrefix",
                id: N_DOM_LOOKUP_PREFIX,
                length: 1,
            },
            Method {
                name: "lookupNamespaceURI",
                id: N_DOM_LOOKUP_NAMESPACE_URI,
                length: 1,
            },
            Method {
                name: "isDefaultNamespace",
                id: N_DOM_IS_DEFAULT_NAMESPACE,
                length: 1,
            },
            Method {
                name: "addEventListener",
                id: N_DOM_ADD_LISTENER,
                length: 2,
            },
            Method {
                name: "removeEventListener",
                id: N_DOM_REMOVE_LISTENER,
                length: 2,
            },
            Method {
                name: "dispatchEvent",
                id: N_DOM_DISPATCH_EVENT,
                length: 1,
            },
            // WHATWG DOM §4.4: `normalize()` merges contiguous `Text`
            // descendants and drops the empty ones.
            Method {
                name: "normalize",
                id: N_DOM_NORMALIZE,
                length: 0,
            },
        ],
    )?;
    for (key, id) in [
        ("nodeType", N_DOM_NODE_TYPE),
        ("nodeName", N_DOM_NODE_NAME),
        ("parentNode", N_DOM_PARENT),
        ("parentElement", N_DOM_PARENT_ELEMENT),
        ("childNodes", N_DOM_CHILD_NODES),
        ("firstChild", N_DOM_FIRST_CHILD),
        ("lastChild", N_DOM_LAST_CHILD),
        ("nextSibling", N_DOM_NEXT_SIBLING),
        ("previousSibling", N_DOM_PREVIOUS_SIBLING),
        ("isConnected", N_DOM_IS_CONNECTED),
        ("baseURI", N_DOM_BASE_URI),
        ("ownerDocument", N_DOM_OWNER_DOCUMENT),
    ] {
        def_dom_attribute(scope, node_proto, key, id, function_proto)?;
    }
    let node_value_get = make_fn(
        scope,
        "get nodeValue",
        0,
        N_DOM_NODE_VALUE,
        function_proto,
        false,
    )?;
    let node_value_set = make_fn(
        scope,
        "set nodeValue",
        1,
        N_DOM_NODE_VALUE_SET,
        function_proto,
        false,
    )?;
    def_dom_attribute_pair(
        scope,
        node_proto,
        "nodeValue",
        Some(node_value_get),
        Some(node_value_set),
    )?;
    let text_get = make_fn(
        scope,
        "get textContent",
        0,
        N_DOM_TEXT_CONTENT,
        function_proto,
        false,
    )?;
    let text_set = make_fn(
        scope,
        "set textContent",
        1,
        N_DOM_TEXT_CONTENT_SET,
        function_proto,
        false,
    )?;
    def_dom_attribute_pair(
        scope,
        node_proto,
        "textContent",
        Some(text_get),
        Some(text_set),
    )?;

    let element_proto = ordinary(scope)?;
    set_proto(scope, element_proto, node_proto)?;
    def_brand(scope, element_proto, string_proto, "Element")?;
    let element_ctor = def_interface(
        scope,
        "Element",
        element_proto,
        function_proto,
        Some(node_ctor),
    )?;
    // WHATWG HTML §4.4: `HTMLElement` and the element-specific interfaces chain
    // through the generic DOM `Element.prototype`. Wrapper selection in
    // `dom_wrap` picks the most specific installed prototype by tag name.
    let html_element_proto = ordinary(scope)?;
    set_proto(scope, html_element_proto, element_proto)?;
    def_brand(scope, html_element_proto, string_proto, "HTMLElement")?;
    let html_element_ctor = def_interface(
        scope,
        "HTMLElement",
        html_element_proto,
        function_proto,
        Some(element_ctor),
    )?;
    // WHATWG HTML §6.5 (`click`) and §6.6.6 (`focus`, `blur`). These three are
    // the first `HTMLElement.prototype` members in this tier; every element
    // interface chains through them.
    install_enumerable(
        scope,
        html_element_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "click",
                id: N_DOM_CLICK,
                length: 0,
            },
            Method {
                name: "focus",
                id: N_DOM_FOCUS,
                length: 0,
            },
            Method {
                name: "blur",
                id: N_DOM_BLUR,
                length: 0,
            },
        ],
    )?;
    // The `HTMLElement` constructor is constructible: a registered custom
    // element constructor reaches it through `super()` and it creates or adopts
    // the element (WHATWG HTML §4.13.3). Every other use is still "Illegal
    // constructor", which the native reports.
    mutate(scope, html_element_ctor, |cell, _| {
        cell.set_native_id(N_DOM_HTML_ELEMENT_CTOR);
    })?;
    // WHATWG HTML §3.2.6.5: `[SameObject] readonly attribute DOMStringMap
    // dataset`, the live view of the element's `data-*` attributes.
    def_dom_attribute(
        scope,
        html_element_proto,
        "dataset",
        N_DOM_DATASET,
        function_proto,
    )?;
    // Spec: WHATWG HTML §3.2.6 & §6.1 global reflected `HTMLElement` attributes.
    for (key, id, setter_id) in [
        ("title", N_DOM_HTML_TITLE, N_DOM_HTML_TITLE_SET),
        ("lang", N_DOM_HTML_LANG, N_DOM_HTML_LANG_SET),
        ("dir", N_DOM_HTML_DIR, N_DOM_HTML_DIR_SET),
        ("hidden", N_DOM_HTML_HIDDEN, N_DOM_HTML_HIDDEN_SET),
        (
            "accessKey",
            N_DOM_HTML_ACCESS_KEY,
            N_DOM_HTML_ACCESS_KEY_SET,
        ),
        ("nonce", N_DOM_HTML_NONCE, N_DOM_HTML_NONCE_SET),
        ("hreflang", N_DOM_HREFLANG, N_DOM_HREFLANG_SET),
        ("rel", N_DOM_REL, N_DOM_REL_SET),
        ("media", N_DOM_MEDIA, N_DOM_MEDIA_SET),
        ("crossOrigin", N_DOM_CROSS_ORIGIN, N_DOM_CROSS_ORIGIN_SET),
        ("integrity", N_DOM_INTEGRITY, N_DOM_INTEGRITY_SET),
        (
            "referrerPolicy",
            N_DOM_REFERRER_POLICY,
            N_DOM_REFERRER_POLICY_SET,
        ),
        ("download", N_DOM_DOWNLOAD, N_DOM_DOWNLOAD_SET),
        ("ping", N_DOM_PING, N_DOM_PING_SET),
        ("as", N_DOM_LINK_AS, N_DOM_LINK_AS_SET),
    ] {
        let getter = make_fn(scope, &format!("get {key}"), 0, id, function_proto, false)?;
        let setter = make_fn(
            scope,
            &format!("set {key}"),
            1,
            setter_id,
            function_proto,
            false,
        )?;
        def_dom_attribute_pair(scope, html_element_proto, key, Some(getter), Some(setter))?;
    }
    // WHATWG HTML §3.2.6.5: `[SameObject, PutForwards=cssText] attribute
    // CSSStyleDeclaration style`. The setter writes the declaration block; it
    // does not replace the declaration object.
    def_dom_accessor(
        scope,
        html_element_proto,
        "style",
        N_DOM_STYLE,
        Some(N_DOM_STYLE_SET),
        function_proto,
    )?;
    for (name, id) in [
        ("offsetParent", N_DOM_OFFSET_PARENT),
        ("offsetLeft", N_DOM_OFFSET_LEFT),
        ("offsetTop", N_DOM_OFFSET_TOP),
        ("offsetWidth", N_DOM_OFFSET_WIDTH),
        ("offsetHeight", N_DOM_OFFSET_HEIGHT),
    ] {
        def_dom_attribute(scope, html_element_proto, name, id, function_proto)?;
    }
    let html_div_proto = ordinary(scope)?;
    set_proto(scope, html_div_proto, html_element_proto)?;
    def_brand(scope, html_div_proto, string_proto, "HTMLDivElement")?;
    let html_div_ctor = def_interface(
        scope,
        "HTMLDivElement",
        html_div_proto,
        function_proto,
        Some(html_element_ctor),
    )?;
    let html_span_proto = ordinary(scope)?;
    set_proto(scope, html_span_proto, html_element_proto)?;
    def_brand(scope, html_span_proto, string_proto, "HTMLSpanElement")?;
    let html_span_ctor = def_interface(
        scope,
        "HTMLSpanElement",
        html_span_proto,
        function_proto,
        Some(html_element_ctor),
    )?;
    let html_unknown_proto = ordinary(scope)?;
    set_proto(scope, html_unknown_proto, html_element_proto)?;
    def_brand(
        scope,
        html_unknown_proto,
        string_proto,
        "HTMLUnknownElement",
    )?;
    let html_unknown_ctor = def_interface(
        scope,
        "HTMLUnknownElement",
        html_unknown_proto,
        function_proto,
        Some(html_element_ctor),
    )?;
    // Every other HTML element interface (WHATWG HTML §4.4). Each is an
    // interface object whose prototype chains through `HTMLElement.prototype`
    // (or through its parent interface, `HTMLAudioElement` ->
    // `HTMLMediaElement`), and the hidden proto is registered as a named root
    // under the interface's own name so `dom_element_proto_root` can select it
    // by tag.
    let mut html_interface_protos = Vec::with_capacity(HTML_INTERFACES.len());
    for _ in HTML_INTERFACES {
        html_interface_protos.push(ordinary(scope)?);
    }
    for (index, interface) in HTML_INTERFACES.iter().enumerate() {
        let parent = interface
            .parent
            .and_then(|name| HTML_INTERFACES.iter().position(|entry| entry.name == name))
            .map_or(html_element_proto, |parent| html_interface_protos[parent]);
        set_proto(scope, html_interface_protos[index], parent)?;
    }
    let mut html_interfaces: Vec<(&'static str, Root<JsCell>)> =
        Vec::with_capacity(HTML_INTERFACES.len());
    let mut html_interface_ctors = vec![None; HTML_INTERFACES.len()];
    for (index, interface) in HTML_INTERFACES.iter().enumerate() {
        // Spec: WHATWG Web IDL §3.7.1: the interface prototype object's
        // @@toStringTag is the interface identifier for every interface.
        def_brand(
            scope,
            html_interface_protos[index],
            string_proto,
            interface.name,
        )?;
        let parent = interface
            .parent
            .and_then(|name| HTML_INTERFACES.iter().position(|entry| entry.name == name))
            .and_then(|parent| html_interface_ctors[parent])
            .unwrap_or(html_element_ctor);
        let ctor = def_interface(
            scope,
            interface.name,
            html_interface_protos[index],
            function_proto,
            Some(parent),
        )?;
        def_gc(scope, global, interface.name, ctor, true, false, true)?;
        html_interface_ctors[index] = Some(ctor);
        if interface.name == "HTMLMediaElement" {
            // Spec: WHATWG HTML §4.8.8, `HTMLMediaElement` network and ready
            // state constants on both the interface object and its prototype.
            for (name, value) in [
                ("NETWORK_EMPTY", 0.0),
                ("NETWORK_IDLE", 1.0),
                ("NETWORK_LOADING", 2.0),
                ("NETWORK_NO_SOURCE", 3.0),
                ("HAVE_NOTHING", 0.0),
                ("HAVE_METADATA", 1.0),
                ("HAVE_CURRENT_DATA", 2.0),
                ("HAVE_FUTURE_DATA", 3.0),
                ("HAVE_ENOUGH_DATA", 4.0),
            ] {
                let bits = value::float_bits(value);
                def_num(scope, ctor, name, bits, false, true, false)?;
                def_num(
                    scope,
                    html_interface_protos[index],
                    name,
                    bits,
                    false,
                    true,
                    false,
                )?;
            }
        }
        if interface.name == "HTMLTrackElement" {
            for (name, value) in [
                ("NONE", 0.0),
                ("LOADING", 1.0),
                ("LOADED", 2.0),
                ("ERROR", 3.0),
            ] {
                let bits = value::float_bits(value);
                def_num(scope, ctor, name, bits, false, true, false)?;
                def_num(
                    scope,
                    html_interface_protos[index],
                    name,
                    bits,
                    false,
                    true,
                    false,
                )?;
            }
        }
        if interface.name == "HTMLSlotElement" {
            def_dom_accessor(
                scope,
                html_interface_protos[index],
                "name",
                N_DOM_SLOT_NAME,
                Some(N_DOM_SLOT_NAME_SET),
                function_proto,
            )?;
            install_enumerable(
                scope,
                html_interface_protos[index],
                object_proto,
                string_proto,
                function_proto,
                &[
                    Method {
                        name: "assign",
                        id: N_DOM_SLOT_ASSIGN,
                        length: 0,
                    },
                    Method {
                        name: "assignedNodes",
                        id: N_DOM_SLOT_ASSIGNED_NODES,
                        length: 0,
                    },
                    Method {
                        name: "assignedElements",
                        id: N_DOM_SLOT_ASSIGNED_ELEMENTS,
                        length: 0,
                    },
                ],
            )?;
        }
        if matches!(interface.name, "HTMLStyleElement" | "HTMLLinkElement") {
            def_dom_attribute(
                scope,
                html_interface_protos[index],
                "sheet",
                N_DOM_ELEMENT_SHEET,
                function_proto,
            )?;
        }
        for (prop, getter_id, attr_name) in match interface.name {
            "HTMLAnchorElement" | "HTMLAreaElement" | "HTMLFormElement" => {
                vec![("relList", N_DOM_REL_LIST, "rel")]
            }
            "HTMLLinkElement" => vec![
                ("relList", N_DOM_REL_LIST, "rel"),
                ("sizes", N_DOM_SIZES, "sizes"),
                ("blocking", N_DOM_BLOCKING, "blocking"),
            ],
            "HTMLIFrameElement" => vec![("sandbox", N_DOM_SANDBOX, "sandbox")],
            "HTMLOutputElement" => vec![("htmlFor", N_DOM_HTML_FOR, "for")],
            "HTMLStyleElement" | "HTMLScriptElement" => {
                vec![("blocking", N_DOM_BLOCKING, "blocking")]
            }
            _ => Vec::new(),
        } {
            def_token_list_reflection(
                scope,
                html_interface_protos[index],
                prop,
                getter_id,
                attr_name,
                function_proto,
            )?;
        }
        html_interfaces.push((interface.name, scope.root(html_interface_protos[index])?));
    }
    install_enumerable(
        scope,
        element_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "setAttribute",
                id: N_DOM_SET_ATTRIBUTE,
                length: 2,
            },
            Method {
                name: "setAttributeNS",
                id: N_DOM_SET_ATTRIBUTE_NS,
                length: 3,
            },
            Method {
                name: "getAttribute",
                id: N_DOM_GET_ATTRIBUTE,
                length: 1,
            },
            Method {
                name: "getAttributeNS",
                id: N_DOM_GET_ATTRIBUTE_NS,
                length: 2,
            },
            Method {
                name: "removeAttributeNS",
                id: N_DOM_REMOVE_ATTRIBUTE_NS,
                length: 2,
            },
            Method {
                name: "hasAttributeNS",
                id: N_DOM_HAS_ATTRIBUTE_NS,
                length: 2,
            },
            // WHATWG DOM §4.2.6 (`ParentNode` queries) and §4.6 (`matches`, `closest`).
            Method {
                name: "querySelector",
                id: N_DOM_QUERY_SELECTOR,
                length: 1,
            },
            Method {
                name: "querySelectorAll",
                id: N_DOM_QUERY_SELECTOR_ALL,
                length: 1,
            },
            Method {
                name: "getElementsByTagName",
                id: N_DOM_GET_BY_TAG_NAME,
                length: 1,
            },
            Method {
                name: "getElementsByTagNameNS",
                id: N_DOM_GET_BY_TAG_NAME_NS,
                length: 2,
            },
            Method {
                name: "getElementsByClassName",
                id: N_DOM_GET_BY_CLASS_NAME,
                length: 1,
            },
            Method {
                name: "matches",
                id: N_DOM_MATCHES,
                length: 1,
            },
            Method {
                name: "webkitMatchesSelector",
                id: N_DOM_MATCHES,
                length: 1,
            },
            Method {
                name: "closest",
                id: N_DOM_CLOSEST,
                length: 1,
            },
            // WHATWG DOM §4.8: `attachShadow(init)` and `shadowRoot`. The host
            // decides whether the element may host a tree; `shadowRoot` answers
            // `null` for a closed root.
            Method {
                name: "attachShadow",
                id: N_DOM_ATTACH_SHADOW,
                length: 1,
            },
            Method {
                name: "setHTMLUnsafe",
                id: N_DOM_SET_HTML_UNSAFE,
                length: 1,
            },
            // Engine extension: WHATWG DOM §4.5 scope-limits `getElementById` to
            // `NonElementParentNode`, but element-scoped lookup through the bridge is
            // requested by the selectors lane and behaves like a descendant-only search.
            Method {
                name: "getElementById",
                id: N_DOM_GET_BY_ID_IN,
                length: 1,
            },
            // WHATWG DOM §4.6 attributes.
            Method {
                name: "hasAttribute",
                id: N_DOM_HAS_ATTRIBUTE,
                length: 1,
            },
            Method {
                name: "removeAttribute",
                id: N_DOM_REMOVE_ATTRIBUTE,
                length: 1,
            },
            Method {
                name: "getAttributeNames",
                id: N_DOM_GET_ATTRIBUTE_NAMES,
                length: 0,
            },
            Method {
                name: "toggleAttribute",
                id: N_DOM_TOGGLE_ATTRIBUTE,
                length: 1,
            },
            // WHATWG DOM §4.9 attribute nodes.
            Method {
                name: "getAttributeNode",
                id: N_DOM_GET_ATTRIBUTE_NODE,
                length: 1,
            },
            Method {
                name: "getAttributeNodeNS",
                id: N_DOM_GET_ATTRIBUTE_NODE_NS,
                length: 2,
            },
            Method {
                name: "setAttributeNode",
                id: N_DOM_SET_ATTRIBUTE_NODE,
                length: 1,
            },
            Method {
                name: "setAttributeNodeNS",
                id: N_DOM_SET_ATTRIBUTE_NODE_NS,
                length: 1,
            },
            Method {
                name: "removeAttributeNode",
                id: N_DOM_REMOVE_ATTRIBUTE_NODE,
                length: 1,
            },
            // WHATWG DOM §4.6.
            Method {
                name: "hasAttributes",
                id: N_DOM_HAS_ATTRIBUTES,
                length: 0,
            },
            Method {
                name: "insertAdjacentElement",
                id: N_DOM_INSERT_ADJACENT_ELEMENT,
                length: 2,
            },
            Method {
                name: "insertAdjacentText",
                id: N_DOM_INSERT_ADJACENT_TEXT,
                length: 2,
            },
            Method {
                name: "insertAdjacentHTML",
                id: N_DOM_INSERT_ADJACENT_HTML,
                length: 2,
            },
            // WHATWG DOM §4.2.4, `ChildNode`.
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
            // Web Animations: two endpoints for a background color or marker image.
            Method {
                name: "animate",
                id: N_WAAPI_ANIMATE,
                length: 2,
            },
            Method {
                name: "getClientRects",
                id: N_DOM_GET_CLIENT_RECTS,
                length: 0,
            },
            // CSSOM View §6. The rect is the border box from layout, or empty.
            Method {
                name: "getBoundingClientRect",
                id: N_DOM_GET_BOUNDING_CLIENT_RECT,
                length: 0,
            },
        ],
    )?;
    // WHATWG DOM §4.2.4–§4.2.5: mixins included by `Element`.
    install_parent_node_mixin(
        scope,
        element_proto,
        object_proto,
        string_proto,
        function_proto,
    )?;
    install_non_document_type_child_node_mixin(scope, element_proto, function_proto)?;
    install_child_node_mixin(
        scope,
        element_proto,
        object_proto,
        string_proto,
        function_proto,
    )?;
    def_dom_unscopables(
        scope,
        element_proto,
        &[
            "before",
            "after",
            "replaceWith",
            "remove",
            "prepend",
            "append",
            "replaceChildren",
            "slot",
        ],
    )?;
    let id_getter = make_fn(scope, "get id", 0, N_DOM_ID, function_proto, false)?;
    let id_setter = make_fn(scope, "set id", 1, N_DOM_ID_SET, function_proto, false)?;
    def_dom_attribute_pair(scope, element_proto, "id", Some(id_getter), Some(id_setter))?;
    // WHATWG HTML §4.4: `Element.slot` reflects the `slot` content attribute,
    // which is the name a light child is distributed under (WHATWG DOM §4.8).
    let slot_getter = make_fn(scope, "get slot", 0, N_DOM_SLOT, function_proto, false)?;
    let slot_setter = make_fn(scope, "set slot", 1, N_DOM_SLOT_SET, function_proto, false)?;
    def_dom_attribute_pair(
        scope,
        element_proto,
        "slot",
        Some(slot_getter),
        Some(slot_setter),
    )?;
    // WHATWG DOM §4.6 element reflection. `outerHTML` is getter-only here: the
    // setter needs a parse-into-parent host service this lane does not have.
    for (key, id) in [
        ("namespaceURI", N_DOM_NAMESPACE_URI),
        ("prefix", N_DOM_PREFIX),
        ("localName", N_DOM_LOCAL_NAME),
        ("tagName", N_DOM_TAG_NAME),
        ("outerHTML", N_DOM_OUTER_HTML),
        ("attributes", N_DOM_ATTRIBUTES),
        ("shadowRoot", N_DOM_SHADOW_ROOT),
        ("assignedSlot", N_DOM_ASSIGNED_SLOT),
        ("customElementRegistry", N_DOM_CUSTOM_ELEMENT_REGISTRY),
        ("clientTop", N_DOM_CLIENT_TOP),
        ("clientLeft", N_DOM_CLIENT_LEFT),
        ("clientWidth", N_DOM_CLIENT_WIDTH),
        ("clientHeight", N_DOM_CLIENT_HEIGHT),
        ("scrollWidth", N_DOM_SCROLL_WIDTH),
        ("scrollHeight", N_DOM_SCROLL_HEIGHT),
    ] {
        def_dom_attribute(scope, element_proto, key, id, function_proto)?;
    }
    for (key, id, setter_id) in [
        ("innerHTML", N_DOM_INNER_HTML, N_DOM_INNER_HTML_SET),
        ("className", N_DOM_CLASS_NAME, N_DOM_CLASS_NAME_SET),
        ("scrollTop", N_DOM_SCROLL_TOP, N_DOM_SCROLL_TOP_SET),
        ("scrollLeft", N_DOM_SCROLL_LEFT, N_DOM_SCROLL_LEFT_SET),
    ] {
        let getter = make_fn(scope, &format!("get {key}"), 0, id, function_proto, false)?;
        let setter = make_fn(
            scope,
            &format!("set {key}"),
            1,
            setter_id,
            function_proto,
            false,
        )?;
        def_dom_attribute_pair(scope, element_proto, key, Some(getter), Some(setter))?;
    }
    // Spec: CSSOM View §6.5 (`Element.prototype.{scroll, scrollTo, scrollBy, scrollIntoView}`).
    for (name, id) in [
        ("scroll", N_DOM_ELEMENT_SCROLL),
        ("scrollTo", N_DOM_ELEMENT_SCROLL),
        ("scrollBy", N_DOM_ELEMENT_SCROLL_BY),
        ("scrollIntoView", N_DOM_ELEMENT_SCROLL_INTO_VIEW),
    ] {
        let func = make_fn(scope, name, 0, id, function_proto, false)?;
        def_gc(scope, element_proto, name, func, true, true, true)?;
    }
    // WHATWG DOM §4.6: `[SameObject, PutForwards=value] readonly attribute
    // DOMTokenList classList`. The setter is the `PutForwards` target, so an
    // assignment writes `classList.value` rather than replacing the property.
    let class_list_get = make_fn(
        scope,
        "get classList",
        0,
        N_DOM_CLASS_LIST,
        function_proto,
        false,
    )?;
    let class_list_set = make_fn(
        scope,
        "set classList",
        1,
        N_DOM_CLASS_LIST_SET,
        function_proto,
        false,
    )?;
    def_dom_attribute_pair(
        scope,
        element_proto,
        "classList",
        Some(class_list_get),
        Some(class_list_set),
    )?;
    // CSS Shadow Parts §5.1: `[SameObject, PutForwards=value] readonly
    // attribute DOMTokenList part`. As with `classList`, the visible setter is
    // the PutForwards target rather than a replaceable object reference.
    let part_get = make_fn(scope, "get part", 0, N_DOM_PART, function_proto, false)?;
    let part_set = make_fn(scope, "set part", 1, N_DOM_PART_SET, function_proto, false)?;
    def_enumerable_accessor_pair(scope, element_proto, "part", Some(part_get), Some(part_set))?;
    // WHATWG HTML §4.6 token-list reflections. Installed on `Element.prototype`
    // with rule-based getters so unsupported pairs answer `undefined` exactly
    // where `DOMTokenList-coverage-for-attributes` requires it (`td.relList`,
    // `output.sizes`, ...); SVG/MathML `a.relList` works because the rule
    // checks the namespace, not the prototype.
    for (key, id) in [
        ("relList", N_DOM_REL_LIST),
        ("sizes", N_DOM_SIZES),
        ("sandbox", N_DOM_SANDBOX),
        ("htmlFor", N_DOM_HTML_FOR),
    ] {
        def_dom_attribute(scope, element_proto, key, id, function_proto)?;
    }
    // `HTMLCanvasElement` (`getContext`, `width`, `height`),
    // `HTMLDialogElement.open`, and `HTMLIFrameElement.src` live on their own
    // interface prototypes. The getters read the null-namespace content
    // attribute, so namespaced lookalikes never leak through.
    let mut canvas_context_proto = None;
    for (index, interface) in HTML_INTERFACES.iter().enumerate() {
        let proto = html_interface_protos[index];
        if interface.name == "HTMLTemplateElement" {
            def_dom_accessor(
                scope,
                proto,
                "content",
                N_DOM_TEMPLATE_CONTENT,
                None,
                function_proto,
            )?;
        }
        if interface.name == "HTMLCanvasElement" {
            let get_context = make_fn(
                scope,
                "getContext",
                1,
                N_CANVAS_GET_CONTEXT,
                function_proto,
                false,
            )?;
            def_gc(scope, proto, "getContext", get_context, true, true, true)?;
            def_dom_accessor(
                scope,
                proto,
                "width",
                N_CANVAS_WIDTH,
                Some(N_CANVAS_WIDTH_SET),
                function_proto,
            )?;
            def_dom_accessor(
                scope,
                proto,
                "height",
                N_CANVAS_HEIGHT,
                Some(N_CANVAS_HEIGHT_SET),
                function_proto,
            )?;
            canvas_context_proto = Some(install_canvas_context(
                scope,
                global,
                object_proto,
                string_proto,
                function_proto,
            )?);
        }
        if matches!(interface.name, "HTMLDialogElement" | "HTMLDetailsElement") {
            let getter = make_fn(
                scope,
                "get open",
                0,
                N_DOM_DIALOG_OPEN,
                function_proto,
                false,
            )?;
            let setter = make_fn(
                scope,
                "set open",
                1,
                N_DOM_DIALOG_OPEN_SET,
                function_proto,
                false,
            )?;
            def_dom_attribute_pair(scope, proto, "open", Some(getter), Some(setter))?;
            if interface.name == "HTMLDialogElement" {
                crate::exec::dialog::install(
                    scope,
                    proto,
                    object_proto,
                    string_proto,
                    function_proto,
                )?;
            }
        }
        if matches!(
            interface.name,
            "HTMLAnchorElement" | "HTMLAreaElement" | "HTMLLinkElement" | "HTMLBaseElement"
        ) {
            let getter = make_fn(
                scope,
                "get href",
                0,
                N_DOM_HYPERLINK_HREF,
                function_proto,
                false,
            )?;
            let setter = make_fn(
                scope,
                "set href",
                1,
                N_DOM_HYPERLINK_HREF_SET,
                function_proto,
                false,
            )?;
            def_dom_attribute_pair(scope, proto, "href", Some(getter), Some(setter))?;
        }
        if matches!(interface.name, "HTMLAnchorElement" | "HTMLAreaElement") {
            let to_str = make_fn(
                scope,
                "toString",
                0,
                N_DOM_ANCHOR_TO_STRING,
                function_proto,
                false,
            )?;
            def_gc(scope, proto, "toString", to_str, true, true, true)?;
            for (key, get, set) in [
                ("origin", N_DOM_ANCHOR_ORIGIN, None),
                (
                    "protocol",
                    N_DOM_ANCHOR_PROTOCOL,
                    Some(N_DOM_ANCHOR_PROTOCOL_SET),
                ),
                (
                    "username",
                    N_DOM_ANCHOR_USERNAME,
                    Some(N_DOM_ANCHOR_USERNAME_SET),
                ),
                (
                    "password",
                    N_DOM_ANCHOR_PASSWORD,
                    Some(N_DOM_ANCHOR_PASSWORD_SET),
                ),
                ("host", N_DOM_ANCHOR_HOST, Some(N_DOM_ANCHOR_HOST_SET)),
                (
                    "hostname",
                    N_DOM_ANCHOR_HOSTNAME,
                    Some(N_DOM_ANCHOR_HOSTNAME_SET),
                ),
                ("port", N_DOM_ANCHOR_PORT, Some(N_DOM_ANCHOR_PORT_SET)),
                (
                    "pathname",
                    N_DOM_ANCHOR_PATHNAME,
                    Some(N_DOM_ANCHOR_PATHNAME_SET),
                ),
                ("search", N_DOM_ANCHOR_SEARCH, Some(N_DOM_ANCHOR_SEARCH_SET)),
                ("hash", N_DOM_ANCHOR_HASH, Some(N_DOM_ANCHOR_HASH_SET)),
            ] {
                let getter = make_fn(scope, &format!("get {key}"), 0, get, function_proto, false)?;
                let setter = match set {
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
                def_dom_attribute_pair(scope, proto, key, Some(getter), setter)?;
            }
        }
        if interface.name == "HTMLImageElement" {
            // WHATWG HTML §4.8.4: `src` is URL reflection, `alt`/`srcset` are
            // string reflection, and `width`/`height` are unsigned-long
            // reflection of the dimension attributes.
            for (key, get, set) in [
                ("src", N_DOM_IFRAME_SRC, N_DOM_IFRAME_SRC_SET),
                ("alt", N_DOM_IMG_ALT, N_DOM_IMG_ALT_SET),
                ("srcset", N_DOM_IMG_SRCSET, N_DOM_IMG_SRCSET_SET),
                ("width", N_DOM_IMG_WIDTH, N_DOM_IMG_WIDTH_SET),
                ("height", N_DOM_IMG_HEIGHT, N_DOM_IMG_HEIGHT_SET),
            ] {
                let getter = make_fn(scope, &format!("get {key}"), 0, get, function_proto, false)?;
                let setter = make_fn(scope, &format!("set {key}"), 1, set, function_proto, false)?;
                def_dom_attribute_pair(scope, proto, key, Some(getter), Some(setter))?;
            }
        }
        if interface.name == "HTMLIFrameElement" {
            let getter = make_fn(scope, "get src", 0, N_DOM_IFRAME_SRC, function_proto, false)?;
            let setter = make_fn(
                scope,
                "set src",
                1,
                N_DOM_IFRAME_SRC_SET,
                function_proto,
                false,
            )?;
            def_dom_attribute_pair(scope, proto, "src", Some(getter), Some(setter))?;
            let doc_get = make_fn(
                scope,
                "get contentDocument",
                0,
                N_DOM_CONTENT_DOCUMENT,
                function_proto,
                false,
            )?;
            def_dom_attribute_pair(scope, proto, "contentDocument", Some(doc_get), None)?;
            let win_get = make_fn(
                scope,
                "get contentWindow",
                0,
                N_DOM_CONTENT_WINDOW,
                function_proto,
                false,
            )?;
            def_dom_attribute_pair(scope, proto, "contentWindow", Some(win_get), None)?;
        }
        if interface.name == "HTMLObjectElement" {
            let getter = make_fn(
                scope,
                "get data",
                0,
                N_DOM_OBJECT_DATA,
                function_proto,
                false,
            )?;
            let setter = make_fn(
                scope,
                "set data",
                1,
                N_DOM_OBJECT_DATA_SET,
                function_proto,
                false,
            )?;
            def_dom_attribute_pair(scope, proto, "data", Some(getter), Some(setter))?;
            let doc_get = make_fn(
                scope,
                "get contentDocument",
                0,
                N_DOM_CONTENT_DOCUMENT,
                function_proto,
                false,
            )?;
            def_dom_attribute_pair(scope, proto, "contentDocument", Some(doc_get), None)?;
            let win_get = make_fn(
                scope,
                "get contentWindow",
                0,
                N_DOM_CONTENT_WINDOW,
                function_proto,
                false,
            )?;
            def_dom_attribute_pair(scope, proto, "contentWindow", Some(win_get), None)?;
        }
    }
    // Window-linked `on*` handlers (WHATWG HTML §7.4.1): one getter/setter
    // pair per attribute on `HTMLBodyElement.prototype`,
    // `HTMLFrameSetElement.prototype`, and the window object itself. Getters
    // and setters share the window slot, so `body.onblur = f` surfaces as
    // `window.onblur` and a body content attribute compiles once for both.
    for (index, name) in [
        "onblur", "onerror", "onfocus", "onload", "onscroll", "onresize",
    ]
    .iter()
    .enumerate()
    {
        let key: &str = name;
        let getter = make_fn(
            scope,
            &format!("get {name}"),
            0,
            N_EVENT_HANDLER_GET_BASE + index as u32,
            function_proto,
            false,
        )?;
        let setter = make_fn(
            scope,
            &format!("set {name}"),
            1,
            N_EVENT_HANDLER_SET_BASE + index as u32,
            function_proto,
            false,
        )?;
        for (position, interface) in HTML_INTERFACES.iter().enumerate() {
            if interface.name != "HTMLBodyElement" && interface.name != "HTMLFrameSetElement" {
                continue;
            }
            def_enumerable_accessor_pair(
                scope,
                html_interface_protos[position],
                key,
                Some(getter),
                Some(setter),
            )?;
        }
        def_enumerable_accessor_pair(scope, global, key, Some(getter), Some(setter))?;
    }

    // `Document.prototype` (WHATWG DOM §4.5). The runtime document object is its
    // primary instance; `documentElement`/`body` stay prototype accessors because
    // a host may not have them. `new Document()` creates an empty XML document
    // with no browsing context; metadata members (`URL`, `compatMode`,
    // `contentType`, ...) answer from the receiver's own document.
    let document_proto = ordinary(scope)?;
    set_proto(scope, document_proto, node_proto)?;
    def_brand(scope, document_proto, string_proto, "Document")?;
    let document_ctor = def_constructible_interface(
        scope,
        "Document",
        0,
        N_DOM_DOCUMENT_CTOR,
        document_proto,
        function_proto,
        Some(node_ctor),
    )?;
    let parse_html_unsafe_fn = make_fn(
        scope,
        "parseHTMLUnsafe",
        1,
        N_DOM_PARSE_HTML_UNSAFE,
        function_proto,
        false,
    )?;
    def_gc(
        scope,
        document_ctor,
        "parseHTMLUnsafe",
        parse_html_unsafe_fn,
        true,
        true,
        true,
    )?;
    install_enumerable(
        scope,
        document_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "createElement",
                id: N_DOM_CREATE_ELEMENT,
                length: 1,
            },
            Method {
                name: "createElementNS",
                id: N_DOM_CREATE_ELEMENT_NS,
                length: 2,
            },
            Method {
                name: "createTextNode",
                id: N_DOM_CREATE_TEXT,
                length: 1,
            },
            Method {
                name: "createDocumentFragment",
                id: N_DOM_CREATE_FRAGMENT,
                length: 0,
            },
            Method {
                name: "createComment",
                id: N_DOM_CREATE_COMMENT,
                length: 1,
            },
            Method {
                name: "createProcessingInstruction",
                id: N_DOM_CREATE_PROCESSING_INSTRUCTION,
                length: 2,
            },
            // WHATWG DOM §4.11: `Document.createCDATASection(data)`.
            Method {
                name: "createCDATASection",
                id: N_DOM_CREATE_CDATA_SECTION,
                length: 1,
            },
            Method {
                name: "createDocumentType",
                id: N_DOM_CREATE_DOCUMENT_TYPE,
                length: 3,
            },
            // WHATWG DOM §5.6: `Document.createRange()`.
            Method {
                name: "createRange",
                id: N_DOM_CREATE_RANGE,
                length: 0,
            },
            // WHATWG DOM §4.5: `Document.importNode(node, options)`.
            Method {
                name: "importNode",
                id: N_DOM_IMPORT_NODE,
                length: 1,
            },
            Method {
                name: "adoptNode",
                id: N_DOM_ADOPT_NODE,
                length: 1,
            },
            Method {
                name: "createNodeIterator",
                id: N_DOM_CREATE_NODE_ITERATOR,
                length: 1,
            },
            // WHATWG DOM §4.9 attribute nodes.
            Method {
                name: "createAttribute",
                id: N_DOM_CREATE_ATTRIBUTE,
                length: 1,
            },
            Method {
                name: "createAttributeNS",
                id: N_DOM_CREATE_ATTRIBUTE_NS,
                length: 2,
            },
            Method {
                name: "createEvent",
                id: N_DOM_CREATE_EVENT,
                length: 1,
            },
            Method {
                name: "getElementById",
                id: N_DOM_GET_BY_ID,
                length: 1,
            },
            // WHATWG DOM §4.2.6: `ParentNode` members Document shares with Element.
            Method {
                name: "querySelector",
                id: N_DOM_QUERY_SELECTOR,
                length: 1,
            },
            Method {
                name: "querySelectorAll",
                id: N_DOM_QUERY_SELECTOR_ALL,
                length: 1,
            },
            Method {
                name: "getElementsByTagName",
                id: N_DOM_GET_BY_TAG_NAME,
                length: 1,
            },
            Method {
                name: "getElementsByTagNameNS",
                id: N_DOM_GET_BY_TAG_NAME_NS,
                length: 2,
            },
            Method {
                name: "getElementsByClassName",
                id: N_DOM_GET_BY_CLASS_NAME,
                length: 1,
            },
            Method {
                name: "getElementsByName",
                id: N_DOM_GET_BY_NAME,
                length: 1,
            },
            // WHATWG DOM §4.5, `createTreeWalker`.
            Method {
                name: "createTreeWalker",
                id: N_DOM_CREATE_TREE_WALKER,
                length: 1,
            },
            // Selection API §Extensions to `Document`.
            Method {
                name: "getSelection",
                id: N_DOM_GET_SELECTION,
                length: 0,
            },
            // CSSOM View §5. Viewport CSS pixels; null when nothing is hit.
            Method {
                name: "elementFromPoint",
                id: N_DOM_ELEMENT_FROM_POINT,
                length: 2,
            },
            Method {
                name: "elementsFromPoint",
                id: N_DOM_ELEMENTS_FROM_POINT,
                length: 2,
            },
        ],
    )?;
    // WHATWG DOM §4.2.5: `ParentNode` included by `Document`.
    install_parent_node_mixin(
        scope,
        document_proto,
        object_proto,
        string_proto,
        function_proto,
    )?;
    def_dom_unscopables(
        scope,
        document_proto,
        &["prepend", "append", "replaceChildren"],
    )?;
    def_dom_attribute(
        scope,
        document_proto,
        "customElementRegistry",
        N_DOM_CUSTOM_ELEMENT_REGISTRY,
        function_proto,
    )?;
    def_dom_attribute(
        scope,
        document_proto,
        "doctype",
        N_DOM_DOCTYPE,
        function_proto,
    )?;
    // WHATWG HTML §4.10.4: `[SameObject] readonly attribute HTMLCollection forms`.
    def_dom_attribute(scope, document_proto, "forms", N_DOM_FORMS, function_proto)?;
    // WHATWG HTML, `Document.title`. It reads and writes through the document
    // element (and a `head`/`title` created on demand), so the setter is a real
    // host mutation rather than an own value on the document.
    let title_get = make_fn(scope, "get title", 0, N_DOM_TITLE, function_proto, false)?;
    let title_set = make_fn(
        scope,
        "set title",
        1,
        N_DOM_TITLE_SET,
        function_proto,
        false,
    )?;
    def_dom_attribute_pair(
        scope,
        document_proto,
        "title",
        Some(title_get),
        Some(title_set),
    )?;
    // WHATWG DOM §4.7: `[SameObject] readonly attribute DOMImplementation implementation`.
    def_dom_attribute(
        scope,
        document_proto,
        "implementation",
        N_DOM_IMPLEMENTATION,
        function_proto,
    )?;
    // WHATWG HTML §6.6.6: `DocumentOrShadowRoot.activeElement`. A document with
    // no focused element answers its body, then its document element.
    def_dom_attribute(
        scope,
        document_proto,
        "activeElement",
        N_DOM_ACTIVE_ELEMENT,
        function_proto,
    )?;
    // Spec: WHATWG HTML §6.6.2 `Document.prototype.hasFocus()`.
    let has_focus = make_fn(
        scope,
        "hasFocus",
        0,
        N_DOM_DOC_HAS_FOCUS,
        function_proto,
        false,
    )?;
    def_gc(
        scope,
        document_proto,
        "hasFocus",
        has_focus,
        true,
        true,
        true,
    )?;

    // `DocumentFragment` (WHATWG DOM §4.12): Node members, the `ParentNode`
    // queries, `NonElementParentNode.getElementById`, and a Web IDL constructor.
    let fragment_proto = ordinary(scope)?;
    set_proto(scope, fragment_proto, node_proto)?;
    def_brand(scope, fragment_proto, string_proto, "DocumentFragment")?;
    let fragment_ctor = def_constructible_interface(
        scope,
        "DocumentFragment",
        0,
        N_DOM_FRAGMENT_CTOR,
        fragment_proto,
        function_proto,
        Some(node_ctor),
    )?;
    install_enumerable(
        scope,
        fragment_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "querySelector",
                id: N_DOM_QUERY_SELECTOR,
                length: 1,
            },
            Method {
                name: "querySelectorAll",
                id: N_DOM_QUERY_SELECTOR_ALL,
                length: 1,
            },
            // WHATWG DOM §4.2.5, `NonElementParentNode`.
            Method {
                name: "getElementById",
                id: N_DOM_GET_BY_ID_IN,
                length: 1,
            },
        ],
    )?;

    // WHATWG DOM §4.2.5: `ParentNode` included by `DocumentFragment`.
    install_parent_node_mixin(
        scope,
        fragment_proto,
        object_proto,
        string_proto,
        function_proto,
    )?;
    def_dom_unscopables(
        scope,
        fragment_proto,
        &["prepend", "append", "replaceChildren"],
    )?;

    // `ShadowRoot` (WHATWG DOM §4.8) is a `DocumentFragment` whose `parentNode`
    // is null and whose host is the element it was attached to. Every wrapper
    // for a shadow root carries the `DocumentFragment` node members plus the
    // root's own `host`/`mode`/`slotAssignment`/`innerHTML` members, so the
    // prototype chains through `DocumentFragment.prototype`. Only the host
    // creates an instance, so the interface object throws "Illegal constructor".
    let shadow_root_proto = ordinary(scope)?;
    set_proto(scope, shadow_root_proto, fragment_proto)?;
    def_brand(scope, shadow_root_proto, string_proto, "ShadowRoot")?;
    let shadow_root_ctor = def_interface(
        scope,
        "ShadowRoot",
        shadow_root_proto,
        function_proto,
        Some(fragment_ctor),
    )?;
    install_enumerable(
        scope,
        shadow_root_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "querySelector",
                id: N_DOM_QUERY_SELECTOR,
                length: 1,
            },
            Method {
                name: "querySelectorAll",
                id: N_DOM_QUERY_SELECTOR_ALL,
                length: 1,
            },
            Method {
                name: "getElementById",
                id: N_DOM_GET_BY_ID_IN,
                length: 1,
            },
            Method {
                name: "setHTMLUnsafe",
                id: N_DOM_SET_HTML_UNSAFE,
                length: 1,
            },
        ],
    )?;
    for (key, id) in [
        ("host", N_DOM_SHADOW_HOST),
        ("mode", N_DOM_SHADOW_MODE),
        ("delegatesFocus", N_DOM_SHADOW_DELEGATES_FOCUS),
        ("serializable", N_DOM_SHADOW_SERIALIZABLE),
        ("slotAssignment", N_DOM_SHADOW_SLOT_ASSIGNMENT),
        ("clonable", N_DOM_SHADOW_CLONABLE),
        ("styleSheets", N_DOM_STYLE_SHEETS),
        ("customElementRegistry", N_DOM_CUSTOM_ELEMENT_REGISTRY),
    ] {
        def_dom_attribute(scope, shadow_root_proto, key, id, function_proto)?;
    }
    let shadow_inner_html_get = make_fn(
        scope,
        "get innerHTML",
        0,
        N_DOM_SHADOW_INNER_HTML,
        function_proto,
        false,
    )?;
    let shadow_inner_html_set = make_fn(
        scope,
        "set innerHTML",
        1,
        N_DOM_SHADOW_INNER_HTML_SET,
        function_proto,
        false,
    )?;
    def_dom_attribute_pair(
        scope,
        shadow_root_proto,
        "innerHTML",
        Some(shadow_inner_html_get),
        Some(shadow_inner_html_set),
    )?;

    // `CharacterData` (WHATWG DOM §4.10) is abstract and owns `data`, `length`,
    // and the offset-based mutators; `Text` (§4.11) and `Comment` (§4.14) are its
    // concrete interfaces and the `ChildNode` mixin (§4.2.4) applies to both.
    let character_data_proto = ordinary(scope)?;
    set_proto(scope, character_data_proto, node_proto)?;
    def_brand(scope, character_data_proto, string_proto, "CharacterData")?;
    install_enumerable(
        scope,
        character_data_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "appendData",
                id: N_DOM_APPEND_DATA,
                length: 1,
            },
            Method {
                name: "insertData",
                id: N_DOM_INSERT_DATA,
                length: 2,
            },
            Method {
                name: "deleteData",
                id: N_DOM_DELETE_DATA,
                length: 2,
            },
            Method {
                name: "replaceData",
                id: N_DOM_REPLACE_DATA,
                length: 3,
            },
            Method {
                name: "substringData",
                id: N_DOM_SUBSTRING_DATA,
                length: 2,
            },
            // WHATWG DOM §4.2.4, `ChildNode`.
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
        ],
    )?;
    // WHATWG DOM §4.2.5: `NonDocumentTypeChildNode` and `ChildNode` included
    // by `CharacterData`.
    install_non_document_type_child_node_mixin(scope, character_data_proto, function_proto)?;
    install_child_node_mixin(
        scope,
        character_data_proto,
        object_proto,
        string_proto,
        function_proto,
    )?;
    def_dom_unscopables(
        scope,
        character_data_proto,
        &["before", "after", "replaceWith", "remove"],
    )?;
    let data_get = make_fn(scope, "get data", 0, N_DOM_DATA, function_proto, false)?;
    let data_set = make_fn(scope, "set data", 1, N_DOM_DATA_SET, function_proto, false)?;
    def_dom_attribute_pair(
        scope,
        character_data_proto,
        "data",
        Some(data_get),
        Some(data_set),
    )?;
    def_dom_attribute(
        scope,
        character_data_proto,
        "length",
        N_DOM_DATA_LENGTH,
        function_proto,
    )?;
    let character_data_ctor = def_interface(
        scope,
        "CharacterData",
        character_data_proto,
        function_proto,
        Some(node_ctor),
    )?;
    let text_proto = ordinary(scope)?;
    set_proto(scope, text_proto, character_data_proto)?;
    def_brand(scope, text_proto, string_proto, "Text")?;
    install_enumerable(
        scope,
        text_proto,
        object_proto,
        string_proto,
        function_proto,
        // WHATWG DOM §4.11: `splitText(offset)` is declared by `Text`, not by
        // `CharacterData`, so only a `Text` wrapper reaches it.
        &[Method {
            name: "splitText",
            id: N_DOM_SPLIT_TEXT,
            length: 1,
        }],
    )?;
    // WHATWG DOM §4.11: `wholeText` is a `Text` member, so `CDATASection`
    // inherits it.
    def_dom_attribute(
        scope,
        text_proto,
        "wholeText",
        N_DOM_WHOLE_TEXT,
        function_proto,
    )?;
    // WHATWG DOM §4.2.2: `Slottable` included by `Text`.
    def_dom_attribute(
        scope,
        text_proto,
        "assignedSlot",
        N_DOM_ASSIGNED_SLOT,
        function_proto,
    )?;
    let text_ctor = def_constructible_interface(
        scope,
        "Text",
        0,
        N_DOM_TEXT_CTOR,
        text_proto,
        function_proto,
        Some(character_data_ctor),
    )?;
    // WHATWG DOM §4.11: `CDATASection : Text` (not constructible directly).
    let cdata_section_proto = ordinary(scope)?;
    set_proto(scope, cdata_section_proto, text_proto)?;
    def_brand(scope, cdata_section_proto, string_proto, "CDATASection")?;
    let cdata_section_ctor = def_interface(
        scope,
        "CDATASection",
        cdata_section_proto,
        function_proto,
        Some(text_ctor),
    )?;
    let comment_proto = ordinary(scope)?;
    set_proto(scope, comment_proto, character_data_proto)?;
    def_brand(scope, comment_proto, string_proto, "Comment")?;
    let comment_ctor = def_constructible_interface(
        scope,
        "Comment",
        0,
        N_DOM_COMMENT_CTOR,
        comment_proto,
        function_proto,
        Some(character_data_ctor),
    )?;
    let pi_proto = ordinary(scope)?;
    set_proto(scope, pi_proto, character_data_proto)?;
    def_dom_attribute(scope, pi_proto, "target", N_DOM_PI_TARGET, function_proto)?;
    // WICG declarative-partial-updates extends the attribute family to
    // `ProcessingInstruction`, whose pseudo-attributes live in its data.
    install_enumerable(
        scope,
        pi_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "setAttribute",
                id: N_DOM_SET_ATTRIBUTE,
                length: 2,
            },
            Method {
                name: "getAttribute",
                id: N_DOM_GET_ATTRIBUTE,
                length: 1,
            },
            Method {
                name: "hasAttribute",
                id: N_DOM_HAS_ATTRIBUTE,
                length: 1,
            },
            Method {
                name: "removeAttribute",
                id: N_DOM_REMOVE_ATTRIBUTE,
                length: 1,
            },
            Method {
                name: "getAttributeNames",
                id: N_DOM_GET_ATTRIBUTE_NAMES,
                length: 0,
            },
            Method {
                name: "toggleAttribute",
                id: N_DOM_TOGGLE_ATTRIBUTE,
                length: 1,
            },
            Method {
                name: "hasAttributes",
                id: N_DOM_HAS_ATTRIBUTES,
                length: 0,
            },
        ],
    )?;
    def_brand(scope, pi_proto, string_proto, "ProcessingInstruction")?;
    // Spec: WHATWG DOM §4.15: `[Exposed=Window] interface ProcessingInstruction`
    // has `constructor(DOMString target, DOMString data)`, so `.length` is 1
    // (Web IDL §3.7.4: `data` has a default value and is optional).
    let pi_ctor = def_constructible_interface(
        scope,
        "ProcessingInstruction",
        1,
        N_DOM_PI_CTOR,
        pi_proto,
        function_proto,
        Some(character_data_ctor),
    )?;

    // `DocumentType` (WHATWG DOM §4.13). This tier does not implement
    // `before`/`after`/`replaceWith`, and a doctype's only parent is a document.
    let doctype_proto = ordinary(scope)?;
    set_proto(scope, doctype_proto, node_proto)?;
    def_brand(scope, doctype_proto, string_proto, "DocumentType")?;
    // WHATWG DOM §4.2.4: `ChildNode` included by `DocumentType`.
    install_child_node_mixin(
        scope,
        doctype_proto,
        object_proto,
        string_proto,
        function_proto,
    )?;
    def_dom_unscopables(
        scope,
        doctype_proto,
        &["before", "after", "replaceWith", "remove"],
    )?;
    let doctype_ctor = def_interface(
        scope,
        "DocumentType",
        doctype_proto,
        function_proto,
        Some(node_ctor),
    )?;
    for (key, id) in [
        ("name", N_DOM_NODE_NAME),
        ("publicId", N_DOM_DOCTYPE_PUBLIC_ID),
        ("systemId", N_DOM_DOCTYPE_SYSTEM_ID),
    ] {
        def_dom_attribute(scope, doctype_proto, key, id, function_proto)?;
    }

    // `DOMTokenList` (WHATWG DOM §7.1): `classList` and `relList` shaped object.
    // The token set lives in the associated element's `class` attribute, so the
    // wrapper holds only the element handle and every read is live.
    let token_list_proto = ordinary(scope)?;
    set_proto(scope, token_list_proto, object_proto)?;
    install_enumerable(
        scope,
        token_list_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "item",
                id: N_DOM_TOKEN_LIST_ITEM,
                length: 1,
            },
            Method {
                name: "contains",
                id: N_DOM_TOKEN_LIST_CONTAINS,
                length: 1,
            },
            Method {
                name: "add",
                id: N_DOM_TOKEN_LIST_ADD,
                length: 0,
            },
            Method {
                name: "remove",
                id: N_DOM_TOKEN_LIST_REMOVE,
                length: 0,
            },
            Method {
                name: "toggle",
                id: N_DOM_TOKEN_LIST_TOGGLE,
                length: 1,
            },
            Method {
                name: "replace",
                id: N_DOM_TOKEN_LIST_REPLACE,
                length: 2,
            },
            Method {
                name: "supports",
                id: N_DOM_TOKEN_LIST_SUPPORTS,
                length: 1,
            },
            // `stringifier` (WHATWG DOM §7.1) is `toString` over `value`.
            Method {
                name: "toString",
                id: N_DOM_TOKEN_LIST_VALUE,
                length: 0,
            },
        ],
    )?;
    def_dom_attribute(
        scope,
        token_list_proto,
        "length",
        N_DOM_TOKEN_LIST_LENGTH,
        function_proto,
    )?;
    let token_value_get = make_fn(
        scope,
        "get value",
        0,
        N_DOM_TOKEN_LIST_VALUE,
        function_proto,
        false,
    )?;
    let token_value_set = make_fn(
        scope,
        "set value",
        1,
        N_DOM_TOKEN_LIST_VALUE_SET,
        function_proto,
        false,
    )?;
    def_dom_attribute_pair(
        scope,
        token_list_proto,
        "value",
        Some(token_value_get),
        Some(token_value_set),
    )?;
    // Web IDL §3.4.5 iterable: `keys`, `values`, `entries`, `forEach`, and
    // `@@iterator` are the very same function objects as `Array.prototype`'s,
    // which `DOMTokenList-iteration` pins by identity. Array's generics read
    // `length` plus indexed members, so they iterate the live token set.
    let array_proto = scope.handle_from_named_root::<JsCell>("array.proto")?;
    let mut array_values = None;
    for name in ["keys", "values", "entries", "forEach"] {
        let slot = scope
            .get(array_proto)?
            .props()
            .iter()
            .position(|prop| matches!(&prop.key, Key::Str(key) if key.as_str() == name));
        if let Some(slot) = slot {
            if let Some(shared) =
                scope.read_field(array_proto, |cell| &cell.props()[slot].value.edge)?
            {
                if name == "values" {
                    array_values = Some(shared);
                }
                // Spec: WHATWG Web IDL §3.7.4: iterable generated operations are
                // enumerable methods of the interface prototype object.
                def_gc(scope, token_list_proto, name, shared, true, true, true)?;
            }
        }
    }
    if let Some(values) = array_values {
        def_sym(scope, token_list_proto, SYM_ITERATOR, values)?;
    }
    // Geometry Interfaces §4 and Web IDL §3.7.5. An indexed getter
    // provides @@iterator using the realm's Array.prototype.values.
    let rect_list_proto = ordinary(scope)?;
    set_proto(scope, rect_list_proto, object_proto)?;
    install_enumerable(
        scope,
        rect_list_proto,
        object_proto,
        string_proto,
        function_proto,
        &[Method {
            name: "item",
            id: N_DOM_RECT_LIST_ITEM,
            length: 1,
        }],
    )?;
    def_dom_attribute(
        scope,
        rect_list_proto,
        "length",
        N_DOM_RECT_LIST_LENGTH,
        function_proto,
    )?;
    if let Some(values) = array_values {
        def_sym(scope, rect_list_proto, SYM_ITERATOR, values)?;
    }
    def_brand(scope, rect_list_proto, string_proto, "DOMRectList")?;
    let rect_list_ctor =
        def_interface(scope, "DOMRectList", rect_list_proto, function_proto, None)?;
    def_brand(scope, token_list_proto, string_proto, "DOMTokenList")?;
    let token_list_ctor = def_interface(
        scope,
        "DOMTokenList",
        token_list_proto,
        function_proto,
        None,
    )?;

    // `DOMImplementation` (WHATWG DOM §4.7). The realm document owns one
    // instance; it carries no state, and the multi-document factory methods are
    // not supported by this single-document bridge.
    let implementation_proto = ordinary(scope)?;
    set_proto(scope, implementation_proto, object_proto)?;
    install_enumerable(
        scope,
        implementation_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "hasFeature",
                id: N_DOM_HAS_FEATURE,
                // Spec: WHATWG DOM §4.7: `hasFeature()` takes no arguments.
                length: 0,
            },
            Method {
                name: "createDocumentType",
                id: N_DOM_IMPL_CREATE_DOCTYPE,
                length: 3,
            },
            Method {
                name: "createDocument",
                id: N_DOM_IMPL_CREATE_DOCUMENT,
                // Spec: WHATWG Web IDL §3.7.4: only namespace and qualifiedName
                // are required; doctype is optional.
                length: 2,
            },
            Method {
                name: "createHTMLDocument",
                id: N_DOM_IMPL_CREATE_HTML_DOCUMENT,
                length: 0,
            },
        ],
    )?;
    def_brand(
        scope,
        implementation_proto,
        string_proto,
        "DOMImplementation",
    )?;
    let implementation_ctor = def_interface(
        scope,
        "DOMImplementation",
        implementation_proto,
        function_proto,
        None,
    )?;
    let implementation = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_DOM_IMPLEMENTATION);
        cell.set_proto(token.field(implementation_proto));
        cell.set_text(document_handle.to_string());
        cell
    })?;

    // `Selection` (Selection API §Selection interface). The realm document owns
    // one instance; the VM caches it on the DOM cache root and the host stores
    // the anchor, focus, and single range.
    let selection_proto = ordinary(scope)?;
    set_proto(scope, selection_proto, object_proto)?;
    install_enumerable(
        scope,
        selection_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "getRangeAt",
                id: N_DOM_SELECTION_GET_RANGE_AT,
                length: 1,
            },
            Method {
                name: "addRange",
                id: N_DOM_SELECTION_ADD_RANGE,
                length: 1,
            },
            Method {
                name: "removeRange",
                id: N_DOM_SELECTION_REMOVE_RANGE,
                length: 1,
            },
            Method {
                name: "removeAllRanges",
                id: N_DOM_SELECTION_REMOVE_ALL_RANGES,
                length: 0,
            },
            Method {
                name: "empty",
                id: N_DOM_SELECTION_REMOVE_ALL_RANGES,
                length: 0,
            },
            Method {
                name: "collapse",
                id: N_DOM_SELECTION_COLLAPSE,
                length: 1,
            },
            Method {
                name: "setPosition",
                id: N_DOM_SELECTION_COLLAPSE,
                length: 1,
            },
            // Selection API §5.2: `extend(node, offset)`.
            Method {
                name: "extend",
                id: N_DOM_SELECTION_EXTEND,
                length: 1,
            },
            Method {
                name: "collapseToStart",
                id: N_DOM_SELECTION_COLLAPSE_TO_START,
                length: 0,
            },
            Method {
                name: "collapseToEnd",
                id: N_DOM_SELECTION_COLLAPSE_TO_END,
                length: 0,
            },
            Method {
                name: "selectAllChildren",
                id: N_DOM_SELECTION_SELECT_ALL_CHILDREN,
                length: 1,
            },
            Method {
                name: "deleteFromDocument",
                id: N_DOM_SELECTION_DELETE_FROM_DOCUMENT,
                length: 0,
            },
            Method {
                name: "toString",
                id: N_DOM_SELECTION_TO_STRING,
                length: 0,
            },
        ],
    )?;
    for (key, id) in [
        ("anchorNode", N_DOM_SELECTION_ANCHOR_NODE),
        ("anchorOffset", N_DOM_SELECTION_ANCHOR_OFFSET),
        ("focusNode", N_DOM_SELECTION_FOCUS_NODE),
        ("focusOffset", N_DOM_SELECTION_FOCUS_OFFSET),
        ("isCollapsed", N_DOM_SELECTION_IS_COLLAPSED),
        ("rangeCount", N_DOM_SELECTION_RANGE_COUNT),
        ("type", N_DOM_SELECTION_TYPE),
        ("direction", N_DOM_SELECTION_DIRECTION),
    ] {
        def_dom_attribute(scope, selection_proto, key, id, function_proto)?;
    }
    def_brand(scope, selection_proto, string_proto, "Selection")?;
    let selection_ctor = def_interface(scope, "Selection", selection_proto, function_proto, None)?;

    // `Range` (WHATWG DOM §5.6). Every live range is created by the host; the
    // wrapper prototype carries the boundary-point accessors, the §5.6 mutation
    // members, the stringifier, and the four `compareBoundaryPoints` constants
    // (Web IDL §3.7.1: constants live on both the interface object and its
    // prototype). The wrapper cache keeps one JavaScript identity per handle.
    // `AbstractRange` and `NodeRange` (WHATWG DOM §5.3–§5.4) are the abstract
    // bases that `Range` and `StaticRange` inherit. Their shared accessors
    // dispatch on the receiver's concrete cell kind.
    let abstract_range_proto = ordinary(scope)?;
    set_proto(scope, abstract_range_proto, object_proto)?;
    for (key, id) in [
        ("startOffset", N_DOM_ABSTRACT_START_OFFSET),
        ("endOffset", N_DOM_ABSTRACT_END_OFFSET),
        ("collapsed", N_DOM_ABSTRACT_COLLAPSED),
    ] {
        def_dom_attribute(scope, abstract_range_proto, key, id, function_proto)?;
    }
    def_brand(scope, abstract_range_proto, string_proto, "AbstractRange")?;
    let abstract_range_ctor = def_interface(
        scope,
        "AbstractRange",
        abstract_range_proto,
        function_proto,
        None,
    )?;
    let node_range_proto = ordinary(scope)?;
    set_proto(scope, node_range_proto, abstract_range_proto)?;
    for (key, id) in [
        ("startContainer", N_DOM_NODE_RANGE_START_CONTAINER),
        ("endContainer", N_DOM_NODE_RANGE_END_CONTAINER),
    ] {
        def_dom_attribute(scope, node_range_proto, key, id, function_proto)?;
    }
    def_brand(scope, node_range_proto, string_proto, "NodeRange")?;
    let node_range_ctor = def_interface(
        scope,
        "NodeRange",
        node_range_proto,
        function_proto,
        Some(abstract_range_ctor),
    )?;
    let range_proto = ordinary(scope)?;
    set_proto(scope, range_proto, node_range_proto)?;
    let range_ctor = def_constructible_interface(
        scope,
        "Range",
        0,
        N_DOM_RANGE_CTOR,
        range_proto,
        function_proto,
        Some(node_range_ctor),
    )?;
    for (name, value) in [
        ("START_TO_START", 0.0),
        ("START_TO_END", 1.0),
        ("END_TO_END", 2.0),
        ("END_TO_START", 3.0),
    ] {
        let bits = value::float_bits(value);
        // Spec: WHATWG Web IDL §3.7.1: interface constants are
        // `{ [[Writable]]: false, [[Enumerable]]: true, [[Configurable]]: false }`
        // on both the interface object and its prototype object.
        def_num(scope, range_ctor, name, bits, false, true, false)?;
        def_num(scope, range_proto, name, bits, false, true, false)?;
    }
    install_enumerable(
        scope,
        range_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "setStart",
                id: N_DOM_RANGE_SET_START,
                length: 2,
            },
            Method {
                name: "setEnd",
                id: N_DOM_RANGE_SET_END,
                length: 2,
            },
            Method {
                name: "setStartBefore",
                id: N_DOM_RANGE_SET_START_BEFORE,
                length: 1,
            },
            Method {
                name: "setStartAfter",
                id: N_DOM_RANGE_SET_START_AFTER,
                length: 1,
            },
            Method {
                name: "setEndBefore",
                id: N_DOM_RANGE_SET_END_BEFORE,
                length: 1,
            },
            Method {
                name: "setEndAfter",
                id: N_DOM_RANGE_SET_END_AFTER,
                length: 1,
            },
            Method {
                name: "collapse",
                id: N_DOM_RANGE_COLLAPSE,
                length: 0,
            },
            Method {
                name: "selectNode",
                id: N_DOM_RANGE_SELECT_NODE,
                length: 1,
            },
            Method {
                name: "selectNodeContents",
                id: N_DOM_RANGE_SELECT_NODE_CONTENTS,
                length: 1,
            },
            Method {
                name: "comparePoint",
                id: N_DOM_RANGE_COMPARE_POINT,
                length: 2,
            },
            Method {
                name: "compareBoundaryPoints",
                id: N_DOM_RANGE_COMPARE_BOUNDARY_POINTS,
                length: 2,
            },
            Method {
                name: "cloneContents",
                id: N_DOM_RANGE_CLONE_CONTENTS,
                length: 0,
            },
            Method {
                name: "deleteContents",
                id: N_DOM_RANGE_DELETE_CONTENTS,
                length: 0,
            },
            Method {
                name: "extractContents",
                id: N_DOM_RANGE_EXTRACT_CONTENTS,
                length: 0,
            },
            Method {
                name: "createContextualFragment",
                id: N_DOM_RANGE_CREATE_CONTEXTUAL_FRAGMENT,
                length: 1,
            },
            Method {
                name: "insertNode",
                id: N_DOM_RANGE_INSERT_NODE,
                length: 1,
            },
            Method {
                name: "surroundContents",
                id: N_DOM_RANGE_SURROUND_CONTENTS,
                length: 1,
            },
            Method {
                name: "cloneRange",
                id: N_DOM_RANGE_CLONE_RANGE,
                length: 0,
            },
            Method {
                name: "detach",
                id: N_DOM_RANGE_DETACH,
                length: 0,
            },
            Method {
                name: "isPointInRange",
                id: N_DOM_RANGE_IS_POINT_IN_RANGE,
                length: 2,
            },
            Method {
                name: "intersectsNode",
                id: N_DOM_RANGE_INTERSECTS_NODE,
                length: 1,
            },
            // §5.6 `stringifier` is `toString` over the selected string.
            Method {
                name: "toString",
                id: N_DOM_RANGE_TO_STRING,
                length: 0,
            },
        ],
    )?;
    def_dom_attribute(
        scope,
        range_proto,
        "commonAncestorContainer",
        N_DOM_RANGE_COMMON_ANCESTOR,
        function_proto,
    )?;
    def_brand(scope, range_proto, string_proto, "Range")?;
    let range_cache = ordinary(scope)?;

    // `StaticRange` (WHATWG DOM §5.5 and §5.7): a fixed boundary-point pair that
    // never joins the live registry. Only its five getters are installed.
    let static_range_proto = ordinary(scope)?;
    set_proto(scope, static_range_proto, node_range_proto)?;
    def_brand(scope, static_range_proto, string_proto, "StaticRange")?;
    let static_range_ctor = def_constructible_interface(
        scope,
        "StaticRange",
        1,
        N_DOM_STATIC_RANGE_CTOR,
        static_range_proto,
        function_proto,
        Some(node_range_ctor),
    )?;
    // `NodeIterator` (WHATWG DOM §6.1). The interface has no constructor: only
    // `document.createNodeIterator` mints an instance. `root`, `referenceNode`,
    // and `filter` are getters over the hidden iterator state; `nextNode` and
    // `previousNode` walk the live host tree.
    let node_iterator_proto = ordinary(scope)?;
    set_proto(scope, node_iterator_proto, object_proto)?;
    install_enumerable(
        scope,
        node_iterator_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "nextNode",
                id: N_DOM_NODE_ITERATOR_NEXT,
                length: 0,
            },
            Method {
                name: "previousNode",
                id: N_DOM_NODE_ITERATOR_PREVIOUS,
                length: 0,
            },
            Method {
                name: "detach",
                id: N_DOM_NODE_ITERATOR_DETACH,
                length: 0,
            },
        ],
    )?;
    for (key, id) in [
        ("root", N_DOM_NODE_ITERATOR_ROOT),
        ("referenceNode", N_DOM_NODE_ITERATOR_REFERENCE),
        (
            "pointerBeforeReferenceNode",
            N_DOM_NODE_ITERATOR_POINTER_BEFORE,
        ),
        ("whatToShow", N_DOM_NODE_ITERATOR_WHAT_TO_SHOW),
        ("filter", N_DOM_NODE_ITERATOR_FILTER),
    ] {
        def_dom_attribute(scope, node_iterator_proto, key, id, function_proto)?;
    }
    def_brand(scope, node_iterator_proto, string_proto, "NodeIterator")?;
    let node_iterator_ctor = def_interface(
        scope,
        "NodeIterator",
        node_iterator_proto,
        function_proto,
        None,
    )?;

    Ok(DomNodesPart {
        global,
        object_proto,
        string_proto,
        function_proto,
        error_proto,
        node_proto,
        node_ctor,
        element_proto,
        element_ctor,
        html_element_proto,
        html_element_ctor,
        html_div_proto,
        html_div_ctor,
        html_span_proto,
        html_span_ctor,
        html_unknown_proto,
        html_unknown_ctor,
        html_interface_protos,
        html_interfaces,
        html_interface_ctors,
        canvas_context_proto,
        document_proto,
        document_ctor,
        fragment_proto,
        fragment_ctor,
        shadow_root_proto,
        shadow_root_ctor,
        character_data_proto,
        character_data_ctor,
        text_proto,
        text_ctor,
        cdata_section_proto,
        cdata_section_ctor,
        comment_proto,
        comment_ctor,
        pi_proto,
        pi_ctor,
        doctype_proto,
        doctype_ctor,
        token_list_proto,
        array_values,
        rect_list_proto,
        rect_list_ctor,
        token_list_ctor,
        implementation_proto,
        implementation_ctor,
        implementation,
        selection_ctor,
        abstract_range_ctor,
        node_range_ctor,
        range_proto,
        range_ctor,
        range_cache,
        static_range_proto,
        static_range_ctor,
        node_iterator_proto,
        node_iterator_ctor,
    })
}
