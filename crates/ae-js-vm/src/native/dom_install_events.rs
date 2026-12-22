use super::*;

pub(super) struct DomEventsPart<'gc> {
    pub(super) parser_proto: Gc<'gc, JsCell>,
    pub(super) parser_ctor: Gc<'gc, JsCell>,
    pub(super) mutation_record_proto: Gc<'gc, JsCell>,
    pub(super) mutation_record_ctor: Gc<'gc, JsCell>,
    pub(super) mutation_observer_proto: Gc<'gc, JsCell>,
    pub(super) mutation_observer_ctor: Gc<'gc, JsCell>,
    pub(super) observers: Gc<'gc, JsCell>,
    pub(super) node_list_proto: Gc<'gc, JsCell>,
    pub(super) array_proto: Gc<'gc, JsCell>,
    pub(super) node_list_ctor: Gc<'gc, JsCell>,
    pub(super) style_sheet_list_proto: Gc<'gc, JsCell>,
    pub(super) style_sheet_list_ctor: Gc<'gc, JsCell>,
    pub(super) style_sheet_base_proto: Gc<'gc, JsCell>,
    pub(super) style_sheet_base_ctor: Gc<'gc, JsCell>,
    pub(super) style_sheet_proto: Gc<'gc, JsCell>,
    pub(super) style_sheet_ctor: Gc<'gc, JsCell>,
    pub(super) style_proto: Gc<'gc, JsCell>,
    pub(super) style_ctor: Gc<'gc, JsCell>,
    pub(super) html_collection_proto: Gc<'gc, JsCell>,
    pub(super) html_collection_ctor: Gc<'gc, JsCell>,
    pub(super) installed_collections: crate::exec::collections_extra::InstalledCollections<'gc>,
    pub(super) node_filter_ctor: Gc<'gc, JsCell>,
    pub(super) tree_walker_proto: Gc<'gc, JsCell>,
    pub(super) tree_walker_ctor: Gc<'gc, JsCell>,
    pub(super) html_form_proto: Gc<'gc, JsCell>,
    pub(super) html_form_ctor: Gc<'gc, JsCell>,
    pub(super) html_form_controls_proto: Gc<'gc, JsCell>,
    pub(super) html_form_controls_ctor: Gc<'gc, JsCell>,
    pub(super) html_input_proto: Gc<'gc, JsCell>,
    pub(super) html_input_ctor: Gc<'gc, JsCell>,
    pub(super) html_textarea_proto: Gc<'gc, JsCell>,
    pub(super) html_textarea_ctor: Gc<'gc, JsCell>,
    pub(super) html_button_proto: Gc<'gc, JsCell>,
    pub(super) html_button_ctor: Gc<'gc, JsCell>,
    pub(super) html_select_proto: Gc<'gc, JsCell>,
    pub(super) html_select_ctor: Gc<'gc, JsCell>,
    pub(super) html_option_proto: Gc<'gc, JsCell>,
    pub(super) html_option_ctor: Gc<'gc, JsCell>,
    pub(super) html_fieldset_proto: Gc<'gc, JsCell>,
    pub(super) html_fieldset_ctor: Gc<'gc, JsCell>,
    pub(super) form_data_proto: Gc<'gc, JsCell>,
    pub(super) form_data_ctor: Gc<'gc, JsCell>,
    pub(super) attr_proto: Gc<'gc, JsCell>,
    pub(super) attr_ctor: Gc<'gc, JsCell>,
    pub(super) named_node_map_proto: Gc<'gc, JsCell>,
    pub(super) named_node_map_ctor: Gc<'gc, JsCell>,
    pub(super) string_map_proto: Gc<'gc, JsCell>,
    pub(super) string_map_ctor: Gc<'gc, JsCell>,
    pub(super) event_proto: Gc<'gc, JsCell>,
    pub(super) event_ctor: Gc<'gc, JsCell>,
    pub(super) custom_event_proto: Gc<'gc, JsCell>,
    pub(super) custom_event_ctor: Gc<'gc, JsCell>,
    pub(super) ui_event_proto: Gc<'gc, JsCell>,
    pub(super) focus_event_proto: Gc<'gc, JsCell>,
    pub(super) mouse_event_proto: Gc<'gc, JsCell>,
    pub(super) wheel_event_proto: Gc<'gc, JsCell>,
    pub(super) keyboard_event_proto: Gc<'gc, JsCell>,
    pub(super) composition_event_proto: Gc<'gc, JsCell>,
    pub(super) input_event_proto: Gc<'gc, JsCell>,
    pub(super) error_event_proto: Gc<'gc, JsCell>,
    pub(super) touch_event_proto: Gc<'gc, JsCell>,
    pub(super) transition_event_proto: Gc<'gc, JsCell>,
    pub(super) animation_event_proto: Gc<'gc, JsCell>,
    pub(super) before_unload_proto: Gc<'gc, JsCell>,
    pub(super) drag_event_proto: Gc<'gc, JsCell>,
    pub(super) hash_change_proto: Gc<'gc, JsCell>,
    pub(super) message_event_proto: Gc<'gc, JsCell>,
    pub(super) storage_event_proto: Gc<'gc, JsCell>,
    pub(super) text_event_proto: Gc<'gc, JsCell>,
    pub(super) device_motion_proto: Gc<'gc, JsCell>,
    pub(super) device_orientation_proto: Gc<'gc, JsCell>,
    pub(super) listeners: Gc<'gc, JsCell>,
    pub(super) last_error: Gc<'gc, JsCell>,
}

pub(super) fn install_dom_events<'gc>(
    scope: &mut GcScope<'gc>,
    nodes: &DomNodesPart<'gc>,
) -> Result<DomEventsPart<'gc>, GcError> {
    let DomNodesPart {
        global,
        object_proto,
        string_proto,
        function_proto,
        node_proto,
        node_ctor,
        html_element_proto,
        html_element_ctor,
        document_proto,
        array_values,
        ..
    } = *nodes;
    // `DOMParser` (WHATWG DOM Parsing §3): a stateless, constructible interface
    // whose only member is `parseFromString`. Unlike the host-created interfaces
    // above it has a real constructor, so `new DOMParser()` builds the branded
    // object and a plain call throws.
    let parser_proto = ordinary(scope)?;
    set_proto(scope, parser_proto, object_proto)?;
    install_enumerable(
        scope,
        parser_proto,
        object_proto,
        string_proto,
        function_proto,
        &[Method {
            name: "parseFromString",
            id: N_DOM_PARSER_PARSE,
            length: 2,
        }],
    )?;
    def_brand(scope, parser_proto, string_proto, "DOMParser")?;
    let parser_ctor = make_fn(
        scope,
        "DOMParser",
        0,
        N_DOM_PARSER_CTOR,
        function_proto,
        true,
    )?;
    def_gc(
        scope,
        parser_ctor,
        "prototype",
        parser_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        parser_proto,
        "constructor",
        parser_ctor,
        true,
        false,
        true,
    )?;

    // `MutationObserver` and `MutationRecord` (WHATWG DOM §4.3). The record
    // shape is a plain object on `MutationRecord.prototype`; the observer holds
    // its host handle and callback, and the creation-ordered hidden array below
    // is the notification order. Records themselves stay in the host queue.
    let mutation_record_proto = ordinary(scope)?;
    set_proto(scope, mutation_record_proto, object_proto)?;
    for (key, id) in [
        ("type", N_DOM_RECORD_TYPE),
        ("target", N_DOM_RECORD_TARGET),
        ("addedNodes", N_DOM_RECORD_ADDED),
        ("removedNodes", N_DOM_RECORD_REMOVED),
        ("previousSibling", N_DOM_RECORD_PREV),
        ("nextSibling", N_DOM_RECORD_NEXT),
        ("attributeName", N_DOM_RECORD_ATTR_NAME),
        ("attributeNamespace", N_DOM_RECORD_ATTR_NS),
        ("oldValue", N_DOM_RECORD_OLD_VALUE),
    ] {
        def_dom_attribute(scope, mutation_record_proto, key, id, function_proto)?;
    }
    def_brand(scope, mutation_record_proto, string_proto, "MutationRecord")?;
    let mutation_record_ctor = def_interface(
        scope,
        "MutationRecord",
        mutation_record_proto,
        function_proto,
        None,
    )?;

    let mutation_observer_proto = ordinary(scope)?;
    set_proto(scope, mutation_observer_proto, object_proto)?;
    install_enumerable(
        scope,
        mutation_observer_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "observe",
                id: N_DOM_OBSERVE,
                length: 1,
            },
            Method {
                name: "disconnect",
                id: N_DOM_DISCONNECT,
                length: 0,
            },
            Method {
                name: "takeRecords",
                id: N_DOM_TAKE_RECORDS,
                length: 0,
            },
        ],
    )?;
    def_brand(
        scope,
        mutation_observer_proto,
        string_proto,
        "MutationObserver",
    )?;
    let mutation_observer_ctor = def_constructible_interface(
        scope,
        "MutationObserver",
        1,
        N_DOM_MUTATION_OBSERVER,
        mutation_observer_proto,
        function_proto,
        None,
    )?;

    // Creation-ordered notification list (WHATWG DOM §4.3, notify mutation
    // observers walks all observers and notifies the ones with records in
    // creation order).
    let observer_array_proto = scope.handle_from_named_root::<JsCell>("array.proto")?;
    let observers = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ARRAY);
        cell.set_proto(token.field(observer_array_proto));
        cell
    })?;

    // `NodeList` (WHATWG DOM §4.8) and `HTMLCollection` (§4.9) are static,
    // host-snapshotted collections. The prototype carries `length` and `item`;
    // indexed reads are own non-writable properties on each instance, which is
    // also what `Object.keys` and `hasOwnProperty` observe.
    // `NodeList` (WHATWG DOM §4.8) and `HTMLCollection` (§4.9) share one cell
    // shape. `querySelectorAll` fills a hidden array with a snapshot; the
    // `[SameObject]` and `getElementsBy*` collections store only the scope
    // handle, query kind, and query argument and re-read the host on every
    // read. `length`/`item` live on the prototype; snapshot instances also carry
    // own non-writable indexed properties.
    let node_list_proto = ordinary(scope)?;
    set_proto(scope, node_list_proto, object_proto)?;
    install_enumerable(
        scope,
        node_list_proto,
        object_proto,
        string_proto,
        function_proto,
        &[Method {
            name: "item",
            id: N_DOM_COLLECTION_ITEM,
            length: 1,
        }],
    )?;
    def_dom_attribute(
        scope,
        node_list_proto,
        "length",
        N_DOM_COLLECTION_LENGTH,
        function_proto,
    )?;
    // Spec: WHATWG Web IDL §3.7.4.10 (indexed collection iterable): a
    // single-type iterable's `keys`, `values`, `entries`, and `forEach` are the
    // very same function objects as `Array.prototype`'s, and `@@iterator` is
    // `Array.prototype[@@iterator]`. Each generic reads `length` and indexed
    // Get, which NodeList already serves live.
    let array_proto = scope.handle_from_named_root::<JsCell>("array.proto")?;
    let mut node_list_values = None;
    for name in ["keys", "values", "entries", "forEach"] {
        let slot = scope
            .get(array_proto)?
            .props()
            .iter()
            .position(|prop| matches!(&prop.key, Key::Str(key) if key.as_str() == name));
        if let Some(slot) = slot
            && let Some(shared) =
                scope.read_field(array_proto, |cell| &cell.props()[slot].value.edge)?
        {
            if name == "values" {
                node_list_values = Some(shared);
            }
            def_gc(scope, node_list_proto, name, shared, true, true, true)?;
        }
    }
    if let Some(values) = node_list_values {
        def_sym(scope, node_list_proto, SYM_ITERATOR, values)?;
    }
    let node_list_ctor = def_interface(scope, "NodeList", node_list_proto, function_proto, None)?;

    // CSSOM §6.2. A live list includes only owning sheets in this tree.
    def_dom_attribute(
        scope,
        document_proto,
        "styleSheets",
        N_DOM_STYLE_SHEETS,
        function_proto,
    )?;
    let style_sheet_list_proto = ordinary(scope)?;
    set_proto(scope, style_sheet_list_proto, object_proto)?;
    install_enumerable(
        scope,
        style_sheet_list_proto,
        object_proto,
        string_proto,
        function_proto,
        &[Method {
            name: "item",
            id: N_DOM_COLLECTION_ITEM,
            length: 1,
        }],
    )?;
    def_dom_attribute(
        scope,
        style_sheet_list_proto,
        "length",
        N_DOM_COLLECTION_LENGTH,
        function_proto,
    )?;
    if let Some(values) = node_list_values {
        def_sym(scope, style_sheet_list_proto, SYM_ITERATOR, values)?;
    }
    let style_sheet_list_ctor = def_interface(
        scope,
        "StyleSheetList",
        style_sheet_list_proto,
        function_proto,
        None,
    )?;
    let style_sheet_base_proto = ordinary(scope)?;
    set_proto(scope, style_sheet_base_proto, object_proto)?;
    def_dom_attribute(
        scope,
        style_sheet_base_proto,
        "ownerNode",
        N_DOM_SHEET_OWNER,
        function_proto,
    )?;
    def_dom_accessor(
        scope,
        style_sheet_base_proto,
        "disabled",
        N_DOM_SHEET_DISABLED,
        Some(N_DOM_SHEET_DISABLED_SET),
        function_proto,
    )?;
    let style_sheet_base_ctor = def_interface(
        scope,
        "StyleSheet",
        style_sheet_base_proto,
        function_proto,
        None,
    )?;
    let style_sheet_proto = ordinary(scope)?;
    set_proto(scope, style_sheet_proto, style_sheet_base_proto)?;
    let style_sheet_ctor = def_constructible_interface(
        scope,
        "CSSStyleSheet",
        0,
        crate::exec::cssom::N_CSS_STYLE_SHEET_CTOR,
        style_sheet_proto,
        function_proto,
        Some(style_sheet_base_ctor),
    )?;

    let html_collection_proto = ordinary(scope)?;
    set_proto(scope, html_collection_proto, object_proto)?;
    install_enumerable(
        scope,
        html_collection_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "item",
                id: N_DOM_COLLECTION_ITEM,
                length: 1,
            },
            Method {
                name: "namedItem",
                id: N_DOM_COLLECTION_NAMED_ITEM,
                length: 1,
            },
        ],
    )?;
    def_dom_attribute(
        scope,
        html_collection_proto,
        "length",
        N_DOM_COLLECTION_LENGTH,
        function_proto,
    )?;
    // WHATWG DOM §4.9: `HTMLCollection` has `@@iterator` but no `values`,
    // `entries`, or `forEach` members.
    let html_collection_iter = make_fn(
        scope,
        "[Symbol.iterator]",
        0,
        N_DOM_NODE_LIST_VALUES,
        function_proto,
        false,
    )?;
    def_sym(
        scope,
        html_collection_proto,
        SYM_ITERATOR,
        html_collection_iter,
    )?;
    let html_collection_ctor = def_interface(
        scope,
        "HTMLCollection",
        html_collection_proto,
        function_proto,
        None,
    )?;
    let installed_collections = crate::exec::collections_extra::install(
        scope,
        global,
        document_proto,
        object_proto,
        string_proto,
        function_proto,
        node_list_proto,
        node_list_ctor,
        html_collection_proto,
        html_collection_ctor,
    )?;

    // `NodeFilter` (WHATWG DOM §6.3) is a callback interface. Spec: WHATWG
    // Web IDL §3.7.1: an interface object for a callback interface with
    // constants has no `prototype` property, inherits %Function.prototype%, and
    // carries the constants directly. The VM accepts a function or an object
    // with `acceptNode` as the callback interface value.
    let node_filter_ctor = make_fn(
        scope,
        "NodeFilter",
        0,
        N_DOM_ILLEGAL_CTOR,
        function_proto,
        true,
    )?;
    for (name, value) in [
        ("FILTER_ACCEPT", 1.0),
        ("FILTER_REJECT", 2.0),
        ("FILTER_SKIP", 3.0),
        ("SHOW_ALL", 4_294_967_295.0),
        ("SHOW_ELEMENT", 1.0),
        ("SHOW_ATTRIBUTE", 2.0),
        ("SHOW_TEXT", 4.0),
        ("SHOW_CDATA_SECTION", 8.0),
        ("SHOW_ENTITY_REFERENCE", 16.0),
        ("SHOW_ENTITY", 32.0),
        ("SHOW_PROCESSING_INSTRUCTION", 64.0),
        ("SHOW_COMMENT", 128.0),
        ("SHOW_DOCUMENT", 256.0),
        ("SHOW_DOCUMENT_TYPE", 512.0),
        ("SHOW_DOCUMENT_FRAGMENT", 1024.0),
        ("SHOW_NOTATION", 2048.0),
    ] {
        let bits = value::float_bits(value);
        // Spec: WHATWG Web IDL §3.7.1: interface constants are enumerable.
        def_num(scope, node_filter_ctor, name, bits, false, true, false)?;
    }

    // `TreeWalker` (WHATWG DOM §6.2). Only `Document.createTreeWalker` creates
    // one, so the interface object stays an illegal constructor.
    let tree_walker_proto = ordinary(scope)?;
    set_proto(scope, tree_walker_proto, object_proto)?;
    install_enumerable(
        scope,
        tree_walker_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "parentNode",
                id: N_DOM_TREE_WALKER_PARENT_NODE,
                length: 0,
            },
            Method {
                name: "firstChild",
                id: N_DOM_TREE_WALKER_FIRST_CHILD,
                length: 0,
            },
            Method {
                name: "lastChild",
                id: N_DOM_TREE_WALKER_LAST_CHILD,
                length: 0,
            },
            Method {
                name: "previousSibling",
                id: N_DOM_TREE_WALKER_PREVIOUS_SIBLING,
                length: 0,
            },
            Method {
                name: "nextSibling",
                id: N_DOM_TREE_WALKER_NEXT_SIBLING,
                length: 0,
            },
            Method {
                name: "previousNode",
                id: N_DOM_TREE_WALKER_PREVIOUS_NODE,
                length: 0,
            },
            Method {
                name: "nextNode",
                id: N_DOM_TREE_WALKER_NEXT_NODE,
                length: 0,
            },
        ],
    )?;
    for (key, id) in [
        ("root", N_DOM_TREE_WALKER_ROOT),
        ("whatToShow", N_DOM_TREE_WALKER_WHAT_TO_SHOW),
        ("filter", N_DOM_TREE_WALKER_FILTER),
    ] {
        def_dom_attribute(scope, tree_walker_proto, key, id, function_proto)?;
    }
    let walker_current_get = make_fn(
        scope,
        "get currentNode",
        0,
        N_DOM_TREE_WALKER_CURRENT_NODE,
        function_proto,
        false,
    )?;
    let walker_current_set = make_fn(
        scope,
        "set currentNode",
        1,
        N_DOM_TREE_WALKER_CURRENT_NODE_SET,
        function_proto,
        false,
    )?;
    def_dom_attribute_pair(
        scope,
        tree_walker_proto,
        "currentNode",
        Some(walker_current_get),
        Some(walker_current_set),
    )?;
    def_brand(scope, tree_walker_proto, string_proto, "TreeWalker")?;
    let tree_walker_ctor =
        def_interface(scope, "TreeWalker", tree_walker_proto, function_proto, None)?;

    // HTML forms (WHATWG HTML §4.10). Every form interface chains through
    // `HTMLElement.prototype`; the wrapper selection in `dom_element_proto_root`
    // picks the most specific installed prototype by tag name. `elements` and
    // the control members read live host state, while the collections remain
    // host snapshots like every other collection in this tier.
    let html_form_proto = ordinary(scope)?;
    set_proto(scope, html_form_proto, html_element_proto)?;
    def_brand(scope, html_form_proto, string_proto, "HTMLFormElement")?;
    let html_form_ctor = def_interface(
        scope,
        "HTMLFormElement",
        html_form_proto,
        function_proto,
        Some(html_element_ctor),
    )?;
    install_enumerable(
        scope,
        html_form_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "submit",
                id: N_DOM_FORM_SUBMIT,
                length: 0,
            },
            Method {
                name: "requestSubmit",
                id: N_DOM_FORM_REQUEST_SUBMIT,
                length: 0,
            },
            Method {
                name: "reset",
                id: N_DOM_FORM_RESET,
                length: 0,
            },
            Method {
                name: "checkValidity",
                id: N_DOM_FORM_CHECK_VALIDITY,
                length: 0,
            },
            Method {
                name: "reportValidity",
                id: N_DOM_FORM_REPORT_VALIDITY,
                length: 0,
            },
        ],
    )?;
    for (key, getter, setter) in [
        ("name", N_DOM_CONTROL_NAME, Some(N_DOM_CONTROL_NAME_SET)),
        ("elements", N_DOM_FORM_ELEMENTS, None),
        ("length", N_DOM_FORM_LENGTH, None),
    ] {
        def_dom_accessor(scope, html_form_proto, key, getter, setter, function_proto)?;
    }
    def_token_list_reflection(
        scope,
        html_form_proto,
        "relList",
        N_DOM_REL_LIST,
        "rel",
        function_proto,
    )?;

    let html_form_controls_proto = ordinary(scope)?;
    set_proto(scope, html_form_controls_proto, html_collection_proto)?;
    def_brand(
        scope,
        html_form_controls_proto,
        string_proto,
        "HTMLFormControlsCollection",
    )?;
    install_enumerable(
        scope,
        html_form_controls_proto,
        object_proto,
        string_proto,
        function_proto,
        &[Method {
            name: "namedItem",
            id: N_DOM_FORM_CONTROLS_NAMED_ITEM,
            length: 1,
        }],
    )?;
    let html_form_controls_ctor = def_interface(
        scope,
        "HTMLFormControlsCollection",
        html_form_controls_proto,
        function_proto,
        Some(html_collection_ctor),
    )?;

    let html_input_proto = ordinary(scope)?;
    set_proto(scope, html_input_proto, html_element_proto)?;
    def_brand(scope, html_input_proto, string_proto, "HTMLInputElement")?;
    let html_input_ctor = def_interface(
        scope,
        "HTMLInputElement",
        html_input_proto,
        function_proto,
        Some(html_element_ctor),
    )?;
    for (key, getter, setter) in [
        ("name", N_DOM_CONTROL_NAME, Some(N_DOM_CONTROL_NAME_SET)),
        ("value", N_DOM_CONTROL_VALUE, Some(N_DOM_CONTROL_VALUE_SET)),
        (
            "checked",
            N_DOM_INPUT_CHECKED,
            Some(N_DOM_INPUT_CHECKED_SET),
        ),
        (
            "disabled",
            N_DOM_CONTROL_DISABLED,
            Some(N_DOM_CONTROL_DISABLED_SET),
        ),
        ("type", N_DOM_CONTROL_TYPE, Some(N_DOM_CONTROL_TYPE_SET)),
        ("form", N_DOM_CONTROL_FORM, None),
    ] {
        def_dom_accessor(scope, html_input_proto, key, getter, setter, function_proto)?;
    }

    let html_textarea_proto = ordinary(scope)?;
    set_proto(scope, html_textarea_proto, html_element_proto)?;
    def_brand(
        scope,
        html_textarea_proto,
        string_proto,
        "HTMLTextAreaElement",
    )?;
    let html_textarea_ctor = def_interface(
        scope,
        "HTMLTextAreaElement",
        html_textarea_proto,
        function_proto,
        Some(html_element_ctor),
    )?;
    for (key, getter, setter) in [
        ("name", N_DOM_CONTROL_NAME, Some(N_DOM_CONTROL_NAME_SET)),
        ("value", N_DOM_CONTROL_VALUE, Some(N_DOM_CONTROL_VALUE_SET)),
        (
            "disabled",
            N_DOM_CONTROL_DISABLED,
            Some(N_DOM_CONTROL_DISABLED_SET),
        ),
        ("type", N_DOM_CONTROL_TYPE, None),
        ("form", N_DOM_CONTROL_FORM, None),
    ] {
        def_dom_accessor(
            scope,
            html_textarea_proto,
            key,
            getter,
            setter,
            function_proto,
        )?;
    }

    let html_button_proto = ordinary(scope)?;
    set_proto(scope, html_button_proto, html_element_proto)?;
    def_brand(scope, html_button_proto, string_proto, "HTMLButtonElement")?;
    let html_button_ctor = def_interface(
        scope,
        "HTMLButtonElement",
        html_button_proto,
        function_proto,
        Some(html_element_ctor),
    )?;
    for (key, getter, setter) in [
        ("name", N_DOM_CONTROL_NAME, Some(N_DOM_CONTROL_NAME_SET)),
        ("value", N_DOM_CONTROL_VALUE, Some(N_DOM_CONTROL_VALUE_SET)),
        (
            "disabled",
            N_DOM_CONTROL_DISABLED,
            Some(N_DOM_CONTROL_DISABLED_SET),
        ),
        ("type", N_DOM_CONTROL_TYPE, Some(N_DOM_CONTROL_TYPE_SET)),
        ("form", N_DOM_CONTROL_FORM, None),
    ] {
        def_dom_accessor(
            scope,
            html_button_proto,
            key,
            getter,
            setter,
            function_proto,
        )?;
    }

    let html_select_proto = ordinary(scope)?;
    set_proto(scope, html_select_proto, html_element_proto)?;
    def_brand(scope, html_select_proto, string_proto, "HTMLSelectElement")?;
    let html_select_ctor = def_interface(
        scope,
        "HTMLSelectElement",
        html_select_proto,
        function_proto,
        Some(html_element_ctor),
    )?;
    for (key, getter, setter) in [
        ("name", N_DOM_CONTROL_NAME, Some(N_DOM_CONTROL_NAME_SET)),
        ("value", N_DOM_CONTROL_VALUE, Some(N_DOM_CONTROL_VALUE_SET)),
        (
            "selectedIndex",
            N_DOM_SELECT_SELECTED_INDEX,
            Some(N_DOM_SELECT_SELECTED_INDEX_SET),
        ),
        ("options", N_DOM_SELECT_OPTIONS, None),
        ("length", N_DOM_SELECT_LENGTH, None),
        (
            "disabled",
            N_DOM_CONTROL_DISABLED,
            Some(N_DOM_CONTROL_DISABLED_SET),
        ),
        ("type", N_DOM_CONTROL_TYPE, None),
        ("form", N_DOM_CONTROL_FORM, None),
    ] {
        def_dom_accessor(
            scope,
            html_select_proto,
            key,
            getter,
            setter,
            function_proto,
        )?;
    }
    for (name, len, id) in [
        ("add", 1u32, N_DOM_SELECT_ADD),
        ("remove", 0u32, N_DOM_SELECT_REMOVE),
        ("item", 1u32, N_DOM_SELECT_ITEM),
        ("namedItem", 1u32, N_DOM_SELECT_NAMED_ITEM),
    ] {
        let method = make_fn(scope, name, len, id, function_proto, false)?;
        def_gc(scope, html_select_proto, name, method, true, true, true)?;
    }

    let html_option_proto = ordinary(scope)?;
    set_proto(scope, html_option_proto, html_element_proto)?;
    def_brand(scope, html_option_proto, string_proto, "HTMLOptionElement")?;
    let html_option_ctor = def_interface(
        scope,
        "HTMLOptionElement",
        html_option_proto,
        function_proto,
        Some(html_element_ctor),
    )?;
    for (key, getter, setter) in [
        ("value", N_DOM_OPTION_VALUE, Some(N_DOM_OPTION_VALUE_SET)),
        ("text", N_DOM_OPTION_TEXT, Some(N_DOM_OPTION_TEXT_SET)),
        (
            "selected",
            N_DOM_OPTION_SELECTED,
            Some(N_DOM_OPTION_SELECTED_SET),
        ),
        ("index", N_DOM_OPTION_INDEX, None),
    ] {
        def_dom_accessor(
            scope,
            html_option_proto,
            key,
            getter,
            setter,
            function_proto,
        )?;
    }

    let html_fieldset_proto = ordinary(scope)?;
    set_proto(scope, html_fieldset_proto, html_element_proto)?;
    def_brand(
        scope,
        html_fieldset_proto,
        string_proto,
        "HTMLFieldSetElement",
    )?;
    let html_fieldset_ctor = def_interface(
        scope,
        "HTMLFieldSetElement",
        html_fieldset_proto,
        function_proto,
        Some(html_element_ctor),
    )?;
    for (key, getter, setter) in [
        ("name", N_DOM_CONTROL_NAME, Some(N_DOM_CONTROL_NAME_SET)),
        (
            "disabled",
            N_DOM_CONTROL_DISABLED,
            Some(N_DOM_CONTROL_DISABLED_SET),
        ),
        ("form", N_DOM_CONTROL_FORM, None),
    ] {
        def_dom_accessor(
            scope,
            html_fieldset_proto,
            key,
            getter,
            setter,
            function_proto,
        )?;
    }

    // `FormData` (WHATWG XHR §5.1). The entries array is the cell's hidden
    // target, the same slot every collection uses, so the constructor and the
    // setters can grow it without a new cell kind.
    let form_data_proto = ordinary(scope)?;
    set_proto(scope, form_data_proto, object_proto)?;
    install_enumerable(
        scope,
        form_data_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "append",
                id: N_FORM_DATA_APPEND,
                length: 2,
            },
            Method {
                name: "delete",
                id: N_FORM_DATA_DELETE,
                length: 1,
            },
            Method {
                name: "get",
                id: N_FORM_DATA_GET,
                length: 1,
            },
            Method {
                name: "getAll",
                id: N_FORM_DATA_GET_ALL,
                length: 1,
            },
            Method {
                name: "has",
                id: N_FORM_DATA_HAS,
                length: 1,
            },
            Method {
                name: "set",
                id: N_FORM_DATA_SET,
                length: 2,
            },
            Method {
                name: "forEach",
                id: N_FORM_DATA_FOR_EACH,
                length: 1,
            },
            Method {
                name: "keys",
                id: N_FORM_DATA_KEYS,
                length: 0,
            },
            Method {
                name: "values",
                id: N_FORM_DATA_VALUES,
                length: 0,
            },
            Method {
                name: "entries",
                id: N_FORM_DATA_ENTRIES,
                length: 0,
            },
        ],
    )?;
    def_brand(scope, form_data_proto, string_proto, "FormData")?;
    let form_data_iter = make_fn(
        scope,
        "[Symbol.iterator]",
        0,
        N_FORM_DATA_ITERATOR,
        function_proto,
        false,
    )?;
    def_sym(scope, form_data_proto, SYM_ITERATOR, form_data_iter)?;
    let form_data_ctor = def_constructible_interface(
        scope,
        "FormData",
        0,
        N_FORM_DATA,
        form_data_proto,
        function_proto,
        None,
    )?;

    // `Attr` (WHATWG DOM §4.9). The bridge has no attribute *nodes*, so the
    // wrapper participates in `Attr.prototype` only: every §4.9 member is an
    // accessor here rather than through `Node.prototype`, and only the host
    // (through `createAttribute`/`getAttributeNode`) mints an instance.
    let attr_proto = ordinary(scope)?;
    // Spec: WHATWG DOM §4.9 — `Attr` instances are nodes, so `Attr.prototype`
    // inherits `Node.prototype` even though the host models attributes outside
    // the node tree.
    set_proto(scope, attr_proto, node_proto)?;
    let attr_value_get = make_fn(
        scope,
        "get value",
        0,
        N_DOM_ATTR_VALUE,
        function_proto,
        false,
    )?;
    let attr_value_set = make_fn(
        scope,
        "set value",
        1,
        N_DOM_ATTR_VALUE_SET,
        function_proto,
        false,
    )?;
    def_dom_attribute_pair(
        scope,
        attr_proto,
        "value",
        Some(attr_value_get),
        Some(attr_value_set),
    )?;
    for (key, id) in [
        ("name", N_DOM_ATTR_NAME),
        ("localName", N_DOM_ATTR_LOCAL_NAME),
        ("prefix", N_DOM_ATTR_PREFIX),
        ("namespaceURI", N_DOM_ATTR_NAMESPACE_URI),
        ("ownerElement", N_DOM_ATTR_OWNER_ELEMENT),
        ("specified", N_DOM_ATTR_SPECIFIED),
        // WHATWG DOM §4.9: `Attr` is a `Node`, so the node-shaped surface is
        // installed here rather than inherited from `Node.prototype`; those
        // handlers brand-check a node handle, which an attribute does not have.
        ("nodeType", N_DOM_ATTR_NODE_TYPE),
        ("nodeName", N_DOM_ATTR_NODE_NAME),
        ("ownerDocument", N_DOM_ATTR_OWNER_DOCUMENT),
        ("parentNode", N_DOM_ATTR_NULL_PARENT),
        ("parentElement", N_DOM_ATTR_NULL_PARENT),
        ("previousSibling", N_DOM_ATTR_NULL_SIBLING),
        ("nextSibling", N_DOM_ATTR_NULL_SIBLING),
        ("firstChild", N_DOM_ATTR_NULL_SIBLING),
        ("lastChild", N_DOM_ATTR_NULL_SIBLING),
        ("childNodes", N_DOM_ATTR_CHILD_NODES),
        ("isConnected", N_DOM_ATTR_IS_CONNECTED),
        ("baseURI", N_DOM_ATTR_BASE_URI),
    ] {
        def_dom_attribute(scope, attr_proto, key, id, function_proto)?;
    }
    for (key, get_id, set_id) in [
        (
            "nodeValue",
            N_DOM_ATTR_NODE_VALUE,
            N_DOM_ATTR_NODE_VALUE_SET,
        ),
        (
            "textContent",
            N_DOM_ATTR_TEXT_CONTENT,
            N_DOM_ATTR_TEXT_CONTENT_SET,
        ),
    ] {
        let getter = make_fn(
            scope,
            &format!("get {key}"),
            0,
            get_id,
            function_proto,
            false,
        )?;
        let setter = make_fn(
            scope,
            &format!("set {key}"),
            1,
            set_id,
            function_proto,
            false,
        )?;
        def_dom_attribute_pair(scope, attr_proto, key, Some(getter), Some(setter))?;
    }
    install_enumerable(
        scope,
        attr_proto,
        object_proto,
        string_proto,
        function_proto,
        &[Method {
            name: "cloneNode",
            id: N_DOM_ATTR_CLONE_NODE,
            length: 0,
        }],
    )?;
    def_brand(scope, attr_proto, string_proto, "Attr")?;
    let attr_ctor = def_interface(scope, "Attr", attr_proto, function_proto, Some(node_ctor))?;

    // `NamedNodeMap` (WHATWG DOM §4.9). `length`, `item`, and the named getters
    // read the host on every call; `setNamedItem`/`removeNamedItem` mutate it.
    let named_node_map_proto = ordinary(scope)?;
    set_proto(scope, named_node_map_proto, object_proto)?;
    install_enumerable(
        scope,
        named_node_map_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "item",
                id: N_DOM_ATTR_MAP_ITEM,
                length: 1,
            },
            Method {
                name: "getNamedItem",
                id: N_DOM_ATTR_MAP_GET_NAMED_ITEM,
                length: 1,
            },
            Method {
                name: "getNamedItemNS",
                id: N_DOM_ATTR_MAP_GET_NAMED_ITEM_NS,
                length: 2,
            },
            Method {
                name: "setNamedItem",
                id: N_DOM_ATTR_MAP_SET_NAMED_ITEM,
                length: 1,
            },
            Method {
                name: "setNamedItemNS",
                id: N_DOM_ATTR_MAP_SET_NAMED_ITEM_NS,
                length: 1,
            },
            Method {
                name: "removeNamedItem",
                id: N_DOM_ATTR_MAP_REMOVE_NAMED_ITEM,
                length: 1,
            },
            Method {
                name: "removeNamedItemNS",
                id: N_DOM_ATTR_MAP_REMOVE_NAMED_ITEM_NS,
                length: 2,
            },
        ],
    )?;
    def_dom_attribute(
        scope,
        named_node_map_proto,
        "length",
        N_DOM_ATTR_MAP_LENGTH,
        function_proto,
    )?;
    // Web IDL §3.7.4.10: interfaces supporting indexed properties expose
    // `@@iterator` bound to `%Array.prototype.values%`.
    if let Some(values) = array_values {
        def_sym(scope, named_node_map_proto, SYM_ITERATOR, values)?;
    }
    def_brand(scope, named_node_map_proto, string_proto, "NamedNodeMap")?;
    let named_node_map_ctor = def_interface(
        scope,
        "NamedNodeMap",
        named_node_map_proto,
        function_proto,
        None,
    )?;

    // `DOMStringMap` (WHATWG HTML §3.2.6.5) has no interface members: every
    // property is a `data-*` named getter/setter/deleter, which the interpreter
    // serves from the associated element's live attribute list.
    let string_map_proto = ordinary(scope)?;
    set_proto(scope, string_map_proto, object_proto)?;
    def_brand(scope, string_map_proto, string_proto, "DOMStringMap")?;
    let string_map_ctor = def_interface(
        scope,
        "DOMStringMap",
        string_map_proto,
        function_proto,
        None,
    )?;
    let (style_proto, style_ctor) =
        install_css_style_declaration(scope, object_proto, string_proto, function_proto)?;
    // `Event` / `CustomEvent` (WHATWG DOM §2.9, UI Events). Both wrappers brand
    // as `KIND_DOM_EVENT`; the prototype chain distinguishes them.
    let event_proto = ordinary(scope)?;
    set_proto(scope, event_proto, object_proto)?;
    for (key, id) in [
        ("type", N_EVENT_TYPE),
        ("target", N_EVENT_TARGET),
        ("srcElement", N_EVENT_SRC_ELEMENT),
        ("currentTarget", N_EVENT_CURRENT_TARGET),
        ("eventPhase", N_EVENT_PHASE),
        ("bubbles", N_EVENT_BUBBLES),
        ("composed", N_EVENT_COMPOSED),
        ("cancelable", N_EVENT_CANCELABLE),
        ("defaultPrevented", N_EVENT_DEFAULT_PREVENTED),
        ("timeStamp", N_EVENT_TIME_STAMP),
    ] {
        def_dom_attribute(scope, event_proto, key, id, function_proto)?;
    }
    for (key, id) in [
        ("cancelBubble", N_EVENT_CANCEL_BUBBLE_SET),
        ("returnValue", N_EVENT_RETURN_VALUE_SET),
    ] {
        let setter = make_fn(scope, &format!("set {key}"), 1, id, function_proto, false)?;
        let getter_id = if key == "cancelBubble" {
            N_EVENT_CANCEL_BUBBLE
        } else {
            N_EVENT_RETURN_VALUE
        };
        let getter = make_fn(
            scope,
            &format!("get {key}"),
            0,
            getter_id,
            function_proto,
            false,
        )?;
        def_dom_attribute_pair(scope, event_proto, key, Some(getter), Some(setter))?;
    }
    install_enumerable(
        scope,
        event_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "preventDefault",
                id: N_EVENT_PREVENT_DEFAULT,
                length: 0,
            },
            Method {
                name: "stopPropagation",
                id: N_EVENT_STOP_PROPAGATION,
                length: 0,
            },
            Method {
                name: "stopImmediatePropagation",
                id: N_EVENT_STOP_IMMEDIATE,
                length: 0,
            },
            Method {
                name: "composedPath",
                id: N_EVENT_COMPOSED_PATH,
                length: 0,
            },
            Method {
                name: "initEvent",
                id: N_EVENT_INIT_EVENT,
                length: 1,
            },
        ],
    )?;
    def_brand(scope, event_proto, string_proto, "Event")?;

    let event_ctor = make_fn(scope, "Event", 1, N_DOM_EVENT, function_proto, true)?;
    def_gc(
        scope,
        event_ctor,
        "prototype",
        event_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        event_proto,
        "constructor",
        event_ctor,
        true,
        false,
        true,
    )?;
    for (name, value) in [
        ("NONE", 0.0),
        ("CAPTURING_PHASE", 1.0),
        ("AT_TARGET", 2.0),
        ("BUBBLING_PHASE", 3.0),
    ] {
        def_num(
            scope,
            event_ctor,
            name,
            value::float_bits(value),
            false,
            true,
            false,
        )?;
        def_num(
            scope,
            event_proto,
            name,
            value::float_bits(value),
            false,
            true,
            false,
        )?;
    }

    let custom_event_proto = ordinary(scope)?;
    set_proto(scope, custom_event_proto, event_proto)?;
    def_dom_attribute(
        scope,
        custom_event_proto,
        "detail",
        N_EVENT_DETAIL,
        function_proto,
    )?;
    install_enumerable(
        scope,
        custom_event_proto,
        object_proto,
        string_proto,
        function_proto,
        &[Method {
            name: "initCustomEvent",
            id: N_EVENT_INIT_CUSTOM_EVENT,
            length: 1,
        }],
    )?;
    def_brand(scope, custom_event_proto, string_proto, "CustomEvent")?;
    let custom_event_ctor = make_fn(
        scope,
        "CustomEvent",
        1,
        N_DOM_CUSTOM_EVENT,
        function_proto,
        true,
    )?;
    // Web IDL: an interface object inherits the parent interface object, so
    // `CustomEvent.CAPTURING_PHASE` resolves through `Event`.
    set_proto(scope, custom_event_ctor, event_ctor)?;
    def_gc(
        scope,
        custom_event_ctor,
        "prototype",
        custom_event_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        custom_event_proto,
        "constructor",
        custom_event_ctor,
        true,
        false,
        true,
    )?;

    // UI Events (§5.2–§5.8), `ErrorEvent` (HTML §7.5.2), and the minimal
    // `TouchEvent` (§5.1). Every wrapper brands as `KIND_DOM_EVENT`; the
    // prototype chain selects the interface and hidden `\0`-prefixed own
    // properties carry the members so prototype accessors stay authoritative.
    let ui_event_proto = ordinary(scope)?;
    set_proto(scope, ui_event_proto, event_proto)?;
    for (key, id) in [
        ("view", N_UI_VIEW),
        ("detail", N_UI_DETAIL),
        // Spec: UI Events §5.2.5: deprecated `UIEvent.which` alias.
        ("which", N_KEY_WHICH),
    ] {
        def_dom_attribute(scope, ui_event_proto, key, id, function_proto)?;
    }
    install_enumerable(
        scope,
        ui_event_proto,
        object_proto,
        string_proto,
        function_proto,
        &[Method {
            name: "initUIEvent",
            id: N_INIT_UI,
            // Spec: WHATWG Web IDL §3.7.4: `.length` counts required arguments;
            // only `typeArg` is required.
            length: 1,
        }],
    )?;
    def_brand(scope, ui_event_proto, string_proto, "UIEvent")?;
    let ui_event_ctor = def_constructible_interface(
        scope,
        "UIEvent",
        1,
        N_UI_EVENT,
        ui_event_proto,
        function_proto,
        Some(event_ctor),
    )?;

    let focus_event_proto = ordinary(scope)?;
    set_proto(scope, focus_event_proto, ui_event_proto)?;
    def_dom_attribute(
        scope,
        focus_event_proto,
        "relatedTarget",
        N_FOCUS_RELATED,
        function_proto,
    )?;
    install_enumerable(
        scope,
        focus_event_proto,
        object_proto,
        string_proto,
        function_proto,
        &[Method {
            name: "initFocusEvent",
            id: N_INIT_FOCUS,
            length: 6,
        }],
    )?;
    def_brand(scope, focus_event_proto, string_proto, "FocusEvent")?;
    let focus_event_ctor = def_constructible_interface(
        scope,
        "FocusEvent",
        1,
        N_FOCUS_EVENT,
        focus_event_proto,
        function_proto,
        Some(ui_event_ctor),
    )?;

    let mouse_event_proto = ordinary(scope)?;
    set_proto(scope, mouse_event_proto, ui_event_proto)?;
    for (key, id) in [
        ("screenX", N_MOUSE_SCREEN_X),
        ("screenY", N_MOUSE_SCREEN_Y),
        ("clientX", N_MOUSE_CLIENT_X),
        ("clientY", N_MOUSE_CLIENT_Y),
        ("button", N_MOUSE_BUTTON),
        ("buttons", N_MOUSE_BUTTONS),
        ("relatedTarget", N_MOUSE_RELATED),
        ("ctrlKey", N_MOD_CTRL),
        ("shiftKey", N_MOD_SHIFT),
        ("altKey", N_MOD_ALT),
        ("metaKey", N_MOD_META),
    ] {
        def_dom_attribute(scope, mouse_event_proto, key, id, function_proto)?;
    }
    install_enumerable(
        scope,
        mouse_event_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "initMouseEvent",
                id: N_INIT_MOUSE,
                length: 15,
            },
            Method {
                name: "getModifierState",
                id: N_MOD_GET_STATE,
                length: 1,
            },
        ],
    )?;
    def_brand(scope, mouse_event_proto, string_proto, "MouseEvent")?;
    let mouse_event_ctor = def_constructible_interface(
        scope,
        "MouseEvent",
        1,
        N_MOUSE_EVENT,
        mouse_event_proto,
        function_proto,
        Some(ui_event_ctor),
    )?;

    let wheel_event_proto = ordinary(scope)?;
    set_proto(scope, wheel_event_proto, mouse_event_proto)?;
    for (key, id) in [
        ("deltaX", N_WHEEL_DELTAX),
        ("deltaY", N_WHEEL_DELTAY),
        ("deltaZ", N_WHEEL_DELTAZ),
        ("deltaMode", N_WHEEL_DELTAMODE),
    ] {
        def_dom_attribute(scope, wheel_event_proto, key, id, function_proto)?;
    }
    def_brand(scope, wheel_event_proto, string_proto, "WheelEvent")?;
    let wheel_event_ctor = def_constructible_interface(
        scope,
        "WheelEvent",
        1,
        N_WHEEL_EVENT,
        wheel_event_proto,
        function_proto,
        Some(mouse_event_ctor),
    )?;

    let keyboard_event_proto = ordinary(scope)?;
    set_proto(scope, keyboard_event_proto, ui_event_proto)?;
    for (key, id) in [
        ("key", N_KEY_KEY),
        ("code", N_KEY_CODE),
        ("location", N_KEY_LOCATION),
        ("repeat", N_KEY_REPEAT),
        ("isComposing", N_KEY_COMPOSING),
        ("ctrlKey", N_MOD_CTRL),
        ("shiftKey", N_MOD_SHIFT),
        ("altKey", N_MOD_ALT),
        ("metaKey", N_MOD_META),
        ("keyCode", N_KEY_KEYCODE),
        ("charCode", N_KEY_CHARCODE),
    ] {
        def_dom_attribute(scope, keyboard_event_proto, key, id, function_proto)?;
    }
    install_enumerable(
        scope,
        keyboard_event_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "initKeyboardEvent",
                id: N_INIT_KEYBOARD,
                // Spec: WHATWG Web IDL §3.7.4: only `typeArg` is required.
                length: 1,
            },
            Method {
                name: "getModifierState",
                id: N_MOD_GET_STATE,
                length: 1,
            },
        ],
    )?;
    def_brand(scope, keyboard_event_proto, string_proto, "KeyboardEvent")?;
    let keyboard_event_ctor = def_constructible_interface(
        scope,
        "KeyboardEvent",
        1,
        N_KEYBOARD_EVENT,
        keyboard_event_proto,
        function_proto,
        Some(ui_event_ctor),
    )?;
    // Spec: UI Events §5.4: `KeyLocationCode` constants on both the interface
    // object and its prototype object (Web IDL §3.7.1, enumerable).
    for (name, value) in [
        ("DOM_KEY_LOCATION_STANDARD", 0.0),
        ("DOM_KEY_LOCATION_LEFT", 1.0),
        ("DOM_KEY_LOCATION_RIGHT", 2.0),
        ("DOM_KEY_LOCATION_NUMPAD", 3.0),
    ] {
        let bits = value::float_bits(value);
        def_num(scope, keyboard_event_ctor, name, bits, false, true, false)?;
        def_num(scope, keyboard_event_proto, name, bits, false, true, false)?;
    }

    let composition_event_proto = ordinary(scope)?;
    set_proto(scope, composition_event_proto, ui_event_proto)?;
    def_dom_attribute(
        scope,
        composition_event_proto,
        "data",
        N_COMP_DATA,
        function_proto,
    )?;
    install_enumerable(
        scope,
        composition_event_proto,
        object_proto,
        string_proto,
        function_proto,
        &[Method {
            name: "initCompositionEvent",
            id: N_INIT_COMPOSITION,
            // Spec: WHATWG Web IDL §3.7.4: only `typeArg` is required.
            length: 1,
        }],
    )?;
    def_brand(
        scope,
        composition_event_proto,
        string_proto,
        "CompositionEvent",
    )?;
    let composition_event_ctor = def_constructible_interface(
        scope,
        "CompositionEvent",
        1,
        N_COMPOSITION_EVENT,
        composition_event_proto,
        function_proto,
        Some(ui_event_ctor),
    )?;

    let input_event_proto = ordinary(scope)?;
    set_proto(scope, input_event_proto, ui_event_proto)?;
    for (key, id) in [
        ("data", N_INPUT_DATA),
        ("isComposing", N_INPUT_ISCOMPOSING),
        ("inputType", N_INPUT_TYPE),
    ] {
        def_dom_attribute(scope, input_event_proto, key, id, function_proto)?;
    }
    def_brand(scope, input_event_proto, string_proto, "InputEvent")?;
    let input_event_ctor = def_constructible_interface(
        scope,
        "InputEvent",
        1,
        N_INPUT_EVENT,
        input_event_proto,
        function_proto,
        Some(ui_event_ctor),
    )?;

    let error_event_proto = ordinary(scope)?;
    set_proto(scope, error_event_proto, event_proto)?;
    for (key, id) in [
        ("message", N_ERR_MESSAGE),
        ("filename", N_ERR_FILENAME),
        ("lineno", N_ERR_LINENO),
        ("colno", N_ERR_COLNO),
        ("error", N_ERR_ERROR),
    ] {
        def_dom_attribute(scope, error_event_proto, key, id, function_proto)?;
    }
    def_brand(scope, error_event_proto, string_proto, "ErrorEvent")?;
    let error_event_ctor = def_constructible_interface(
        scope,
        "ErrorEvent",
        1,
        N_ERROR_EVENT,
        error_event_proto,
        function_proto,
        Some(event_ctor),
    )?;

    let touch_event_proto = ordinary(scope)?;
    set_proto(scope, touch_event_proto, ui_event_proto)?;
    def_brand(scope, touch_event_proto, string_proto, "TouchEvent")?;
    let touch_event_ctor = def_constructible_interface(
        scope,
        "TouchEvent",
        1,
        N_TOUCH_EVENT,
        touch_event_proto,
        function_proto,
        Some(ui_event_ctor),
    )?;

    // `TransitionEvent` (CSS Transitions Level 2 §4). The wrapper brands as
    // `KIND_DOM_EVENT`; `propertyName`/`elapsedTime`/`pseudoElement` live in
    // hidden ` `-prefixed own properties so prototype accessors stay
    // authoritative.
    let transition_event_proto = ordinary(scope)?;
    set_proto(scope, transition_event_proto, ui_event_proto)?;
    for (key, id) in [
        ("propertyName", N_TRANS_EVENT_PROPERTY_NAME),
        ("elapsedTime", N_TRANS_EVENT_ELAPSED_TIME),
        ("pseudoElement", N_TRANS_EVENT_PSEUDO_ELEMENT),
    ] {
        def_dom_attribute(scope, transition_event_proto, key, id, function_proto)?;
    }
    def_brand(
        scope,
        transition_event_proto,
        string_proto,
        "TransitionEvent",
    )?;
    let transition_event_ctor = def_constructible_interface(
        scope,
        "TransitionEvent",
        1,
        N_TRANSITION_EVENT,
        transition_event_proto,
        function_proto,
        Some(ui_event_ctor),
    )?;
    let animation_event_proto = ordinary(scope)?;
    set_proto(scope, animation_event_proto, event_proto)?;
    for (key, id) in [
        ("animationName", N_ANIM_EVENT_NAME),
        ("elapsedTime", N_ANIM_EVENT_ELAPSED),
        ("pseudoElement", N_ANIM_EVENT_PSEUDO),
    ] {
        def_dom_attribute(scope, animation_event_proto, key, id, function_proto)?;
    }
    def_brand(scope, animation_event_proto, string_proto, "AnimationEvent")?;
    let animation_event_ctor = def_constructible_interface(
        scope,
        "AnimationEvent",
        1,
        N_ANIMATION_EVENT,
        animation_event_proto,
        function_proto,
        Some(event_ctor),
    )?;

    // Legacy `document.createEvent` aliases that name real event interfaces.
    // Each reuses the plain `Event` cell with the aliased prototype; only the
    // interfaces installed above carry extra members. `WheelEvent` is
    // intentionally absent: WHATWG DOM §4.5 keeps it a `NotSupportedError`.
    let before_unload_proto = ordinary(scope)?;
    set_proto(scope, before_unload_proto, event_proto)?;
    // Spec: WHATWG HTML §7.4.6: BeforeUnloadEvent.returnValue attribute. The
    // legacy Event accessor pair already implements its first step; expose the
    // same pair as an own member of BeforeUnloadEvent.prototype.
    let before_unload_get = make_fn(
        scope,
        "get returnValue",
        0,
        N_EVENT_RETURN_VALUE,
        function_proto,
        false,
    )?;
    let before_unload_set = make_fn(
        scope,
        "set returnValue",
        1,
        N_EVENT_RETURN_VALUE_SET,
        function_proto,
        false,
    )?;
    def_dom_attribute_pair(
        scope,
        before_unload_proto,
        "returnValue",
        Some(before_unload_get),
        Some(before_unload_set),
    )?;
    def_brand(
        scope,
        before_unload_proto,
        string_proto,
        "BeforeUnloadEvent",
    )?;
    // Spec: WHATWG HTML §7.4.6: BeforeUnloadEvent has no constructor, so the
    // interface object is not constructible and its `.length` is 0.
    let before_unload_ctor = def_interface(
        scope,
        "BeforeUnloadEvent",
        before_unload_proto,
        function_proto,
        Some(event_ctor),
    )?;
    let drag_event_proto = ordinary(scope)?;
    set_proto(scope, drag_event_proto, mouse_event_proto)?;
    def_brand(scope, drag_event_proto, string_proto, "DragEvent")?;
    let drag_event_ctor = def_constructible_interface(
        scope,
        "DragEvent",
        1,
        N_MOUSE_EVENT,
        drag_event_proto,
        function_proto,
        Some(mouse_event_ctor),
    )?;
    let hash_change_proto = ordinary(scope)?;
    set_proto(scope, hash_change_proto, event_proto)?;
    def_brand(scope, hash_change_proto, string_proto, "HashChangeEvent")?;
    let hash_change_ctor = def_constructible_interface(
        scope,
        "HashChangeEvent",
        1,
        N_DOM_EVENT,
        hash_change_proto,
        function_proto,
        Some(event_ctor),
    )?;
    let message_event_proto = ordinary(scope)?;
    set_proto(scope, message_event_proto, event_proto)?;
    // Spec: WHATWG HTML §7.3.2 — `data` is the only member this tier keeps; the
    // rest of the dictionary is accepted and ignored.
    def_dom_attribute(
        scope,
        message_event_proto,
        "data",
        N_DOM_MESSAGE_DATA,
        function_proto,
    )?;
    def_brand(scope, message_event_proto, string_proto, "MessageEvent")?;
    let message_event_ctor = def_constructible_interface(
        scope,
        "MessageEvent",
        1,
        N_DOM_MESSAGE_EVENT,
        message_event_proto,
        function_proto,
        Some(event_ctor),
    )?;
    let storage_event_proto = ordinary(scope)?;
    set_proto(scope, storage_event_proto, event_proto)?;
    def_brand(scope, storage_event_proto, string_proto, "StorageEvent")?;
    let storage_event_ctor = def_constructible_interface(
        scope,
        "StorageEvent",
        1,
        crate::exec::events::N_STORAGE_EVENT_CTOR,
        storage_event_proto,
        function_proto,
        Some(event_ctor),
    )?;
    let text_event_proto = ordinary(scope)?;
    set_proto(scope, text_event_proto, ui_event_proto)?;
    // Spec: UI Events §5.8: TextEvent.data and initTextEvent(type, ...).
    def_dom_attribute(scope, text_event_proto, "data", N_COMP_DATA, function_proto)?;
    install_enumerable(
        scope,
        text_event_proto,
        object_proto,
        string_proto,
        function_proto,
        &[Method {
            name: "initTextEvent",
            id: N_INIT_TEXT_EVENT,
            length: 1,
        }],
    )?;
    def_brand(scope, text_event_proto, string_proto, "TextEvent")?;
    // Spec: UI Events §5.8: TextEvent has no constructor in the IDL, so its
    // interface object length is 0 and construction throws Illegal constructor.
    let text_event_ctor = def_interface(
        scope,
        "TextEvent",
        text_event_proto,
        function_proto,
        Some(ui_event_ctor),
    )?;
    let device_motion_proto = ordinary(scope)?;
    set_proto(scope, device_motion_proto, event_proto)?;
    def_brand(
        scope,
        device_motion_proto,
        string_proto,
        "DeviceMotionEvent",
    )?;
    let device_motion_ctor = def_constructible_interface(
        scope,
        "DeviceMotionEvent",
        1,
        N_DOM_EVENT,
        device_motion_proto,
        function_proto,
        Some(event_ctor),
    )?;
    let device_orientation_proto = ordinary(scope)?;
    set_proto(scope, device_orientation_proto, event_proto)?;
    def_brand(
        scope,
        device_orientation_proto,
        string_proto,
        "DeviceOrientationEvent",
    )?;
    let device_orientation_ctor = def_constructible_interface(
        scope,
        "DeviceOrientationEvent",
        1,
        N_DOM_EVENT,
        device_orientation_proto,
        function_proto,
        Some(event_ctor),
    )?;
    for (name, ctor) in [
        ("UIEvent", ui_event_ctor),
        ("FocusEvent", focus_event_ctor),
        ("MouseEvent", mouse_event_ctor),
        ("WheelEvent", wheel_event_ctor),
        ("KeyboardEvent", keyboard_event_ctor),
        ("CompositionEvent", composition_event_ctor),
        ("InputEvent", input_event_ctor),
        ("ErrorEvent", error_event_ctor),
        ("TouchEvent", touch_event_ctor),
        ("TransitionEvent", transition_event_ctor),
        ("AnimationEvent", animation_event_ctor),
        ("BeforeUnloadEvent", before_unload_ctor),
        ("DragEvent", drag_event_ctor),
        ("HashChangeEvent", hash_change_ctor),
        ("MessageEvent", message_event_ctor),
        ("StorageEvent", storage_event_ctor),
        ("TextEvent", text_event_ctor),
        ("DeviceMotionEvent", device_motion_ctor),
        ("DeviceOrientationEvent", device_orientation_ctor),
    ] {
        def_gc(scope, global, name, ctor, true, false, true)?;
    }

    let array_proto = scope.handle_from_named_root::<JsCell>("array.proto")?;
    let listeners = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ARRAY);
        cell.set_proto(token.field(array_proto));
        cell
    })?;
    let last_error = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ARRAY);
        cell.set_proto(token.field(array_proto));
        cell
    })?;

    Ok(DomEventsPart {
        parser_proto,
        parser_ctor,
        mutation_record_proto,
        mutation_record_ctor,
        mutation_observer_proto,
        mutation_observer_ctor,
        observers,
        node_list_proto,
        array_proto,
        node_list_ctor,
        style_sheet_list_proto,
        style_sheet_list_ctor,
        style_sheet_base_proto,
        style_sheet_base_ctor,
        style_sheet_proto,
        style_sheet_ctor,
        style_proto,
        style_ctor,
        html_collection_proto,
        html_collection_ctor,
        installed_collections,
        node_filter_ctor,
        tree_walker_proto,
        tree_walker_ctor,
        html_form_proto,
        html_form_ctor,
        html_form_controls_proto,
        html_form_controls_ctor,
        html_input_proto,
        html_input_ctor,
        html_textarea_proto,
        html_textarea_ctor,
        html_button_proto,
        html_button_ctor,
        html_select_proto,
        html_select_ctor,
        html_option_proto,
        html_option_ctor,
        html_fieldset_proto,
        html_fieldset_ctor,
        form_data_proto,
        form_data_ctor,
        attr_proto,
        attr_ctor,
        named_node_map_proto,
        named_node_map_ctor,
        string_map_proto,
        string_map_ctor,
        event_proto,
        event_ctor,
        custom_event_proto,
        custom_event_ctor,
        ui_event_proto,
        focus_event_proto,
        mouse_event_proto,
        wheel_event_proto,
        keyboard_event_proto,
        composition_event_proto,
        input_event_proto,
        error_event_proto,
        touch_event_proto,
        transition_event_proto,
        animation_event_proto,
        before_unload_proto,
        drag_event_proto,
        hash_change_proto,
        message_event_proto,
        storage_event_proto,
        text_event_proto,
        device_motion_proto,
        device_orientation_proto,
        listeners,
        last_error,
    })
}
